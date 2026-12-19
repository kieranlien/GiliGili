mod directory;
mod paging;
mod render;
mod reorder;

use ui_core::network::{Priority, ReadExecutor};
use directory::{CollapsedGroups, Directory};
use paging::{Append, Page, Resources};

use std::{
    collections::{BTreeSet, HashMap},
    num::NonZeroU64,
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use app_core::{
    Application, RequestError, VideoCard,
    accounts::Purpose,
    favorites::{
        FavoriteCategory, FavoriteOrder, FavoritePage, FavoriteResource, FavoriteScope, Folder,
        FolderChange, FolderDraft, MANUAL_SORT_LIMIT, NoteKind, PAGE_SIZE, ResourceId, SubscriptionId,
        Transfer,
    },
    links::{LinkTarget, VideoLink},
    list::ListAction,
    pgc::FollowStatus,
    pgc_browse::{BrowseKind, FollowChange},
    snapshots::{self, SnapshotStore},
    video::VideoAccount,
};
use gpui_kit::{
    App, Context, Entity, EventEmitter, PathPromptOptions, ScrollHandle, Subscription, Task, Window,
    base::input::{InputEvent, InputState, TextareaState},
    component::WindowExt,
    prelude::*,
};
use http::HeaderValue;
use reorder::OrderList;

use ui_core::accounts::VideoIdentity;

use ui_core::snapshot::{LoadMode, Read, publish_follow_change};
use ui_core::accounts::AccountChanges;
use ui_core::incognito::Incognito;
use ui_kit::ui::{self, ConfirmAction, Palette, page::MediaLayout};

const SEARCH_DELAY: Duration = Duration::from_millis(300);

#[derive(Clone)]
pub enum Location {
    Favorites,
    Detail {
        id: SubscriptionId,
        title: String,
        origin: DetailOrigin,
    },
}

#[derive(Clone, Copy)]
pub enum DetailOrigin {
    Folder,
    Subscription,
    Member(NonZeroU64),
}

#[derive(Clone)]
pub struct FavoritesVisit {
    pub location: Location,
    options: FavoriteOptions,
}

#[derive(Clone)]
struct FavoriteOptions {
    directory: Option<CollapsedGroups>,
    tab: FavoritesTab,
    follow: FollowStatus,
    notes: NoteKind,
    scope: SearchScope,
    reverse: bool,
    order: FavoriteOrder,
    keyword: String,
    input: String,
    layout: MediaLayout,
    revision: u64,
}

impl Location {
    fn public(&self) -> bool {
        matches!(self, Self::Detail { .. })
    }
}

#[derive(Clone)]
pub enum FavoritesEvent {
    RefreshFailed(&'static str),
    Open(LinkTarget),
    Video { link: VideoLink, card: VideoCard, play_now: bool },
    Show(Location),
    Playlist(ui_core::playback::ListPlayback),
    SignIn,
    CloseFolder,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum FavoritesTab {
    #[default]
    Videos,
    Anime,
    Films,
    Articles,
    Notes,
    Topics,
    Courses,
}

impl FavoritesTab {
    const ALL: [Self; 7] = [
        Self::Videos,
        Self::Anime,
        Self::Films,
        Self::Articles,
        Self::Notes,
        Self::Topics,
        Self::Courses,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Videos => "视频",
            Self::Anime => "追番",
            Self::Films => "追剧",
            Self::Articles => "专栏",
            Self::Notes => "笔记",
            Self::Topics => "话题",
            Self::Courses => "课堂",
        }
    }

    fn category(self, follow: FollowStatus, notes: NoteKind) -> Option<FavoriteCategory> {
        Some(match self {
            Self::Videos => return None,
            Self::Anime => FavoriteCategory::Pgc(BrowseKind::Anime, follow),
            Self::Films => FavoriteCategory::Pgc(BrowseKind::Film, follow),
            Self::Articles => FavoriteCategory::Articles,
            Self::Notes => FavoriteCategory::Notes(notes),
            Self::Topics => FavoriteCategory::Topics,
            Self::Courses => FavoriteCategory::Courses,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SearchScope {
    Current,
    All,
}

#[derive(Default)]
struct CollectionDetails {
    info: Option<Folder>,
    subscribed: Option<bool>,
}

#[derive(Clone, PartialEq, Eq)]
enum Source {
    Favorites(FavoriteScope, String, FavoriteOrder),
    SubscribedSeason(NonZeroU64, String),
    MemberSeason { owner: NonZeroU64, id: NonZeroU64 },
}

impl Source {
    fn fetch(
        &self,
        api: &Application,
        page: u64,
        cookie: Option<&HeaderValue>,
    ) -> Result<FavoritePage, RequestError> {
        match self {
            Self::Favorites(scope, keyword, order) => {
                api.favorites().favorite_page(*scope, keyword, *order, page, cookie)
            }
            Self::SubscribedSeason(id, _) => api.favorites().subscribed_season_page(*id, page, cookie),
            Self::MemberSeason { owner, id } => api.space_client()?.favorite_season(*owner, *id, page),
        }
    }

    fn has_filtered_count(&self) -> bool {
        matches!(self, Self::Favorites(FavoriteScope::All(_), ..))
            || matches!(self, Self::Favorites(_, keyword, _) if !keyword.is_empty())
    }

    fn filter_season(&self, items: &mut Vec<FavoriteResource>) {
        if let Self::SubscribedSeason(_, term) = self
            && !term.is_empty()
        {
            items.retain(|item| item.title.to_lowercase().contains(term));
        }
    }

    fn fetch_end(
        &self,
        fetch: impl Fn(u64) -> Result<FavoritePage, RequestError>,
    ) -> Result<(u64, FavoritePage), RequestError> {
        let first = fetch(1)?;
        if !first.has_more {
            return Ok((1, first));
        }
        if first.complete() {
            return Ok(((first.items.len() as u64).div_ceil(PAGE_SIZE), first));
        }
        let mut low = 1;
        let mut high = if self.has_filtered_count() {
            2
        } else {
            first.total.unwrap_or(0).div_ceil(PAGE_SIZE).max(2)
        };
        let mut end = fetch(high)?;
        while end.has_more {
            low = high;
            high = high
                .checked_mul(2)
                .ok_or_else(|| RequestError::Retryable("收藏页数超出范围。".into()))?;
            end = fetch(high)?;
        }
        while end.items.is_empty() && high - low > 1 {
            let middle = low + (high - low) / 2;
            let result = fetch(middle)?;
            if result.has_more {
                low = middle;
            } else {
                high = middle;
                end = result;
            }
        }
        if !end.items.is_empty() {
            return Ok((high, end));
        }
        for page in (2..=low).rev() {
            let result = fetch(page)?;
            if !result.items.is_empty() {
                return Ok((page, result));
            }
        }
        Ok((1, first))
    }

    fn all(
        &self,
        api: &Application,
        cookie: Option<&HeaderValue>,
        limit: Option<u64>,
    ) -> Result<Vec<FavoriteResource>, RequestError> {
        let mut items = Vec::new();
        for page in 1.. {
            let result = self.fetch(api, page, cookie)?;
            if let Some(limit) = limit
                && (items.len() as u64 + result.items.len() as u64 > limit
                    || result.total.is_some_and(|total| total > limit))
            {
                return Err(RequestError::Unavailable(format!("最多可以手动排序 {limit} 个内容。")));
            }
            let end = result.complete() || !result.has_more;
            items.extend(result.items);
            if end {
                self.filter_season(&mut items);
                return Ok(items);
            }
        }
        unreachable!()
    }
}

struct Editor {
    folder: Option<Folder>,
    title: Entity<InputState>,
    intro: Entity<TextareaState>,
    public: bool,
    cover: Option<String>,
    local_cover: Option<PathBuf>,
}

enum Panel {
    Editor(Editor),
    FolderOrder(OrderList<Folder>),
    ResourceOrder {
        folder: NonZeroU64,
        order: OrderList<(ResourceId, FavoriteResource)>,
    },
    Share {
        folder: NonZeroU64,
        text: Entity<InputState>,
    },
}

fn write_folder_change(
    store: &dyn SnapshotStore,
    uid: NonZeroU64,
    revision: u64,
    change: &FolderChange,
    fallback: Option<Vec<Folder>>,
) {
    if store.revision() != revision {
        return;
    }
    let snapshot = snapshots::favorite_folders(uid);
    if let Some(mut folders) = snapshot.read(store).into_value().or(fallback) {
        change.apply(&mut folders);
        snapshot.write_at(store, revision, &folders);
    }
}

pub struct FavoritesView {
    directory: Option<Directory>,
    reset_input: bool,
    location: Location,
    tab: FavoritesTab,
    follow: FollowStatus,
    notes: NoteKind,
    scope: SearchScope,
    reverse: bool,
    order: FavoriteOrder,
    keyword: String,
    input: Entity<InputState>,
    _input_event: Subscription,
    search_delay: Option<Task<()>>,
    folders: Vec<Folder>,
    folder_refresh: Option<Task<()>>,
    page_refresh: Option<Task<()>>,
    content_revision: u64,
    details: CollectionDetails,
    layout: MediaLayout,
    batch_selection: Option<HashMap<ResourceId, usize>>,
    selected_notes: BTreeSet<NonZeroU64>,
    uid: Option<NonZeroU64>,
    revision: u64,
    work: Option<Task<()>>,
    data: Read<Page>,
    panel: Option<Panel>,
    palette: Palette,
    width: f32,
    scroll: ScrollHandle,
}

impl EventEmitter<FavoritesEvent> for FavoritesView {}

impl FavoritesView {
    pub fn new(location: Location, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::open(location, false, window, cx)
    }

    pub fn current_folder(&self) -> Option<NonZeroU64> {
        match self.location {
            Location::Detail {
                id: SubscriptionId::Folder(id),
                origin: DetailOrigin::Folder,
                ..
            } if self.directory.is_some() => Some(id),
            _ => None,
        }
    }

    pub fn session_offset(&self) -> f32 {
        self.scroll.offset().y.into()
    }

    pub fn restore_offset(&mut self, offset: f32) {
        if let Some(id) = self.current_folder()
            && let Some(directory) = &mut self.directory
        {
            directory.restore_offset = (offset < 0.).then_some((id, offset));
        }
    }

    pub fn resume_folder(id: NonZeroU64, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::open(
            Location::Detail {
                id: SubscriptionId::Folder(id),
                title: String::new(),
                origin: DetailOrigin::Folder,
            },
            true,
            window,
            cx,
        )
    }

    fn open(location: Location, resume: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let directory =
            (resume || matches!(location, Location::Favorites)).then(CollapsedGroups::default);
        let reverse = matches!(location, Location::Detail { id: SubscriptionId::Season(_), .. });
        Self::restore(
            FavoritesVisit {
                location,
                options: FavoriteOptions {
                    directory,
                    tab: FavoritesTab::default(),
                    follow: FollowStatus::Watching,
                    notes: NoteKind::Private,
                    scope: SearchScope::Current,
                    reverse,
                    order: FavoriteOrder::Added,
                    keyword: String::new(),
                    input: String::new(),
                    layout: MediaLayout::default(),
                    revision: AccountChanges::revision(cx, Purpose::Main),
                },
            },
            window,
            cx,
        )
    }

    pub fn restore(visit: FavoritesVisit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<ui_core::feed::WatchLater>(|_, cx| cx.notify())
            .detach();
        let FavoritesVisit { mut location, mut options } = visit;
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let same_account = revision == options.revision;
        if options.directory.is_some() && !same_account {
            options.directory = Some(CollapsedGroups::default());
            options.scope = SearchScope::Current;
            location = Location::Favorites;
            options.tab = FavoritesTab::Videos;
            options.keyword.clear();
            options.input.clear();
            options.reverse = false;
            options.order = FavoriteOrder::Added;
        }
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(if options.directory.is_some() {
                    "搜索收藏"
                } else {
                    "搜索此收藏夹"
                })
                .default_value(options.input)
        });
        let input_event = cx.subscribe(&input, |view, _, event, cx| match event {
            InputEvent::PressEnter { .. } => view.search(cx),
            InputEvent::Change if view.searchable() => {
                if view.input.read(cx).value().trim().is_empty() {
                    view.scope = SearchScope::Current;
                    view.search(cx);
                } else {
                    view.schedule_search(cx);
                }
                cx.notify();
            }
            _ => {}
        });
        if options.directory.is_some() {
            cx.observe_global::<ui_core::services::ReclaimCaches>(|view, _| {
                if let Some(directory) = &mut view.directory {
                    directory.recent.clear();
                }
            })
            .detach();
        }
        let mut view = Self {
            directory: options
                .directory
                .map(|collapsed| Directory { collapsed, ..Default::default() }),
            reset_input: false,
            location,
            tab: options.tab,
            follow: options.follow,
            notes: options.notes,
            scope: options.scope,
            reverse: options.reverse,
            order: options.order,
            keyword: options.keyword,
            input,
            _input_event: input_event,
            search_delay: None,
            folders: Vec::new(),
            folder_refresh: None,
            page_refresh: None,
            content_revision: 0,
            details: CollectionDetails::default(),
            layout: options.layout,
            batch_selection: None,
            selected_notes: BTreeSet::new(),
            uid: None,
            revision,
            work: None,
            data: Read::Idle,
            panel: None,
            palette: Palette::LIGHT,
            width: 720.,
            scroll: ScrollHandle::new(),
        };
        if view.searchable() && view.input.read(cx).value().trim() != view.keyword {
            view.search(cx);
        } else {
            view.load(cx);
        }
        view
    }

    pub fn visit(&self, cx: &App) -> FavoritesVisit {
        FavoritesVisit {
            location: self.location.clone(),
            options: FavoriteOptions {
                directory: self.directory.as_ref().map(|directory| directory.collapsed.clone()),
                tab: self.tab,
                follow: self.follow,
                notes: self.notes,
                scope: self.scope,
                reverse: self.reverse,
                order: self.order,
                keyword: self.keyword.clone(),
                input: self.input.read(cx).value().to_string(),
                layout: self.layout,
                revision: self.revision,
            },
        }
    }

    pub fn set_layout(&mut self, width: f32, palette: Palette, cx: &mut Context<Self>) {
        if (self.palette, self.width) != (palette, width) {
            self.palette = palette;
            self.width = width;
            cx.notify();
        }
    }

    pub fn activate(&mut self, cx: &mut Context<Self>) {
        if !self.refresh_account(cx)
            && !self.busy()
            && self.content_revision != ui_core::services::application(cx).favorites_revision()
        {
            self.first(cx);
        } else {
            self.refresh_stale_folder(cx);
        }
    }

    fn refresh_stale_folder(&mut self, cx: &mut Context<Self>) {
        if !self.busy()
            && self.page_refresh.is_none()
            && self.batch_selection.is_none()
            && let Some(id) = self.current_folder()
            && self
                .directory
                .as_ref()
                .and_then(|directory| directory.loaded)
                .is_some_and(|at| at.elapsed() >= snapshots::LIBRARY_FRESH)
            && matches!(&self.data, Read::Ready(Page::Resources(resources)) if resources.items.len() <= PAGE_SIZE as usize && !matches!(resources.next, Append::Loading { .. }))
            && self.scroll.offset().y == gpui_kit::Pixels::ZERO
            && let Ok(Some(reader)) = VideoIdentity::selected(&ui_core::services::application(cx))
            && self.uid == Some(reader.mid())
        {
            self.load_folder_head(id, Arc::new(reader), LoadMode::Refresh, true, cx);
        }
    }

    pub fn refresh_account(&mut self, cx: &mut Context<Self>) -> bool {
        let revision = AccountChanges::revision(cx, Purpose::Main);
        if self.revision == revision {
            return false;
        }
        self.revision = revision;
        self.work = None;
        self.folder_refresh = None;
        self.folders.clear();
        if self.directory.is_some() {
            self.directory = Some(Directory::default());
        }
        self.details = CollectionDetails::default();
        self.batch_selection = None;
        self.panel = None;
        if self.uid.is_some_and(|uid| {
            VideoIdentity::selected(&ui_core::services::application(cx))
                .ok()
                .flatten()
                .is_some_and(|identity| identity.mid() == uid)
        }) {
            self.load(cx);
        } else {
            self.uid = None;
            if self.directory.is_some() {
                self.reset_location(Location::Favorites, FavoritesTab::Videos);
            }
            self.first(cx);
        }
        true
    }

    fn busy(&self) -> bool {
        matches!(self.data, Read::Loading { .. }) || self.work.is_some()
    }

    pub fn dismiss_panel(&mut self, cx: &mut Context<Self>) -> bool {
        if self.panel.is_none() {
            let managing = self.batch_selection.is_some();
            if managing && self.work.is_none() {
                self.finish_batch(cx);
            }
            return managing;
        }
        if !self.busy() {
            self.panel = None;
            if self.search_delay.is_some() {
                self.search(cx);
            }
            cx.notify();
        }
        true
    }

    pub fn can_refresh(&self) -> bool {
        self.panel.is_none() && !self.busy()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.first_with_folders(LoadMode::Refresh, cx);
    }

    fn first(&mut self, cx: &mut Context<Self>) {
        self.first_with_folders(LoadMode::Open, cx);
    }

    fn first_with_folders(&mut self, mode: LoadMode, cx: &mut Context<Self>) {
        if let Some(selection) = &mut self.batch_selection {
            selection.clear();
        }
        self.selected_notes.clear();
        self.load_with_folders(mode, cx);
    }

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self.search_delay = Some(cx.spawn(async move |view, cx| {
            cx.background_executor().timer(SEARCH_DELAY).await;
            let _ = view.update(cx, Self::search);
        }));
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        if self.work.is_some() || self.panel.is_some() || !self.searchable() {
            return;
        }
        self.search_delay = None;
        let keyword = self.input.read(cx).value().trim().to_owned();
        if self.keyword != keyword {
            self.batch_selection = None;
            self.keyword = keyword;
            self.first(cx);
        }
    }

    fn searchable(&self) -> bool {
        self.folder_id().is_some()
            || self.directory.is_some() && matches!(self.location, Location::Detail { .. })
    }

    fn searching_all(&self) -> bool {
        self.scope == SearchScope::All && !self.keyword.is_empty()
    }

    fn reversed(&self) -> bool {
        self.reverse && (!self.searching_all() || self.folder_id().is_some())
    }

    fn change_scope(&mut self, scope: SearchScope, cx: &mut Context<Self>) {
        if self.scope == scope || self.work.is_some() || self.panel.is_some() || self.directory.is_none()
        {
            return;
        }
        self.search_delay = None;
        self.scope = scope;
        let keyword = self.input.read(cx).value().trim().to_owned();
        if !keyword.is_empty() || !self.keyword.is_empty() {
            self.keyword = keyword;
            self.batch_selection = None;
            self.first(cx);
        } else {
            cx.notify();
        }
    }

    fn folder_id(&self) -> Option<NonZeroU64> {
        match self.location {
            Location::Detail { id: SubscriptionId::Folder(id), .. } => Some(id),
            _ => None,
        }
    }

    fn owned_folder(&self) -> Option<&Folder> {
        if self.searching_all() {
            return None;
        }
        let uid = self.uid?;
        self.details.info.as_ref().filter(|info| info.owner == Some(uid))
    }

    fn can_select_resources(&self) -> bool {
        !self.searching_all()
            && self.folder_id().is_some()
            && self.uid.is_some()
            && self.details.info.as_ref().is_some_and(|info| info.owner.is_some())
    }

    fn finish_batch(&mut self, cx: &mut Context<Self>) {
        self.batch_selection = None;
        cx.notify();
    }

    fn source(&self) -> Option<Source> {
        source(&self.location, &self.folders, self.scope, &self.keyword, self.order)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.load_with_folders(LoadMode::Open, cx);
    }

    fn load_with_folders(&mut self, mode: LoadMode, cx: &mut Context<Self>) {
        self.page_refresh = None;
        self.scroll.set_offset(Default::default());
        let api = ui_core::services::application(cx);
        if let Some(directory) = &mut self.directory {
            directory.loaded = None;
            if self.content_revision != api.favorites_revision() || mode == LoadMode::Refresh {
                directory.recent.clear();
            }
        }
        self.content_revision = api.favorites_revision();
        let snapshot_revision = api.snapshots().revision();
        let identity = match VideoIdentity::selected(&api) {
            Ok(identity) => identity,
            Err(error) => {
                self.uid = None;
                self.folders.clear();
                self.details = CollectionDetails::default();
                self.data = Read::Failed(error);
                cx.notify();
                return;
            }
        };
        let uid = identity.as_ref().map(VideoIdentity::mid);
        if self.uid != uid {
            self.folders.clear();
            self.details = CollectionDetails::default();
            self.uid = uid;
        }
        match identity.map(Arc::new) {
            Some(identity) if self.directory.is_some() => {
                let initial = self.directory.as_ref().is_some_and(|directory| !directory.started);
                if initial || mode == LoadMode::Refresh {
                    self.load_subscriptions(true, cx);
                }
                if initial || mode == LoadMode::Refresh || self.folders.is_empty() {
                    self.load_directory(mode, api, identity, snapshot_revision, cx);
                } else {
                    self.load_page(mode, api, Some(identity), cx);
                }
            }
            identity => self.load_page(mode, api, identity, cx),
        }
    }

    fn load_directory(
        &mut self,
        mode: LoadMode,
        api: Application,
        identity: Arc<VideoIdentity>,
        snapshot_revision: u64,
        cx: &mut Context<Self>,
    ) {
        self.folder_refresh = None;
        let uid = identity.mid();
        let snapshot = snapshots::favorite_folders(uid);
        let store = api.snapshots();
        let (cached, fetch) = mode.plan(|| snapshot.read(store));
        let independent = self.tab != FavoritesTab::Videos
            || (!self.searching_all()
                && matches!(self.location, Location::Detail { origin: DetailOrigin::Subscription, .. }));
        let silent = (cached.is_some() || independent) && fetch;
        let initial = fetch
            .then(|| match mode {
                LoadMode::Open => cached.clone(),
                LoadMode::Refresh => snapshot.read(store).into_value(),
            })
            .flatten();
        if let Some(folders) = cached {
            self.install_folders(folders);
        }
        if !fetch {
            self.load_page(mode, api, Some(identity), cx);
            return;
        }
        if silent {
            self.load_page(mode, api.clone(), Some(identity.clone()), cx);
        }

        let revision = self.revision;
        let cookie = identity.account().cookie.clone();
        let request = api.clone();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    request.favorites().owned_favorite_folders(uid, &cookie)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                if revision != AccountChanges::revision(cx, Purpose::Main) {
                    view.refresh_account(cx);
                    return;
                }
                view.folder_refresh = None;
                match result {
                    Ok(folders) => {
                        let store = api.snapshots();
                        let folders = match snapshot.read(store).into_value() {
                            Some(latest) if initial.as_ref() != Some(&latest) => latest,
                            _ => {
                                snapshot.write_at(store, snapshot_revision, &folders);
                                folders
                            }
                        };
                        let source = view.source();
                        let changed = view.folders != folders;
                        view.install_folders(folders);
                        if !silent || view.source() != source {
                            view.load_page(mode, api, Some(identity), cx);
                        } else if changed {
                            cx.notify();
                        }
                    }
                    Err(error) if !silent => {
                        view.data = Read::Failed(error);
                        cx.notify();
                    }
                    Err(_) => {
                        cx.emit(FavoritesEvent::RefreshFailed("未能更新收藏夹目录"));
                    }
                }
            });
        });
        if silent {
            self.folder_refresh = Some(task);
        } else {
            self.data = Read::Loading { _task: task };
            cx.notify();
        }
    }

    fn load_page(
        &mut self,
        mode: LoadMode,
        api: Application,
        identity: Option<Arc<VideoIdentity>>,
        cx: &mut Context<Self>,
    ) {
        self.page_refresh = None;
        let location = self.location.clone();
        let category = self.tab.category(self.follow, self.notes);
        let source = self.source();
        let directory = self.directory.is_some();
        let all = self.searching_all();
        let known_subscription = mode == LoadMode::Open && self.directory.as_ref().is_some_and(|directory| {
            matches!(location, Location::Detail { id, origin: DetailOrigin::Subscription, .. } if directory.subscriptions.iter().any(|entry| entry.id == id))
        });
        if directory && category.is_none() && identity.is_some() && source.is_none() {
            self.data = Read::Ready(Page::Resources(Resources::default()));
            cx.notify();
            return;
        }
        let revision = self.revision;
        let reverse = self.reversed();
        if directory
            && !reverse
            && category.is_none()
            && let Location::Detail { origin: DetailOrigin::Folder, .. } = location
            && let Some(Source::Favorites(FavoriteScope::Folder(id), keyword, FavoriteOrder::Added)) =
                &source
            && keyword.is_empty()
            && let Some(identity) = &identity
        {
            self.load_folder_head(*id, identity.clone(), mode, false, cx);
            return;
        }
        let fetch_folders = !directory
            && self.folder_id().is_some()
            && (self.folders.is_empty() || mode == LoadMode::Refresh);
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    let account = identity.as_deref().map(VideoIdentity::account);
                    let cookie = account.as_ref().map(|account| account.cookie);
                    let mut folders = None;
                    let mut details = CollectionDetails::default();
                    let loaded = match (&location, account.as_ref(), category) {
                        (_, None, _) if directory || !location.public() => Page::Guest,
                        (Location::Favorites, Some(account), Some(category)) => {
                            Page::category(&api, account, category, NonZeroU64::MIN)?
                        }
                        _ => {
                            let mut resources = Resources::default();
                            if let Some(source) = source {
                                let (batch, info) = source.resources(&api, None, reverse, cookie)?;
                                resources = batch;
                                let subscribed = match (&location, account.as_ref()) {
                                    _ if all => None,
                                    _ if known_subscription => Some(true),
                                    (Location::Detail { origin: DetailOrigin::Folder, .. }, _)
                                        if directory =>
                                    {
                                        None
                                    }
                                    (Location::Detail { id, .. }, Some(account))
                                        if info.as_ref().and_then(|info| info.owner)
                                            != Some(account.mid) =>
                                    {
                                        match (id, info.as_ref().and_then(|info| info.subscribed)) {
                                            (SubscriptionId::Folder(_), Some(state)) => Some(state),
                                            _ => Some(
                                                api.favorites()
                                                    .is_favorite_subscription(account, *id)?,
                                            ),
                                        }
                                    }
                                    (Location::Detail { .. }, None) => Some(false),
                                    _ => None,
                                };
                                if !all {
                                    details = CollectionDetails { info, subscribed };
                                }
                            }
                            if fetch_folders && let Some(account) = &account {
                                folders =
                                    Some(api.favorites().favorite_folders(account.mid, account.cookie)?);
                            }
                            Page::Resources(resources)
                        }
                    };
                    Ok((folders, details, loaded))
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                if revision != AccountChanges::revision(cx, Purpose::Main) {
                    view.refresh_account(cx);
                    return;
                }
                view.data = result
                    .map(|(folders, details, data)| {
                        if let Some(folders) = folders {
                            view.folders = folders;
                        }
                        view.details = details;
                        data
                    })
                    .into();
                cx.notify();
            });
        });
        self.data = Read::Loading { _task: task };
        cx.notify();
    }

    fn run<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: impl FnOnce(&Application, Option<&VideoAccount<'_>>) -> Result<T, RequestError>
        + Send
        + 'static,
        finish: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.busy() || self.refresh_account(cx) {
            return;
        }
        let api = ui_core::services::application(cx);
        let uid = self.uid;
        let revision = self.revision;
        self.work = Some(cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let identity = VideoIdentity::selected(&api)?;
                    if identity.as_ref().map(VideoIdentity::mid) != uid {
                        return Err(RequestError::Retryable("主账号已切换，请重新操作。".into()));
                    }
                    request(&api, identity.as_ref().map(VideoIdentity::account).as_ref())
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                if revision != AccountChanges::revision(cx, Purpose::Main) {
                    view.refresh_account(cx);
                    return;
                }
                view.work = None;
                match result {
                    Ok(value) => finish(view, value, window, cx),
                    Err(error) => window.push_notification(error.to_string(), cx),
                }
                if view.search_delay.is_some() {
                    view.search(cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn change(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        receipt: String,
        request: impl FnOnce(&Application, &VideoAccount<'_>) -> Result<(), RequestError> + Send + 'static,
    ) {
        if self.uid.is_none() {
            cx.emit(FavoritesEvent::SignIn);
            return;
        }
        let tab = self.tab;
        self.run(
            window,
            cx,
            move |api, account| {
                let account =
                    account.ok_or_else(|| RequestError::Unavailable("请先登录主账号。".into()))?;
                request(api, account)
            },
            move |view, (), window, cx| {
                window.push_notification(receipt, cx);
                if view.tab == tab {
                    view.panel = None;
                    view.first_with_folders(LoadMode::Refresh, cx);
                }
            },
        );
    }

    fn change_directory(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: impl FnOnce(&Application, &VideoAccount<'_>) -> Result<FolderChange, RequestError>
        + Send
        + 'static,
        finish: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let Some(uid) = self.uid else {
            cx.emit(FavoritesEvent::SignIn);
            return;
        };
        if self.busy() || self.refresh_account(cx) {
            return;
        }
        self.folder_refresh = None;
        let revision = ui_core::services::application(cx).snapshots().revision();
        let persist = cx.try_global::<Incognito>().is_none_or(|mode| !mode.is_enabled());
        self.run(
            window,
            cx,
            move |api, account| {
                let account =
                    account.ok_or_else(|| RequestError::Unavailable("请先登录主账号。".into()))?;
                let change = request(api, account)?;
                let store = api.snapshots();
                let fallback = if persist
                    && store.revision() == revision
                    && snapshots::favorite_folders(uid).read(store).into_value().is_none()
                {
                    api.favorites().owned_favorite_folders(uid, account.cookie).ok()
                } else {
                    None
                };
                Ok((change, fallback))
            },
            move |view, (change, fallback), window, cx| {
                if persist {
                    write_folder_change(
                        ui_core::services::application(cx).snapshots(),
                        uid,
                        revision,
                        &change,
                        fallback,
                    );
                }
                let receipt = match &change {
                    FolderChange::Save(_) => "已保存收藏夹",
                    FolderChange::Delete(_) => "已删除收藏夹",
                    FolderChange::Sort(_) => "已保存收藏夹排序",
                };
                window.push_notification(receipt, cx);
                change.apply(&mut view.folders);
                if view.directory.is_some() {
                    view.select_default_folder();
                }
                finish(view, window, cx);
            },
        );
    }

    fn set_pgc_follow(
        &mut self,
        season: NonZeroU64,
        previous: FollowStatus,
        next: FollowStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.uid.is_none() {
            cx.emit(FavoritesEvent::SignIn);
            return;
        }
        let tab = self.tab;
        let kind = match tab {
            FavoritesTab::Anime => Some(BrowseKind::Anime),
            FavoritesTab::Films => Some(BrowseKind::Film),
            _ => None,
        };
        let revision = ui_core::services::application(cx).snapshots().revision();
        self.run(
            window,
            cx,
            move |api, account| {
                let account =
                    account.ok_or_else(|| RequestError::Unavailable("请先登录主账号。".into()))?;
                api.seasons().set_season_follow(season, previous, next, account)?;
                Ok(FollowChange::new(account.mid, season, next, kind))
            },
            move |view, change, window, cx| {
                window.push_notification(
                    if next == FollowStatus::Unfollowed {
                        "已取消追更"
                    } else {
                        "已更新追更状态"
                    },
                    cx,
                );
                publish_follow_change(cx, change, revision);
                if view.tab == tab {
                    view.panel = None;
                    view.first(cx);
                }
            },
        );
    }

    fn play_list(&mut self, action: ListAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source() else {
            return;
        };
        let tab = self.tab;
        let reverse = self.reversed();
        self.run(
            window,
            cx,
            move |api, account| {
                let mut episodes: Vec<_> = source
                    .all(api, account.map(|account| account.cookie), None)?
                    .into_iter()
                    .filter_map(FavoriteResource::episode)
                    .collect();
                if reverse {
                    episodes.reverse();
                }
                Ok(episodes)
            },
            move |view, episodes, window, cx| {
                if view.tab != tab {
                    return;
                }
                match ui_core::playback::ListPlayback::new(episodes, action, cx) {
                    Some(playback) => cx.emit(FavoritesEvent::Playlist(playback)),
                    None => window.push_notification("暂无可连续播放的视频。", cx),
                }
            },
        );
    }

    fn set_resource_selection(&mut self, id: ResourceId, checked: bool, cx: &mut Context<Self>) {
        let (Some(selection), Read::Ready(Page::Resources(resources))) =
            (&mut self.batch_selection, &self.data)
        else {
            return;
        };
        if checked {
            if let Some(&index) = resources.positions.get(&id) {
                selection.insert(id, index);
            }
        } else {
            selection.remove(&id);
        }
        cx.notify();
    }

    fn selected_resources(&self) -> Vec<ResourceId> {
        let mut selected = self.batch_selection.iter().flatten().collect::<Vec<_>>();
        selected.sort_by_key(|(_, position)| **position);
        selected.into_iter().map(|(id, _)| *id).collect()
    }

    fn confirm_removal(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
        title: impl Into<gpui_kit::SharedString>,
        detail: Option<&'static str>,
        label: &'static str,
        submit: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.busy() {
            return;
        }
        let revision = self.revision;
        let folder = self.folder_id();
        let tab = self.tab;
        let notes = self.notes;
        let answer =
            ui::confirm(window, cx, title, detail.map(Into::into), ConfirmAction::Danger(label));
        cx.spawn_in(window, async move |view, cx| {
            if answer.recv().await != Ok(true) {
                return;
            }
            let _ = view.update_in(cx, |view, window, cx| {
                if view.revision == revision
                    && revision == AccountChanges::revision(cx, Purpose::Main)
                    && view.folder_id() == folder
                    && view.tab == tab
                    && view.notes == notes
                {
                    submit(view, window, cx);
                }
            });
        })
        .detach();
    }

    fn confirm_resource_removal(
        &self,
        folder: NonZeroU64,
        resources: Vec<ResourceId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = resources.len();
        if count == 0 || self.folder_id() != Some(folder) || self.owned_folder().is_none() {
            return;
        }
        self.confirm_removal(
            window,
            cx,
            format!("从收藏夹移除 {count} 项内容？"),
            Some("其他收藏夹中的收藏会保留。"),
            "移除",
            move |view, window, cx| {
                view.change(window, cx, format!("已移除 {count} 项收藏"), move |api, account| {
                    api.favorites()
                        .set_favorite_resources(account, &resources, &[], &[folder])?;
                    api.invalidate_folders(account.mid, &[folder]);
                    Ok(())
                });
            },
        );
    }

    fn toggle_note(&mut self, id: NonZeroU64, cx: &mut Context<Self>) {
        if !self.selected_notes.remove(&id) {
            self.selected_notes.insert(id);
        }
        cx.notify();
    }

    fn confirm_note_deletion(
        &self,
        kind: NoteKind,
        ids: Vec<NonZeroU64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let count = ids.len();
        if count == 0 {
            return;
        }
        self.confirm_removal(
            window,
            cx,
            format!("删除 {count} 条笔记？"),
            Some("此操作无法撤销。"),
            "删除",
            move |view, window, cx| {
                view.change(window, cx, format!("已删除 {count} 条笔记"), move |api, account| {
                    api.favorite_categories().delete_notes(account, kind, &ids)
                });
            },
        );
    }

    fn transfer(
        &mut self,
        from: NonZeroU64,
        target: &Folder,
        operation: Transfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let resources = self.selected_resources();
        if resources.is_empty() || from == target.id {
            return;
        }
        let action = match operation {
            Transfer::Copy => "复制",
            Transfer::Move => "移动",
        };
        let receipt = format!("已{action} {} 项到「{}」", resources.len(), target.title);
        let to = target.id;
        self.change(window, cx, receipt, move |api, account| {
            api.favorites()
                .transfer_favorite_resources(account, operation, from, to, &resources)?;
            api.invalidate_folders(account.mid, &[from, to]);
            Ok(())
        });
    }

    fn edit_folder(&mut self, folder: Option<Folder>, window: &mut Window, cx: &mut Context<Self>) {
        let title = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("收藏夹名称");
            if let Some(folder) = &folder {
                input.set_value(folder.title.clone(), window, cx);
            }
            input
        });
        let intro = cx.new(|cx| {
            let mut input = TextareaState::new(window, cx).placeholder("简介");
            if let Some(folder) = &folder {
                input.set_value(folder.intro.clone(), window, cx);
            }
            input
        });
        let public = folder.as_ref().is_none_or(Folder::is_public);
        let cover = folder.as_ref().and_then(|folder| folder.cover.clone());
        self.panel = Some(Panel::Editor(Editor {
            folder,
            title,
            intro,
            public,
            cover,
            local_cover: None,
        }));
        cx.notify();
    }

    fn choose_cover(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择收藏夹封面".into()),
        });
        self.work = Some(cx.spawn_in(window, async move |view, cx| {
            let result = prompt.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.work = None;
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(Panel::Editor(editor)) = &mut view.panel {
                            editor.local_cover = paths.into_iter().next();
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => window.push_notification("无法打开文件选择器。", cx),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn save_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Panel::Editor(editor)) = &self.panel else {
            return;
        };
        let folder = editor.folder.clone();
        let local = editor.local_cover.clone();
        let mut draft = FolderDraft {
            title: editor.title.read(cx).value().trim().into(),
            intro: editor.intro.read(cx).value().trim().into(),
            public: editor.public,
            cover: editor.cover.clone(),
        };
        if draft.title.is_empty()
            || draft.title.chars().count() > 20
            || draft.intro.chars().count() > 200
        {
            window.push_notification("名称须为 1–20 个字符，简介最多 200 个字符。", cx);
            return;
        }
        self.change_directory(
            window,
            cx,
            move |api, account| {
                if let Some(path) = local {
                    draft.cover = Some(api.favorites().upload_favorite_cover(account, &path)?);
                }
                api.favorites()
                    .save_favorite_folder(account, folder.as_ref(), draft)
                    .map(FolderChange::Save)
            },
            |view, _, cx| {
                view.panel = None;
                view.first(cx);
            },
        );
    }

    fn start_resource_order(&mut self, folder: NonZeroU64, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tab;
        let source =
            Source::Favorites(FavoriteScope::Folder(folder), String::new(), FavoriteOrder::Added);
        self.run(
            window,
            cx,
            move |api, account| {
                source.all(api, account.map(|account| account.cookie), Some(MANUAL_SORT_LIMIT))
            },
            move |view, items, window, cx| {
                if view.tab != tab {
                    return;
                }
                let order = OrderList::new(
                    items
                        .into_iter()
                        .filter_map(|item| item.id.map(|id| (id, item)))
                        .collect(),
                );
                if order.items.len() < 2 {
                    window.push_notification("至少需要两项可排序内容。", cx);
                    return;
                }
                view.panel = Some(Panel::ResourceOrder { folder, order });
                view.scroll.set_offset(Default::default());
                cx.notify();
            },
        );
    }

    fn save_resource_order(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Panel::ResourceOrder { folder, order }) = &self.panel else {
            return;
        };
        let folder = *folder;
        let desired: Vec<_> = order.items.iter().map(|(id, _)| *id).collect();
        self.change(window, cx, "已保存收藏内容排序".into(), move |api, account| {
            api.favorites().sort_favorite_resources(account, folder, &desired)?;
            api.invalidate_folders(account.mid, &[folder]);
            Ok(())
        });
    }

    fn save_folder_order(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Panel::FolderOrder(order)) = &self.panel else {
            return;
        };
        let ids: Vec<_> = order.items.iter().map(|folder| folder.id).collect();
        self.change_directory(
            window,
            cx,
            move |api, account| {
                api.favorites().sort_favorite_folders(account, &ids)?;
                Ok(FolderChange::Sort(ids))
            },
            |view, _, cx| {
                view.panel = None;
                view.first(cx);
            },
        );
    }

    fn confirm_folder_deletion(&self, id: NonZeroU64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self
            .owned_folder()
            .filter(|folder| self.folder_id() == Some(id) && folder.id == id && !folder.is_default())
        else {
            return;
        };
        self.confirm_removal(
            window,
            cx,
            format!("删除收藏夹「{}」？", folder.title),
            Some("此操作无法撤销。"),
            "删除",
            move |view, window, cx| {
                view.change_directory(
                    window,
                    cx,
                    move |api, account| {
                        api.favorites().delete_favorite_folder(account, id)?;
                        api.invalidate_folders(account.mid, &[id]);
                        Ok(FolderChange::Delete(id))
                    },
                    |view, _, cx| {
                        view.panel = None;
                        if view.directory.is_some() {
                            view.reset_location(Location::Favorites, FavoritesTab::Videos);
                            view.select_default_folder();
                            view.first(cx);
                        } else {
                            cx.emit(FavoritesEvent::CloseFolder);
                        }
                    },
                );
            },
        );
    }

    fn confirm_cleanup(&self, folder: NonZeroU64, window: &mut Window, cx: &mut Context<Self>) {
        if self.folder_id() != Some(folder) || self.owned_folder().is_none() {
            return;
        }
        self.confirm_removal(
            window,
            cx,
            "清除当前收藏夹中的所有失效内容？",
            None,
            "清除",
            move |view, window, cx| {
                view.change(
                    window,
                    cx,
                    "已清除收藏夹中的失效内容".into(),
                    move |api, account| {
                        api.favorites().clean_favorite_folder(account, folder)?;
                        api.invalidate_folders(account.mid, &[folder]);
                        Ok(())
                    },
                );
            },
        );
    }
}

fn source(
    location: &Location,
    folders: &[Folder],
    scope: SearchScope,
    keyword: &str,
    order: FavoriteOrder,
) -> Option<Source> {
    if scope == SearchScope::All && !keyword.is_empty() {
        let default = directory::default_folder(folders)?;
        return Some(Source::Favorites(FavoriteScope::All(default.id), keyword.into(), order));
    }
    match location {
        Location::Detail { id: SubscriptionId::Folder(id), .. } => {
            Some(Source::Favorites(FavoriteScope::Folder(*id), keyword.into(), order))
        }
        Location::Detail {
            id: SubscriptionId::Season(id),
            origin: DetailOrigin::Member(owner),
            ..
        } => Some(Source::MemberSeason { owner: *owner, id: *id }),
        Location::Detail { id: SubscriptionId::Season(id), .. } => {
            Some(Source::SubscribedSeason(*id, keyword.to_lowercase()))
        }
        Location::Favorites => None,
    }
}

#[cfg(test)]
mod tests {
    use ui_core::snapshot::fixtures::Snapshots;

    use super::*;

    fn folder(owner: NonZeroU64, id: u64, title: &str) -> Folder {
        Folder {
            id: NonZeroU64::new(id).unwrap(),
            owner: Some(owner),
            title: title.into(),
            intro: "intro".into(),
            cover: Some("https://i0.hdslb.com/folder.jpg".into()),
            media_count: 4,
            contains_video: false,
            subscribed: None,
            default_folder: id == 1,
            public: false,
        }
    }

    #[test]
    fn directory_prefers_default_and_keeps_folder_and_season_sources_distinct() {
        let uid = NonZeroU64::MIN;
        let folders = [folder(uid, 9, "custom"), folder(uid, 1, "default")];
        assert_eq!(directory::default_folder(&folders), Some(&folders[1]));
        assert_eq!(directory::default_folder(&folders[..1]), Some(&folders[0]));
        assert!(directory::default_folder(&[]).is_none());
        let subscription = |id| Location::Detail {
            id,
            title: String::new(),
            origin: DetailOrigin::Subscription,
        };
        let resource = |id| {
            source(
                &subscription(id),
                &folders,
                SearchScope::Current,
                "query",
                FavoriteOrder::Added,
            )
        };
        let second = subscription(SubscriptionId::Folder(folders[0].id));
        assert!(
            matches!(source(&second, &folders, SearchScope::All, "rust", FavoriteOrder::Views),
            Some(Source::Favorites(FavoriteScope::All(id), keyword, FavoriteOrder::Views))
            if id == uid && keyword == "rust")
        );
        assert!(
            matches!(source(&second, &folders, SearchScope::All, "", FavoriteOrder::Added),
            Some(Source::Favorites(FavoriteScope::Folder(id), keyword, _))
            if id == folders[0].id && keyword.is_empty())
        );
        assert!(
            matches!(resource(SubscriptionId::Folder(uid)), Some(Source::Favorites(FavoriteScope::Folder(id), term, _)) if id == uid && term == "query")
        );
        assert!(
            matches!(resource(SubscriptionId::Season(uid)), Some(Source::SubscribedSeason(id, term)) if id == uid && term == "query")
        );
    }

    #[test]
    fn stale_directory_can_start_search_without_waiting_for_refresh() {
        let uid = NonZeroU64::MIN;
        let store = Snapshots::stale();
        let snapshot = snapshots::favorite_folders(uid);
        let folders = vec![folder(uid, 9, "later"), folder(uid, 1, "default")];
        snapshot.write(&store, &folders);
        let (cached, fetch) = LoadMode::Open.plan(|| snapshot.read(&store));
        assert!(fetch);
        assert_eq!(cached.as_ref(), Some(&folders));
        assert!(
            matches!(source(&Location::Favorites, &cached.unwrap(), SearchScope::All, "query", FavoriteOrder::Added),
            Some(Source::Favorites(FavoriteScope::All(id), keyword, _)) if id == NonZeroU64::MIN && keyword == "query")
        );
    }

    #[test]
    fn folder_changes_write_through_without_touching_another_accounts_directory() {
        let store = Snapshots::default();
        let uid = NonZeroU64::MIN;
        let other = NonZeroU64::new(2).unwrap();
        let snapshot = snapshots::favorite_folders(uid);
        let other_snapshot = snapshots::favorite_folders(other);
        let default = folder(uid, 1, "default");
        let created = folder(uid, 3, "created");
        let other_folders = vec![folder(other, 3, "private")];
        other_snapshot.write(&store, &other_folders);

        write_folder_change(
            &store,
            uid,
            0,
            &FolderChange::Save(created.clone()),
            Some(vec![default.clone(), created.clone()]),
        );
        assert_eq!(
            snapshot.read(&store).into_value(),
            Some(vec![default.clone(), created.clone()])
        );

        let renamed = Folder {
            title: "renamed".into(),
            public: true,
            ..created.clone()
        };
        write_folder_change(
            &store,
            uid,
            0,
            &FolderChange::Save(Folder { media_count: 999, ..renamed.clone() }),
            None,
        );
        assert_eq!(snapshot.read(&store).into_value(), Some(vec![default.clone(), renamed]));

        let delete = FolderChange::Delete(created.id);
        write_folder_change(&store, uid, 1, &delete, None);
        assert_eq!(snapshot.read(&store).into_value().unwrap().len(), 2);
        write_folder_change(&store, uid, 0, &delete, None);
        assert_eq!(snapshot.read(&store).into_value(), Some(vec![default]));
        assert_eq!(other_snapshot.read(&store).into_value(), Some(other_folders));
    }
}
