use ui_core::network::{Priority, ReadExecutor};
use media_core::playlist::{Order, Playlist};
mod actions;
mod preview;
mod render;
mod weekly;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    num::NonZeroU64,
    ops::Range,
    rc::Rc,
    time::{Duration, Instant},
};

use app_core::{
    Application, Episode, RequestError,
    accounts::{Account, Purpose},
    feed::{Card, CardTarget, Page as CardPage, PageRequest, RankCategory, Source, WeeklyIssue},
    links::{VideoId, VideoLink},
    snapshots::{self, Snapshot},
};
use gpui_kit::{component::WindowExt, Context, FocusHandle, ScrollHandle, Task, Window, point};

use ui_core::{
    accounts::AccountChanges,
    feed::{BrowseIdentity, PlatformBlocks, Reader, local_blocks},
    snapshot::{LoadMode, Read, SnapshotRead},
};
use crate::{
    MainView, PageContent, PageState, VideoOpen,
    navigation::{HomeTab, Page, Route},
    preferences::{
        Settings,
        feed::{FeedPrefs, Scope},
    },
    ui::{feedback::Feedback, reveal::CoverReveal},
};

use ui_kit::ui::grid::{BrowseColumns, CardGrid};
use actions::CardActions;

const RECOMMENDATION_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
const MAX_FEED_CARDS: usize = 384;
const MAX_CACHED_FEEDS: usize = 8;
const MAX_RECENT_CURSORS: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Feed {
    Recommended(Source),
    Popular,
    Ranking(RankCategory),
    Weekly { number: u32, uid: Option<NonZeroU64> },
    Classics,
}

impl Feed {
    fn snapshot(self) -> Option<Snapshot<CardPage>> {
        match self {
            Self::Ranking(category) => Some(snapshots::ranking(category)),
            Self::Weekly { number, uid } => Some(snapshots::weekly(number, uid)),
            Self::Classics => Some(snapshots::classics()),
            _ => None,
        }
    }

    fn rolling_head(self) -> Option<Snapshot<CardPage>> {
        match self {
            Self::Recommended(source) => Some(snapshots::home_feed(Some(source))),
            Self::Popular => Some(snapshots::home_feed(None)),
            _ => None,
        }
    }

    fn head(self) -> Option<Snapshot<CardPage>> {
        self.snapshot().or_else(|| self.rolling_head())
    }

    fn scope(self) -> Scope {
        match self {
            Self::Recommended(source) => Scope::Recommendation(source),
            _ => Scope::Browse,
        }
    }

    fn start(self, operation: LoadKind, priority: Priority, cx: &gpui_kit::App) -> FeedRequest {
        let api = crate::application(cx);
        let identity = BrowseIdentity::recommendations(cx);
        let revision = api.snapshots().revision();
        FeedRequest {
            started: Instant::now(),
            task: cx.background_executor().spawn_read(priority, async move {
                let reader = identity.reader(&api)?;
                if matches!(operation, LoadKind::Initial)
                    && let Some(snapshot) = self.head().map(|head| head.for_reader(reader.uid()))
                {
                    let (cached, refresh) = LoadMode::Open.plan(|| snapshot.read(api.snapshots()));
                    if let Some(page) = cached {
                        return Ok(FeedResponse { page, revalidate: refresh });
                    }
                }
                self.response(&api, operation, &reader, revision)
            }),
        }
    }

    fn response(
        self,
        api: &Application,
        operation: LoadKind,
        reader: &Reader,
        revision: u64,
    ) -> Result<FeedResponse, RequestError> {
        let snapshot = self
            .head()
            .filter(|_| !matches!(operation, LoadKind::More(_)))
            .map(|snapshot| snapshot.for_reader(reader.uid()));
        let page = self.fetch(api, operation, reader)?;
        if let Some(snapshot) = snapshot {
            snapshot.write_at(api.snapshots(), revision, &page);
        }
        Ok(FeedResponse { page, revalidate: false })
    }

    fn fetch(
        self,
        api: &Application,
        operation: LoadKind,
        reader: &Reader,
    ) -> Result<CardPage, RequestError> {
        let cookie = reader.cookie();
        let cookie = cookie.as_ref();
        let unpaged = |cards| CardPage { cards, next: None };
        let page = match operation {
            LoadKind::More(page) => page,
            _ => 1,
        };
        match self {
            Self::Recommended(source) => api.feeds().recommendations(
                source,
                match operation {
                    LoadKind::Initial => PageRequest::Initial,
                    LoadKind::Refresh(index) => PageRequest::Refresh(index),
                    LoadKind::More(index) => PageRequest::More(index),
                },
                cookie,
                reader.session.as_ref().and_then(|session| session.access_key()),
                reader.buvid.as_ref(),
            ),
            Self::Popular => api.feeds().popular_page(page, cookie),
            Self::Ranking(category) => api.feeds().ranking_cards(category, cookie).map(unpaged),
            Self::Weekly { number, uid } => {
                if reader.uid() != uid {
                    return Err(RequestError::Retryable("推荐账号已切换，请重新加载。".into()));
                }
                api.feeds().weekly(number, cookie).map(unpaged)
            }
            Self::Classics => api.feeds().classics(page, cookie),
        }
    }
}

#[derive(Clone, Copy)]
enum LoadKind {
    Initial,
    Refresh(u32),
    More(u32),
}

struct FeedRequest {
    started: Instant,
    task: ui_core::network::ReadTask<Result<FeedResponse, RequestError>>,
}

struct FeedResponse {
    page: CardPage,
    revalidate: bool,
}

enum AppendTrigger {
    Prefetch { visible_cards: usize },
    Button,
}

enum Status {
    Loading {
        id: u64,
        appending: bool,
        visible: bool,
        _request: Task<()>,
        _delay: Task<()>,
    },
    Ready,
    Failed(LoadKind, RequestError),
}

struct FeedState {
    keyboard: RefCell<super::GridSelection<CardTarget>>,
    cards: Vec<Card>,
    next: Option<u32>,
    loaded_cursors: VecDeque<u32>,
    retained: Option<Range<usize>>,
    refresh_buffer: Vec<Card>,
    cover_reveal: RefCell<CoverReveal>,
    titles: RefCell<Option<render::TitleLayout>>,
    status: Status,
    revalidation: Option<Task<()>>,
    request_started: Instant,
    last_used: Instant,
    last_prefetch_card_count: Option<usize>,
    refreshed_unchanged: Option<gpui_kit::Entity<Feedback>>,
}

impl FeedState {
    fn new(now: Instant) -> Self {
        Self {
            keyboard: RefCell::default(),
            cards: Vec::new(),
            next: None,
            loaded_cursors: VecDeque::new(),
            retained: None,
            refresh_buffer: Vec::new(),
            cover_reveal: RefCell::default(),
            titles: RefCell::default(),
            status: Status::Ready,
            revalidation: None,
            request_started: now,
            last_used: now,
            last_prefetch_card_count: None,
            refreshed_unchanged: None,
        }
    }

    fn fail(&mut self, kind: LoadKind, error: RequestError) -> Option<String> {
        if matches!(kind, LoadKind::Refresh(_)) && !self.cards.is_empty() {
            self.status = Status::Ready;
            Some(format!("刷新失败 · {error}"))
        } else {
            self.status = Status::Failed(kind, error);
            None
        }
    }

    fn replace_snapshot(&mut self, mut page: CardPage) -> bool {
        let mut seen = HashSet::new();
        page.cards.retain(|card| seen.insert(card.target.clone()));
        if self.cards == page.cards && self.next == page.next {
            return false;
        }
        let positions: HashMap<_, _> = self
            .cards
            .iter()
            .enumerate()
            .map(|(index, card)| ((&card.target, &card.cover), index))
            .collect();
        self.cover_reveal.get_mut().retain_shown(
            page.cards
                .iter()
                .map(|card| positions.get(&(&card.target, &card.cover)).copied()),
        );
        self.cards = page.cards;
        *self.titles.get_mut() = None;
        self.next = page.next;
        self.loaded_cursors.clear();
        self.last_prefetch_card_count = None;
        true
    }

    fn has_new_cards(&self, cards: &[Card]) -> bool {
        let visible: HashSet<_> = self.cards.iter().map(|card| &card.target).collect();
        cards.iter().any(|card| !visible.contains(&card.target))
    }

    fn ready_cursor(&self) -> Option<u32> {
        match self.status {
            Status::Ready => self.next,
            _ => None,
        }
    }

    fn can_prefetch(&self, visible_cards: usize) -> bool {
        self.last_prefetch_card_count.is_none_or(|count| visible_cards > count)
    }

    fn accept(
        &mut self,
        page: CardPage,
        operation: LoadKind,
        retained_columns: Option<usize>,
        allows: impl Fn(&Card) -> bool,
    ) -> bool {
        match operation {
            LoadKind::More(cursor) => {
                if self.loaded_cursors.len() == MAX_RECENT_CURSORS {
                    self.loaded_cursors.pop_front();
                }
                self.loaded_cursors.push_back(cursor);
            }
            _ => {
                self.loaded_cursors.clear();
                self.last_prefetch_card_count = None;
            }
        }
        self.next = page.next.filter(|cursor| !self.loaded_cursors.contains(cursor));
        self.status = Status::Ready;
        let mut seen = HashSet::new();
        if matches!(operation, LoadKind::More(_)) {
            seen.extend(self.cards.iter().map(|card| card.target.clone()));
            seen.extend(self.refresh_buffer.iter().map(|card| card.target.clone()));
        }
        let mut unique = |card: &Card| seen.insert(card.target.clone());
        match operation {
            LoadKind::More(_) => {
                self.cards.extend(page.cards.into_iter().filter(unique));
                self.cover_reveal.get_mut().resize(self.cards.len());
                false
            }
            LoadKind::Refresh(_) if let Some(columns) = retained_columns => {
                let candidates: Vec<_> = self
                    .refresh_buffer
                    .drain(..)
                    .chain(page.cards)
                    .filter(&mut unique)
                    .collect();
                let visible = candidates.iter().filter(|card| allows(card)).count();
                let mut remaining = visible / columns * columns;
                let mut fresh = Vec::new();
                for card in candidates {
                    if !allows(&card) {
                        fresh.push(card);
                    } else if remaining > 0 {
                        remaining -= 1;
                        fresh.push(card);
                    } else {
                        self.refresh_buffer.push(card);
                    }
                }
                let mut seen: HashSet<_> = fresh.iter().map(|card| card.target.clone()).collect();
                let changed = self.has_new_cards(&fresh);
                if !fresh.is_empty() {
                    let boundary = fresh.len();
                    fresh.extend(
                        self.cards
                            .drain(..)
                            .filter(|card| seen.insert(card.target.clone()))
                            .take(MAX_FEED_CARDS.saturating_sub(boundary)),
                    );
                    self.retained = (fresh.len() > boundary).then_some(boundary..fresh.len());
                    self.cards = fresh;
                    *self.titles.get_mut() = None;
                    *self.cover_reveal.get_mut() = CoverReveal::new(self.cards.len());
                }
                changed
            }
            _ => {
                let cards: Vec<_> = page.cards.into_iter().filter(unique).collect();
                let changed = matches!(operation, LoadKind::Refresh(_)) && self.has_new_cards(&cards);
                self.cards = cards;
                *self.titles.get_mut() = None;
                self.retained = None;
                self.refresh_buffer.clear();
                *self.cover_reveal.get_mut() = CoverReveal::new(self.cards.len());
                changed
            }
        }
    }

    fn trim_appended_cards(&mut self, scroll: &ScrollHandle) {
        let excess = self.cards.len().saturating_sub(MAX_FEED_CARDS);
        if excess == 0 {
            return;
        }
        let keyboard = self.keyboard.borrow();
        let (removed, visible_removed, height) = if keyboard.has_items() {
            let remaining: HashSet<_> = self.cards[excess..].iter().map(|card| &card.target).collect();
            let Some(prefix) = keyboard.prefix_above(|key| remaining.contains(key)) else {
                return;
            };
            let Some(index) = self
                .cards
                .iter()
                .position(|card| &card.target == prefix.first_remaining)
            else {
                return;
            };
            (index, prefix.removed, prefix.height)
        } else {
            (excess, 0, gpui_kit::px(0.))
        };
        drop(keyboard);
        let offset = scroll.offset();
        scroll.set_offset(point(offset.x, offset.y + height));
        self.cards.drain(..removed);
        *self.titles.get_mut() = None;
        self.cover_reveal.get_mut().trim(removed);
        self.retained = self.retained.take().and_then(|range| {
            let start = range.start.saturating_sub(removed);
            let end = range.end.saturating_sub(removed);
            (start < end).then_some(start..end)
        });
        if let Some(count) = &mut self.last_prefetch_card_count {
            *count = count.saturating_sub(visible_removed);
        }
    }
}

#[derive(PartialEq, Eq)]
struct Weekly {
    uid: Option<NonZeroU64>,
    issues: Rc<[WeeklyIssue]>,
    selected: usize,
}

impl Weekly {
    fn normalize(issues: &mut Vec<WeeklyIssue>) {
        issues.sort_by_key(|issue| std::cmp::Reverse(issue.number));
        issues.dedup_by_key(|issue| issue.number);
    }

    fn new(uid: Option<NonZeroU64>, mut issues: Vec<WeeklyIssue>) -> Self {
        Self::normalize(&mut issues);
        Self { uid, issues: issues.into(), selected: 0 }
    }

    fn refreshed(&self, issues: Vec<WeeklyIssue>) -> Self {
        let mut next = Self::new(self.uid, issues);
        if self.selected != 0
            && let Some(issue) = self.selected()
        {
            next.select(issue.number);
        }
        next
    }

    fn selected(&self) -> Option<&WeeklyIssue> {
        self.issues.get(self.selected)
    }

    fn select(&mut self, number: u32) -> bool {
        let Some(index) = self.issues.iter().position(|issue| issue.number == number) else {
            return false;
        };
        if index == self.selected {
            return false;
        }
        self.selected = index;
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct AccountRevision {
    main: u64,
    recommendations: BrowseIdentity,
}

impl AccountRevision {
    fn read(cx: &gpui_kit::App) -> Self {
        Self {
            main: AccountChanges::revision(cx, Purpose::Main),
            recommendations: BrowseIdentity::recommendations(cx),
        }
    }
}

#[derive(Clone)]
struct CardFocus {
    play: FocusHandle,
    later: FocusHandle,
}

pub(crate) struct HomeFeed {
    focus: RefCell<HashMap<CardTarget, CardFocus>>,
    lists: HashMap<Feed, FeedState>,
    columns: BrowseColumns,
    next_request: u64,
    region: RankCategory,
    weekly: SnapshotRead<Weekly>,
    source: Source,
}

impl HomeFeed {
    pub(crate) fn new(source: Source) -> Self {
        Self {
            focus: RefCell::default(),
            lists: HashMap::new(),
            columns: BrowseColumns::default(),
            next_request: 0,
            region: RankCategory::All,
            weekly: SnapshotRead::default(),
            source,
        }
    }

    pub(crate) fn save(&self, tab: HomeTab) -> Option<(Source, RankCategory, CardPage)> {
        let feed = self.current(tab)?;
        if matches!(feed, Feed::Weekly { .. }) {
            return None;
        }
        let state = self.lists.get(&feed)?;
        if state.cards.is_empty() || state.cards.len() > MAX_FEED_CARDS {
            return None;
        }
        Some((
            self.source,
            self.region,
            CardPage { cards: state.cards.clone(), next: state.next },
        ))
    }

    pub(crate) fn resume(tab: HomeTab, source: Source, region: RankCategory, cards: CardPage) -> Self {
        let mut home = Self::new(source);
        home.region = region;
        if let Some(feed) = home.current(tab) {
            let mut state = FeedState::new(Instant::now());
            state.replace_snapshot(cards);
            home.insert_feed(feed, state);
        }
        home
    }

    pub(crate) fn cached(
        store: &dyn snapshots::SnapshotStore,
        tab: HomeTab,
        source: Source,
        uid: Option<NonZeroU64>,
    ) -> Option<CardPage> {
        let feed = Self::new(source).current(tab)?;
        feed.head()?.for_reader(uid).read(store).into_value()
    }

    pub(super) fn grid(&mut self, width: f32, settings: &Settings) -> CardGrid {
        self.columns.layout(width, settings)
    }

    fn adjacent_rank_category(&self, next: bool) -> Option<RankCategory> {
        super::adjacent_category(&RankCategory::ALL, self.region, next)
    }

    fn current(&self, tab: HomeTab) -> Option<Feed> {
        match tab {
            HomeTab::Recommend => Some(Feed::Recommended(self.source)),
            HomeTab::Popular => Some(Feed::Popular),
            HomeTab::Ranking => Some(Feed::Ranking(self.region)),
            HomeTab::Weekly => match &self.weekly.read {
                Read::Ready(weekly) => weekly
                    .selected()
                    .map(|issue| Feed::Weekly { number: issue.number, uid: weekly.uid }),
                _ => None,
            },
            HomeTab::Classics => Some(Feed::Classics),
        }
    }

    fn unloaded_feed(&mut self, tab: HomeTab) -> Option<Feed> {
        let feed = self.current(tab)?;
        if let Some(list) = self.lists.get_mut(&feed) {
            list.last_used = Instant::now();
            return None;
        }
        Some(feed)
    }

    fn insert_feed(&mut self, feed: Feed, state: FeedState) {
        if self.lists.len() >= MAX_CACHED_FEEDS
            && let Some((&oldest, _)) = self.lists.iter().min_by_key(|(_, list)| list.last_used)
        {
            self.lists.remove(&oldest);
            self.prune_focus();
        }
        self.lists.insert(feed, state);
    }

    fn cancel_fetches(&mut self) {
        self.weekly.cancel();
        self.lists.retain(|_, list| {
            list.revalidation = None;
            if let Status::Loading { appending, .. } = list.status {
                if !appending && list.cards.is_empty() {
                    return false;
                }
                list.last_prefetch_card_count = None;
                list.status = Status::Ready;
            }
            true
        });
    }

    fn prune_focus(&mut self) {
        let targets: HashSet<_> = self
            .lists
            .values()
            .flat_map(|list| list.cards.iter().map(|card| &card.target))
            .collect();
        self.focus.get_mut().retain(|target, _| targets.contains(target));
    }
}

pub(crate) struct HomeFeeds {
    account_revision: AccountRevision,
    recommendation_account: Option<Account>,
    platform_owner: Option<NonZeroU64>,
    platform_blocks: PlatformBlocks,
    pub(crate) local_blocks: BTreeMap<NonZeroU64, String>,
    pub(crate) block_error: Option<String>,
    platform_request: Option<Task<()>>,
    actions: CardActions,
    preview: Option<preview::Preview>,
}

impl HomeFeeds {
    pub(crate) fn new(saved: Option<&ui_account::SavedAccounts>, cx: &gpui_kit::App) -> Self {
        let recommendation_account = saved
            .filter(|_| !cx.global::<ui_core::incognito::Incognito>().is_enabled())
            .and_then(|saved| saved.selected_account(Purpose::Recommendations))
            .cloned();
        Self {
            account_revision: AccountRevision::read(cx),
            recommendation_account,
            platform_owner: None,
            platform_blocks: PlatformBlocks::current(cx),
            local_blocks: BTreeMap::new(),
            block_error: None,
            platform_request: None,
            actions: CardActions::default(),
            preview: None,
        }
    }

    pub(crate) fn recommendation_source(&self, prefs: &FeedPrefs) -> Source {
        Self::source_for(prefs, self.recommendation_account.as_ref())
    }

    pub(crate) fn source_for(prefs: &FeedPrefs, account: Option<&Account>) -> Source {
        prefs
            .source
            .unwrap_or_else(|| Source::for_account(account.map(|account| account.method)))
    }

    fn allows(&self, prefs: &FeedPrefs, feed: Feed, card: &Card) -> bool {
        let blocked = card.owner_id.is_some_and(|uid| {
            self.platform_blocks.contains(uid) || self.local_blocks.contains_key(&uid)
        });
        !blocked
            && !self.actions.hidden(feed, &card.target, self.feedback_uid(feed))
            && prefs.filters.allows(card, feed.scope())
    }

    fn feedback_uid(&self, feed: Feed) -> Option<NonZeroU64> {
        match feed {
            Feed::Recommended(Source::App) => {
                self.recommendation_account.as_ref().map(|account| account.mid)
            }
            Feed::Recommended(_) => self.platform_owner,
            _ => None,
        }
    }
}

fn recommendation_account(cx: &gpui_kit::App) -> Option<Account> {
    BrowseIdentity::recommendations(cx)
        .reader(&crate::application(cx))
        .ok()?
        .session
        .map(|session| session.account().clone())
}

impl PageState {
    fn feed(&self) -> &RefCell<HomeFeed> {
        match &self.content {
            PageContent::HomeFeed(state) => state,
            _ => unreachable!(),
        }
    }

    fn reset_feed(&self) {
        let mut feed = self.feed().borrow_mut();
        feed.weekly = SnapshotRead::default();
        feed.lists.clear();
        feed.focus.get_mut().clear();
        self.resume_focus.take();
        self.reset_scroll();
    }
}

impl MainView {
    fn feed_page(&self) -> Option<&Rc<PageState>> {
        self.current_page()
            .filter(|page| matches!(page.content, PageContent::HomeFeed(_)))
    }

    pub(crate) fn leave_home_feed(&self) {
        if let Some(page) = self.feed_page() {
            page.feed().borrow_mut().cancel_fetches();
        }
    }

    pub fn home_accounts_changed(&mut self, cx: &mut Context<Self>) {
        let revision = AccountRevision::read(cx);
        let previous = std::mem::replace(&mut self.home_feeds.account_revision, revision);
        let tab = match self.history.current() {
            Route::List(Page::Home(tab), _) => Some(*tab),
            _ => None,
        };
        if previous.main != revision.main {
            self.home_feeds.actions.later = Default::default();
            self.home_feeds.platform_request = None;
            self.publish_blocks(PlatformBlocks::default(), cx);
            self.refresh_platform_blocks(cx);
        }
        if previous.recommendations != revision.recommendations {
            self.home_feeds.recommendation_account = recommendation_account(cx);
            self.sync_recommendations(true, cx);
            self.reset_pgc_browse(cx);
            for affected in [HomeTab::Popular, HomeTab::Ranking, HomeTab::Weekly, HomeTab::Classics] {
                let Some(page) = self.history.home_page(affected) else {
                    continue;
                };
                page.reset_feed();
                if tab == Some(affected) {
                    if affected == HomeTab::Weekly {
                        Self::load_weekly_issues(page, LoadMode::Open, cx);
                    }
                    Self::ensure_home_feed(page, affected, cx);
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn enter_home_tab(&mut self, tab: HomeTab, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_local_blocks(cx);
        if tab == HomeTab::Recommend {
            self.update_recommendation_source(false);
        }
        let Some(page) = self.feed_page() else {
            return;
        };
        if tab == HomeTab::Weekly {
            Self::load_weekly_issues(page, LoadMode::Open, cx);
        }
        let retained = {
            let home = page.feed().borrow();
            home.current(tab)
                .filter(|feed| home.lists.contains_key(feed))
                .map(|feed| (feed, home.next_request))
        };
        if let Some((feed, request)) = retained {
            let page = Rc::downgrade(page);
            let visit = self.history.current_visit_id();
            let view = cx.weak_entity();
            crate::ui::after_next_draw(window, move |_, cx| {
                let _ = view.update(cx, |view, cx| {
                    if view.history.current_visit_id() == visit
                        && let Some(page) = view.active_page(&page)
                    {
                        let home = page.feed().borrow();
                        if home.current(tab) == Some(feed) && home.next_request == request {
                            drop(home);
                            Self::ensure_home_feed(&page, tab, cx);
                        }
                    }
                });
            });
        } else {
            Self::ensure_home_feed(page, tab, cx);
        }
    }

    pub fn refresh_local_blocks(&mut self, cx: &mut Context<Self>) {
        match local_blocks(cx) {
            Ok(blocked) => {
                self.blacklist.retain_local_selection(|uid| blocked.contains_key(uid));
                self.home_feeds.local_blocks = blocked;
            }
            Err(error) => self.home_feeds.block_error = Some(error.to_string()),
        }
        cx.notify();
    }

    fn ensure_home_feed(page: &Rc<PageState>, tab: HomeTab, cx: &mut Context<Self>) {
        let mut home = page.feed().borrow_mut();
        let Some(feed) = home.current(tab) else {
            return;
        };
        let unloaded = home.unloaded_feed(tab).is_some();
        drop(home);
        if unloaded {
            Self::load_home_feed(page, feed, LoadKind::Initial, cx);
        } else {
            Self::revalidate_home_snapshot(page, feed, LoadMode::Open, cx);
        }
    }

    fn notify_feed_failure(&self, message: String, cx: &mut Context<Self>) {
        let _ = self.appearance_observer.0.update(cx, |_, window, cx| {
            window.push_notification(message, cx);
        });
    }

    fn revalidate_home_snapshot(
        page: &Rc<PageState>,
        feed: Feed,
        mode: LoadMode,
        cx: &mut Context<Self>,
    ) {
        let mut home = page.feed().borrow_mut();
        let Some(state) = home.lists.get_mut(&feed) else {
            return;
        };
        if !matches!(state.status, Status::Ready) || state.revalidation.is_some() {
            return;
        }
        let api = crate::application(cx);
        let revision = api.snapshots().revision();
        let target = Rc::downgrade(page);
        let identity = BrowseIdentity::recommendations(cx);
        let request = cx.background_executor().spawn_read(Priority::Background, async move {
            let Some(snapshot) = feed.head() else {
                return Ok(None);
            };
            let reader = identity.reader(&api)?;
            let (_, fetch) = mode.plan(|| snapshot.for_reader(reader.uid()).read(api.snapshots()));
            if !fetch {
                return Ok(None);
            }
            feed.response(&api, LoadKind::Initial, &reader, revision).map(Some)
        });
        state.revalidation = Some(cx.spawn(async move |view, cx| {
            let result = request.await;
            let Some(target) = target.upgrade() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                let mut home = target.feed().borrow_mut();
                let current = matches!(view.history.current(), Route::List(Page::Home(tab), page)
                    if Rc::ptr_eq(page, &target) && home.current(*tab) == Some(feed));
                let Some(state) = home.lists.get_mut(&feed) else {
                    return;
                };
                state.revalidation = None;
                if let Err(error) = result {
                    if matches!(state.status, Status::Ready) {
                        if let Some(message) = state.fail(LoadKind::Refresh(1), error)
                            && current
                        {
                            view.notify_feed_failure(message, cx);
                        }
                        cx.notify();
                    }
                } else if let Ok(Some(response)) = result
                    && target.scroll.offset().y == gpui_kit::Pixels::ZERO
                    && state.loaded_cursors.is_empty()
                    && state.replace_snapshot(response.page)
                {
                    state.status = Status::Ready;
                    home.prune_focus();
                    if view.feed_page().is_some_and(|page| Rc::ptr_eq(page, &target)) {
                        cx.notify();
                    }
                }
            });
        }));
    }

    pub fn refresh_home_tab(&mut self, tab: HomeTab, cx: &mut Context<Self>) {
        let Some(page) = self.feed_page().cloned() else {
            return;
        };
        if tab == HomeTab::Weekly {
            self.refresh_platform_blocks(cx);
            Self::load_weekly_issues(&page, LoadMode::Refresh, cx);
        }
        let state = page.feed().borrow();
        if let Some(feed) = state.current(tab) {
            let loaded = state.lists.get(&feed);
            if tab == HomeTab::Recommend
                && loaded
                    .is_some_and(|list| list.request_started.elapsed() < RECOMMENDATION_REFRESH_INTERVAL)
            {
                return;
            }
            let kind = match loaded {
                _ if feed.snapshot().is_some() => LoadKind::Refresh(1),
                Some(state) if !state.cards.is_empty() => LoadKind::Refresh(state.next.unwrap_or(1)),
                _ => LoadKind::Initial,
            };
            drop(state);
            if tab != HomeTab::Weekly {
                self.refresh_platform_blocks(cx);
                page.reset_scroll();
            }
            Self::load_home_feed(&page, feed, kind, cx);
        }
    }

    pub(crate) fn home_refresh_unchanged(page: &PageState, tab: HomeTab, cx: &gpui_kit::App) -> bool {
        let PageContent::HomeFeed(feed) = &page.content else {
            return false;
        };
        let home = feed.borrow();
        home.current(tab)
            .and_then(|feed| home.lists.get(&feed))
            .and_then(|list| list.refreshed_unchanged.as_ref())
            .is_some_and(|feedback| feedback.read(cx).active())
    }

    pub fn choose_recommendation_source(
        &mut self,
        source: Option<Source>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings.feed.source != source {
            self.edit_settings(window, cx, |settings| settings.feed.source = source);
        }
    }

    fn update_recommendation_source(&self, account_changed: bool) {
        let Some(page) = self.history.home_page(HomeTab::Recommend) else {
            return;
        };
        let source = self.home_feeds.recommendation_source(&self.settings.feed);
        if account_changed || page.feed().borrow().source != source {
            page.reset_feed();
            page.feed().borrow_mut().source = source;
        }
    }

    pub(crate) fn sync_recommendations(&self, account_changed: bool, cx: &mut Context<Self>) {
        self.update_recommendation_source(account_changed);
        if let Route::List(Page::Home(HomeTab::Recommend), page) = self.history.current() {
            Self::ensure_home_feed(page, HomeTab::Recommend, cx);
        }
    }

    fn select_ranking(&mut self, region: RankCategory, cx: &mut Context<Self>) {
        let Route::List(Page::Home(HomeTab::Ranking), page) = self.history.current() else {
            return;
        };
        if page.feed().borrow().region != region {
            self.leave_home_feed();
            page.feed().borrow_mut().region = region;
            page.reset_scroll();
            Self::ensure_home_feed(page, HomeTab::Ranking, cx);
            cx.notify();
        }
    }

    fn select_weekly(&mut self, issue: u32, cx: &mut Context<Self>) {
        let Route::List(Page::Home(HomeTab::Weekly), page) = self.history.current() else {
            return;
        };
        let mut state = page.feed().borrow_mut();
        let Read::Ready(weekly) = &mut state.weekly.read else {
            return;
        };
        if weekly.select(issue) {
            state.cancel_fetches();
            drop(state);
            page.reset_scroll();
            Self::ensure_home_feed(page, HomeTab::Weekly, cx);
            cx.notify();
        }
    }

    fn load_weekly_issues(page: &Rc<PageState>, mode: LoadMode, cx: &mut Context<Self>) {
        let api = crate::application(cx);
        let reader = match BrowseIdentity::recommendations(cx).reader(&api) {
            Ok(reader) => reader,
            Err(error) => {
                if page.feed().borrow_mut().weekly.finish(Err(error)) {
                    cx.notify();
                }
                return;
            }
        };
        let uid = reader.uid();
        let snapshot = snapshots::weekly_issues(uid);
        let (hydrated, fetch) = page.feed().borrow_mut().weekly.begin(
            mode,
            || snapshot.read(api.snapshots()),
            |issues| Weekly::new(uid, issues),
        );
        if hydrated {
            cx.notify();
        }
        if !fetch {
            return;
        }

        let target = Rc::downgrade(page);
        let revision = api.snapshots().revision();
        let task = cx.spawn(async move |view, cx| {
            let request = api.clone();
            let result = cx
                .background_executor()
                .spawn_read(Priority::page(hydrated), async move {
                    request
                        .feeds()
                        .weekly_issues(reader.cookie().as_ref())
                        .map(|mut issues| {
                            Weekly::normalize(&mut issues);
                            issues
                        })
                })
                .await;
            let Some(target) = target.upgrade() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                let mut state = target.feed().borrow_mut();
                let result = result.map(|issues| {
                    snapshot.write_at(api.snapshots(), revision, &issues);
                    match state.weekly.ready() {
                        Some(weekly) if weekly.uid == uid => weekly.refreshed(issues),
                        _ => Weekly::new(uid, issues),
                    }
                });
                let changed = state.weekly.finish(result);
                drop(state);
                if changed {
                    if view.current_page().is_some_and(|page| Rc::ptr_eq(page, &target)) {
                        Self::ensure_home_feed(&target, HomeTab::Weekly, cx);
                    }
                    cx.notify();
                }
            });
        });
        if page.feed().borrow_mut().weekly.track(task) {
            cx.notify();
        }
    }

    fn append_home_feed(
        &self,
        page: &Rc<PageState>,
        feed: Feed,
        cursor: u32,
        trigger: AppendTrigger,
        cx: &mut Context<Self>,
    ) {
        let Route::List(Page::Home(tab), _) = self.history.current() else {
            return;
        };
        let mut home = page.feed().borrow_mut();
        if home.current(*tab) != Some(feed) {
            return;
        }
        let Some(state) = home.lists.get_mut(&feed) else {
            return;
        };
        if state.ready_cursor() != Some(cursor) {
            return;
        }
        let priority = Priority::page(matches!(trigger, AppendTrigger::Prefetch { .. }));
        if let (Feed::Recommended(_), AppendTrigger::Prefetch { visible_cards }) = (feed, trigger) {
            if !state.can_prefetch(visible_cards) {
                return;
            }
            state.last_prefetch_card_count = Some(visible_cards);
        }
        drop(home);
        Self::request_home_feed(page, feed, LoadKind::More(cursor), priority, cx);
    }

    fn load_home_feed(page: &Rc<PageState>, feed: Feed, operation: LoadKind, cx: &mut Context<Self>) {
        Self::request_home_feed(page, feed, operation, Priority::Interactive, cx);
    }

    fn request_home_feed(
        page: &Rc<PageState>,
        feed: Feed,
        operation: LoadKind,
        priority: Priority,
        cx: &mut Context<Self>,
    ) {
        let mut state = page.feed().borrow_mut();
        if let Some(Status::Loading { appending, .. }) =
            state.lists.get(&feed).map(|state| &state.status)
            && !(*appending && matches!(operation, LoadKind::Refresh(_)))
        {
            return;
        }
        let target = Rc::downgrade(page);
        let snapshot_head = feed.snapshot().is_some() && !matches!(operation, LoadKind::More(_));
        let FeedRequest { started: request_started, task: request } =
            feed.start(operation, priority, cx);
        state.next_request += 1;
        let id = state.next_request;
        let task = cx.spawn(async move |view, cx| {
            let result = request.await;
            let Some(target) = target.upgrade() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                let mut home = target.feed().borrow_mut();
                let current = matches!(view.history.current(), Route::List(Page::Home(tab), page)
                    if Rc::ptr_eq(page, &target) && home.current(*tab) == Some(feed));
                let columns = home.columns.count();
                let Some(state) = home.lists.get_mut(&feed) else {
                    return;
                };
                if !matches!(state.status, Status::Loading { id: active, .. } if active == id) {
                    return;
                }
                let retained_columns = (matches!(feed, Feed::Recommended(_))
                    && view.settings.feed.keep_on_refresh
                    && !state.cards.is_empty())
                .then_some(columns);
                match result {
                    Ok(response) => {
                        let FeedResponse { page, revalidate } = response;
                        let changed = if snapshot_head {
                            let changed = state.replace_snapshot(page);
                            state.status = Status::Ready;
                            changed
                        } else {
                            state.accept(page, operation, retained_columns, |card| {
                                view.home_feeds.allows(&view.settings.feed, feed, card)
                            })
                        };
                        if matches!(operation, LoadKind::Refresh(_)) && !changed {
                            state.refreshed_unchanged = Some(Feedback::pulse(cx));
                        }
                        if current && matches!(operation, LoadKind::More(_)) {
                            state.trim_appended_cards(&target.scroll);
                        }
                        home.prune_focus();
                        if revalidate {
                            drop(home);
                            Self::revalidate_home_snapshot(&target, feed, LoadMode::Refresh, cx);
                        }
                    }
                    Err(error) => {
                        if let Some(message) = state.fail(operation, error)
                            && current
                        {
                            view.notify_feed_failure(message, cx);
                        }
                    }
                }
                cx.notify();
            });
        });
        let target = Rc::downgrade(page);
        let delay = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(Duration::from_millis(150)).await;
            let Some(target) = target.upgrade() else {
                return;
            };
            let _ = view.update(cx, |_, cx| {
                let mut state = target.feed().borrow_mut();
                if let Some(FeedState {
                    status: Status::Loading { id: active, visible, .. },
                    ..
                }) = state.lists.get_mut(&feed)
                    && *active == id
                {
                    *visible = true;
                    cx.notify();
                }
            });
        });
        let status = Status::Loading {
            id,
            appending: matches!(operation, LoadKind::More(_)),
            visible: false,
            _request: task,
            _delay: delay,
        };
        if let Some(state) = state.lists.get_mut(&feed) {
            state.revalidation = None;
            state.status = status;
            state.request_started = request_started;
            state.last_used = request_started;
            state.refreshed_unchanged = None;
        } else {
            let mut list = FeedState::new(request_started);
            list.status = status;
            state.insert_feed(feed, list);
        }
        cx.notify();
    }

    fn publish_blocks(&mut self, blocks: PlatformBlocks, cx: &mut Context<Self>) {
        if self.home_feeds.platform_blocks != blocks {
            self.home_feeds.platform_blocks = blocks.clone();
            cx.set_global(blocks);
            cx.notify();
        }
    }

    pub(crate) fn reload_platform_blocks(&mut self, cx: &mut Context<Self>) {
        self.home_feeds.platform_request = None;
        self.refresh_platform_blocks(cx);
    }

    pub(crate) fn refresh_platform_blocks(&mut self, cx: &mut Context<Self>) {
        let owner = match self.account_view.read(cx).snapshot() {
            Ok(saved) => saved.selected_account(Purpose::Main).map(|account| account.mid),
            Err(error) => {
                self.home_feeds.block_error = Some(error.to_owned());
                cx.notify();
                return;
            }
        };
        if self.home_feeds.platform_owner != owner {
            self.home_feeds.platform_owner = owner;
            self.publish_blocks(PlatformBlocks::default(), cx);
            self.home_feeds.platform_request = None;
        }
        if owner.is_none() {
            self.home_feeds.platform_request = None;
            return;
        }
        if self.home_feeds.platform_request.is_some() {
            return;
        }
        let api = crate::application(cx);
        self.home_feeds.platform_request = Some(cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Background, async move {
                    let reader = Reader::selected(&api, Purpose::Main)?;
                    if reader.uid() != owner {
                        return Err(RequestError::Retryable("主账号已切换，请重新加载。".into()));
                    }
                    reader.blocked_creators(&api)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.home_feeds.platform_request = None;
                match result {
                    Ok(blocked) => {
                        view.publish_blocks(PlatformBlocks(blocked.into()), cx);
                    }
                    Err(error) => {
                        view.home_feeds.block_error = Some(format!("无法更新平台黑名单。{error}"))
                    }
                }
                cx.notify();
            });
        }));
    }

    fn open_card(
        &mut self,
        feed: Feed,
        target: &CardTarget,
        play_now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match target {
            CardTarget::Video(id) => self.open_feed_video(feed, id, play_now, window, cx),
            CardTarget::Season(url) => self.open_pgc_url(url, window, cx),
            CardTarget::Dynamic(url) => {
                if let Some(source) = app_core::comments::Source::from_url(url) {
                    self.open_comments(source, url.clone(), window, cx);
                }
            }
        }
    }

    fn open_feed_video(
        &mut self,
        feed: Feed,
        id: &VideoId,
        play_now: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.feed_page() else {
            return;
        };
        let feed_state = page.feed().borrow();
        let Some(state) = feed_state.lists.get(&feed) else {
            return;
        };
        let cards: Vec<_> = self.playable_feed_cards(feed, state).collect();
        let Some(index) = cards.iter().position(|(_, card_id)| *card_id == id) else {
            return;
        };
        let entries = cards.iter().map(|(card, id)| video_episode(card, id)).collect();
        if let Some(playlist) = Playlist::new(entries, index, Order::Forward) {
            let card = cards[index].0.preview();
            drop(feed_state);
            self.open_detail(
                playlist.current().playback_link(false),
                VideoOpen {
                    card,
                    playlist: Some(playlist),
                    play_now,
                    ..Default::default()
                },
                window,
                cx,
            );
        }
    }

    fn playable_feed_cards<'a>(
        &self,
        feed: Feed,
        state: &'a FeedState,
    ) -> impl Iterator<Item = (&'a Card, &'a VideoId)> {
        state.cards.iter().filter_map(move |card| {
            let CardTarget::Video(id) = &card.target else {
                return None;
            };
            self.home_feeds
                .allows(&self.settings.feed, feed, card)
                .then_some((card, id))
        })
    }
}

fn video_episode(card: &Card, id: &VideoId) -> Episode {
    Episode {
        cover: card.cover.clone(),
        cid: card.cid,
        link: VideoLink { id: id.clone(), part: None, start: None },
        title: card.title.clone(),
        duration: card.duration.filter(|&seconds| seconds > 0).map(Duration::from_secs),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn weekly_snapshot_starts_the_latest_feed_and_preserves_a_selected_past_issue() {
        use ui_core::snapshot::fixtures::Snapshots;

        let issue = |number| WeeklyIssue {
            number,
            name: format!("第{number}期"),
            subject: format!("主题 {number}"),
            dates: None,
        };
        let store = Snapshots::default();
        let uid = Some(NonZeroU64::MIN);
        let directory = snapshots::weekly_issues(uid);
        directory.write(&store, &vec![issue(3), issue(2)]);
        let mut state = HomeFeed::new(Source::default());
        assert_eq!(
            state.weekly.begin(
                LoadMode::Open,
                || directory.read(&store),
                |issues| Weekly::new(uid, issues)
            ),
            (true, false)
        );
        let latest = state.current(HomeTab::Weekly).unwrap().snapshot().unwrap();
        let page = CardPage { cards: vec![card(1)], next: None };
        latest.write_at(&store, 0, &page);
        assert_eq!(
            LoadMode::Open.plan(|| snapshots::weekly(3, uid).read(&store)),
            (Some(page.clone()), false)
        );
        assert_eq!(LoadMode::Refresh.plan(|| latest.read(&store)), (None, true));
        assert!(matches!(
            snapshots::weekly(3, None).read(&store),
            snapshots::SnapshotLookup::Miss
        ));
        let Read::Ready(weekly) = &mut state.weekly.read else {
            unreachable!()
        };
        assert_eq!(weekly.selected().unwrap().subject, "主题 3");
        weekly.select(2);
        let same = weekly.refreshed(vec![issue(3), issue(2)]);
        assert!(!state.weekly.finish(Ok(same)));
        assert_eq!(
            state.weekly.begin(
                LoadMode::Refresh,
                || -> app_core::snapshots::SnapshotLookup<Vec<WeeklyIssue>> { panic!() },
                |issues| Weekly::new(uid, issues)
            ),
            (false, true)
        );
        let next = state
            .weekly
            .ready()
            .unwrap()
            .refreshed(vec![issue(4), issue(3), issue(2)]);
        assert!(state.weekly.finish(Ok(next)));
        assert!(state.current(HomeTab::Weekly) == Some(Feed::Weekly { number: 2, uid }));
        let past = state.current(HomeTab::Weekly).unwrap().snapshot().unwrap();
        assert_eq!(LoadMode::Open.plan(|| past.read(&store)), (None, true));
        let stale = Snapshots::stale();
        past.write(&stale, &page);
        assert_eq!(LoadMode::Open.plan(|| past.read(&stale)), (Some(page), true));
    }

    use super::*;

    fn ready_feed() -> FeedState {
        FeedState::new(Instant::now())
    }

    #[test]
    fn refresh_failure_preserves_cards_and_cursor_but_other_failures_allow_retry() {
        let mut state = ready_feed();
        let error = || RequestError::Retryable("请求限流".into());
        assert!(state.fail(LoadKind::Refresh(1), error()).is_none());
        assert!(matches!(state.status, Status::Failed(LoadKind::Refresh(1), _)));
        state.cards.push(card(1));
        state.next = Some(42);
        let message = state.fail(LoadKind::Refresh(1), error()).unwrap();
        assert!(message.contains("请求限流"));
        assert!(matches!(state.status, Status::Ready));
        assert_eq!(state.cards, [card(1)]);
        assert_eq!(state.next, Some(42));
        assert!(state.fail(LoadKind::More(42), error()).is_none());
        assert!(matches!(state.status, Status::Failed(LoadKind::More(42), _)));
    }

    #[test]
    fn leaving_home_releases_pending_reads_and_preserves_pagination() {
        let mut home = HomeFeed::new(Source::Web);
        let loading = |appending| Status::Loading {
            id: 1,
            appending,
            visible: true,
            _request: Task::ready(()),
            _delay: Task::ready(()),
        };
        let mut initial = ready_feed();
        initial.status = loading(false);
        home.insert_feed(Feed::Classics, initial);
        let mut more = ready_feed();
        more.cards.push(card(1));
        more.next = Some(42);
        more.last_prefetch_card_count = Some(1);
        more.status = loading(true);
        home.insert_feed(Feed::Popular, more);
        home.cancel_fetches();
        assert!(!home.lists.contains_key(&Feed::Classics));
        let list = &home.lists[&Feed::Popular];
        assert_eq!(list.cards.len(), 1);
        assert_eq!(list.ready_cursor(), Some(42));
        assert!(list.can_prefetch(1));
    }

    #[test]
    fn only_browse_heads_hydrate_and_unchanged_revalidation_keeps_revealed_covers() {
        use app_core::links::Bvid;
        use ui_core::snapshot::fixtures::Snapshots;

        assert!(Feed::Recommended(Source::Web).snapshot().is_none());
        assert!(Feed::Popular.snapshot().is_none());
        let ranking = Feed::Ranking(RankCategory::Anime).snapshot().unwrap();
        let classics = Feed::Classics.snapshot().unwrap();
        let page = CardPage {
            cards: vec![
                Card {
                    target: CardTarget::Season(
                        "https://www.bilibili.com/bangumi/play/ss1".parse().unwrap(),
                    ),
                    ..card(1)
                },
                Card {
                    target: CardTarget::Video(VideoId::Bv(Bvid::from_aid(NonZeroU64::MIN).unwrap())),
                    ..card(2)
                },
                Card {
                    target: CardTarget::Dynamic("https://www.bilibili.com/opus/3".parse().unwrap()),
                    ..card(3)
                },
            ],
            next: None,
        };

        let fresh = Snapshots::default();
        ranking.write(&fresh, &page);
        assert_eq!(LoadMode::Open.plan(|| ranking.read(&fresh)), (Some(page.clone()), false));
        assert!(matches!(classics.read(&fresh), snapshots::SnapshotLookup::Miss));
        assert_eq!(LoadMode::Refresh.plan(|| ranking.read(&fresh)), (None, true));

        let stale = Snapshots::stale();
        classics.write(&stale, &page);
        let (cached, fetch) = LoadMode::Open.plan(|| classics.read(&stale));
        let mut state = ready_feed();
        assert!(fetch && state.replace_snapshot(cached.unwrap()));
        state.cover_reveal.get_mut().mark_shown(0);
        assert!(!state.replace_snapshot(page.clone()));
        assert!(!state.cover_reveal.get_mut().tracks(0));

        let mut changed = page;
        changed.cards[0].views = Some(30);
        assert!(state.replace_snapshot(changed));
        assert!(!state.cover_reveal.get_mut().tracks(0));
    }

    fn card(id: usize) -> Card {
        Card {
            target: CardTarget::Video(VideoId::Av(NonZeroU64::new(id as u64).unwrap())),
            title: String::new(),
            cover: None,
            owner: String::new(),
            owner_id: None,
            aid: None,
            cid: None,
            duration: None,
            views: None,
            danmaku: None,
            likes: None,
            published: None,
            category: None,
            reason: None,
            badge: None,
            followed: false,
            app_feedback: None,
        }
    }

    #[test]
    fn ranking_shortcuts_follow_the_category_order_and_reuse_loaded_results() {
        let mut home = HomeFeed::new(Source::Web);
        assert!(home.adjacent_rank_category(false).is_none());
        for category in RankCategory::ALL {
            assert!(home.current(HomeTab::Ranking) == Some(Feed::Ranking(category)));
            if let Some(next) = home.adjacent_rank_category(true) {
                home.region = next;
                assert_eq!(home.adjacent_rank_category(false), Some(category));
            }
        }
        assert!(home.adjacent_rank_category(true).is_none());
        assert!(home.unloaded_feed(HomeTab::Ranking) == Some(Feed::Ranking(home.region)));
        home.lists.insert(Feed::Ranking(home.region), ready_feed());
        home.region = home.adjacent_rank_category(false).unwrap();
        assert!(home.unloaded_feed(HomeTab::Ranking) == Some(Feed::Ranking(home.region)));
        home.region = home.adjacent_rank_category(true).unwrap();
        assert!(home.unloaded_feed(HomeTab::Ranking).is_none());
    }

    #[test]
    fn weekly_loads_issues_before_cards_and_loads_only_uncached_selections() {
        let mut home = HomeFeed::new(Source::Web);
        for tab in HomeTab::ALL {
            assert_eq!(home.current(tab).is_none(), tab == HomeTab::Weekly);
        }
        assert!(home.unloaded_feed(HomeTab::Weekly).is_none());
        let issue = |number| WeeklyIssue {
            number,
            name: format!("第 {number} 期"),
            subject: String::new(),
            dates: None,
        };
        home.weekly.read = Read::Ready(Weekly::new(None, vec![issue(19), issue(20), issue(19)]));
        assert!(home.unloaded_feed(HomeTab::Weekly) == Some(Feed::Weekly { number: 20, uid: None }));
        let mut list = ready_feed();
        list.cards.push(card(1));
        home.lists.insert(Feed::Weekly { number: 20, uid: None }, list);

        let Read::Ready(weekly) = &mut home.weekly.read else {
            unreachable!();
        };
        assert_eq!(weekly.issues.len(), 2);
        assert!(!weekly.select(21));
        assert!(!weekly.select(20));
        assert!(weekly.select(19));
        assert!(home.unloaded_feed(HomeTab::Weekly) == Some(Feed::Weekly { number: 19, uid: None }));

        let Read::Ready(weekly) = &mut home.weekly.read else {
            unreachable!();
        };
        assert!(weekly.select(20));
        assert!(home.unloaded_feed(HomeTab::Weekly).is_none());
        assert_eq!(
            home.lists[&Feed::Weekly { number: 20, uid: None }].cards[0].target,
            card(1).target
        );

        home.weekly.read = Read::Ready(Weekly::new(None, vec![]));
        assert!(home.unloaded_feed(HomeTab::Weekly).is_none());
    }

    #[test]
    fn revisiting_any_home_tab_keeps_its_loaded_cards_and_cursor() {
        use crate::navigation::History;

        let route = |tab| {
            PageState::list(
                Page::Home(tab),
                ScrollHandle::new(),
                PageContent::HomeFeed(HomeFeed::new(Source::Web).into()),
            )
        };
        let mut history = History::new(route(HomeTab::Recommend));
        for (index, tab) in HomeTab::ALL.into_iter().enumerate() {
            if tab != HomeTab::Recommend {
                history.push(route(tab));
            }
            let mut home = history.home_page(tab).unwrap().feed().borrow_mut();
            if tab == HomeTab::Weekly {
                home.weekly.read = Read::Ready(Weekly::new(
                    None,
                    vec![WeeklyIssue {
                        number: 20,
                        name: "第 20 期".into(),
                        subject: String::new(),
                        dates: None,
                    }],
                ));
            }
            let feed = home.unloaded_feed(tab).unwrap();
            let mut list = ready_feed();
            let cursor = u32::try_from(index + 2).unwrap();
            list.cards.push(card(index + 1));
            list.next = Some(cursor);
            home.lists.insert(feed, list);
        }
        for (index, tab) in HomeTab::ALL.into_iter().enumerate() {
            history.push(route(tab));
            let Route::List(_, page) = history.current() else {
                unreachable!();
            };
            let mut home = page.feed().borrow_mut();
            assert!(home.unloaded_feed(tab).is_none());
            let list = &home.lists[&home.current(tab).unwrap()];
            assert_eq!(list.cards[0].target, card(index + 1).target);
            assert_eq!(list.next, u32::try_from(index + 2).ok());
        }
    }

    #[test]
    fn refresh_retains_the_front_of_the_old_batch_below_new_cards() {
        let mut state = ready_feed();
        state.cards.extend((2..=MAX_FEED_CARDS + 4).map(card));
        state.accept(
            CardPage { cards: vec![card(1), card(2)], next: Some(5) },
            LoadKind::Refresh(4),
            Some(2),
            |_| true,
        );
        assert_eq!(state.cards.len(), MAX_FEED_CARDS);
        assert_eq!(state.retained, Some(2..MAX_FEED_CARDS));
        assert_eq!(state.cards[2].target, card(3).target);
        assert_eq!(state.cards.last().unwrap().target, card(MAX_FEED_CARDS).target);
        assert_eq!(state.ready_cursor(), Some(5));
    }

    #[test]
    fn repeated_cursor_stops_pagination_until_refresh() {
        let mut state = ready_feed();
        let page = |next| CardPage { cards: Vec::new(), next: Some(next) };

        state.accept(page(1), LoadKind::Initial, None, |_| true);
        state.accept(page(2), LoadKind::More(1), None, |_| true);
        assert_eq!(state.ready_cursor(), Some(2));
        state.accept(page(1), LoadKind::More(2), None, |_| true);
        assert_eq!(state.ready_cursor(), None);
        state.accept(page(1), LoadKind::Refresh(2), None, |_| true);
        assert_eq!(state.ready_cursor(), Some(1));
    }

    #[test]
    fn refreshed_rows_use_visible_cards_and_reuse_overflow_before_the_next_batch() {
        let mut state = ready_feed();
        state.cards.push(card(20));
        let allows = |item: &Card| item.target != card(2).target;
        state.accept(
            CardPage { cards: (1..=10).map(card).collect(), next: Some(2) },
            LoadKind::Refresh(1),
            Some(4),
            allows,
        );
        assert_eq!(state.retained, Some(9..10));
        assert_eq!(state.cards[..9].iter().filter(|item| allows(item)).count(), 8);
        assert_eq!(state.refresh_buffer[0].target, card(10).target);

        state.accept(
            CardPage {
                cards: (10..=17).map(card).collect(),
                next: Some(3),
            },
            LoadKind::Refresh(2),
            Some(3),
            allows,
        );
        assert_eq!(state.retained, Some(6..16));
        assert_eq!(state.cards[0].target, card(10).target);
        assert_eq!(state.cards[1].target, card(11).target);
        assert_eq!(state.refresh_buffer[0].target, card(16).target);
        assert_eq!(state.refresh_buffer.len(), 2);
    }

    #[test]
    fn prefetch_requires_visible_growth_after_first_request() {
        let mut state = ready_feed();
        let page = |next| CardPage { cards: Vec::new(), next: Some(next) };

        state.accept(page(1), LoadKind::Initial, None, |_| true);
        assert!(state.can_prefetch(0));
        state.last_prefetch_card_count = Some(0);
        state.accept(page(2), LoadKind::More(1), None, |_| true);
        assert!(!state.can_prefetch(0));
        assert!(state.can_prefetch(1));
        state.last_prefetch_card_count = Some(1);
        assert!(!state.can_prefetch(1));
        assert!(!state.can_prefetch(0));
        state.accept(page(1), LoadKind::Refresh(2), None, |_| true);
        assert!(state.can_prefetch(1));
    }
}
