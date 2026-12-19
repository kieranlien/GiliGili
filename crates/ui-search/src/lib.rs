use ui_core::network::{Priority, ReadExecutor};
use media_core::playlist::{Order, Playlist};
mod cards;
mod filters;
mod follow;
mod hints;
mod render;

use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    num::{NonZeroU32, NonZeroU64},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, Context, Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, Pixels, Point,
    ScrollHandle, Subscription, Task, Window,
    base::input::{InputEvent, InputState},
    px,
};

use app_core::history::History as HistoryRepository;
use app_core::{
    Episode, RequestError, VideoCard,
    accounts::Purpose,
    history::SearchHint,
    links::{LinkTarget, VideoLink},
    search::{Category, Filters, SearchDefaultAction, SearchItem, SearchKind, SearchPage},
};

use ui_core::accounts::AccountChanges;
use ui_core::{
    incognito::Incognito,
    playback::VideoOpen,
    preferences::{
        Settings,
        changes::{DataRestored, SearchSettingsChanged},
    },
    services::LocalHistory,
    shortcuts::GridCommand,
    snapshot::Read,
};
use ui_kit::ui::{
    Palette,
    browse::near_scroll_end,
    grid::{CardGrid, GridSelection, adjacent_category},
};
use filters::{FilterVisit, SearchFilters};
use ui_core::card_follow::CardFollows;
use hints::BrowseHints;

const PLACEHOLDER: &str = "搜索视频、番剧、UP主...";
const HISTORY_LIMIT: u32 = 30;
const SEARCH_WAIT_DELAY: Duration = Duration::from_millis(150);

pub enum OpenContent {
    Video(VideoLink, VideoOpen),
    Link { target: LinkTarget, play_now: bool },
    NewWindow(LinkTarget),
    Category(Category),
    CancelPendingLink,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct SavedSearch {
    keyword: String,
    category: Category,
    items: Vec<SearchItem>,
    next: Option<NonZeroU32>,
    offset: f32,
}

#[derive(Clone)]
pub struct SearchVisit {
    input: String,
    category: Category,
    filters: FilterVisit,
    results: Option<ResultsVisit>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchAccount {
    Recommendations(u64),
    Incognito,
}

impl SearchAccount {
    fn current(cx: &App) -> Self {
        if cx.global::<Incognito>().is_enabled() {
            Self::Incognito
        } else {
            Self::Recommendations(AccountChanges::revision(cx, Purpose::Recommendations))
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SearchKey {
    keyword: String,
    category: Category,
    account: SearchAccount,
    filters: Result<Filters, &'static str>,
}

#[cfg(feature = "playback-test")]
type FetchSearch = dyn Fn(&str) -> ui_core::network::ReadTask<Result<SearchPage, RequestError>>;

#[cfg(feature = "playback-test")]
pub struct SearchFixture(pub Box<FetchSearch>);

#[cfg(feature = "playback-test")]
impl gpui_kit::Global for SearchFixture {}

struct Results {
    key: SearchKey,
    ready: ReadyResults,
    state: ResultsState,
}

enum ResultsState {
    Waiting(NonZeroU32),
    Loading {
        page: NonZeroU32,
        delay: Option<Task<()>>,
        _request: Task<()>,
    },
    Failed {
        page: NonZeroU32,
        error: RequestError,
    },
    End,
    InvalidFilters(&'static str),
}

#[derive(Default)]
struct ReadyResults {
    fetched: Option<Instant>,
    live_supplement: Read<()>,
    live_scroll: ScrollHandle,
    live_selection: Cell<Option<(usize, f32)>>,
    following: Option<LiveFollowing>,
    items: Rc<Vec<SearchItem>>,
    keyboard: Rc<RefCell<GridSelection<usize>>>,
}

struct LiveFollowing {
    revision: u64,
    rooms: HashSet<NonZeroU64>,
    _task: Task<()>,
}

#[derive(Clone)]
struct ResultsVisit {
    key: SearchKey,
    fetched: Option<Instant>,
    items: Rc<Vec<SearchItem>>,
    state: ResultsVisitState,
    live_supplement_loaded: bool,
    offset: Point<Pixels>,
}

#[derive(Clone)]
enum ResultsVisitState {
    Waiting(NonZeroU32),
    Failed(NonZeroU32, RequestError),
    End,
    InvalidFilters(&'static str),
}

impl ResultsVisitState {
    fn capture(state: &ResultsState) -> Self {
        match state {
            ResultsState::Waiting(page) | ResultsState::Loading { page, .. } => Self::Waiting(*page),
            ResultsState::Failed { page, error } => Self::Failed(*page, error.clone()),
            ResultsState::End => Self::End,
            ResultsState::InvalidFilters(message) => Self::InvalidFilters(message),
        }
    }

    fn restore(self) -> ResultsState {
        match self {
            Self::Waiting(page) => ResultsState::Waiting(page),
            Self::Failed(page, error) => ResultsState::Failed { page, error },
            Self::End => ResultsState::End,
            Self::InvalidFilters(message) => ResultsState::InvalidFilters(message),
        }
    }
}

impl Results {
    fn reusable(&self, key: &SearchKey) -> bool {
        &self.key == key
            && (matches!(self.state, ResultsState::Loading { page: NonZeroU32::MIN, .. })
                || !matches!(self.state, ResultsState::Failed { .. })
                    && self
                        .ready
                        .fetched
                        .is_some_and(|time| time.elapsed() < Duration::from_secs(15)))
    }

    fn fetch(
        &self,
        category: Category,
        filters: Filters,
        page: NonZeroU32,
        priority: Priority,
        cx: &Context<SearchView>,
    ) -> ui_core::network::ReadTask<Result<SearchPage, RequestError>> {
        #[cfg(feature = "playback-test")]
        if let Some(fixture) = cx.try_global::<SearchFixture>() {
            return (fixture.0)(&self.key.keyword);
        }
        let api = ui_core::services::application(cx);
        let SearchKey { keyword, account, .. } = self.key.clone();
        cx.background_executor().spawn_read(priority, async move {
            let cookie = api.search_cookie(account == SearchAccount::Incognito)?;
            api.search().search(&keyword, category, filters, page, cookie.as_ref())
        })
    }

    fn has_live_preview(&self) -> bool {
        self.key.category == Category::All
            && self
                .ready
                .items
                .iter()
                .any(|item| matches!(item.kind, SearchKind::Live(_)))
    }

    fn append(&mut self, incoming: impl IntoIterator<Item = SearchItem>) {
        let items = Rc::make_mut(&mut self.ready.items);
        for item in incoming {
            if self.key.category == Category::All
                && let SearchKind::Live(live) = &item.kind
                && live.is_live != Some(true)
            {
                continue;
            }
            if !items.iter().any(|existing| existing.target == item.target) {
                items.push(item);
            }
        }
    }

    fn accept_live_supplement(&mut self, result: Result<SearchPage, RequestError>) {
        self.ready.live_supplement = result
            .map(|page| {
                self.append(
                    page.items
                        .into_iter()
                        .filter(|item| matches!(item.kind, SearchKind::Live(_))),
                );
            })
            .into();
    }

    fn accept(&mut self, page: NonZeroU32, result: Result<SearchPage, RequestError>) {
        match result {
            Ok(next) => {
                if page == NonZeroU32::MIN {
                    self.ready.fetched = Some(Instant::now());
                }
                self.append(next.items);
                self.state = if next.has_next {
                    page.checked_add(1).map_or(ResultsState::End, ResultsState::Waiting)
                } else {
                    ResultsState::End
                };
            }
            Err(error) => self.state = ResultsState::Failed { page, error },
        }
    }
}

#[derive(Clone, Copy)]
struct Visibility<'a> {
    history: Option<&'a History>,
    platform: &'a ui_core::feed::PlatformBlocks,
}

impl Visibility<'_> {
    fn shows(self, item: &SearchItem) -> bool {
        item.uid.is_none_or(|uid| {
            !self.platform.contains(uid)
                && self.history.is_none_or(|history| {
                    !history.blocked.contains(&uid) && !history.local_blocks.contains(&uid)
                })
        })
    }
}

impl ReadyResults {
    fn visible_items<'a>(
        &'a self,
        visibility: Visibility<'a>,
    ) -> impl Iterator<Item = (usize, &'a SearchItem)> + Clone {
        self.items
            .iter()
            .enumerate()
            .filter(move |(_, item)| visibility.shows(item))
    }

    fn video_entries<'a>(
        &'a self,
        visibility: Visibility<'a>,
    ) -> impl Iterator<Item = (usize, Episode)> + 'a {
        self.visible_items(visibility).filter_map(|(row, item)| {
            let LinkTarget::Video(link) = &item.target else {
                return None;
            };
            Some((
                row,
                Episode {
                    cover: item.cover.clone(),
                    cid: None,
                    link: link.clone(),
                    title: item.title.clone(),
                    duration: item.video().and_then(|video| video.duration),
                },
            ))
        })
    }
}

fn video_preview(item: &SearchItem) -> Option<VideoCard> {
    let link = match &item.target {
        LinkTarget::Video(link) | LinkTarget::VideoComment(link, _) => link,
        _ => return None,
    };
    ui_core::content_links::video_card_preview(
        link,
        &item.title,
        item.video()?.author.as_deref().unwrap_or_default(),
        item.uid,
        item.cover.as_deref(),
    )
}

#[derive(Default)]
struct Suggestions {
    words: Vec<String>,
    request: Option<Task<()>>,
}

struct History {
    terms: Vec<String>,
    suggestions_visible: bool,
    blocked: Vec<NonZeroU64>,
    local_blocks: Vec<NonZeroU64>,
}

impl History {
    fn read(store: &dyn HistoryRepository) -> app_core::history::HistoryResult<Self> {
        Ok(Self {
            terms: store.search_history(HISTORY_LIMIT)?,
            suggestions_visible: store.search_hint_visible(SearchHint::Suggestions)?,
            blocked: store.search_blocked_users()?,
            local_blocks: store.blocked_authors()?.into_iter().map(|author| author.uid).collect(),
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
struct SearchLayout {
    inset: Pixels,
    width: Pixels,
    grid: CardGrid,
    posters: CardGrid,
}

impl SearchLayout {
    const MAX_WIDTH: f32 = 1120.;
    const NARROW_WIDTH: f32 = 490.;

    fn new(viewport: f32, grid_width: Option<f32>, settings: &Settings) -> Self {
        let scale = settings.scale();
        let inset = if viewport < Self::NARROW_WIDTH * scale {
            12.
        } else {
            21. * scale
        };
        let width =
            grid_width.unwrap_or_else(|| (viewport - 2. * inset).clamp(1., Self::MAX_WIDTH * scale));
        Self {
            inset: px(if grid_width.is_some() { 0. } else { inset }),
            width: px(width),
            grid: CardGrid::list(width, settings),
            posters: CardGrid::pgc(width, settings),
        }
    }
}

pub struct SearchView {
    input: Entity<InputState>,
    category: Category,
    filters: SearchFilters,
    results: Option<Results>,
    suggestions: Suggestions,
    back_on_escape: bool,
    platform: ui_core::feed::PlatformBlocks,
    history: Result<History, String>,
    account_revision: u64,
    notice: Option<String>,
    scroll: ScrollHandle,
    results_focus: FocusHandle,
    palette: Palette,
    layout: SearchLayout,
    embedded_player_visible: bool,
    _platform_events: Subscription,
    _input_events: Subscription,
    _browse_hints: Subscription,
    _follow_changes: Subscription,
    _search_settings: Subscription,
    _data_restored: Subscription,
}

impl EventEmitter<OpenContent> for SearchView {}

impl SearchView {
    pub fn save_session(&self, cx: &App) -> Option<SavedSearch> {
        let results = self.results.as_ref()?;
        if results.key.account != SearchAccount::current(cx)
            || results.key.filters != Ok(Filters::default())
            || results.ready.items.len() > 400
        {
            return None;
        }
        let next = match results.state {
            ResultsState::Waiting(page)
            | ResultsState::Loading { page, .. }
            | ResultsState::Failed { page, .. } => Some(page),
            ResultsState::End => None,
            ResultsState::InvalidFilters(_) => return None,
        };
        Some(SavedSearch {
            keyword: results.key.keyword.clone(),
            category: results.key.category,
            items: results.ready.items.as_ref().clone(),
            next,
            offset: self.scroll.offset().y.into(),
        })
    }

    pub fn resume(&mut self, saved: SavedSearch, window: &mut Window, cx: &mut Context<Self>) {
        let visit = SearchVisit {
            input: saved.keyword.clone(),
            category: saved.category,
            filters: self.filters.visit(cx),
            results: Some(ResultsVisit {
                key: SearchKey {
                    keyword: saved.keyword,
                    category: saved.category,
                    account: SearchAccount::current(cx),
                    filters: Ok(Filters::default()),
                },
                fetched: None,
                items: Rc::new(saved.items),
                state: saved.next.map_or(ResultsVisitState::End, ResultsVisitState::Waiting),
                live_supplement_loaded: false,
                offset: gpui_kit::point(px(0.), px(saved.offset.min(0.))),
            }),
        };
        self.restore_visit(visit, window, cx);
    }

    pub fn visit(&self, cx: &App) -> SearchVisit {
        SearchVisit {
            input: self.input.read(cx).value().to_string(),
            category: self.category,
            filters: self.filters.visit(cx),
            results: self.results.as_ref().map(|results| ResultsVisit {
                key: results.key.clone(),
                fetched: results.ready.fetched,
                items: results.ready.items.clone(),
                state: ResultsVisitState::capture(&results.state),
                live_supplement_loaded: matches!(results.ready.live_supplement, Read::Ready(())),
                offset: self.scroll.offset(),
            }),
        }
    }

    pub fn restore_visit(&mut self, visit: SearchVisit, window: &mut Window, cx: &mut Context<Self>) {
        self.category = visit.category;
        self.filters.restore(visit.filters, window, cx);
        self.input
            .update(cx, |input, cx| input.set_value(visit.input, window, cx));
        self.suggestions = Suggestions::default();
        if let Some(results) = visit.results {
            if results.key.account == SearchAccount::current(cx) {
                self.scroll.set_offset(results.offset);
                self.results = Some(Results {
                    key: results.key,
                    ready: ReadyResults {
                        fetched: results.fetched,
                        items: results.items,
                        live_supplement: if results.live_supplement_loaded {
                            Read::Ready(())
                        } else {
                            Read::Idle
                        },
                        ..ReadyResults::default()
                    },
                    state: results.state.restore(),
                });
                self.load_live_preview(cx);
                if let Some(Results { state: ResultsState::Waiting(page), ready, .. }) = &self.results
                    && ready.items.is_empty()
                {
                    self.load_page(*page, Priority::Interactive, cx);
                }
            } else {
                self.start_results(results.key.keyword, cx);
            }
        }
    }

    pub fn new(window: &mut Window, settings: &Settings, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<ui_core::feed::WatchLater>(|_, cx| cx.notify())
            .detach();
        let (input, browse_hints) = BrowseHints::input(PLACEHOLDER, window, cx);
        let input_events = cx.subscribe_in(&input, window, |view, _, event, window, cx| match event {
            InputEvent::PressEnter { .. } => view.submit(window, cx),
            InputEvent::Change => view.input_changed(cx),
            _ => {}
        });
        Self {
            _platform_events: cx.observe_global::<ui_core::feed::PlatformBlocks>(|view, cx| {
                view.platform = ui_core::feed::PlatformBlocks::current(cx);
                cx.notify();
            }),
            platform: ui_core::feed::PlatformBlocks::current(cx),
            input,
            category: settings.navigation.search_start,
            filters: SearchFilters::new(window, cx),
            results: None,
            suggestions: Suggestions::default(),
            back_on_escape: false,
            history: cx
                .global::<LocalHistory>()
                .store()
                .and_then(|store| History::read(store).map_err(|error| error.to_string())),
            account_revision: AccountChanges::revision(cx, Purpose::Recommendations),
            notice: None,
            scroll: ScrollHandle::new(),
            results_focus: cx.focus_handle(),
            palette: Palette::LIGHT,
            layout: SearchLayout::new(f32::from(window.viewport_size().width), None, settings),
            embedded_player_visible: false,
            _input_events: input_events,
            _browse_hints: browse_hints,
            _follow_changes: cx.observe_global::<CardFollows>(|_, cx| cx.notify()),
            _search_settings: cx.observe_global::<SearchSettingsChanged>(Self::refresh_history),
            _data_restored: cx.observe_global::<DataRestored>(Self::refresh_history),
        }
    }

    pub fn enable_back_on_escape(&mut self) {
        self.back_on_escape = true;
    }

    pub fn back_on_escape(&self) -> bool {
        self.back_on_escape
    }

    pub fn dismiss_composition(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let input = self.input.read(cx);
        if self.back_on_escape && input.focus_handle(cx).is_focused(window) && input.is_composing() {
            self.input.update(cx, |input, cx| input.unmark_text(window, cx));
            return true;
        }
        false
    }

    pub fn set_layout(
        &mut self,
        width: f32,
        grid_width: Option<f32>,
        palette: Palette,
        settings: &Settings,
        cx: &mut Context<Self>,
    ) -> CardGrid {
        let layout = SearchLayout::new(width, grid_width, settings);
        if (self.palette, self.layout) != (palette, layout) {
            self.palette = palette;
            self.layout = layout;
            cx.notify();
        }
        layout.grid
    }

    pub fn set_embedded_player_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if self.embedded_player_visible != visible {
            self.embedded_player_visible = visible;
            cx.notify();
        }
    }

    pub fn results_scroll(&self) -> Option<&ScrollHandle> {
        self.results.as_ref().map(|_| &self.scroll)
    }

    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_history(cx);
        BrowseHints::entity(cx).clone().update(cx, BrowseHints::refresh);
        self.refresh_account(cx);
        self.input.update(cx, |input, cx| input.focus(window, cx));
    }

    pub fn refresh_account(&mut self, cx: &mut Context<Self>) {
        let revision = AccountChanges::revision(cx, Purpose::Recommendations);
        if self.account_revision == revision {
            self.load_live_following(cx);
            return;
        }
        self.account_revision = revision;
        self.suggestions = Suggestions::default();
        let input = self.input.read(cx).value();
        self.load_suggestions(input.trim(), cx);
        if let Some(results) = &self.results {
            self.start_results(results.key.keyword.clone(), cx);
        }
        cx.notify();
    }

    pub fn incognito_changed(&mut self, cx: &mut Context<Self>) {
        self.suggestions = Suggestions::default();
        if let Some(results) = &self.results {
            self.start_results(results.key.keyword.clone(), cx);
        }
        cx.notify();
    }

    fn clear_input_feedback(&mut self, cx: &mut Context<Self>) {
        self.suggestions = Suggestions::default();
        cx.emit(OpenContent::CancelPendingLink);
        self.notice = None;
    }

    #[cfg(feature = "playback-test")]
    pub fn completed_search(&self) -> Option<(&str, &[SearchItem])> {
        let results = self.results.as_ref()?;
        matches!(results.state, ResultsState::End)
            .then_some((&results.key.keyword, results.ready.items.as_slice()))
    }

    pub fn search_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let keyword = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !keyword.is_empty() {
            self.search_term(keyword, window, cx);
        }
    }

    fn search_term(&mut self, term: String, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value(term.clone(), window, cx));
        self.search_keyword(term, cx);
        self.results_focus.focus(window, cx);
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input.read(cx).value();
        let term = input.trim();
        self.clear_input_feedback(cx);
        if let Some(target) = LinkTarget::parse(term) {
            self.open_target(target, None, None, false, cx);
        } else if looks_like_url(term) {
            self.notice = Some("无法识别这个链接，请粘贴支持的哔哩哔哩内容链接。".into());
        } else if !term.is_empty() {
            self.search_keyword(term.to_owned(), cx);
            self.results_focus.focus(window, cx);
        } else if let Some(action) = BrowseHints::entity(cx)
            .read(cx)
            .default_candidate()
            .map(|candidate| candidate.action.clone())
        {
            match action {
                SearchDefaultAction::Search(term) => self.search_term(term, window, cx),
                SearchDefaultAction::Open(target) => self.open_target(target, None, None, false, cx),
            }
        }
        cx.notify();
    }

    fn input_changed(&mut self, cx: &mut Context<Self>) {
        self.clear_input_feedback(cx);
        let input = self.input.read(cx).value();
        let term = input.trim();
        if term.is_empty() {
            self.results = None;
            self.scroll.set_offset(Default::default());
        } else {
            self.load_suggestions(term, cx);
        }
        cx.notify();
    }

    fn search_keyword(&mut self, keyword: String, cx: &mut Context<Self>) {
        self.back_on_escape = false;
        self.clear_input_feedback(cx);
        if !cx.global::<Incognito>().is_enabled() {
            self.change_history(|store| store.record_search(&keyword), cx);
        }
        self.start_results(keyword, cx);
    }

    pub fn results_focused(&self, window: &Window) -> bool {
        self.results_focus.is_focused(window)
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if let Some(results) = &mut self.results {
            results.ready.fetched = None;
            let keyword = results.key.keyword.clone();
            self.start_results(keyword, cx);
        } else {
            BrowseHints::entity(cx).clone().update(cx, BrowseHints::reload_default);
        }
    }

    pub fn grid_available(&self, command: GridCommand, cx: &App) -> bool {
        let Some(results) = &self.results else {
            return false;
        };
        match command {
            GridCommand::PreviousCategory | GridCommand::NextCategory | GridCommand::Top => true,
            _ => {
                results.key.account == SearchAccount::current(cx)
                    && results.ready.keyboard.borrow().has_items()
            }
        }
    }

    pub fn navigate_grid(
        &mut self,
        command: GridCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.grid_available(command, cx) {
            return false;
        }
        match command {
            GridCommand::Top => {
                self.scroll_to_top(cx);
            }
            GridCommand::PreviousCategory | GridCommand::NextCategory => {
                if let Some(category) = adjacent_category(
                    &Category::ALL,
                    self.category,
                    command == GridCommand::NextCategory,
                ) {
                    self.select_category(category, cx);
                }
            }
            _ => {
                let Some(ready) = self.results.as_ref().map(|results| &results.ready) else {
                    return false;
                };
                let mut keyboard = ready.keyboard.borrow_mut();
                if command == GridCommand::QuickLook {
                    let index = if self.results_focused(window) {
                        keyboard.pointed_or_active()
                    } else {
                        keyboard.pointed_or_focused(keyboard.focused(window))
                    };
                    let Some((index, item)) =
                        index.and_then(|i| ready.items.get(i).map(|item| (i, item)))
                    else {
                        return false;
                    };
                    return item
                        .video()
                        .and_then(|video| Self::video_menu(index, item, video, cx))
                        .is_some_and(|menu| menu.quick_look(window, cx));
                }
                keyboard.sync_focus(window);
                let Some(index) = keyboard.navigate(command) else {
                    return false;
                };
                drop(keyboard);
                let target = ready.items[index].target.clone();
                match command {
                    GridCommand::Open => self.open_result(index, &target, true, cx),
                    GridCommand::OpenInNewWindow => cx.emit(OpenContent::NewWindow(target)),
                    _ => self.results_focus.focus(window, cx),
                }
            }
        }
        cx.notify();
        true
    }

    pub fn category(&self) -> Category {
        self.category
    }

    pub fn restore_category(&mut self, category: Category, cx: &mut Context<Self>) {
        if self.category != category {
            self.category = category;
            self.reload_results(cx);
            cx.notify();
        }
    }

    fn select_category(&mut self, category: Category, cx: &mut Context<Self>) {
        if self.category != category {
            cx.emit(OpenContent::Category(category));
        }
    }

    fn reload_results(&mut self, cx: &mut Context<Self>) {
        self.clear_input_feedback(cx);
        if let Some(results) = &self.results {
            self.start_results(results.key.keyword.clone(), cx);
        }
    }

    fn scroll_to_top(&self, cx: &mut Context<Self>) {
        self.scroll.set_offset(Default::default());
        if let Some(results) = &self.results {
            results.ready.keyboard.borrow_mut().clear();
        }
        cx.notify();
    }

    fn start_results(&mut self, keyword: String, cx: &mut Context<Self>) {
        let category = self.category;
        let filters = self.filters.read(category, cx);
        let key = SearchKey {
            keyword,
            category,
            account: SearchAccount::current(cx),
            filters,
        };
        if self.results.as_ref().is_some_and(|results| results.reusable(&key)) {
            self.scroll_to_top(cx);
            return;
        }
        self.scroll.set_offset(Default::default());
        self.results = Some(Results {
            key,
            ready: ReadyResults::default(),
            state: match filters {
                Ok(_) => ResultsState::Waiting(NonZeroU32::MIN),
                Err(message) => ResultsState::InvalidFilters(message),
            },
        });
        if filters.is_ok() {
            self.load_page(NonZeroU32::MIN, Priority::Interactive, cx);
        } else {
            cx.notify();
        }
    }

    fn prefetch_next_page(&mut self, cx: &mut Context<Self>) {
        let Some(Results { key, state: ResultsState::Waiting(page), .. }) = &self.results else {
            return;
        };
        if key.account == SearchAccount::current(cx) && near_scroll_end(&self.scroll) {
            self.load_page(*page, Priority::Background, cx);
        }
    }

    fn retry_page(&mut self, cx: &mut Context<Self>) {
        if let Some(Results {
            key, state: ResultsState::Failed { page, error }, ..
        }) = &self.results
            && key.account == SearchAccount::current(cx)
            && error.can_retry()
        {
            self.load_page(*page, Priority::Interactive, cx);
        }
    }

    fn load_live_preview(&mut self, cx: &mut Context<Self>) {
        self.load_live_following(cx);
        let Some(results) = &mut self.results else { return };
        if !matches!(results.ready.live_supplement, Read::Idle) || !results.has_live_preview() {
            return;
        }
        let request =
            results.fetch(Category::Live, Filters::default(), NonZeroU32::MIN, Priority::Background, cx);
        let task = cx.spawn(async move |view, cx| {
            let result = request.await;
            let _ = view.update(cx, |view, cx| {
                if let Some(results) = &mut view.results
                    && results.key.account == SearchAccount::current(cx)
                {
                    results.accept_live_supplement(result);
                    cx.notify();
                }
            });
        });
        results.ready.live_supplement = Read::Loading { _task: task };
    }

    fn load_page(&mut self, page: NonZeroU32, priority: Priority, cx: &mut Context<Self>) {
        let Some(results) = &mut self.results else {
            return;
        };
        let Ok(filters) = results.key.filters else {
            return;
        };
        let fetch = results.fetch(results.key.category, filters, page, priority, cx);
        let request = cx.spawn(async move |view, cx| {
            let result = fetch.await;
            let _ = view.update(cx, |view, cx| {
                if let Some(results) = &mut view.results
                    && results.key.account == SearchAccount::current(cx)
                {
                    results.accept(page, result);
                    view.load_live_preview(cx);
                    cx.notify();
                }
            });
        });
        let delay = cx.spawn(async move |view, cx| {
            cx.background_executor().timer(SEARCH_WAIT_DELAY).await;
            let _ = view.update(cx, |view, cx| {
                if let Some(Results { state: ResultsState::Loading { delay, .. }, .. }) =
                    &mut view.results
                {
                    delay.take();
                    cx.notify();
                }
            });
        });
        results.state = ResultsState::Loading { page, delay: Some(delay), _request: request };
        cx.notify();
    }

    fn open_result(
        &mut self,
        index: usize,
        target: &LinkTarget,
        play_now: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(Results { key, ready, .. }) = &self.results else {
            return;
        };
        if key.account != SearchAccount::current(cx) {
            return;
        }
        let visibility = self.visibility();
        let Some(item) = ready
            .items
            .get(index)
            .filter(|item| item.target == *target && visibility.shows(item))
        else {
            return;
        };
        let card = video_preview(item);
        let target = item.target.clone();
        let playlist = if matches!(target, LinkTarget::Video(_)) {
            let mut selected = None;
            let entries = ready
                .video_entries(visibility)
                .enumerate()
                .map(|(position, (row, episode))| {
                    if row == index {
                        selected = Some(position);
                    }
                    episode
                })
                .collect();
            let Some(selected) = selected else {
                return;
            };
            Playlist::new(entries, selected, Order::Forward)
        } else {
            None
        };
        self.open_target(target, card, playlist, play_now, cx);
    }

    fn open_target(
        &mut self,
        target: LinkTarget,
        card: Option<VideoCard>,
        playlist: Option<Playlist<Episode>>,
        play_now: bool,
        cx: &mut Context<Self>,
    ) {
        self.back_on_escape = false;
        self.clear_input_feedback(cx);
        let open = VideoOpen { card, playlist, play_now, ..Default::default() };
        cx.emit(match target {
            LinkTarget::Video(link) => OpenContent::Video(link, open),
            LinkTarget::VideoComment(link, anchor) => {
                OpenContent::Video(link, VideoOpen { anchor: Some(anchor), ..open })
            }
            LinkTarget::Page(_) | LinkTarget::Short(_) => OpenContent::Link { target, play_now },
        });
        cx.notify();
    }

    fn load_suggestions(&mut self, term: &str, cx: &mut Context<Self>) {
        if term.is_empty()
            || looks_like_url(term)
            || LinkTarget::parse(term).is_some()
            || !self.suggestions_visible()
        {
            return;
        }
        let api = ui_core::services::application(cx);
        let anonymous = cx.global::<Incognito>().is_enabled();
        let keyword = term.to_owned();
        self.suggestions.request = Some(cx.spawn(async move |view, cx| {
            let executor = cx.background_executor();
            executor.timer(Duration::from_millis(250)).await;
            let response = executor
                .spawn_read(Priority::Interactive, async move {
                    let cookie = api.search_cookie(anonymous)?;
                    api.search().search_suggestions(&keyword, cookie.as_ref())
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.suggestions.request.take();
                view.suggestions.words = response.unwrap_or_default();
                cx.notify();
            });
        }));
    }

    fn visibility(&self) -> Visibility<'_> {
        Visibility {
            history: self.history.as_ref().ok(),
            platform: &self.platform,
        }
    }

    fn suggestions_visible(&self) -> bool {
        self.history
            .as_ref()
            .map_or(true, |history| history.suggestions_visible)
    }

    fn refresh_history(&mut self, cx: &mut Context<Self>) {
        let was_visible = self.suggestions_visible();
        self.history = cx
            .global::<LocalHistory>()
            .store()
            .and_then(|store| History::read(store).map_err(|error| error.to_string()));
        let visible = self.suggestions_visible();
        if was_visible != visible {
            self.suggestions = Suggestions::default();
            if visible {
                let input = self.input.read(cx).value();
                self.load_suggestions(input.trim(), cx);
            }
        }
        cx.notify();
    }

    pub fn refresh_local_blocks(&mut self, cx: &mut Context<Self>) {
        self.refresh_history(cx);
    }

    fn change_history(
        &mut self,
        change: impl FnOnce(&dyn HistoryRepository) -> app_core::history::HistoryResult<()>,
        cx: &mut Context<Self>,
    ) {
        let result = cx.global::<LocalHistory>().store().and_then(|store| {
            change(store)
                .and_then(|_| History::read(store))
                .map_err(|error| error.to_string())
        });
        match result {
            Ok(history) => {
                self.history = Ok(history);
                self.notice = None;
            }
            Err(error) => self.notice = Some(format!("无法更新搜索历史。{error}")),
        }
        cx.notify();
    }
}

pub use ui_core::accounts::numeric_uid;

fn looks_like_url(term: &str) -> bool {
    term.contains("://") || term.starts_with("//") || term.starts_with("www.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(id: u64, is_live: Option<bool>) -> SearchItem {
        SearchItem {
            target: LinkTarget::parse(&format!("https://live.bilibili.com/{id}")).unwrap(),
            title: format!("直播 {id}"),
            kind: SearchKind::Live(app_core::search::SearchLive {
                room: NonZeroU64::new(id).unwrap(),
                is_live,
                viewers: None,
                author: None,
                category: None,
            }),
            cover: None,
            uid: NonZeroU64::new(id),
        }
    }

    fn combined_results() -> Results {
        let first = NonZeroU32::MIN;
        Results {
            key: SearchKey {
                keyword: "白银之城".into(),
                category: Category::All,
                account: SearchAccount::Incognito,
                filters: Ok(Filters::default()),
            },
            ready: ReadyResults::default(),
            state: ResultsState::Waiting(first),
        }
    }

    #[test]
    fn repeated_search_keeps_recent_results_only_for_the_same_reader_and_filters() {
        let mut results = combined_results();
        let key = results.key.clone();
        results.accept(NonZeroU32::MIN, Ok(SearchPage { items: vec![], has_next: false }));
        assert!(results.reusable(&key));
        let account = SearchAccount::Recommendations(2);
        assert!(!results.reusable(&SearchKey { account, ..key.clone() }));
        assert!(!results.reusable(&SearchKey { category: Category::Live, ..key.clone() }));
        results.ready.fetched = Some(Instant::now() - Duration::from_secs(16));
        assert!(!results.reusable(&key));
        results.accept(NonZeroU32::MIN, Err(RequestError::Retryable(String::new())));
        assert!(!results.reusable(&key));
    }

    #[test]
    fn live_search_expands_three_rooms_without_changing_combined_pagination() {
        let mut results = combined_results();
        let first = NonZeroU32::MIN;
        assert!(!results.has_live_preview());
        results.accept(
            first,
            Ok(SearchPage {
                items: (1..=3).map(|id| room(id, Some(true))).collect(),
                has_next: true,
            }),
        );
        assert!(results.has_live_preview());
        let original = results.ready.items.clone();
        let mut extra = (2..=20).map(|id| room(id, Some(true))).collect::<Vec<_>>();
        extra.extend([room(21, Some(false)), room(22, None)]);
        let mut article = room(23, None);
        article.kind = SearchKind::Article { subtitle: String::new() };
        extra.push(article);
        results.accept_live_supplement(Ok(SearchPage { items: extra, has_next: false }));
        assert_eq!(original.len(), 3);
        assert!(matches!(results.ready.live_supplement, Read::Ready(())));
        assert!(matches!(results.state, ResultsState::Waiting(page) if page.get() == 2));
        let ids: Vec<_> = results.ready.items.iter().map(|item| item.uid.unwrap().get()).collect();
        assert_eq!(ids, (1..=20).collect::<Vec<_>>());
    }

    #[test]
    fn failed_live_search_preserves_the_initial_rooms_and_combined_footer() {
        let mut results = combined_results();
        results.accept(
            NonZeroU32::MIN,
            Ok(SearchPage { items: vec![room(1, Some(true))], has_next: false }),
        );
        let original = results.ready.items.clone();
        results.accept_live_supplement(Err(RequestError::Retryable("连接中断".into())));
        assert!(matches!(results.ready.live_supplement, Read::Failed(_)));
        assert!(matches!(results.state, ResultsState::End));
        assert!(Rc::ptr_eq(&original, &results.ready.items));
    }

    #[test]
    fn combined_live_preview_filters_before_dedup_and_prioritizes_before_limiting() {
        let first = NonZeroU32::MIN;
        let mut results = combined_results();
        let offline = || SearchPage {
            items: vec![room(1, Some(false)), room(2, None)],
            has_next: true,
        };
        results.accept(first, Ok(offline()));
        assert!(results.ready.items.is_empty());
        results.accept(
            first.checked_add(1).unwrap(),
            Ok(SearchPage {
                items: (1..=20).map(|id| room(id, Some(true))).collect(),
                has_next: false,
            }),
        );
        let mut items: Vec<_> = results.ready.items.iter().enumerate().collect();
        cards::live_preview(&mut items, |item| matches!(item.uid.map(NonZeroU64::get), Some(3 | 19)));
        assert_eq!(items.len(), cards::LIVE_PREVIEW_LIMIT);
        assert_eq!(
            items.iter().take(5).map(|(index, _)| *index).collect::<Vec<_>>(),
            [2, 18, 0, 1, 3]
        );

        results.key.category = Category::Live;
        results.ready = ReadyResults::default();
        results.accept(first, Ok(offline()));
        assert_eq!(results.ready.items.len(), 2);
    }

    #[test]
    fn updating_the_search_blacklist_refilters_loaded_results_without_losing_them() {
        let uid = NonZeroU64::MIN;
        let ready = ReadyResults {
            items: Rc::new(vec![SearchItem {
                target: LinkTarget::Page(LinkTarget::user_home(uid)),
                title: uid.to_string(),
                kind: SearchKind::Article { subtitle: String::new() },
                cover: None,
                uid: Some(uid),
            }]),
            ..ReadyResults::default()
        };
        let count = |history: Option<&History>, platform: &ui_core::feed::PlatformBlocks| {
            ready.visible_items(Visibility { history, platform }).count()
        };
        let blocked = ui_core::feed::PlatformBlocks(std::collections::HashSet::from([uid]).into());
        let empty = Default::default();
        let mut history = History {
            terms: Vec::new(),
            suggestions_visible: true,
            blocked: Vec::new(),
            local_blocks: Vec::new(),
        };
        assert_eq!(count(None, &blocked), 0);
        assert_eq!(count(Some(&history), &blocked), 0);
        assert_eq!(count(Some(&history), &empty), 1);
        history.blocked.push(uid);
        assert_eq!(count(Some(&history), &empty), 0);
        history.blocked.clear();
        assert_eq!(count(Some(&history), &empty), 1);
        history.local_blocks.push(uid);
        assert_eq!(count(Some(&history), &empty), 0);
    }

    #[test]
    fn a_failed_append_preserves_results_and_retries_the_same_page() {
        let page = |uids: &[u64], has_next| SearchPage {
            items: uids
                .iter()
                .map(|&uid| {
                    let uid = NonZeroU64::new(uid).unwrap();
                    SearchItem {
                        target: LinkTarget::Page(LinkTarget::user_home(uid)),
                        title: uid.to_string(),
                        kind: SearchKind::Article { subtitle: String::new() },
                        cover: None,
                        uid: Some(uid),
                    }
                })
                .collect(),
            has_next,
        };
        let first = NonZeroU32::MIN;
        let second = first.checked_add(1).unwrap();
        let mut results = Results {
            key: SearchKey {
                keyword: "孤独".into(),
                category: Category::All,
                account: SearchAccount::Incognito,
                filters: Ok(Filters::default()),
            },
            ready: ReadyResults::default(),
            state: ResultsState::Waiting(first),
        };
        results.accept(first, Ok(page(&[1, 2], true)));
        assert!(matches!(results.state, ResultsState::Waiting(page) if page == second));
        let snapshot = results.ready.items.clone();
        results.accept(second, Err(RequestError::Retryable("连接中断".into())));
        let restored = ResultsVisitState::capture(&results.state).restore();
        assert!(matches!(restored, ResultsState::Failed { page, .. } if page == second));
        assert_eq!(results.ready.items.len(), 2);

        results.accept(second, Ok(page(&[2, 3], false)));
        let ids: Vec<_> = results
            .ready
            .items
            .iter()
            .filter_map(|item| item.uid.map(NonZeroU64::get))
            .collect();
        assert_eq!(ids, [1, 2, 3]);
        assert_eq!(snapshot.len(), 2);
        assert!(matches!(results.state, ResultsState::End));
    }
}
