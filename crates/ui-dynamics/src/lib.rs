use ui_core::network::{Priority, ReadExecutor};
use app_core::accounts::LoginTarget;
mod actions;
pub mod compose;
mod feed;
mod render;
mod snapshot;
pub use render::upload_title;
pub use snapshot::{has_emote_token, topic_ranges};
mod viewport;

use std::{
    collections::{HashMap, HashSet, VecDeque, hash_map::Entry},
    num::NonZeroU64,
    time::Duration,
};

use app_core::{
    Application, RequestError,
    accounts::{Purpose, Session},
    dynamics::{
        DetailTarget, DynamicId, FeedItem, FeedPage, Page, Person, Post, Reaction, Source, Topic,
        TopicDetail, TopicSort,
    },
    messages::ShareCard,
    snapshots,
};
use gpui_kit::{
    App, AppContext, Context, Entity, EventEmitter, Global, ScrollAnchor, ScrollHandle, Subscription,
    Task, Window,
    base::input::{InputEvent, InputState},
    component::WindowExt,
};
use http::HeaderValue;
use url::Url;

use ui_core::{
    accounts::AccountChanges,
    feed::local_blocks,
    snapshot::{Load, LoadMode},
};
use ui_account::login_and_resume;
use ui_comments::CommentsView;
use ui_core::preferences::{
    BrowseWidth, CommentPrefs, DynamicsPrefs, InteractionPrefs, Settings, contains_keyword,
};
use ui_kit::ui::Palette;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReadingPage {
    DynamicsFeed,
    DynamicDetail,
}

impl ReadingPage {
    pub fn default_width(self, scale: f32) -> f32 {
        let width = match self {
            Self::DynamicsFeed => 644.,
            Self::DynamicDetail => 720.,
        };
        width * scale
    }
    pub fn preference(self, settings: &Settings) -> Option<BrowseWidth> {
        match self {
            Self::DynamicsFeed => settings.dynamics.feed_width,
            Self::DynamicDetail => settings.dynamics.detail_width,
        }
    }

    pub fn save(self, settings: &mut Settings, preference: Option<BrowseWidth>) {
        match self {
            Self::DynamicsFeed => settings.dynamics.feed_width = preference,
            Self::DynamicDetail => settings.dynamics.detail_width = preference,
        }
    }
}

const PREPARED_POST_LIMIT: usize = 600;
const TOPIC_SEARCH_DELAY: Duration = Duration::from_millis(260);

use self::actions::{Panel, ReactionKind, plain_text};
use self::compose::{ComposeMode, ResolveComposerChrome, ComposerEvent, ComposerView};
use self::feed::Feed;
use self::snapshot::{FeedRow, PostSnapshot};

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub enum Screen {
    Feed,
    User(Person),
    Post(DetailTarget),
    Topics(String),
    Topic(Topic),
    FoldedTopic { topic: Topic, sort: Option<i32> },
}

#[derive(Clone)]
pub enum DynamicsEvent {
    Open(Screen),
    SelectFeed(FeedTab),
    SignIn,
    User(NonZeroU64),
    Search(String),
    Link(Url),
    Playlist(ui_core::playback::ListPlayback),
    Share(ShareCard),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FeedTab {
    All,
    Video,
    TextAndImage,
    Forward,
    Pgc,
}

impl FeedTab {
    fn source(self) -> Source {
        match self {
            Self::All => Source::All,
            Self::Video => Source::Video,
            Self::TextAndImage => Source::TextAndImage,
            Self::Forward => Source::Forward,
            Self::Pgc => Source::Pgc,
        }
    }
}

#[derive(Clone)]
pub struct Writer {
    pub session: Session,
    pub cookie: HeaderValue,
}

impl Writer {
    fn uid(&self) -> NonZeroU64 {
        self.session.account().mid
    }

    fn csrf(&self) -> Result<&str, RequestError> {
        self.session
            .csrf()
            .ok_or_else(|| RequestError::Unavailable("当前登录缺少操作凭据，请重新登录。".into()))
    }
}

pub struct Reader {
    pub writer: Option<Writer>,
    guest_cookie: Option<HeaderValue>,
}

impl Reader {
    pub fn selected(api: &Application) -> Result<Self, RequestError> {
        let error = |reason| RequestError::Retryable(format!("无法读取动态账号。{reason}"));
        let (session, buvid) = api
            .read_account(Purpose::Main, app_core::accounts::AccountScope::IncludeGuest)
            .and_then(|account| account.require_saved("请重新登录主账号。"))
            .map_err(error)?;
        Ok(match session {
            Some(session) => Self {
                writer: Some(Writer {
                    cookie: session.cookie_header(buvid.as_ref()),
                    session,
                }),
                guest_cookie: None,
            },
            None => Self {
                writer: None,
                guest_cookie: app_core::accounts::account_cookie(None, buvid.as_ref()),
            },
        })
    }

    pub fn cookie(&self) -> Option<&HeaderValue> {
        self.writer
            .as_ref()
            .map(|writer| &writer.cookie)
            .or(self.guest_cookie.as_ref())
    }

    fn uid(&self) -> Option<NonZeroU64> {
        self.writer.as_ref().map(Writer::uid)
    }
}

struct PageError {
    error: RequestError,
    append: bool,
}

struct Paged<Rows> {
    rows: Rows,
    next: Option<String>,
    loaded: bool,
    request: Option<Task<()>>,
    error: Option<PageError>,
}

type Pages<T> = Paged<Vec<T>>;

impl<Rows: Default> Default for Paged<Rows> {
    fn default() -> Self {
        Self {
            rows: Rows::default(),
            next: None,
            loaded: false,
            request: None,
            error: None,
        }
    }
}

impl<Rows> Paged<Rows> {
    fn offset(&mut self, append: bool) -> Option<Option<String>> {
        if append && self.request.is_some() {
            return None;
        }
        let offset = if append { Some(self.next.clone()?) } else { None };
        self.error = None;
        self.request.take();
        Some(offset)
    }

    fn finish<T>(
        &mut self,
        result: Result<Page<T>, RequestError>,
        offset: Option<&str>,
    ) -> Option<Vec<T>> {
        self.request.take();
        match result {
            Ok(Page { items, next }) => {
                self.next = next.filter(|next| Some(next.as_str()) != offset);
                self.loaded = true;
                Some(items)
            }
            Err(error) => {
                self.error = Some(PageError { error, append: offset.is_some() });
                None
            }
        }
    }
}

impl<T> Paged<Vec<T>> {
    fn receive(&mut self, result: Result<Page<T>, RequestError>, offset: Option<&str>) {
        if let Some(items) = self.finish(result, offset) {
            if offset.is_none() {
                self.rows.clear();
            }
            self.rows.extend(items);
        }
    }
}

#[derive(Default)]
struct FeedRows {
    items: Vec<FeedRow>,
    positions: HashMap<DynamicId, usize>,
    prepared: VecDeque<DynamicId>,
}

impl FeedRows {
    fn len(&self) -> usize {
        self.items.len()
    }

    fn iter_from(&self, position: usize) -> impl Iterator<Item = (usize, &FeedRow)> {
        (position..).zip(&self.items[position..])
    }

    fn get(&self, position: usize) -> Option<&FeedRow> {
        self.items.get(position)
    }

    fn contains(&self, id: DynamicId) -> bool {
        self.positions.contains_key(&id)
    }

    fn post_mut(&mut self, id: DynamicId) -> Option<&mut PostSnapshot> {
        let position = *self.positions.get(&id)?;
        match &mut self.items[position] {
            FeedRow::Post(post) => Some(post),
            FeedRow::Folded(_) => unreachable!(),
        }
    }

    fn prepare(&mut self, position: usize) {
        let Some(FeedRow::Post(post)) = self.items.get_mut(position) else {
            return;
        };
        if !post.prepare() {
            return;
        }
        let id = post.id;
        if self.prepared.len() == PREPARED_POST_LIMIT
            && let Some(oldest) = self.prepared.pop_front()
            && let Some(post) = self.post_mut(oldest)
        {
            post.discard_prepared();
        }
        self.prepared.push_back(id);
    }

    fn extend(&mut self, items: Vec<FeedItem>) {
        for item in items {
            if let FeedItem::Post(post) = &item {
                let position = self.len();
                match self.positions.entry(post.id) {
                    Entry::Occupied(_) => continue,
                    Entry::Vacant(entry) => {
                        entry.insert(position);
                    }
                }
            }
            self.items.push(FeedRow::from(item));
        }
    }

    fn clear(&mut self) {
        self.items.clear();
        self.positions.clear();
        self.prepared.clear();
    }

    fn retain(&mut self, keep: impl FnMut(&FeedRow) -> bool) -> bool {
        let previous = self.len();
        self.items.retain(keep);
        if self.len() == previous {
            return false;
        }
        self.positions.clear();
        self.positions
            .extend(self.items.iter().enumerate().filter_map(|(position, row)| match row {
                FeedRow::Post(post) => Some((post.id, position)),
                FeedRow::Folded(_) => None,
            }));
        self.prepared.retain(|id| self.positions.contains_key(id));
        true
    }
}

struct Listing {
    pages: u64,
    source: Source,
    posts: Paged<FeedRows>,
    empty_pages: usize,
    sorts: Vec<TopicSort>,
    viewport: viewport::Viewport,
}

impl Listing {
    const EMPTY_PAGE_LIMIT: usize = 3;

    fn new(source: Source) -> Self {
        Self {
            source,
            pages: 0,
            posts: Paged::default(),
            empty_pages: 0,
            sorts: Vec::new(),
            viewport: viewport::Viewport::default(),
        }
    }

    fn receive(&mut self, result: Result<FeedPage, RequestError>, offset: Option<&str>) {
        let result = result.map(|page| {
            if !page.sorts.is_empty() {
                self.sorts = page.sorts;
            }
            if let Source::Topic { id, sort: None } = self.source
                && let Some(sort) = page.default_sort
            {
                self.source = Source::Topic { id, sort: Some(sort) };
            }
            Page { items: page.items, next: page.next }
        });
        let Some(items) = self.posts.finish(result, offset) else {
            return;
        };
        self.pages = if offset.is_none() { 1 } else { self.pages + 1 };
        if offset.is_none() {
            self.posts.rows.clear();
            self.viewport.invalidate();
        }
        let previous = self.posts.rows.len();
        self.posts.rows.extend(items);
        if matches!(
            self.source,
            Source::TextAndImage | Source::Forward | Source::Video | Source::User(_)
        ) {
            if offset.is_none() || self.pagination_paused() {
                self.empty_pages = 0;
            }
            if previous == self.posts.rows.len() {
                self.empty_pages += 1;
            } else {
                self.empty_pages = 0;
            }
        }
    }

    fn pagination_paused(&self) -> bool {
        self.empty_pages >= Self::EMPTY_PAGE_LIMIT && self.posts.next.is_some()
    }

    fn sync(&mut self, allows: impl Fn(&Post) -> bool) {
        self.viewport.sync(&self.posts.rows, |row| match row {
            FeedRow::Post(post) => allows(post),
            FeedRow::Folded(_) => true,
        });
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum DiscussionTab {
    #[default]
    Comments,
    Reactions(ReactionKind),
}

#[derive(Default)]
struct Discussion {
    post: Option<DynamicId>,
    active: DiscussionTab,
    reaction_list: std::cell::OnceCell<gpui_kit::ListState>,
    reposts: Pages<Reaction>,
    likes: Pages<Reaction>,
}

impl Discussion {
    fn reactions(&self, kind: ReactionKind) -> &Pages<Reaction> {
        match kind {
            ReactionKind::Reposts => &self.reposts,
            ReactionKind::Likes => &self.likes,
        }
    }

    fn reactions_mut(&mut self, kind: ReactionKind) -> &mut Pages<Reaction> {
        match kind {
            ReactionKind::Reposts => &mut self.reposts,
            ReactionKind::Likes => &mut self.likes,
        }
    }
}

enum Body {
    Feed(Box<Feed>),
    User(Person, Listing),
    Topic {
        topic: Topic,
        details: Load<TopicDetail>,
        listing: Listing,
    },
    Folded(Topic, Listing),
    Post(DetailTarget, Load<PostSnapshot>, Discussion),
    Topics {
        query: Entity<InputState>,
        keyword: String,
        results: Load<Vec<Topic>>,
    },
}

impl Body {
    fn listing(&self) -> Option<&Listing> {
        match self {
            Self::Feed(feed) => Some(&feed.active.listing),
            Self::User(_, listing) | Self::Topic { listing, .. } | Self::Folded(_, listing) => {
                Some(listing)
            }
            _ => None,
        }
    }

    fn listing_mut(&mut self) -> Option<&mut Listing> {
        match self {
            Self::Feed(feed) => Some(&mut feed.active.listing),
            Self::User(_, listing) | Self::Topic { listing, .. } | Self::Folded(_, listing) => {
                Some(listing)
            }
            _ => None,
        }
    }

    fn for_each_listing(&mut self, mut visit: impl FnMut(&mut Listing)) {
        if let Self::Feed(feed) = self {
            for entry in feed.entries_mut() {
                visit(&mut entry.listing);
            }
        } else if let Some(listing) = self.listing_mut() {
            visit(listing);
        }
    }

    fn update_post(&mut self, id: DynamicId, mut update: impl FnMut(&mut PostSnapshot)) {
        if let Self::Post(_, Load::Ready(post), _) = self {
            if post.id == id {
                update(post);
            }
        } else {
            self.for_each_listing(|listing| {
                if let Some(post) = listing.posts.rows.post_mut(id) {
                    update(post);
                }
            });
        }
    }

    fn for_each_post(&mut self, mut visit: impl FnMut(&mut PostSnapshot)) {
        if let Self::Post(_, Load::Ready(post), _) = self {
            visit(post);
        } else {
            self.for_each_listing(|listing| {
                for row in &mut listing.posts.rows.items {
                    if let FeedRow::Post(post) = row {
                        visit(post);
                    }
                }
            });
        }
    }

    fn retain_posts(&mut self, mut keep: impl FnMut(&Post) -> bool) {
        self.for_each_listing(|listing| {
            if listing.posts.rows.retain(|row| match row {
                FeedRow::Post(post) => keep(post),
                FeedRow::Folded(_) => true,
            }) {
                listing.viewport.invalidate();
            }
        });
    }
}

#[derive(Clone, Copy, Default)]
struct DynamicsRevision(u64);

impl Global for DynamicsRevision {}

pub struct DynamicsView {
    space: Option<(FeedTab, String)>,
    body: Body,
    api: Application,
    reader: Result<Reader, RequestError>,
    account_revision: u64,
    content_revision: u64,
    composer: Option<(Entity<ComposerView>, Subscription)>,
    composer_chrome: ResolveComposerChrome,
    comments: Option<InlineComments>,
    panel: Option<Panel>,
    request: Option<Task<()>>,
    panel_request: Option<Task<()>>,
    work: Option<Task<()>>,
    visibility_check: Option<Task<()>>,
    expanded: HashSet<DynamicId>,
    notice: Option<String>,
    scroll: ScrollHandle,
    panel_scroll: ScrollHandle,
    discussion_anchor: ScrollAnchor,
    palette: Palette,
    width: f32,
    column_width: Option<f32>,
    scale: f32,
    prefs: DynamicsPrefs,
    blocked_authors: BlockedAuthors,
    _platform_events: Subscription,
    comment_prefs: CommentPrefs,
    interactions: InteractionPrefs,
}

struct InlineComments {
    post: DynamicId,
    view: Entity<CommentsView>,
    _count: Subscription,
}

#[derive(Default)]
struct BlockedAuthors {
    local: HashSet<NonZeroU64>,
    platform: ui_core::feed::PlatformBlocks,
}

fn allows_post(prefs: &DynamicsPrefs, blocked_authors: &BlockedAuthors, post: &Post) -> bool {
    let blocked = post.author.as_ref().is_some_and(|author| {
        blocked_authors.local.contains(&author.id) || blocked_authors.platform.contains(author.id)
    });
    let commercial = prefs.filters.hide_commercial && post.commercial;
    let keywords = &prefs.keywords;
    let keyword = !keywords.is_empty()
        && (contains_keyword(keywords, &post.title)
            || contains_keyword(keywords, &plain_text(post))
            || post
                .caption
                .as_ref()
                .is_some_and(|caption| contains_keyword(keywords, caption))
            || post
                .media
                .as_ref()
                .is_some_and(|media| contains_keyword(keywords, &media.label)));
    !blocked
        && !commercial
        && !keyword
        && post
            .original
            .as_ref()
            .is_none_or(|original| allows_post(prefs, blocked_authors, original))
}

impl EventEmitter<DynamicsEvent> for DynamicsView {}

impl DynamicsView {
    pub fn new(
        screen: Screen,
        composer_chrome: ResolveComposerChrome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let api = ui_core::services::application(cx);
        let reader = Reader::selected(&api);
        let body = match screen {
            Screen::Feed => {
                Body::Feed(Box::new(Feed::new(FeedTab::All, reader.as_ref().ok().and_then(Reader::uid))))
            }
            Screen::User(person) => {
                let id = person.id;
                Body::User(person, Listing::new(Source::User(id)))
            }
            Screen::Post(target) => Body::Post(target, Load::Loading, Discussion::default()),
            Screen::Topics(text) => {
                let query = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("搜索动态话题…")
                        .default_value(text)
                });
                cx.subscribe(&query, |view, _, event, cx| match event {
                    InputEvent::Change => view.search_topics(TOPIC_SEARCH_DELAY, cx),
                    InputEvent::PressEnter { .. } => view.search_topics(Duration::ZERO, cx),
                    _ => {}
                })
                .detach();
                Body::Topics {
                    query,
                    keyword: String::new(),
                    results: Load::Loading,
                }
            }
            Screen::Topic(topic) => Body::Topic {
                listing: Listing::new(Source::Topic { id: topic.id, sort: None }),
                topic,
                details: Load::Loading,
            },
            Screen::FoldedTopic { topic, sort } => {
                let listing = Listing::new(Source::FoldedTopic { id: topic.id, sort });
                Body::Folded(topic, listing)
            }
        };
        cx.observe_global::<ui_core::feed::WatchLater>(|_, cx| cx.notify())
            .detach();
        let scroll = ScrollHandle::new();
        Self {
            body,
            space: None,
            api,
            reader,
            account_revision: AccountChanges::revision(cx, Purpose::Main),
            content_revision: Self::revision(cx),
            composer: None,
            composer_chrome,
            comments: None,
            panel: None,
            request: None,
            panel_request: None,
            work: None,
            visibility_check: None,
            expanded: HashSet::new(),
            notice: None,
            discussion_anchor: ScrollAnchor::for_handle(scroll.clone()),
            scroll,
            panel_scroll: ScrollHandle::new(),
            palette: Palette::LIGHT,
            width: 800.,
            column_width: None,
            scale: 1.,
            prefs: DynamicsPrefs::default(),
            blocked_authors: BlockedAuthors {
                platform: ui_core::feed::PlatformBlocks::current(cx),
                local: HashSet::new(),
            },
            _platform_events: cx.observe_global::<ui_core::feed::PlatformBlocks>(|view, cx| {
                view.blocked_authors.platform = ui_core::feed::PlatformBlocks::current(cx);
                view.body.for_each_listing(|listing| listing.viewport.invalidate());
                cx.notify();
            }),
            comment_prefs: CommentPrefs::default(),
            interactions: InteractionPrefs::default(),
        }
    }

    #[cfg(feature = "memory-soak")]
    pub fn loaded_posts(&self) -> usize {
        self.body.listing().map_or(0, |listing| listing.posts.rows.len())
    }

    pub fn screen(&self, cx: &App) -> Screen {
        match &self.body {
            Body::Feed(_) => Screen::Feed,
            Body::User(person, _) => Screen::User(person.clone()),
            Body::Post(target, ..) => Screen::Post(*target),
            Body::Topics { query, .. } => Screen::Topics(query.read(cx).value().to_string()),
            Body::Topic { topic, .. } => Screen::Topic(topic.clone()),
            Body::Folded(topic, listing) => Screen::FoldedTopic {
                topic: topic.clone(),
                sort: match listing.source {
                    Source::FoldedTopic { sort, .. } => sort,
                    _ => unreachable!(),
                },
            },
        }
    }

    pub fn is_screen(&self, screen: &Screen) -> bool {
        match (&self.body, screen) {
            (Body::Feed(_), Screen::Feed) | (Body::Topics { .. }, Screen::Topics(_)) => true,
            (Body::Post(target, ..), Screen::Post(next)) => target == next,
            (Body::User(person, _), Screen::User(next)) => person.id == next.id,
            (Body::Topic { topic, .. }, Screen::Topic(next)) => topic.id == next.id,
            (Body::Folded(_, listing), Screen::FoldedTopic { topic, sort }) => {
                listing.source == Source::FoldedTopic { id: topic.id, sort: *sort }
            }
            _ => false,
        }
    }

    pub fn set_layout(
        &mut self,
        width: f32,
        column_width: Option<f32>,
        palette: Palette,
        settings: &Settings,
        cx: &mut Context<Self>,
    ) {
        let scale = settings.scale();
        if self.width == width
            && self.column_width == column_width
            && self.scale == scale
            && self.palette == palette
            && self.prefs == settings.dynamics
            && self.comment_prefs == settings.comments
            && self.interactions == settings.interactions
        {
            return;
        }
        if self.width != width
            || self.column_width != column_width
            || self.scale != scale
            || self.prefs != settings.dynamics
        {
            self.body.for_each_listing(|listing| listing.viewport.state.remeasure());
        }
        self.width = width;
        self.column_width = column_width;
        self.scale = scale;
        self.palette = palette;
        if self.prefs.filters.hide_commercial != settings.dynamics.filters.hide_commercial
            || self.prefs.keywords != settings.dynamics.keywords
        {
            self.body.for_each_listing(|listing| listing.viewport.invalidate());
        }
        self.prefs = settings.dynamics.clone();
        self.comment_prefs = settings.comments.clone();
        self.interactions = settings.interactions;
        if let Some((editor, _)) = &self.composer {
            editor.update(cx, |editor, cx| editor.set_palette(palette, cx));
        }
        if let Some(comments) = &self.comments {
            comments.view.update(cx, |comments, cx| {
                comments.set_layout(
                    self.comments_width(),
                    palette,
                    &self.comment_prefs,
                    self.interactions,
                    cx,
                );
            });
        }
        cx.notify();
    }

    pub fn reading_resize(&self) -> Option<(ReadingPage, Option<ScrollHandle>)> {
        if self.composer.is_some() || self.panel.is_some() {
            return None;
        }
        match self.body {
            Body::Feed(_) if self.signed_in().is_some() => Some((ReadingPage::DynamicsFeed, None)),
            Body::Post(..) => Some((ReadingPage::DynamicDetail, Some(self.scroll.clone()))),
            _ => None,
        }
    }

    pub fn can_pull_to_refresh(&self, at: gpui_kit::Point<gpui_kit::Pixels>) -> bool {
        let Body::Feed(feed) = &self.body else {
            return false;
        };
        let state = &feed.active.listing.viewport.state;
        self.can_refresh()
            && !feed.active.loading_head()
            && state.logical_scroll_top() == Default::default()
            && state.viewport_bounds().contains(&at)
    }

    fn scroll_handle(&self) -> &ScrollHandle {
        &self.scroll
    }

    fn revision(cx: &gpui_kit::App) -> u64 {
        cx.try_global::<DynamicsRevision>().map_or(0, |revision| revision.0)
    }

    fn mark_changed(&mut self, cx: &mut Context<Self>) {
        self.content_revision = Self::note_change(cx);
        if let Body::Feed(feed) = &mut self.body {
            feed.invalidate();
        }
    }

    pub fn note_change(cx: &mut gpui_kit::App) -> u64 {
        let revision = Self::revision(cx).wrapping_add(1);
        cx.set_global(DynamicsRevision(revision));
        revision
    }

    pub fn account_changed(&mut self, active: bool, cx: &mut Context<Self>) {
        let revision = AccountChanges::revision(cx, Purpose::Main);
        if self.account_revision == revision {
            return;
        }
        self.account_revision = revision;
        let previous = self.signed_in().map(Writer::uid);
        self.reader = Reader::selected(&ui_core::services::application(cx));
        let current = self.signed_in().map(Writer::uid);
        if let Some(comments) = &self.comments {
            comments.view.update(cx, |comments, cx| comments.activate(cx));
        }
        if current.is_some() && previous == current {
            cx.notify();
            return;
        }
        self.work.take();
        self.visibility_check.take();
        self.notice = None;
        self.comments = None;
        if let Body::Post(_, _, discussion) = &mut self.body {
            *discussion = Discussion::default();
        }
        self.close_panel();
        if self.composer.as_ref().is_some_and(|(editor, _)| {
            let editor = editor.read(cx);
            Some(editor.owner()) != current && !editor.is_submitting()
        }) {
            self.composer.take();
        }
        if let Body::Feed(feed) = &mut self.body {
            feed.set_owner(current);
            if active {
                self.resume_feed(cx);
            }
            cx.notify();
            return;
        }
        if active {
            self.refresh(cx);
        } else {
            cx.notify();
        }
    }

    pub fn refresh_local_blocks(&mut self, cx: &Context<Self>) {
        if let Ok(blocked) = local_blocks(cx) {
            let blocked = blocked.into_keys().collect();
            if self.blocked_authors.local != blocked {
                self.body.for_each_listing(|listing| listing.viewport.invalidate());
                self.blocked_authors.local = blocked;
            }
        }
    }

    fn allows_post(&self, post: &Post) -> bool {
        allows_post(&self.prefs, &self.blocked_authors, post)
    }

    pub fn feed_anchor(&self) -> Option<(DynamicId, f32)> {
        let Body::Feed(feed) = &self.body else { return None };
        feed.active.listing.viewport.anchor()
    }

    pub fn resume_tab(&mut self, tab: FeedTab, anchor: Option<(DynamicId, f32)>) {
        self.change_feed_tab(tab);
        if let Body::Feed(feed) = &mut self.body {
            feed.active.listing.viewport.resume = anchor;
        }
    }

    pub fn enter(&mut self, target: Option<FeedTab>, cx: &mut Context<Self>) {
        if let Some(tab) = target
            && self.feed_tab() != Some(tab)
        {
            self.change_feed_tab(tab);
        }
        self.activate(cx);
    }

    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.refresh_local_blocks(cx);
        if self.account_revision != AccountChanges::revision(cx, Purpose::Main) {
            let feed = matches!(self.body, Body::Feed(_));
            self.account_changed(!feed, cx);
            if !feed {
                return;
            }
        }
        let revision = Self::revision(cx);
        if matches!(self.body, Body::Feed(_)) {
            self.resume_feed(cx);
            return;
        }
        let initial = match &mut self.body {
            Body::Post(_, post, _) => matches!(post, Load::Loading) && self.request.is_none(),
            Body::Topics { results, .. } => matches!(results, Load::Loading) && self.request.is_none(),
            body => body
                .listing_mut()
                .is_some_and(|listing| !listing.posts.loaded && listing.posts.request.is_none()),
        };
        if initial || self.content_revision != revision {
            self.content_revision = revision;
            self.refresh(cx);
        }
    }

    fn visible_comments(&self) -> Option<&InlineComments> {
        match &self.body {
            Body::Post(_, Load::Ready(_), discussion)
                if discussion.active == DiscussionTab::Comments =>
            {
                self.comments.as_ref()
            }
            Body::Post(..) => None,
            _ => self.comments.as_ref(),
        }
    }

    pub fn has_overlay(&self, cx: &gpui_kit::App) -> bool {
        self.composer.is_some()
            || self.panel.is_some()
            || self.visible_comments().is_some_and(|comments| {
                !matches!(self.body, Body::Post(..)) || comments.view.read(cx).has_panel()
            })
    }

    pub fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some((editor, _)) = &self.composer {
            if !editor.read(cx).is_submitting() {
                self.composer.take();
                cx.notify();
            }
            return true;
        }
        if self.panel.is_some() {
            if self.work.is_none() {
                self.close_panel();
                cx.notify();
            }
            return true;
        }
        if let Some(comments) = self.visible_comments() {
            if comments.view.update(cx, |view, cx| view.dismiss_panel(window, cx)) {
                cx.notify();
                return true;
            }
            if !matches!(self.body, Body::Post(..)) {
                self.comments = None;
                cx.notify();
                return true;
            }
        }
        false
    }

    fn cookie(&self) -> Option<HeaderValue> {
        self.reader.as_ref().ok().and_then(Reader::cookie).cloned()
    }

    fn signed_in(&self) -> Option<&Writer> {
        self.reader.as_ref().ok()?.writer.as_ref()
    }

    fn writer(&self, cx: &mut Context<Self>) -> Option<Writer> {
        let Some(writer) = self.signed_in() else {
            cx.emit(DynamicsEvent::SignIn);
            return None;
        };
        Some(writer.clone())
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if matches!(self.body, Body::Feed(_)) {
            self.refresh_feed(cx);
            return;
        }
        let api = self.api.clone();
        let cookie = self.cookie();
        self.expanded.clear();
        self.request.take();
        match &mut self.body {
            Body::Post(target, state, discussion) => {
                let target = *target;
                *state = Load::Loading;
                discussion.likes = Pages::default();
                discussion.reposts = Pages::default();
                self.request = Some(cx.spawn(async move |view, cx| {
                    let result = cx
                        .background_executor()
                        .spawn_read(Priority::Interactive, async move {
                            api.dynamic_feed().dynamic_detail(target, cookie.as_ref()).map(Box::new)
                        })
                        .await;
                    let _ = view.update(cx, |view, cx| {
                        view.request.take();
                        if let Body::Post(_, state, discussion) = &mut view.body {
                            if let Ok(post) = &result
                                && discussion.post != Some(post.id)
                            {
                                *discussion =
                                    Discussion { post: Some(post.id), ..Discussion::default() };
                            }
                            *state = result.map(|post| PostSnapshot::from(*post)).into();
                            let active = discussion.active;
                            view.select_discussion(active, cx);
                        }
                        cx.notify();
                    });
                }));
            }
            Body::Topic { topic, .. } => {
                let id = topic.id;
                self.request = Some(cx.spawn(async move |view, cx| {
                    let result = cx
                        .background_executor()
                        .spawn_read(Priority::Interactive, async move {
                            api.dynamic_feed().dynamic_topic(id, cookie.as_ref())
                        })
                        .await;
                    let _ = view.update(cx, |view, cx| {
                        view.request.take();
                        if let Body::Topic { topic, details, .. } = &mut view.body {
                            if let Ok(detail) = &result {
                                *topic = detail.topic.clone();
                            }
                            *details = result.into();
                        }
                        cx.notify();
                    });
                }));
                self.load_feed(false, cx);
            }
            Body::Topics { .. } => self.search_topics(Duration::ZERO, cx),
            _ => self.load_feed(false, cx),
        }
        cx.notify();
    }

    fn load_feed(&mut self, append: bool, cx: &mut Context<Self>) {
        if let Body::Feed(feed) = &self.body {
            if !append {
                self.refresh_feed(cx);
                return;
            }
            if self.signed_in().is_none() || feed.active.loading_head() {
                return;
            }
        }
        let api = self.api.clone();
        let cookie = self.cookie();
        let space = match (&self.body, &self.space) {
            (Body::User(person, listing), Some((_, keyword))) => {
                Some((person.id, keyword.clone(), if append { listing.pages + 1 } else { 1 }))
            }
            _ => None,
        };
        let viewer = self.reader.as_ref().ok().and_then(Reader::uid);
        let Some(listing) = self.body.listing_mut() else {
            return;
        };
        let Some(offset) = listing.posts.offset(append) else {
            return;
        };
        if !append {
            listing.viewport.reset();
        }
        let source = listing.source;
        let cursor = offset.clone();
        listing.posts.request = Some(cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    if let Some((uid, keyword, page)) = space {
                        let client = api.space_client()?;
                        if client.uid() != viewer {
                            return Err(RequestError::Unavailable(
                                "主账号已切换，请重新打开用户空间。".into(),
                            ));
                        }
                        return client.dynamic_posts(uid, &keyword, page, cursor.as_deref(), source);
                    }
                    api.dynamic_feed()
                        .dynamic_feed(source, cursor.as_deref(), cookie.as_ref())
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                let listing = match &mut view.body {
                    Body::Feed(feed) => feed.entry_mut(source).map(|entry| &mut entry.listing),
                    body => body.listing_mut(),
                };
                if let Some(listing) = listing {
                    listing.receive(result, offset.as_deref());
                }
                cx.notify();
            });
        }));
        if !append {
            self.scroll.set_offset(Default::default());
        }
        cx.notify();
    }

    pub fn space_keyword(&self) -> &str {
        self.space.as_ref().map_or("", |(_, keyword)| keyword.as_str())
    }

    pub fn space_filter(&self) -> Option<FeedTab> {
        self.space.as_ref().map(|(tab, _)| *tab)
    }

    pub fn set_space_filter(&mut self, tab: FeedTab, keyword: String, cx: &mut Context<Self>) {
        let Body::User(person, listing) = &mut self.body else {
            return;
        };
        self.space = Some((tab, keyword));
        *listing = Listing::new(if tab == FeedTab::All {
            Source::User(person.id)
        } else {
            tab.source()
        });
        self.comments = None;
        self.refresh_local_blocks(cx);
        self.refresh(cx);
    }

    pub fn feed_tab(&self) -> Option<FeedTab> {
        match &self.body {
            Body::Feed(feed) => Some(feed.tab),
            _ => None,
        }
    }

    pub fn select_feed_tab(&mut self, tab: FeedTab, cx: &mut Context<Self>) {
        if self.change_feed_tab(tab) {
            self.resume_feed(cx);
        }
        cx.notify();
    }

    fn change_feed_tab(&mut self, tab: FeedTab) -> bool {
        self.apply_feed_selection(|feed| feed.select_tab(tab))
    }

    fn choose_followed_author(&mut self, id: Option<NonZeroU64>, cx: &mut Context<Self>) {
        if self.apply_feed_selection(|feed| feed.select_followed_author(id)) {
            self.resume_feed(cx);
        }
        cx.notify();
    }

    fn apply_feed_selection(&mut self, select: impl FnOnce(&mut Feed) -> bool) -> bool {
        if let Body::Feed(feed) = &mut self.body
            && select(feed)
        {
            self.expanded.clear();
            self.comments = None;
            return true;
        }
        false
    }

    fn choose_sort(&mut self, sort: i32, cx: &mut Context<Self>) {
        if let Body::Topic { listing, topic, .. } = &mut self.body {
            let source = Source::Topic { id: topic.id, sort: Some(sort) };
            if listing.source != source {
                listing.source = source;
                listing.posts = Paged::default();
                listing.viewport.reset();
                self.load_feed(false, cx);
            }
        }
    }

    fn load_followed(&mut self, append: bool, cx: &mut Context<Self>) {
        if append {
            self.request_followed(true, false, cx);
        } else {
            self.open_followed(LoadMode::Refresh, cx);
        }
    }

    fn open_followed(&mut self, mode: LoadMode, cx: &mut Context<Self>) {
        let Body::Feed(feed) = &mut self.body else {
            return;
        };
        let (hydrated, fetch) = feed.begin_followed(mode, self.api.snapshots());
        if hydrated {
            cx.notify();
        }
        if fetch {
            let silent = mode == LoadMode::Open && feed.followed.loaded;
            self.request_followed(false, silent, cx);
        }
    }

    fn request_followed(&mut self, append: bool, silent: bool, cx: &mut Context<Self>) {
        let Some(writer) = self.signed_in() else {
            return;
        };
        let uid = writer.uid();
        let cookie = writer.cookie.clone();
        let api = self.api.clone();
        let revision = api.snapshots().revision();
        if let Body::Feed(feed) = &mut self.body
            && feed.shows_followed()
            && let Some(offset) = if silent {
                Some(None)
            } else {
                feed.followed.offset(append)
            }
        {
            if !append && !silent {
                feed.followed_refresh = None;
            }
            let cursor = offset.clone();
            let task = cx.spawn(async move |view, cx| {
                let request = api.clone();
                let result = cx
                    .background_executor()
                    .spawn_read(Priority::page(silent), async move {
                        request
                            .dynamic_feed()
                            .dynamic_followed(cursor.as_deref(), Some(&cookie))
                    })
                    .await;
                let _ = view.update(cx, |view, cx| {
                    if view.account_revision != AccountChanges::revision(cx, Purpose::Main) {
                        view.account_changed(false, cx);
                    }
                    if view.signed_in().map(Writer::uid) != Some(uid) {
                        return;
                    }
                    let Body::Feed(feed) = &mut view.body else {
                        return;
                    };
                    if offset.is_none()
                        && let Ok(page) = &result
                        && Reader::selected(&api).is_ok_and(|reader| reader.uid() == Some(uid))
                    {
                        snapshots::followed_authors(uid).write_at(api.snapshots(), revision, page);
                    }
                    if silent {
                        feed.followed_refresh = None;
                        if result.is_ok_and(|page| feed.replace_followed_head(page)) {
                            cx.notify();
                        }
                    } else {
                        feed.receive_followed(result, offset.as_deref());
                        cx.notify();
                    }
                });
            });
            if silent {
                feed.followed_refresh = Some(task);
            } else {
                feed.followed.request = Some(task);
                cx.notify();
            }
        }
    }

    fn search_topics(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Body::Topics { query, keyword, results } = &mut self.body else {
            return;
        };
        let phrase = query.read(cx).value().trim().to_owned();
        if !delay.is_zero() && phrase == *keyword {
            return;
        }
        *keyword = phrase.clone();
        *results = Load::Loading;
        self.scroll.set_offset(Default::default());
        let api = self.api.clone();
        let cookie = self.cookie();
        self.request = Some(cx.spawn(async move |view, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    api.dynamic_feed()
                        .dynamic_topics((!phrase.is_empty()).then_some(phrase.as_str()), cookie.as_ref())
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.request.take();
                if let Body::Topics { results, .. } = &mut view.body {
                    *results = result.into();
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn own_posts(&self, cx: &mut Context<Self>) {
        if let Some(writer) = self.writer(cx) {
            let account = writer.session.account();
            cx.emit(DynamicsEvent::Open(Screen::User(Person {
                id: account.mid,
                name: account.name.clone(),
                avatar: None,
            })));
        }
    }

    fn open_edit(&mut self, post: &Post, window: &mut Window, cx: &mut Context<Self>) {
        if self.work.is_some() {
            return;
        }
        let Some(writer) = self.writer(cx) else {
            return;
        };
        if post.author.as_ref().is_none_or(|author| author.id != writer.uid()) {
            return;
        }
        let id = post.id;
        let api = self.api.clone();
        self.notice = Some("正在读取动态原文…".into());
        self.work = Some(cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    api.dynamic_feed()
                        .dynamic_detail(DetailTarget::Dynamic(id), Some(&writer.cookie))
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.work.take();
                match result {
                    Ok(post) if !post.full_text_in_opus => {
                        view.notice = None;
                        view.open_editor(ComposeMode::Edit(Box::new(post)), window, cx);
                    }
                    Ok(_) => view.notice = Some("暂时无法读取完整正文，编辑未打开。".into()),
                    Err(error) => view.notice = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn open_editor(&mut self, mode: ComposeMode, window: &mut Window, cx: &mut Context<Self>) {
        if self.composer.is_some() || self.work.is_some() {
            return;
        }
        let Some(writer) = self.signed_in().cloned() else {
            match LoginTarget::selected(&ui_core::services::application(cx), Purpose::Main) {
                Ok(target) => login_and_resume(target, window, cx, move |view, window, cx| {
                    view.open_editor(mode, window, cx);
                }),
                Err(error) => {
                    self.notice = Some(error);
                    cx.notify();
                }
            }
            return;
        };
        let repost = matches!(mode, ComposeMode::Repost(_));
        let editor = cx.new(|cx| {
            ComposerView::new(
                mode,
                self.api.clone(),
                writer,
                Some(self.interactions.check_visibility),
                self.composer_chrome,
                window,
                cx,
            )
        });
        editor.update(cx, |editor, cx| editor.set_palette(self.palette, cx));
        let events =
            cx.subscribe_in(&editor, window, move |view, _, event: &ComposerEvent, window, cx| {
                view.composer.take();
                match event {
                    ComposerEvent::Cancel => {}
                    ComposerEvent::Published { id, check_public, warning } => {
                        view.notice = warning.clone().or_else(|| {
                            (id.is_none() && *check_public).then(|| {
                                "动态已提交。哔哩哔哩未返回编号，暂时无法自动检查可见性。".into()
                            })
                        });
                        if view.notice.is_none() {
                            window.push_notification(
                                if repost {
                                    "已转发到动态"
                                } else {
                                    "已提交动态"
                                },
                                cx,
                            );
                        }
                        view.mark_changed(cx);
                        view.refresh(cx);
                        if let Some(id) = id
                            && *check_public
                        {
                            view.check_visibility(*id, Duration::from_secs(5), cx);
                        }
                    }
                    ComposerEvent::Edited => {
                        view.notice = None;
                        window.push_notification("已更新动态", cx);
                        view.mark_changed(cx);
                        view.refresh(cx);
                    }
                }
                cx.notify();
            });
        self.composer = Some((editor, events));
        cx.notify();
    }

    fn check_visibility(&mut self, id: DynamicId, delay: Duration, cx: &mut Context<Self>) {
        let api = self.api.clone();
        if delay.is_zero() {
            self.notice = Some("正在检查动态在游客模式下是否可见…".into());
        }
        self.visibility_check = Some(cx.spawn(async move |view, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let result = cx
                .background_executor()
                .spawn_read(Priority::Background, async move {
                    api.dynamic_feed().check_dynamic_visibility(id)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.visibility_check.take();
                view.notice = Some(match result {
                    Ok(true) => "游客模式下可查看此动态。".into(),
                    Ok(false) => "游客模式下无法查看此动态。".into(),
                    Err(error) => format!("无法确认动态可见性。{error}"),
                });
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn close_panel(&mut self) {
        self.panel_request.take();
        self.panel.take();
    }
}
