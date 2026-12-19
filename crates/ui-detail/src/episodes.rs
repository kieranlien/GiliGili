use ui_core::network::{Priority, ReadExecutor};
use app_core::list::{EpisodeHistory, EpisodeWatchStatus, ListAction, PlaylistStart};
use media_core::playlist::{EndBehavior, Order, Playlist};
use std::{
    cell::Cell,
    collections::HashSet,
    num::{NonZeroU32, NonZeroU64},
    time::{Duration, Instant},
};

use gpui_kit::{
    Anchor, Context, Div, ElementId, FontWeight, Global, ScrollHandle, ScrollStrategy, Stateful, Task,
    Window,
    component::{
        Disableable, Icon,
        button::{Button, ButtonVariants},
        Sizable,
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb, uniform_list,
};

use app_core::{
    Episode, VideoCard, VideoDetail,
    accounts::Identity,
    links::{Bvid, VideoId, VideoLink},
    pgc::SeasonKind,
};

use ui_core::snapshot::Load;
use ui_core::watch_sync;

use ui_core::services::LocalHistory;
use ui_core::incognito::Incognito;
use ui_core::preferences::media::MediaChange;
use ui_core::shortcuts::{SidebarCommand, SidebarSection};
use ui_kit::ui::theme::Palette;
use ui_kit::ui::{
    self,
    player::{SIDEBAR_COLUMN_GAP, SIDEBAR_ROW_HEIGHT, sidebar_tool_button},
    scroll_latch::ScrollFrame,
    split::vertical_split_handle,
};
use media_core::playback::Phase;

use super::{
    DetailView, MediaCommand, OpenRelated, Playback, PlaybackKind, PlaybackMode, RelatedAction,
    SeasonEvent, detail_preview,
    startup::{NextEpisode, EpisodeMedia},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowStyle {
    Text,
    PlayerText,
    Thumbnail,
}

impl RowStyle {
    fn height(self) -> f32 {
        match self {
            Self::Text => SIDEBAR_ROW_HEIGHT,
            Self::PlayerText => 40.,
            Self::Thumbnail => 48.,
        }
    }

    fn list_height(self, rows: usize) -> f32 {
        rows as f32 * self.height()
            + rows.saturating_sub(1) as f32 * EPISODE_ROW_GAP
            + EPISODE_LIST_END_INSET
    }
}

const MIN_SIDEBAR_LIST_HEIGHT: f32 = 96.;
const EPISODE_ROW_GAP: f32 = 2.;
const EPISODE_LIST_END_INSET: f32 = 4.;
const SEASON_VISIBLE_ROWS: usize = 5;

fn episode_toolbar(count: String, title: Option<&str>, actions: Div, palette: Palette) -> Div {
    div()
        .flex_none()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .pl_2()
        .text_xs()
        .text_color(rgb(palette.muted))
        .child(
            div()
                .flex_none()
                .whitespace_nowrap()
                .font_features(ui::tabular_numbers())
                .child(count),
        )
        .children(title.map(|title| div().flex_1().min_w_0().truncate().child(title.to_owned())))
        .child(actions.flex_none().flex().items_center().gap(px(2.)).ml_auto())
}

#[derive(Clone, Copy, PartialEq)]
struct SidebarListHeight(Option<f32>);

impl Global for SidebarListHeight {}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum EpisodeList {
    Parts,
    Collection,
    Playlist,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SidebarTab {
    Episodes(EpisodeList),
    Season,
    Recommendations,
    Danmaku,
}

impl SidebarTab {
    pub(super) fn scroll_id(self) -> ElementId {
        match self {
            Self::Episodes(EpisodeList::Parts) => "episode-parts",
            Self::Episodes(EpisodeList::Collection) => "episode-collection",
            Self::Episodes(EpisodeList::Playlist) => "episode-playlist",
            Self::Season => "season-episodes",
            Self::Recommendations => "recommendations",
            Self::Danmaku => "danmaku-list",
        }
        .into()
    }
}

struct SidebarTabs {
    items: Vec<(SidebarTab, String)>,
    selected: Option<SidebarTab>,
    collapsible: bool,
}

impl SidebarTabs {
    fn new(
        mut items: Vec<(SidebarTab, String)>,
        requested: Option<SidebarTab>,
        preferred: Option<SidebarTab>,
        in_column: bool,
        recommendations: bool,
    ) -> Self {
        if in_column && recommendations && items.iter().all(|(tab, _)| *tab == SidebarTab::Danmaku) {
            items.insert(0, (SidebarTab::Recommendations, "推荐".into()));
        }
        let available = |tab| items.iter().any(|(candidate, _)| *candidate == tab);
        let collapsible = !in_column && matches!(items.as_slice(), [(SidebarTab::Danmaku, _)]);
        let selected = requested
            .filter(|&tab| available(tab))
            .or_else(|| preferred.filter(|&tab| available(tab)))
            .or_else(|| items.first().filter(|_| !collapsible).map(|(tab, _)| *tab));
        Self { items, selected, collapsible }
    }

    fn selection_after_click(&self, tab: SidebarTab) -> Option<SidebarTab> {
        (!self.collapsible || self.selected != Some(tab)).then_some(tab)
    }
}

#[derive(Clone, Copy)]
pub(super) enum EpisodeListLayout<'a> {
    Bounded {
        height: f32,
        frame: &'a ScrollFrame<ElementId>,
        tab: SidebarTab,
    },
    PlayerSidebar,
    Popover(&'a gpui_kit::UniformListScrollHandle),
}

impl EpisodeListLayout<'_> {
    pub(super) fn palette(self, page: Palette) -> Palette {
        match self {
            Self::PlayerSidebar | Self::Popover(_) => page.player(),
            _ => page,
        }
    }

    pub(super) fn in_player_sidebar(self) -> bool {
        matches!(self, Self::PlayerSidebar | Self::Popover(_))
    }

    pub(super) fn rows(
        self,
        rows: gpui_kit::UniformList,
        scroll: &gpui_kit::UniformListScrollHandle,
        content_height: f32,
    ) -> gpui_kit::AnyElement {
        let scroll = match self {
            Self::Popover(handle) => handle,
            _ => scroll,
        };
        let rows = rows.w_full().track_scroll(scroll);
        match self {
            Self::Bounded { height, frame, tab } => frame
                .chain_vertical_scroll(
                    tab.scroll_id(),
                    &scroll.0.borrow().base_handle,
                    rows.h(px(content_height.min(height))),
                )
                .into_any_element(),
            Self::PlayerSidebar | Self::Popover(_) => rows
                .min_h_0()
                .flex_1()
                .on_scroll(ui::stop_vertical_scroll_propagation)
                .into_any_element(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum SidebarRow {
    Episode(EpisodeList, usize),
    Season { section: usize, index: usize },
    Related(Bvid),
}

struct SidebarRows {
    items: Vec<SidebarRow>,
    current: usize,
    preferred_playback: Option<usize>,
}

impl SidebarRows {
    fn new(
        mut items: Vec<SidebarRow>,
        related: impl Iterator<Item = Bvid>,
        in_column: bool,
        preferred: Option<&SidebarRow>,
        cursor: Option<&SidebarRow>,
    ) -> Self {
        if in_column {
            items.extend(related.map(SidebarRow::Related));
        }
        let position = |target: &SidebarRow| items.iter().position(|row| row == target);
        let preferred_playback = preferred.and_then(position);
        let current = cursor.and_then(position).or(preferred_playback).unwrap_or(0);
        Self { items, current, preferred_playback }
    }

    fn jump_target(self, section: SidebarSection) -> Option<SidebarRow> {
        let first_recommendation = self
            .items
            .iter()
            .position(|row| matches!(row, SidebarRow::Related(_)))?;
        if first_recommendation == 0 {
            return None;
        }
        let index = match section {
            SidebarSection::Playlist if self.current >= first_recommendation => {
                self.preferred_playback.unwrap_or(0)
            }
            SidebarSection::Recommendations if self.current < first_recommendation => {
                first_recommendation
            }
            _ => self.current,
        };
        self.items.into_iter().nth(index)
    }
}

impl EpisodeList {
    fn id(self) -> &'static str {
        match self {
            Self::Parts => "video-parts",
            Self::Collection => "video-collection",
            Self::Playlist => "video-playlist",
        }
    }
}

struct CollectionQueue {
    has_covers: bool,
    title: String,
    list: Playlist<Episode>,
    id: Option<NonZeroU64>,
    owner: Option<NonZeroU64>,
    history: EpisodeHistory,
    reveal: Cell<Option<CollectionReveal>>,
    follow_cloud: Cell<bool>,
    cloud_scope: Option<watch_sync::Scope>,
    cloud_loaded_at: Option<Instant>,
}

#[derive(Clone, Copy)]
enum CollectionReveal {
    History,
    Current,
}

impl CollectionQueue {
    fn reveal_index(&self, reveal: CollectionReveal) -> usize {
        match reveal {
            CollectionReveal::History => self.history.latest().unwrap_or(self.list.current_index()),
            CollectionReveal::Current => self.list.current_index(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum QueueSource {
    Online(EpisodeList),
    Offline,
}

#[derive(Clone, Copy)]
pub(super) struct QueueRows {
    source: QueueSource,
    len: usize,
    current: Option<usize>,
    order: Order,
}

impl QueueRows {
    fn online(source: EpisodeList, list: &Playlist<Episode>, current: bool) -> Self {
        Self {
            source: QueueSource::Online(source),
            len: list.entries().len(),
            current: current.then_some(list.current_index()),
            order: list.order(),
        }
    }

    pub(super) fn offline(cached: &super::offline::CachedPlayback) -> Self {
        Self {
            source: QueueSource::Offline,
            len: cached.completed.len(),
            current: Some(cached.playlist.current_index()),
            order: cached.playlist.order(),
        }
    }

    fn row(self, view: &DetailView, position: usize) -> Option<(usize, EpisodeRow)> {
        match self.source {
            QueueSource::Online(source) => view.episode_queue.episode_row(source, position),
            QueueSource::Offline => {
                let cached = view.mode.cached()?;
                let index = playback_position(position, self.len, self.order);
                let entry = cached.completed.get(index)?;
                Some((
                    entry.index,
                    EpisodeRow {
                        cover: None,
                        number: format!("{:02}", position + 1),
                        title: entry.title.clone(),
                        duration: entry.duration,
                        watch_label: None,
                    },
                ))
            }
        }
    }

    fn choose(
        self,
        view: &mut DetailView,
        index: usize,
        window: &mut Window,
        cx: &mut Context<DetailView>,
    ) {
        match self.source {
            QueueSource::Online(source) => view.select_episode(source, index, window, cx),
            QueueSource::Offline => view.select_cached(index, window, cx),
        }
    }
}

struct EpisodeRow {
    cover: Option<String>,
    number: String,
    title: String,
    duration: Option<Duration>,
    watch_label: Option<&'static str>,
}

fn has_independent_covers(list: &Playlist<Episode>) -> bool {
    let mut covers = list
        .entries()
        .iter()
        .filter_map(|entry| entry.cover.as_deref())
        .filter(|url| !url.is_empty());
    covers.next().is_some_and(|first| covers.any(|url| url != first))
}

pub(super) struct EpisodeQueue {
    reveal_current: Cell<bool>,
    playlist_has_covers: bool,
    parts: Option<Playlist<Episode>>,
    collection: Option<CollectionQueue>,
    playlist: Option<Playlist<Episode>>,
    source: Option<EpisodeList>,
    autoplay: bool,
    restored_order: Option<GeneratedQueueOrder>,
    related_seen: HashSet<Bvid>,
    related_request: Option<Task<()>>,
    related_notice: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct EpisodeQueueVisit {
    playlist: Option<SavedPlaylist>,
    source: Option<EpisodeList>,
    autoplay: bool,
    order: GeneratedQueueOrder,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedPlaylist {
    entries: Vec<Episode>,
    current: usize,
    order: Order,
}

pub(super) struct EpisodeQueueSnapshot {
    pub(super) playlist: Option<Playlist<Episode>>,
    pub(super) related_seen: HashSet<Bvid>,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct GeneratedQueueOrder {
    parts: Order,
    collection: Order,
}

impl EpisodeQueue {
    pub(super) fn visit(&self) -> EpisodeQueueVisit {
        EpisodeQueueVisit {
            playlist: None,
            source: self.source,
            autoplay: self.autoplay,
            order: self.restored_order.unwrap_or_else(|| GeneratedQueueOrder {
                parts: self.parts.as_ref().map_or(Order::Forward, Playlist::order),
                collection: self
                    .collection
                    .as_ref()
                    .map_or(Order::Forward, |collection| collection.list.order()),
            }),
        }
    }

    pub(super) fn save_playlist(&self, visit: &mut EpisodeQueueVisit) {
        if let Some(list) = &self.playlist
            && list.entries().len() <= 500
        {
            visit.playlist = Some(SavedPlaylist {
                entries: list.entries().to_vec(),
                current: list.current_index(),
                order: list.order(),
            });
        }
    }

    pub(super) fn snapshot(&self) -> EpisodeQueueSnapshot {
        EpisodeQueueSnapshot {
            playlist: self.playlist.clone(),
            related_seen: self.related_seen.clone(),
        }
    }

    pub(super) fn restore(visit: &EpisodeQueueVisit, snapshot: Option<&EpisodeQueueSnapshot>) -> Self {
        Self {
            reveal_current: Cell::new(false),
            source: visit.source,
            autoplay: visit.autoplay,
            restored_order: Some(visit.order),
            related_seen: snapshot.map_or_else(HashSet::new, |snapshot| snapshot.related_seen.clone()),
            ..Self::new(
                snapshot.and_then(|snapshot| snapshot.playlist.clone()).or_else(|| {
                    let list = visit.playlist.as_ref()?;
                    Playlist::new(list.entries.clone(), list.current, list.order)
                }),
                false,
            )
        }
    }

    pub(super) fn new(playlist: Option<Playlist<Episode>>, play_now: bool) -> Self {
        let source = (play_now && playlist.is_some()).then_some(EpisodeList::Playlist);
        Self {
            parts: None,
            collection: None,
            reveal_current: Cell::new(true),
            playlist_has_covers: playlist.as_ref().is_some_and(has_independent_covers),
            playlist,
            source,
            autoplay: source.is_some(),
            restored_order: None,
            related_seen: HashSet::new(),
            related_request: None,
            related_notice: None,
        }
    }

    pub(super) fn cancel_related(&mut self) {
        self.related_request.take();
        self.related_notice = None;
    }

    fn has_covers(&self, source: EpisodeList) -> bool {
        match source {
            EpisodeList::Parts => false,
            EpisodeList::Collection => self.collection.as_ref().is_some_and(|list| list.has_covers),
            EpisodeList::Playlist => self.playlist_has_covers,
        }
    }

    fn list(&self, source: EpisodeList) -> Option<&Playlist<Episode>> {
        match source {
            EpisodeList::Parts => self.parts.as_ref(),
            EpisodeList::Collection => self.collection.as_ref().map(|collection| &collection.list),
            EpisodeList::Playlist => self.playlist.as_ref(),
        }
    }

    fn next_row(&self, source: EpisodeList) -> Option<EpisodeRow> {
        let list = self.list(source)?;
        let position = playback_position(list.next_index()?, list.entries().len(), list.order());
        Some(self.episode_row(source, position)?.1)
    }

    fn episode_row(&self, source: EpisodeList, position: usize) -> Option<(usize, EpisodeRow)> {
        let list = self.list(source)?;
        let len = list.entries().len();
        if position >= len {
            return None;
        }
        let index = playback_position(position, len, list.order());
        let episode = &list.entries()[index];
        let number = match source {
            EpisodeList::Parts => {
                let part = episode.link.part.map_or(index + 1, |part| part.get() as usize);
                format!("P{part}")
            }
            _ => format!("{:02}", position + 1),
        };
        let watch_label = self
            .collection
            .as_ref()
            .filter(|_| source == EpisodeList::Collection)
            .and_then(|collection| {
                let history = &collection.history;
                if history.latest() == Some(index) {
                    Some("上次观看")
                } else {
                    history.status(index).map(|status| match status {
                        EpisodeWatchStatus::Watched => "已看",
                        EpisodeWatchStatus::Completed => "已看完",
                    })
                }
            });
        Some((
            index,
            EpisodeRow {
                cover: episode.cover.clone(),
                number,
                title: episode.title.clone(),
                duration: episode.duration,
                watch_label,
            },
        ))
    }

    fn list_mut(&mut self, source: EpisodeList) -> Option<&mut Playlist<Episode>> {
        match source {
            EpisodeList::Parts => self.parts.as_mut(),
            EpisodeList::Collection => self.collection.as_mut().map(|collection| &mut collection.list),
            EpisodeList::Playlist => self.playlist.as_mut(),
        }
    }
}

impl DetailView {
    pub(super) fn selected_part(&self) -> Option<NonZeroU32> {
        if let Load::Ready(video) = &self.detail
            && let Ok(start) = video.start
        {
            return Some(start.part);
        }
        self.mode.video_link().and_then(|link| link.part)
    }

    pub(super) fn update_lists(&mut self, cx: &mut Context<Self>) {
        let number = self.selected_part().unwrap_or(NonZeroU32::MIN);
        let Load::Ready(video) = &mut self.detail else {
            return;
        };
        let detail = &video.detail;
        let queue = &mut self.episode_queue;
        let order = queue.restored_order.take();
        if let Some(list) = &mut queue.parts
            && detail.matches_id(&list.current().link.id)
        {
            sync_playlist(list, detail, number);
        } else {
            let parts = detail.parts();
            let index = parts.iter().position(|part| part.number == number).unwrap_or(0);
            let entries = parts
                .iter()
                .map(|part| Episode {
                    cover: None,
                    cid: Some(part.cid),
                    link: VideoLink {
                        id: VideoId::Bv(detail.bvid.clone()),
                        part: Some(part.number),
                        start: None,
                    },
                    title: if part.title.is_empty() {
                        format!("第 {} 部分", part.number)
                    } else {
                        part.title.clone()
                    },
                    duration: part.duration,
                })
                .collect();
            queue.parts =
                Playlist::new(entries, index, order.map_or(Order::Forward, |order| order.parts));
        }
        if let Some(list) = &mut queue.playlist {
            sync_playlist(list, detail, number);
        }
        if let Some(collection) = &mut queue.collection
            && sync_playlist(&mut collection.list, detail, number)
        {
            return;
        }
        queue.collection = detail.collection.as_ref().and_then(|collection| {
            let index = episode_index(&collection.episodes, detail, number)?;
            let order = order.map_or(Order::Forward, |order| order.collection);
            Playlist::new(collection.episodes.clone(), index, order).map(|list| CollectionQueue {
                title: collection.title.clone(),
                has_covers: has_independent_covers(&list),
                list,
                id: collection.id,
                owner: collection.owner.or(detail.owner_id),
                history: EpisodeHistory::default(),
                reveal: Cell::new((!self.history_pending).then_some(CollectionReveal::History)),
                follow_cloud: Cell::new(!self.history_pending),
                cloud_scope: None,
                cloud_loaded_at: None,
            })
        });
        self.refresh_collection_history(cx);
        self.request_collection_history(cx);
    }

    pub(super) fn request_collection_history(&self, cx: &mut Context<Self>) {
        if self.episode_queue.collection.is_some()
            && watch_sync::scope(cx).is_some()
            && let Identity::Saved(uid) = LocalHistory::playback_identity(&self.api)
        {
            watch_sync::refresh_recent_watch_history(uid, cx);
        }
    }

    pub(super) fn collection_sync_changed(&mut self, cx: &mut Context<Self>) {
        let Some(collection) = &self.episode_queue.collection else {
            return;
        };
        let scope_changed = collection.cloud_scope != watch_sync::scope(cx);
        let loaded_at = watch_sync::recent_watch_history(cx).map(|history| history.loaded_at);
        let cache_invalidated = collection.cloud_loaded_at.is_some() && loaded_at.is_none();
        if scope_changed || collection.cloud_loaded_at != loaded_at {
            self.refresh_collection_history(cx);
        }
        if scope_changed || cache_invalidated {
            self.request_collection_history(cx);
        }
    }

    pub(super) fn refresh_collection_history(&mut self, cx: &mut Context<Self>) {
        let Some(collection) = &mut self.episode_queue.collection else {
            return;
        };
        collection.cloud_scope = watch_sync::scope(cx);
        let cloud = watch_sync::recent_watch_history(cx);
        let loaded_at = cloud.map(|history| history.loaded_at);
        let cloud_changed = collection.cloud_loaded_at != loaded_at && loaded_at.is_some();
        collection.cloud_loaded_at = loaded_at;
        let history = if cx.global::<Incognito>().is_enabled() {
            Ok(EpisodeHistory::default())
        } else {
            (|| {
                let identity = LocalHistory::playback_identity(&self.api);
                let store = cx.global::<LocalHistory>().store()?;
                let remote = cloud
                    .filter(|snapshot| identity == Identity::Saved(snapshot.uid))
                    .map_or(&[][..], |snapshot| snapshot.entries.as_slice());
                EpisodeHistory::load(collection.list.entries(), identity, store, remote)
                    .map_err(|error| error.to_string())
            })()
        };
        let history = history.unwrap_or_else(|error| {
            ui_core::services::local_data(cx).record_error("无法读取合集观看记录", &error);
            EpisodeHistory::default()
        });
        if collection.history != history {
            if cloud_changed
                && history.latest().is_some()
                && history.latest() != collection.history.latest()
                && collection.reveal.get().is_none()
                && collection.follow_cloud.replace(false)
            {
                collection.reveal.set(Some(CollectionReveal::History));
            }
            collection.history = history;
            cx.notify();
        }
    }

    fn stop_following_collection_history(&self) {
        if let Some(collection) = &self.episode_queue.collection {
            collection.follow_cloud.set(false);
        }
    }

    pub(super) fn collection_id(&self) -> Option<NonZeroU64> {
        self.episode_queue.collection.as_ref()?.id
    }

    fn same_video(&self, link: &VideoLink) -> bool {
        self.mode.video_link().is_some_and(|current| current.id == link.id)
            || matches!(&self.detail, Load::Ready(video) if video.detail.matches_id(&link.id))
    }

    fn is_current_episode(&self, link: &VideoLink) -> bool {
        self.same_video(link) && link.part.is_none_or(|part| Some(part) == self.selected_part())
    }

    pub(super) fn open_episode(&mut self, link: VideoLink, window: &mut Window, cx: &mut Context<Self>) {
        if !self.playback_kind().is_online() {
            return;
        }
        self.episode_queue.reveal_current.set(true);
        self.history_pending = false;
        self.return_playback = None;
        self.stop_following_collection_history();
        if let Some(collection) = &self.episode_queue.collection {
            collection.reveal.set(Some(CollectionReveal::Current));
        }
        let same_video = self.same_video(&link);
        let changing_episode = !self.is_current_episode(&link);
        let start = match &self.detail {
            Load::Ready(video) if same_video && changing_episode && !self.private_playback => {
                Some(video.start_for(&link))
            }
            _ => None,
        };
        if changing_episode {
            self.narrow_content_tab = super::NarrowContentTab::Comments;
            self.tools.close_panel();
            self.timer.update(cx, |timer, cx| timer.cancel_waiting(cx));
            if same_video {
                self.reset_session_controls();
            }
        }
        let episode = self
            .episode_queue
            .source
            .and_then(|source| self.episode_queue.list(source))
            .map(|list| list.current());
        let (card, hint) = detail_preview(&link, episode, None);
        let card = card.or_else(|| {
            let VideoId::Bv(bvid) = &link.id else { return None };
            self.related_cards().iter().find(|card| &card.bvid == bvid).cloned()
        });
        self.stop_for_episode_switch(!changing_episode, window, cx);
        let Some(selected) = self.mode.video_link_mut() else {
            return;
        };
        *selected = link.clone();
        if same_video && let Load::Ready(video) = &mut self.detail {
            video.start = start.unwrap_or_else(|| video.start_for(&link));
            self.update_lists(cx);
            self.opening_cover = self.player_cover().and_then(|url| ui::decoded_poster(url, cx));
            self.play(window, cx);
        } else {
            self.card = card;
            self.opening_cover = self
                .card
                .as_ref()
                .and_then(|card| ui::decoded_poster(card.cover.as_deref()?, cx));
            self.player_related_scroll.set_offset(Default::default());
            self.play_on_load = true;
            self.fetch_detail_with_hint(hint, window, cx);
        }
    }

    fn select_episode(
        &mut self,
        source: EpisodeList,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_following_collection_history();
        let Some(episode) = self.episode_queue.list_mut(source).and_then(|list| list.select(index))
        else {
            return;
        };
        let link = episode.link.clone();
        let queue = &mut self.episode_queue;
        queue.autoplay &= queue.source == Some(source);
        queue.source = Some(source);
        queue.related_seen.clear();
        queue.cancel_related();
        if !self.is_current_episode(&link) {
            self.open_episode(link, window, cx);
        }
        cx.notify();
    }

    fn start_episode_list(
        &mut self,
        source: EpisodeList,
        action: ListAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(list) = self.episode_queue.list(source) else {
            return;
        };
        let Some(PlaylistStart { index, order, from_beginning }) =
            action.start(list.entries(), LocalHistory::recent_playback(cx))
        else {
            return;
        };
        let queue = &mut self.episode_queue;
        let Some(list) = queue.list_mut(source) else {
            return;
        };
        list.set_order(order);
        let Some(episode) = list.select(index) else {
            return;
        };
        let link = episode.playback_link(from_beginning);
        queue.source = Some(source);
        queue.autoplay = true;
        queue.related_seen.clear();
        queue.cancel_related();
        if !from_beginning && self.is_current_episode(&link) {
            self.sync_media_episode_neighbors();
            match &self.playback {
                Playback::Resolving(_) => {}
                Playback::Active { status, .. } => {
                    if matches!(status.phase, Phase::Paused | Phase::Ended) {
                        self.toggle(window, cx);
                    }
                }
                _ => self.open_episode(link, window, cx),
            }
        } else {
            self.open_episode(link, window, cx);
        }
        cx.notify();
    }

    fn current_episode_list(&self) -> Option<EpisodeList> {
        let queue = &self.episode_queue;
        let is_current = |source| {
            queue
                .list(source)
                .is_some_and(|list| self.is_current_episode(&list.current().link))
        };
        if let Some(source) = queue.source.filter(|&source| is_current(source)) {
            return Some(source);
        }
        let sources = [EpisodeList::Parts, EpisodeList::Collection, EpisodeList::Playlist];
        sources
            .into_iter()
            .find(|&source| {
                is_current(source) && queue.list(source).is_some_and(|list| list.entries().len() > 1)
            })
            .or_else(|| sources.into_iter().find(|&source| is_current(source)))
    }

    pub(super) fn next_episode_preview(&self) -> Option<String> {
        let row = match &self.mode {
            PlaybackMode::Vod { .. } => self.episode_queue.next_row(self.current_episode_list()?)?,
            PlaybackMode::Season { playback, .. } => {
                let index = playback.queue.entries()[playback.queue.next_index()?];
                let episode = &playback.work.sections[playback.section].episodes[index];
                return Some(episode.title.clone());
            }
            PlaybackMode::Offline { playback, .. } => {
                let index = playback.playlist.next_index()?;
                let row = playback
                    .completed
                    .binary_search_by_key(&index, |entry| entry.index)
                    .ok()?;
                let rows = QueueRows::offline(playback);
                rows.row(self, playback_position(row, rows.len, rows.order))?.1
            }
            PlaybackMode::LocalFile { .. } => return None,
        };
        Some(format!("{} {}", row.number, row.title))
    }

    pub(super) fn step_episode(
        &mut self,
        direction: super::input::Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.mode {
            PlaybackMode::Offline { playback, .. } => {
                if let Some(index) = episode_index_in_direction(&playback.playlist, direction) {
                    self.select_cached(index, window, cx);
                }
            }
            PlaybackMode::Season { .. } => self.step_season_episode(direction, window, cx),
            PlaybackMode::Vod { .. } => {
                if let Some(source) = self.current_episode_list()
                    && let Some(list) = self.episode_queue.list(source)
                    && let Some(index) = episode_index_in_direction(list, direction)
                {
                    self.select_episode(source, index, window, cx);
                }
            }
            PlaybackMode::LocalFile { .. } => {}
        }
    }

    fn queue_behavior(&self, behavior: Option<EndBehavior>) -> EndBehavior {
        behavior.unwrap_or(if self.episode_queue.autoplay {
            EndBehavior::Advance
        } else {
            EndBehavior::Stop
        })
    }

    fn next_target(&self) -> Option<(VideoLink, Option<EpisodeMedia>, Option<&str>)> {
        let behavior = self.queue_behavior(self.end_behavior());
        match &self.mode {
            PlaybackMode::Season { playback, .. } => {
                let queue = &playback.queue;
                let index = queue.finished_index(behavior)?;
                if index == queue.current_index() {
                    return None;
                }
                let episode = &playback.work.sections[playback.section].episodes[queue.entries()[index]];
                let target = EpisodeMedia {
                    bvid: episode.bvid.clone()?,
                    cid: episode.cid?,
                    episode: Some(episode.playback(playback.work.kind)?),
                    restriction: episode.restriction,
                };
                Some((
                    episode.video_link()?,
                    Some(target),
                    episode.cover.as_deref().or(playback.work.cover.as_deref()),
                ))
            }
            PlaybackMode::Vod { .. } => {
                let list = self.episode_queue.list(self.current_episode_list()?)?;
                let Some(index) = list.finished_index(behavior) else {
                    if behavior != EndBehavior::Related {
                        return None;
                    }
                    let Load::Ready(video) = &self.detail else {
                        return None;
                    };
                    let card = self.related_cards().iter().find(|card| {
                        card.bvid != video.detail.bvid
                            && !self.episode_queue.related_seen.contains(&card.bvid)
                    })?;
                    let link = VideoLink {
                        id: VideoId::Bv(card.bvid.clone()),
                        part: None,
                        start: Some(Duration::ZERO),
                    };
                    return Some((link, None, card.cover.as_deref()));
                };
                if index == list.current_index() {
                    return None;
                }
                let episode = &list.entries()[index];
                let media = if self.same_video(&episode.link) {
                    let Load::Ready(video) = &self.detail else {
                        return None;
                    };
                    Some(EpisodeMedia {
                        bvid: video.detail.bvid.clone(),
                        cid: video.detail.part(episode.link.part).ok()?.cid,
                        episode: None,
                        restriction: None,
                    })
                } else {
                    None
                };
                Some((episode.link.clone(), media, episode.cover.as_deref()))
            }
            _ => None,
        }
    }

    pub(super) fn prepare_next_episode(&mut self, cx: &mut Context<Self>) {
        let Playback::Active { status, progress: super::Progress::Following, .. } = &self.playback
        else {
            return;
        };
        if status.phase != Phase::Playing || status.confirmed_position.is_none() {
            return;
        }
        let remaining = status.duration - status.position;
        if !(0. ..=15.).contains(&remaining)
            || status.duration <= 0.
            || self.private_playback
            || cx.global::<Incognito>().is_enabled()
            || ui_core::services::CachePolicy::constrained(cx)
            || self.timer.read(cx).waiting_for_end()
            || self.media.is_preview()
            || self.interaction.active_cid().is_some()
        {
            self.next_episode = None;
            return;
        }
        let Some((link, media, cover)) = self.next_target() else {
            self.next_episode = None;
            return;
        };
        if self.next_episode.as_ref().is_some_and(|next| next.matches(&link)) {
            return;
        }
        if let Some(cover) = cover {
            ui::warm_finished_recommendation_cover(cover, cx);
        }
        self.next_episode =
            Some(NextEpisode::spawn(link, media, self.api.clone(), cx.background_executor()));
    }

    pub(super) fn finish_episode(
        &mut self,
        behavior: Option<EndBehavior>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.playback_kind().is_offline() {
            return self.finish_cached_episode(behavior, window, cx);
        }
        let behavior = self.queue_behavior(behavior);
        if matches!(self.playback_kind(), PlaybackKind::Season(_)) {
            return self.finish_season_episode(behavior, window, cx);
        }
        match behavior {
            EndBehavior::Stop => return false,
            EndBehavior::RepeatCurrent => {
                self.toggle(window, cx);
                return true;
            }
            EndBehavior::Related => {
                if let Load::Ready(video) = &self.detail {
                    self.episode_queue.related_seen.insert(video.detail.bvid.clone());
                }
            }
            _ => {}
        }
        if let Some(source) = self.current_episode_list()
            && let Some(list) = self.episode_queue.list_mut(source)
        {
            let previous = list.current_index();
            if let Some(episode) = list.on_finished(behavior) {
                let link = episode.playback_link(true);
                let same_entry = previous == list.current_index();
                self.episode_queue.source = Some(source);
                if same_entry
                    && link.part.unwrap_or(NonZeroU32::MIN)
                        == self.selected_part().unwrap_or(NonZeroU32::MIN)
                {
                    self.toggle(window, cx);
                } else {
                    self.open_episode(link, window, cx);
                }
                return true;
            }
        }
        behavior == EndBehavior::Related && self.play_related(window, cx)
    }

    fn play_related(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Load::Ready(video) = &self.detail else {
            return false;
        };
        let bvid = video.detail.bvid.clone();
        let api = self.api.clone();
        let identity = ui_core::feed::BrowseIdentity::recommendations(cx);
        let playback = ui_core::feed::BrowseIdentity::playback(cx);
        let filters = self.related_filters.clone();
        let local = ui_core::feed::local_blocks(cx);
        let seen = self.episode_queue.related_seen.clone();
        let cached = (!self.related_cards().is_empty()).then(|| self.related_cards().to_vec());
        let mut next = self.next_episode.take();
        let client = api.clone();
        self.episode_queue.related_notice = None;
        self.episode_queue.related_request = Some(cx.spawn_in(window, async move |view, cx| {
            let executor = cx.background_executor();
            let entries = executor
                .spawn_read(Priority::Playback, async move {
                    let local = local?;
                    if let Some(mut cards) = cached {
                        cards.retain(|card| card.owner_id.is_none_or(|id| !local.contains_key(&id)));
                        return Ok(cards);
                    }
                    super::video::related_videos(&client, &bvid, identity, &filters, &local)
                })
                .await;
            let result = match entries {
                Ok(entries) => {
                    let mut found = None;
                    for bvid in entries
                        .into_iter()
                        .map(|card| card.bvid)
                        .filter(|bvid| !seen.contains(bvid))
                    {
                        let link = VideoLink {
                            id: VideoId::Bv(bvid),
                            part: None,
                            start: Some(Duration::ZERO),
                        };
                        if let Some(prepared) = next.take().filter(|next| next.matches(&link))
                            && let Some(prepared) = prepared.validated().await
                        {
                            found = Some((link, Some(prepared)));
                            break;
                        }
                        let client = api.clone();
                        let candidate = link.id.clone();
                        let detail = executor
                            .spawn_read(Priority::Playback, async move {
                                playback.detail(&client, &candidate)
                            })
                            .await;
                        if detail.is_ok_and(|detail| detail.part(None).is_ok()) {
                            found = Some((link, None));
                            break;
                        }
                    }
                    Ok(found)
                }
                Err(error) => Err(error),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                let queue = &mut view.episode_queue;
                queue.related_request.take();
                if let Ok(Some((link, next))) = result {
                    view.next_episode = next;
                    queue.source = None;
                    queue.autoplay = false;
                    queue.playlist = None;
                    queue.collection = None;
                    view.open_episode(link, window, cx);
                    return;
                }
                view.exit_fullscreen_on_completion(window, cx);
                cx.notify();
            });
        }));
        cx.notify();
        true
    }

    pub(super) fn player_sidebar_episode_tab(&self) -> Option<(SidebarTab, &'static str)> {
        if let Some(cached) = self.mode.cached() {
            return (cached.completed.len() > 1)
                .then_some((SidebarTab::Episodes(EpisodeList::Playlist), "选集"));
        }
        if let Some(season) = self.mode.season() {
            let episodes = season
                .work
                .sections
                .iter()
                .flat_map(|section| &section.episodes)
                .filter(|episode| episode.bvid.is_some())
                .take(2)
                .count();
            return (episodes > 1).then_some((SidebarTab::Season, "选集"));
        }
        self.current_episode_list()
            .into_iter()
            .chain([EpisodeList::Collection, EpisodeList::Parts, EpisodeList::Playlist])
            .find(|&source| {
                self.episode_queue
                    .list(source)
                    .is_some_and(|list| list.entries().len() > 1)
            })
            .map(|source| {
                let label = if source == EpisodeList::Collection {
                    "合集"
                } else {
                    "选集"
                };
                (SidebarTab::Episodes(source), label)
            })
    }

    pub(super) fn audio_episode_label(&self) -> Option<&'static str> {
        let (tab, label) = self.player_sidebar_episode_tab()?;
        Some(match tab {
            SidebarTab::Episodes(EpisodeList::Playlist) => "播放列表",
            SidebarTab::Episodes(EpisodeList::Parts) => "分 P",
            SidebarTab::Season => "分集",
            _ => label,
        })
    }

    pub(super) fn reveal_playing_episode(&self, popup: Option<&gpui_kit::UniformListScrollHandle>) {
        let (scroll, position) = match &self.mode {
            PlaybackMode::Season { playback, .. } => {
                if playback.shown_section != playback.section {
                    return;
                }
                (
                    &playback.scroll,
                    playback_position(
                        *playback.queue.current(),
                        playback.work.sections[playback.section].episodes.len(),
                        playback.queue.order(),
                    ),
                )
            }
            PlaybackMode::Offline { playback, .. } => {
                let Some(row) = playback.current_row() else { return };
                (
                    &self.episode_scroll,
                    playback_position(row, playback.completed.len(), playback.playlist.order()),
                )
            }
            PlaybackMode::Vod { .. } => {
                let Some(list) = self
                    .current_episode_list()
                    .and_then(|source| self.episode_queue.list(source))
                else {
                    return;
                };
                (
                    &self.episode_scroll,
                    playback_position(list.current_index(), list.entries().len(), list.order()),
                )
            }
            PlaybackMode::LocalFile { .. } => return,
        };
        popup
            .unwrap_or(scroll)
            .scroll_to_item(position, ScrollStrategy::Nearest);
    }

    pub(super) fn player_episode_list(
        &self,
        tab: SidebarTab,
        layout: EpisodeListLayout<'_>,
        cx: &Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        if let Some(cached) = self.mode.cached() {
            return Some(self.episode_choices(QueueRows::offline(cached), layout, None, cx));
        }
        match tab {
            SidebarTab::Episodes(source) => self
                .episode_queue
                .list(source)
                .map(|list| self.episode_list(source, list, layout, None, cx).into_any_element()),
            SidebarTab::Season => self.season_episodes(layout, None, cx),
            _ => None,
        }
    }

    fn sidebar_tabs(&self, in_column: bool) -> SidebarTabs {
        let mut tabs = Vec::new();
        let parts = self.episode_queue.parts.as_ref();
        if let Some(parts) = parts.filter(|list| list.entries().len() > 1) {
            tabs.push((
                SidebarTab::Episodes(EpisodeList::Parts),
                format!("分 P ({})", parts.entries().len()),
            ));
        }
        let kind = self.playback_kind();
        if let PlaybackKind::Season(season) = kind {
            let label = if season == SeasonKind::Course {
                "课程目录"
            } else {
                "分集"
            };
            tabs.push((SidebarTab::Season, label.into()));
        }
        if self.episode_queue.collection.is_some() {
            tabs.push((SidebarTab::Episodes(EpisodeList::Collection), "合集".into()));
        }
        if self
            .episode_queue
            .playlist
            .as_ref()
            .is_some_and(|list| list.entries().len() > 1)
        {
            tabs.push((SidebarTab::Episodes(EpisodeList::Playlist), "播放列表".into()));
        }
        if kind.supports_danmaku_controls()
            && !self.media.audio_only
            && matches!(&self.detail, Load::Ready(video) if video.start.is_ok())
        {
            tabs.push((SidebarTab::Danmaku, "弹幕列表".into()));
        }
        let preferred = if matches!(kind, PlaybackKind::Season(_)) {
            Some(SidebarTab::Season)
        } else {
            self.current_episode_list().map(SidebarTab::Episodes)
        };
        let recommendations = kind.supports_related_videos() && matches!(self.detail, Load::Ready(_));
        SidebarTabs::new(tabs, self.sidebar_tab, preferred, in_column, recommendations)
    }

    pub(super) fn sync_media_episode_neighbors(&self) {
        if let Playback::Active { media_track, .. } = &self.playback {
            media_track.update_neighbors(self.media_episode_neighbors());
        }
    }

    pub(super) fn media_episode_neighbors(&self) -> Option<app_core::system_media::EpisodeNeighbors> {
        match &self.mode {
            PlaybackMode::Offline { playback, .. } => neighbors(&playback.playlist),
            PlaybackMode::Season { playback, .. } => neighbors(&playback.queue),
            PlaybackMode::Vod { .. } => {
                neighbors(self.episode_queue.list(self.current_episode_list()?)?)
            }
            PlaybackMode::LocalFile { .. } => None,
        }
    }

    pub(super) fn episode_step_available(&self) -> bool {
        matches!(self.playback_kind(), PlaybackKind::Season(_))
            || self
                .mode
                .cached()
                .is_some_and(|cached| cached.playlist.entries().len() > 1)
            || self
                .current_episode_list()
                .and_then(|source| self.episode_queue.list(source))
                .is_some_and(|list| list.entries().len() > 1)
    }

    pub(super) fn keyboard_sidebar_available(&self, in_column: bool) -> bool {
        let tabs = self.sidebar_tabs(in_column);
        tabs.items.iter().any(|(tab, _)| *tab == SidebarTab::Danmaku)
            || in_column && !self.related_cards().is_empty()
            || match tabs.selected {
                Some(SidebarTab::Episodes(source)) => self.episode_queue.list(source).is_some(),
                Some(SidebarTab::Season) => self.mode.season().is_some_and(|season| {
                    season.work.sections[season.shown_section]
                        .episodes
                        .iter()
                        .any(|episode| episode.bvid.is_some())
                }),
                _ => false,
            }
    }

    fn sidebar_rows(&self, tab: Option<SidebarTab>, in_column: bool) -> SidebarRows {
        let mut items = Vec::new();
        let mut preferred = None;
        match tab {
            Some(SidebarTab::Episodes(source)) => {
                if let Some(list) = self.episode_queue.list(source) {
                    items.extend(
                        playback_positions(list.entries().len(), list.order())
                            .map(|index| SidebarRow::Episode(source, index)),
                    );
                    let collection = self.episode_queue.collection.as_ref();
                    if source == EpisodeList::Collection
                        && let Some(collection) = collection
                        && let Some(reveal) = collection.reveal.get()
                    {
                        preferred = Some(SidebarRow::Episode(source, collection.reveal_index(reveal)));
                    } else if self.is_current_episode(&list.current().link) {
                        preferred = Some(SidebarRow::Episode(source, list.current_index()));
                    }
                }
            }
            Some(SidebarTab::Season) => {
                if let Some(season) = self.mode.season() {
                    let section = season.shown_section;
                    let episodes = &season.work.sections[section].episodes;
                    items.extend(
                        playback_positions(episodes.len(), season.queue.order())
                            .filter(|&index| episodes[index].bvid.is_some())
                            .map(|index| SidebarRow::Season { section, index }),
                    );
                    if season.section == section {
                        preferred = Some(SidebarRow::Season { section, index: *season.queue.current() });
                    }
                }
            }
            Some(SidebarTab::Danmaku) => {
                return SidebarRows { items, current: 0, preferred_playback: None };
            }
            Some(SidebarTab::Recommendations) | None => {}
        }
        SidebarRows::new(
            items,
            self.related_cards().iter().map(|card| card.bvid.clone()),
            in_column,
            preferred.as_ref(),
            self.sidebar_cursor.as_ref(),
        )
    }

    pub(super) fn sidebar_open_label(&self, cx: &gpui_kit::App) -> &'static str {
        let tabs = self.sidebar_tabs(self.has_sidebar_column(cx));
        match tabs.selected {
            Some(SidebarTab::Danmaku) => "定位弹幕",
            None if tabs.collapsible => "展开弹幕",
            _ => "播放",
        }
    }

    pub(super) fn sidebar_command_available(
        &self,
        command: SidebarCommand,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> bool {
        if let SidebarCommand::JumpTo(section) = command {
            return self.can_jump_sidebar_section(section, window, cx);
        }
        if !self.episodes_focus.is_focused(window) || ui::player::input::editing_input(window) {
            return false;
        }
        let in_column = self.has_sidebar_column(cx);
        let tabs = self.sidebar_tabs(in_column);
        if matches!(command, SidebarCommand::PreviousTab | SidebarCommand::NextTab) {
            return tabs.items.len() > 1 && tabs.selected.is_some();
        }
        if tabs.selected == Some(SidebarTab::Danmaku) {
            return command != SidebarCommand::Enqueue && self.has_keyboard_danmaku();
        }
        if tabs.collapsible && tabs.selected.is_none() {
            return command == SidebarCommand::Open;
        }
        let row = self.keyboard_sidebar_row(in_column, window);
        if command == SidebarCommand::Enqueue {
            return matches!(row, Some(SidebarRow::Related(_))) && self.current_episode_list().is_some();
        }
        row.is_some()
    }

    fn can_jump_sidebar_section(
        &self,
        section: SidebarSection,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> bool {
        let Some(target) = self.sidebar_section_target(section, window, cx) else {
            return false;
        };
        self.keyboard_sidebar_row(self.has_sidebar_column(cx), window).as_ref() != Some(&target)
    }

    fn sidebar_section_target(
        &self,
        section: SidebarSection,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> Option<SidebarRow> {
        if !self.sidebar_available(window)
            || !self.episodes_focus.contains_focused(window, cx)
            || ui::player::input::editing_input(window)
        {
            return None;
        }
        let in_column = self.has_sidebar_column(cx);
        self.sidebar_rows(self.sidebar_tabs(in_column).selected, in_column)
            .jump_target(section)
    }

    pub(crate) fn keyboard_sidebar_row(&self, in_column: bool, window: &Window) -> Option<SidebarRow> {
        if !self.episodes_focus.is_focused(window) {
            return None;
        }
        let tab = self.sidebar_tabs(in_column).selected;
        if let Some(row) = &self.sidebar_cursor {
            let visible = match row {
                SidebarRow::Episode(source, index) => {
                    tab == Some(SidebarTab::Episodes(*source))
                        && self
                            .episode_queue
                            .list(*source)
                            .is_some_and(|list| *index < list.entries().len())
                }
                SidebarRow::Season { section, index } => {
                    tab == Some(SidebarTab::Season)
                        && self.mode.season().is_some_and(|season| {
                            *section == season.shown_section
                                && season.work.sections[*section]
                                    .episodes
                                    .get(*index)
                                    .is_some_and(|item| item.bvid.is_some())
                        })
                }
                SidebarRow::Related(id) => {
                    in_column
                        && tab != Some(SidebarTab::Danmaku)
                        && self.related_cards().iter().any(|card| card.bvid == *id)
                }
            };
            if visible {
                return Some(row.clone());
            }
        }
        let rows = self.sidebar_rows(tab, in_column);
        rows.items.into_iter().nth(rows.current)
    }

    pub(super) fn prepare_keyboard_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let in_column = self.has_sidebar_column(cx);
        let tabs = self.sidebar_tabs(in_column);
        if tabs.selected == Some(SidebarTab::Danmaku) {
            self.prepare_sidebar_danmaku(cx);
            self.rail_scroll(cx).1.clone().scroll_to(window, cx);
        } else {
            let rows = self.sidebar_rows(tabs.selected, in_column);
            self.sidebar_cursor = rows.items.into_iter().nth(rows.current);
            self.reveal_keyboard_sidebar_row(window, cx);
        }
        cx.notify();
    }

    pub(super) fn episode_scroll_handle(&self) -> ScrollHandle {
        self.episode_scroll.0.borrow().base_handle.clone()
    }

    fn reveal_keyboard_sidebar_row(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_related_row.set(false);
        match &self.sidebar_cursor {
            Some(SidebarRow::Related(_)) => {
                self.reveal_related_row.set(true);
                return;
            }
            Some(SidebarRow::Episode(source, index)) => {
                if *source == EpisodeList::Collection {
                    self.stop_following_collection_history();
                }
                if let Some(list) = self.episode_queue.list(*source) {
                    self.episode_scroll.scroll_to_item(
                        playback_position(*index, list.entries().len(), list.order()),
                        ScrollStrategy::Nearest,
                    );
                }
            }
            Some(SidebarRow::Season { section, index }) => {
                if let Some(season) = self.mode.season() {
                    season.scroll.scroll_to_item(
                        playback_position(
                            *index,
                            season.work.sections[*section].episodes.len(),
                            season.queue.order(),
                        ),
                        ScrollStrategy::Nearest,
                    );
                }
            }
            None => {}
        }
        self.rail_scroll(cx).1.clone().scroll_to(window, cx);
    }

    pub(super) fn keyboard_sidebar(&self, rail: Div, cx: &Context<Self>) -> Stateful<Div> {
        let rail = rail.id("player-right-sidebar");
        if !self.keyboard_sidebar_available(self.has_sidebar_column(cx)) {
            return rail;
        }
        rail.key_context("RightSidebar PlayerLists")
            .track_focus(&self.episodes_focus)
            .anchor_scroll(Some(self.rail_scroll(cx).1.clone()))
            .on_action(cx.listener(|view, command: &SidebarCommand, window, cx| {
                view.keyboard_sidebar_action(*command, window, cx);
            }))
    }

    pub(super) fn focus_sidebar_row(
        &mut self,
        row: SidebarRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(row, SidebarRow::Related(_)) && self.sidebar_tab == Some(SidebarTab::Danmaku) {
            self.select_sidebar_tab(None, cx);
        }
        self.sidebar_cursor = Some(row);
        window.focus(&self.episodes_focus, cx);
        self.reveal_keyboard_sidebar_row(window, cx);
        cx.notify();
    }

    fn keyboard_sidebar_action(
        &mut self,
        command: SidebarCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let SidebarCommand::JumpTo(section) = command {
            let Some(row) = self.sidebar_section_target(section, window, cx) else {
                cx.propagate();
                return;
            };
            self.focus_sidebar_row(row, window, cx);
            return;
        }
        if !self.episodes_focus.is_focused(window) || ui::player::input::editing_input(window) {
            cx.propagate();
            return;
        }
        let in_column = self.has_sidebar_column(cx);
        let tabs = self.sidebar_tabs(in_column);
        let active = tabs.selected;
        if matches!(command, SidebarCommand::PreviousTab | SidebarCommand::NextTab) {
            let Some(index) = tabs.items.iter().position(|(tab, _)| Some(*tab) == active) else {
                return;
            };
            let next = match command {
                SidebarCommand::PreviousTab => (index + tabs.items.len() - 1) % tabs.items.len(),
                _ => (index + 1) % tabs.items.len(),
            };
            if index != next {
                self.select_sidebar_tab(Some(tabs.items[next].0), cx);
                self.prepare_keyboard_sidebar(window, cx);
            }
            return;
        }
        if active == Some(SidebarTab::Danmaku) {
            self.keyboard_danmaku_action(command, window, cx);
            return;
        }
        if tabs.collapsible && active.is_none() && command == SidebarCommand::Open {
            self.select_sidebar_tab(Some(SidebarTab::Danmaku), cx);
            self.prepare_keyboard_sidebar(window, cx);
            return;
        }
        let rows = self.sidebar_rows(active, in_column);
        let current = match command {
            SidebarCommand::Previous => rows.current.saturating_sub(1),
            SidebarCommand::Next => (rows.current + 1).min(rows.items.len().saturating_sub(1)),
            _ => rows.current,
        };
        let Some(row) = rows.items.into_iter().nth(current) else {
            return;
        };
        self.sidebar_cursor = Some(row.clone());
        match command {
            SidebarCommand::Open => self.open_sidebar_row(row, window, cx),
            SidebarCommand::Enqueue => {
                if let SidebarRow::Related(id) = row
                    && let Some(card) = self.related_cards().iter().find(|card| card.bvid == id)
                {
                    self.enqueue_related(card.clone());
                }
            }
            _ => {}
        }
        self.reveal_keyboard_sidebar_row(window, cx);
        cx.notify();
    }

    fn open_sidebar_row(&mut self, row: SidebarRow, window: &mut Window, cx: &mut Context<Self>) {
        match row {
            SidebarRow::Episode(source, index) => {
                self.select_episode(source, index, window, cx);
            }
            SidebarRow::Season { section, index } => {
                self.pick_season_episode(section, index, window, cx);
            }
            SidebarRow::Related(id) => {
                if let Some(card) = self.related_cards().iter().find(|card| card.bvid == id) {
                    cx.emit(OpenRelated { card: card.clone(), action: RelatedAction::Play });
                }
                return;
            }
        }
        match self.playback {
            Playback::Idle | Playback::Failed { .. } => self.toggle(window, cx),
            Playback::Active { .. } => {
                self.media_command(super::TrackCommand::System(MediaCommand::Play), window, cx)
            }
            Playback::Resolving(_) => {}
        }
    }

    fn enqueue_related(&mut self, card: VideoCard) {
        let Some(source) = self.current_episode_list() else {
            return;
        };
        let queue = &mut self.episode_queue;
        let Some(list) = queue.list(source) else {
            return;
        };
        if list
            .entries()
            .iter()
            .any(|entry| entry.link.id.bvid().as_deref() == Some(&card.bvid))
        {
            queue.related_notice = Some("此视频已在播放列表中。".into());
            return;
        }
        let episode = Episode {
            cover: card.cover,
            cid: None,
            link: VideoLink {
                id: VideoId::Bv(card.bvid),
                part: None,
                start: None,
            },
            title: card.title,
            duration: card.duration,
        };
        if source != EpisodeList::Playlist {
            queue.playlist = Some(list.clone());
        }
        if let Some(playlist) = &mut queue.playlist {
            playlist.append(episode);
            queue.playlist_has_covers = has_independent_covers(playlist);
            queue.source = Some(EpisodeList::Playlist);
            queue.autoplay = true;
            queue.related_seen.clear();
            queue.cancel_related();
            queue.related_notice = Some("已添加到播放列表。".into());
        }
    }

    fn select_sidebar_tab(&mut self, tab: Option<SidebarTab>, cx: &mut Context<Self>) {
        if let Some(SidebarTab::Episodes(source)) = tab
            && self
                .episode_queue
                .list(source)
                .is_some_and(|list| self.is_current_episode(&list.current().link))
        {
            self.episode_queue.source = Some(source);
            self.sync_media_episode_neighbors();
        }
        self.sidebar_tab = tab;
        self.sidebar_cursor = None;
        self.reveal_related_row.set(false);
        if tab == Some(SidebarTab::Danmaku) {
            self.prepare_sidebar_danmaku(cx);
        } else {
            self.episode_scroll = Default::default();
            self.episode_queue.reveal_current.set(true);
            if tab == Some(SidebarTab::Episodes(EpisodeList::Collection)) {
                self.refresh_collection_history(cx);
                self.request_collection_history(cx);
                if let Some(collection) = &self.episode_queue.collection {
                    collection.reveal.set(Some(CollectionReveal::History));
                }
            }
        }
        cx.notify();
    }

    fn row_style(&self, source: QueueSource, in_player: bool) -> RowStyle {
        if self.media_prefs.playlist_covers
            && let QueueSource::Online(source) = source
            && self.episode_queue.has_covers(source)
        {
            RowStyle::Thumbnail
        } else if in_player {
            RowStyle::PlayerText
        } else {
            RowStyle::Text
        }
    }

    pub(super) fn episode_lists(
        &self,
        in_column: bool,
        frame: &ScrollFrame<ElementId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let tabs = self.sidebar_tabs(in_column);
        let related_status = if self.episode_queue.related_request.is_some() {
            Some("正在查找相关推荐…")
        } else {
            self.episode_queue.related_notice.as_deref()
        };
        if tabs.items.is_empty() && related_status.is_none() {
            return None;
        }
        let selected = tabs.selected;
        let maximum = (self.content_height * 0.72).max(MIN_SIDEBAR_LIST_HEIGHT);
        let season_with_recommendations = self.mode.season().filter(|season| !season.is_course());
        let style = match selected {
            Some(SidebarTab::Episodes(source)) => self.row_style(QueueSource::Online(source), false),
            _ => RowStyle::Text,
        };
        let default_height = match selected {
            Some(SidebarTab::Season) => season_with_recommendations
                .map_or(maximum, |season| season.episode_list_height(Some(SEASON_VISIBLE_ROWS))),
            Some(SidebarTab::Danmaku) => 5. * SIDEBAR_ROW_HEIGHT,
            _ => style.list_height(4),
        }
        .clamp(MIN_SIDEBAR_LIST_HEIGHT, maximum);
        let list_maximum = match selected {
            Some(SidebarTab::Episodes(source)) => self
                .episode_queue
                .list(source)
                .map_or(default_height, |list| style.list_height(list.entries().len()).min(maximum)),
            Some(SidebarTab::Season) => season_with_recommendations.map_or(maximum, |season| {
                season.episode_list_height(None).clamp(MIN_SIDEBAR_LIST_HEIGHT, maximum)
            }),
            _ => maximum,
        };
        let resizable = in_column
            && match selected {
                Some(SidebarTab::Episodes(_)) => list_maximum > default_height,
                Some(SidebarTab::Season) => {
                    season_with_recommendations.is_none() || list_maximum > default_height
                }
                Some(SidebarTab::Danmaku) => true,
                _ => false,
            };
        let height = cx
            .try_global::<SidebarListHeight>()
            .and_then(|height| height.0)
            .map(|height| height.clamp(MIN_SIDEBAR_LIST_HEIGHT, maximum))
            .filter(|height| resizable && *height <= list_maximum)
            .unwrap_or(default_height);
        let splitter = resizable.then(|| {
            div().relative().h(px(8.)).child(vertical_split_handle(
                "episode-list-height",
                px(height),
                self.palette,
                window,
                cx,
                move |_: &mut Self, height, _, cx| {
                    let next =
                        SidebarListHeight(height.map(|height| {
                            f32::from(height).clamp(MIN_SIDEBAR_LIST_HEIGHT, list_maximum)
                        }));
                    if cx.try_global::<SidebarListHeight>() != Some(&next) {
                        cx.set_global(next);
                        cx.notify();
                    }
                },
            ))
        });
        let keyboard_focus = self.episodes_focus.is_focused(window);
        let keyboard_row = self.keyboard_sidebar_row(in_column, window);
        let collapsible = tabs.collapsible;
        let bounded = |tab| EpisodeListLayout::Bounded { height, frame, tab };
        let lists = div()
            .id("player-episodes-region")
            .flex()
            .flex_col()
            .gap_2()
            .when(!tabs.items.is_empty(), |panel| {
                panel.child(
                    ui::player::sidebar_tabs(self.palette)
                        .relative()
                        .children(self.sidebar_heading_hint(cx))
                        .when(collapsible && selected.is_none(), |tabs| {
                            tabs.children(crate::guide::sidebar_open_cap(&self.list_hints, cx))
                        })
                        .children(tabs.items.into_iter().enumerate().map(|(index, (tab, title))| {
                            ui::chip(
                                ("player-sidebar-tab", index),
                                title,
                                Some(tab) == selected,
                                self.palette,
                            )
                            .when(keyboard_focus && Some(tab) == selected, |chip| {
                                chip.bg(self.palette.accent_fill(0.22))
                            })
                            .when(collapsible, |chip| chip.aria_expanded(Some(tab) == selected))
                            .on_click(cx.listener(move |view, _, _, cx| {
                                let tabs = view.sidebar_tabs(view.has_sidebar_column(cx));
                                view.select_sidebar_tab(tabs.selection_after_click(tab), cx);
                            }))
                        })),
                )
            })
            .children(match selected {
                Some(SidebarTab::Episodes(source)) => self.episode_queue.list(source).map(|list| {
                    self.episode_list(
                        source,
                        list,
                        bounded(SidebarTab::Episodes(source)),
                        keyboard_row.as_ref(),
                        cx,
                    )
                    .into_any_element()
                }),
                Some(SidebarTab::Season) => {
                    self.season_episodes(bounded(SidebarTab::Season), keyboard_row.as_ref(), cx)
                }
                Some(SidebarTab::Danmaku) => self
                    .sidebar_danmaku_list(
                        (in_column || collapsible).then_some(height),
                        keyboard_focus,
                        frame,
                        cx,
                    )
                    .map(IntoElement::into_any_element),
                Some(SidebarTab::Recommendations) | None => None,
            })
            .children(splitter);
        Some(lists.children(related_status.map(|status| {
            div()
                .text_sm()
                .text_color(rgb(self.palette.muted))
                .child(status.to_string())
        })))
    }

    fn queue_order(&self) -> Option<Order> {
        Some(match &self.mode {
            PlaybackMode::Season { playback, .. } => playback.queue.order(),
            PlaybackMode::Offline { playback, .. } => playback.playlist.order(),
            PlaybackMode::Vod { .. } => self.episode_queue.list(self.current_episode_list()?)?.order(),
            PlaybackMode::LocalFile { .. } => return None,
        })
    }

    pub(super) fn set_queue_order(&mut self, order: Order, cx: &mut Context<Self>) {
        if let Some(season) = self.mode.season_mut() {
            season.queue.set_order(order);
            season.scroll = gpui_kit::UniformListScrollHandle::new();
        } else if let Some(cached) = self.mode.cached_mut() {
            cached.playlist.set_order(order);
        } else if let Some(source) = self.current_episode_list()
            && let Some(list) = self.episode_queue.list_mut(source)
        {
            list.set_order(order);
        }
        self.episode_queue.reveal_current.set(true);
        self.sync_media_episode_neighbors();
        cx.notify();
    }

    const POLICIES: [(EndBehavior, &'static str); 4] = [
        (EndBehavior::Advance, "顺序播放"),
        (EndBehavior::RepeatCurrent, "单集循环"),
        (EndBehavior::RepeatList, "列表循环"),
        (EndBehavior::Stop, "播完暂停"),
    ];
    const ORDERS: [(Order, &'static str); 3] = [
        (Order::Forward, "正序"),
        (Order::Reverse, "倒序"),
        (Order::Shuffle, "随机"),
    ];

    fn select_policy(&mut self, behavior: EndBehavior, cx: &mut Context<Self>) {
        self.repeat_current = None;
        self.edit_options(cx, |options| options.end_behavior = Some(behavior));
    }

    pub(super) fn audio_queue_controls(&self, cx: &Context<Self>) -> Option<Div> {
        if !self.media.audio_only {
            return None;
        }
        self.player_sidebar_episode_tab()?;
        let order = self.queue_order()?;
        let behavior = self.queue_behavior(self.end_behavior());
        let owner = cx.weak_entity();
        let label = Self::ORDERS.iter().find(|(value, _)| *value == order)?.1;
        let policy = Self::POLICIES
            .iter()
            .find(|(value, _)| *value == behavior)
            .map_or("连播推荐", |item| item.1);
        let button = Button::new("queue-settings")
            .ghost()
            .small()
            .label(format!("{label} · {policy}"))
            .tooltip("播放顺序与循环")
            .dropdown_caret(true);
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_end()
                .when_some(self.mode.cached(), |row, cache| {
                    let count = cache.completed.len();
                    row.children(cache.current_row().map(|index| {
                        let position = playback_position(index, count, order) + 1;
                        div()
                            .flex_1()
                            .pl_2()
                            .text_xs()
                            .font_features(ui::tabular_numbers())
                            .child(format!("播放列表  {position}/{count}"))
                    }))
                })
                .child(button.dropdown_menu_with_anchor(Anchor::BottomCenter, move |mut menu, _, _| {
                    for (value, label) in Self::ORDERS {
                        let owner = owner.clone();
                        menu = menu.item(PopupMenuItem::new(label).checked(order == value).on_click(
                            move |_, _, cx| {
                                let _ = owner.update(cx, |view, cx| view.set_queue_order(value, cx));
                            },
                        ));
                    }
                    menu = menu.separator();
                    for (value, label) in Self::POLICIES {
                        let owner = owner.clone();
                        menu = menu.item(PopupMenuItem::new(label).checked(behavior == value).on_click(
                            move |_, _, cx| {
                                let _ = owner.update(cx, |view, cx| view.select_policy(value, cx));
                            },
                        ));
                    }
                    menu
                })),
        )
    }

    pub(super) fn queue_options(&self, cx: &Context<Self>) -> Div {
        let selected = self.queue_behavior(self.end_behavior());
        let options = self
            .option_row("播完后")
            .children(Self::POLICIES.map(|(behavior, label)| {
                ui::button(label, label, selected == behavior).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.select_policy(behavior, cx);
                    },
                ))
            }));
        div().flex().flex_col().gap_2().child(options).children(
            self.queue_order()
                .filter(|_| self.episode_step_available())
                .map(|order| {
                    self.option_row("播放顺序").children(Self::ORDERS.map(|(value, label)| {
                        ui::button(label, label, order == value)
                            .on_click(cx.listener(move |view, _, _, cx| view.set_queue_order(value, cx)))
                    }))
                }),
        )
    }

    fn episode_list(
        &self,
        source: EpisodeList,
        list: &Playlist<Episode>,
        layout: EpisodeListLayout<'_>,
        keyboard_row: Option<&SidebarRow>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let palette = layout.palette(self.palette);
        let current = self.is_current_episode(&list.current().link);
        let previous = list.previous_index();
        let next = list.next_index();
        let reverse = list.order() == Order::Reverse;
        let shuffle = list.order() == Order::Shuffle;
        let weak = cx.weak_entity();
        let collection = self
            .episode_queue
            .collection
            .as_ref()
            .filter(|_| source == EpisodeList::Collection);
        let title = collection
            .map(|collection| collection.title.as_str())
            .filter(|title| !title.is_empty());
        let heading = title.filter(|_| layout.in_player_sidebar());
        let title = title.filter(|_| !layout.in_player_sidebar());
        let len = list.entries().len();
        if let Some(collection) = collection
            && let Some(reveal) = collection.reveal.take()
        {
            self.episode_scroll.scroll_to_item(
                playback_position(collection.reveal_index(reveal), len, list.order()),
                ScrollStrategy::Nearest,
            );
        }
        if matches!(layout, EpisodeListLayout::Bounded { .. })
            && collection.is_none()
            && current
            && self.episode_queue.reveal_current.replace(false)
        {
            self.episode_scroll.scroll_to_item(
                playback_position(list.current_index(), len, list.order()),
                ScrollStrategy::Nearest,
            );
        }
        let last_watched = collection.and_then(|collection| collection.history.latest());
        let count = if current {
            format!("{}/{len}", playback_position(list.current_index(), len, list.order()) + 1)
        } else if source == EpisodeList::Parts {
            format!("共 {len} P")
        } else {
            format!("共 {len} 集")
        };
        let collection_link = collection
            .and_then(|collection| Some((collection.id?, collection.owner, collection.title.clone())));
        div()
            .id(source.id())
            .flex()
            .flex_col()
            .gap_1()
            .when(layout.in_player_sidebar(), |list| list.min_h_0().flex_1())
            .children(heading.map(|title| {
                div()
                    .px_2()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(palette.ink))
                    .line_clamp(2)
                    .text_ellipsis()
                    .child(title.to_owned())
            }))
            .child(episode_toolbar(
                count,
                title,
                div()
                    .children(
                        [
                            ("previous", "skip-prev", "上一集", previous),
                            ("next", "skip-next", "下一集", next),
                        ]
                        .map(|(id, icon, label, target)| {
                            let shortcut = if id == "previous" {
                                ui_core::shortcuts::Shortcut::PreviousEpisode
                            } else {
                                ui_core::shortcuts::Shortcut::NextEpisode
                            };
                            let button = match target.and_then(|_| self.shortcut_hints.get(shortcut)) {
                                Some(key) => ui_kit::ui::player::sidebar_tool_control(
                                    id,
                                    ui_kit::ui::keycaps::hint_cap(key, 1., cx),
                                    label,
                                ),
                                None => sidebar_tool_button(id, icon, label),
                            }
                            .when_some(self.shortcut_label(shortcut, cx), |button, key| {
                                button.tooltip(format!("{label}  [{key}]"))
                            });
                            match target {
                                Some(target) => {
                                    button.on_click(cx.listener(move |view, _, window, cx| {
                                        view.select_episode(source, target, window, cx);
                                    }))
                                }
                                None => button.disabled(true),
                            }
                        }),
                    )
                    .child(
                        sidebar_tool_button(
                            "episode-order",
                            if reverse { "sort-descending" } else { "repeat" },
                            "播放顺序",
                        )
                        .when(reverse, |button| {
                            button
                                .bg(palette.selection_fill())
                                .text_color(rgb(palette.selection_ink()))
                        })
                        .dropdown_menu_with_anchor(
                            Anchor::BottomCenter,
                            move |mut menu, _, _| {
                                for (action, label) in [
                                    (ListAction::All, "播放全部"),
                                    (ListAction::Continue, "继续播放"),
                                    (ListAction::Reverse, "倒序播放"),
                                ] {
                                    let weak = weak.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(label)
                                            .checked(reverse && action == ListAction::Reverse)
                                            .on_click(move |_, window, cx| {
                                                let _ = weak.update(cx, |view, cx| {
                                                    view.start_episode_list(source, action, window, cx);
                                                });
                                            }),
                                    );
                                }
                                let weak = weak.clone();
                                menu.item(PopupMenuItem::new("随机播放").checked(shuffle).on_click(
                                    move |_, _, cx| {
                                        let _ = weak.update(cx, |view, cx| {
                                            view.episode_queue.source = Some(source);
                                            view.episode_queue.autoplay = true;
                                            view.set_queue_order(Order::Shuffle, cx);
                                        });
                                    },
                                ))
                            },
                        ),
                    )
                    .children(last_watched.map(|_| {
                        sidebar_tool_button("last-watched", "clock", "定位到上次观看").on_click(
                            cx.listener(|view, _, _, cx| {
                                view.stop_following_collection_history();
                                if let Some(collection) = &view.episode_queue.collection {
                                    collection.reveal.set(Some(CollectionReveal::History));
                                    cx.notify();
                                }
                            }),
                        )
                    }))
                    .children(collection_link.map(|(id, owner, title)| {
                        sidebar_tool_button("open-collection", "external-link", "查看合集").on_click(
                            cx.listener(move |_, _, _, cx| {
                                cx.emit(SeasonEvent::Collection { id, owner, title: title.clone() });
                            }),
                        )
                    }))
                    .when(self.episode_queue.has_covers(source), |actions| {
                        let show = self.media_prefs.playlist_covers;
                        let (icon, label) = if show {
                            ("menu", "切换为纯文字列表")
                        } else {
                            ("image", "切换为缩略图列表")
                        };
                        let scroll = match layout {
                            EpisodeListLayout::Popover(handle) => handle,
                            _ => &self.episode_scroll,
                        }
                        .0
                        .borrow()
                        .base_handle
                        .clone();
                        let in_player = layout.in_player_sidebar();
                        actions.child(sidebar_tool_button("playlist-view", icon, label).on_click(
                            cx.listener(move |view, _, _, cx| {
                                let source = QueueSource::Online(source);
                                let before = view.row_style(source, in_player).height();
                                view.media_prefs.playlist_covers = !show;
                                let after = view.row_style(source, in_player).height();
                                let mut offset = scroll.offset();
                                offset.y *= (after + EPISODE_ROW_GAP) / (before + EPISODE_ROW_GAP);
                                scroll.set_offset(offset);
                                cx.emit(MediaChange::PlaylistCovers(!show));
                                cx.notify();
                            }),
                        ))
                    }),
                palette,
            ))
            .child(self.episode_choices(
                QueueRows::online(source, list, current),
                layout,
                keyboard_row,
                cx,
            ))
    }

    pub(super) fn episode_choices(
        &self,
        queue: QueueRows,
        layout: EpisodeListLayout<'_>,
        keyboard_row: Option<&SidebarRow>,
        cx: &Context<Self>,
    ) -> gpui_kit::AnyElement {
        let palette = layout.palette(self.palette);
        let style = self.row_style(queue.source, layout.in_player_sidebar());
        let popup = matches!(layout, EpisodeListLayout::Popover(_));
        let selected = queue.current;
        let focused = match keyboard_row {
            Some(SidebarRow::Episode(tab, index)) if QueueSource::Online(*tab) == queue.source => {
                Some(*index)
            }
            _ => None,
        };
        let weak = cx.weak_entity();
        let len = queue.len;
        let rows = uniform_list("choices", len, move |range, window, cx| {
            let Some(view) = weak.upgrade() else {
                return Vec::new();
            };
            let view = view.read(cx);
            range
                .filter_map(|position| {
                    let (index, row) = queue.row(view, position)?;
                    let weak = weak.clone();
                    let button = Self::episode_button_styled(
                        palette,
                        ("episode", index),
                        row,
                        selected == Some(index),
                        style,
                        window,
                    )
                    .when(focused == Some(index), |button| {
                        button.border_1().border_color(rgb(palette.accent))
                    })
                    .on_click(move |_, window, cx| {
                        let _ = weak.update(cx, |view, cx| {
                            if popup {
                                view.dismiss_episode_picker(window, cx);
                            }
                            queue.choose(view, index, window, cx);
                        });
                    });
                    Some(
                        div()
                            .relative()
                            .w_full()
                            .pb(px(EPISODE_ROW_GAP))
                            .child(button)
                            .when(focused == Some(index), |row| {
                                row.children(crate::guide::sidebar_open_cap(&view.list_hints, cx))
                            })
                            .children((selected == Some(index)).then(|| {
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_1()
                                    .bottom(px(4. + EPISODE_ROW_GAP))
                                    .w(px(3.))
                                    .rounded_full()
                                    .bg(rgb(palette.primary_fill()))
                            })),
                    )
                })
                .collect()
        })
        .pb(px(EPISODE_LIST_END_INSET - EPISODE_ROW_GAP))
        .when(queue.source == QueueSource::Online(EpisodeList::Collection), |rows| {
            rows.on_scroll(cx.listener(|view, _, _, _| {
                view.stop_following_collection_history();
            }))
        });
        layout.rows(rows, &self.episode_scroll, style.list_height(len))
    }

    fn episode_button_styled(
        palette: Palette,
        id: impl Into<ElementId>,
        row: EpisodeRow,
        selected: bool,
        style: RowStyle,
        window: &Window,
    ) -> Button {
        let EpisodeRow { cover, number, title, duration, watch_label } = row;
        let label = watch_label.map_or_else(|| title.clone(), |watch| format!("{title} · {watch}"));
        ui::chip(id, "", selected, palette)
            .h(px(style.height()))
            .flex_none()
            .w_full()
            .justify_start()
            .px_2()
            .accessibility_label(label.clone())
            .tooltip(label)
            .when(selected, |row| row.bg(palette.accent_fill(0.10)))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(SIDEBAR_COLUMN_GAP)
                    .when_else(
                        style == RowStyle::Thumbnail && cover.is_some(),
                        |content| {
                            content.child(ui::sidebar_cover(cover.as_ref(), px(60.), px(34.), window))
                        },
                        |content| {
                            content.child(
                                div()
                                    .min_w(px(if style == RowStyle::Thumbnail { 60. } else { 22. }))
                                    .flex_none()
                                    .text_xs()
                                    .font_features(ui::tabular_numbers())
                                    .when_else(
                                        selected,
                                        |number| {
                                            number.child(
                                                Icon::empty()
                                                    .path("iconoir/play.svg")
                                                    .size(px(12.))
                                                    .text_color(rgb(palette.accent)),
                                            )
                                        },
                                        |column| column.text_color(rgb(palette.muted)).child(number),
                                    ),
                            )
                        },
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .when_else(
                                        style == RowStyle::PlayerText,
                                        |title| title.line_height(px(17.)).line_clamp(2).text_ellipsis(),
                                        |title| title.truncate(),
                                    )
                                    .text_color(rgb(if selected { palette.accent } else { palette.ink }))
                                    .child(title),
                            )
                            .children(watch_label.map(|label| {
                                div().flex_none().text_xs().text_color(rgb(palette.muted)).child(label)
                            }))
                            .children(duration.map(|duration| {
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .font_features(ui::tabular_numbers())
                                    .text_color(rgb(palette.meta))
                                    .when(palette.has_wallpaper(), |text| {
                                        text.font_weight(gpui_kit::FontWeight::MEDIUM)
                                    })
                                    .child(super::timestamp(duration.as_secs_f64()))
                            })),
                    ),
            )
    }
}

fn neighbors<T>(list: &Playlist<T>) -> Option<app_core::system_media::EpisodeNeighbors> {
    (list.entries().len() > 1).then(|| app_core::system_media::EpisodeNeighbors {
        previous: list.previous_index().is_some(),
        next: list.next_index().is_some(),
    })
}

pub(super) fn episode_index_in_direction<T>(
    list: &Playlist<T>,
    direction: super::input::Direction,
) -> Option<usize> {
    match direction {
        super::input::Direction::Backward => list.previous_index(),
        super::input::Direction::Forward => list.next_index(),
    }
}

pub(super) fn playback_positions(len: usize, order: Order) -> impl Iterator<Item = usize> {
    (0..len).map(move |index| playback_position(index, len, order))
}

pub(super) fn playback_position(index: usize, len: usize, order: Order) -> usize {
    match order {
        Order::Forward | Order::Shuffle => index,
        Order::Reverse => len - 1 - index,
    }
}

fn sync_playlist(list: &mut Playlist<Episode>, detail: &VideoDetail, number: NonZeroU32) -> bool {
    let current = &list.current().link;
    if detail.matches_id(&current.id) && current.part.is_none_or(|part| part == number) {
        return true;
    }
    if let Some(index) = episode_index(list.entries(), detail, number) {
        list.select(index);
        return true;
    }
    false
}

fn episode_index(episodes: &[Episode], detail: &VideoDetail, number: NonZeroU32) -> Option<usize> {
    let same_video = |episode: &Episode| detail.matches_id(&episode.link.id);
    episodes
        .iter()
        .position(|episode| {
            same_video(episode) && episode.link.part.unwrap_or(NonZeroU32::MIN) == number
        })
        .or_else(|| episodes.iter().position(same_video))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_independent_covers_enable_thumbnails_and_follow_reverse_order() {
        let episode = |aid, cover: Option<&str>| Episode {
            cover: cover.map(str::to_owned),
            link: VideoLink {
                id: VideoId::Av(NonZeroU64::new(aid).unwrap()),
                part: None,
                start: None,
            },
            cid: None,
            title: aid.to_string(),
            duration: None,
        };
        let mut entries = vec![episode(1, None), episode(2, Some("shared")), episode(3, Some("shared"))];
        let queue = |entries| EpisodeQueue::new(Playlist::new(entries, 0, Order::Reverse), true);
        assert!(!queue(entries.clone()).has_covers(EpisodeList::Playlist));
        entries.push(episode(4, Some("other")));
        let queue = queue(entries);
        assert!(queue.has_covers(EpisodeList::Playlist));
        assert!(!queue.has_covers(EpisodeList::Parts));
        let (_, row) = queue.episode_row(EpisodeList::Playlist, 0).unwrap();
        assert_eq!(row.title, "4");
        assert_eq!(row.cover.as_deref(), Some("other"));
    }

    #[test]
    fn virtual_rows_map_display_positions_to_the_original_episodes() {
        let entries = (1..=940)
            .map(|part| Episode {
                cover: None,
                link: VideoLink {
                    id: VideoId::Av(NonZeroU64::MIN),
                    part: NonZeroU32::new(part),
                    start: None,
                },
                cid: None,
                title: format!("第 {part} 集"),
                duration: None,
            })
            .collect();
        let mut queue = EpisodeQueue::new(Playlist::new(entries, 0, Order::Forward), false);
        let source = EpisodeList::Playlist;
        assert_eq!(queue.next_row(source).unwrap().title, "第 2 集");
        let (index, row) = queue.episode_row(source, 939).unwrap();
        assert_eq!((index, row.number.as_str(), row.title.as_str()), (939, "940", "第 940 集"));

        queue.list_mut(source).unwrap().set_order(Order::Reverse);
        assert!(queue.next_row(source).is_none());
        queue.list_mut(source).unwrap().select(939);
        let next = queue.next_row(source).unwrap();
        assert_eq!((next.number.as_str(), next.title.as_str()), ("02", "第 939 集"));
        for position in [0, 1, 521, 939] {
            let (index, row) = queue.episode_row(source, position).unwrap();
            assert_eq!(index, 939 - position);
            assert_eq!(row.number, format!("{:02}", position + 1));
            assert_eq!(row.title, format!("第 {} 集", index + 1));
            assert_eq!(playback_position(index, 940, Order::Reverse), position);
        }
        assert!(queue.episode_row(source, 940).is_none());

        queue.parts = queue.playlist.take();
        assert!(queue.episode_row(source, 0).is_none());
        assert_eq!(queue.next_row(EpisodeList::Parts).unwrap().number, "P939");
        let (index, row) = queue.episode_row(EpisodeList::Parts, 1).unwrap();
        assert_eq!((index, row.number.as_str()), (938, "P939"));
    }

    #[test]
    fn pending_metadata_keeps_the_playlist_without_a_temporary_recommendations_tab() {
        let tabs = SidebarTabs::new(Vec::new(), None, None, true, false);
        assert!(tabs.items.is_empty());
        let playlist = SidebarTab::Episodes(EpisodeList::Playlist);
        let tabs = SidebarTabs::new(
            vec![(playlist, "播放列表".into())],
            Some(SidebarTab::Recommendations),
            None,
            true,
            false,
        );
        assert!(tabs.selected == Some(playlist));
    }

    #[test]
    fn single_episode_danmaku_starts_closed_and_toggles_only_below_the_player() {
        let danmaku = SidebarTab::Danmaku;
        let recommended = SidebarTab::Recommendations;
        let tabs = |in_column, requested| {
            SidebarTabs::new(vec![(danmaku, "弹幕列表".into())], requested, None, in_column, true)
        };
        let narrow = tabs(false, Some(recommended));
        assert!(narrow.items.iter().map(|(tab, _)| *tab).eq([danmaku]));
        assert!(narrow.selected.is_none());

        let opened = tabs(false, narrow.selection_after_click(danmaku));
        assert!(opened.selected == Some(danmaku));
        assert!(opened.selection_after_click(danmaku).is_none());

        let wide = tabs(true, None);
        assert!(wide.items.iter().map(|(tab, _)| *tab).eq([recommended, danmaku]));
        assert!(wide.selected == Some(recommended));
        assert!(tabs(true, Some(danmaku)).selection_after_click(danmaku) == Some(danmaku));
    }

    #[test]
    fn episode_lists_remain_selected_and_danmaku_is_not_a_toggle() {
        let parts = SidebarTab::Episodes(EpisodeList::Parts);
        let collection = SidebarTab::Episodes(EpisodeList::Collection);
        let danmaku = SidebarTab::Danmaku;
        let tabs = |requested| {
            SidebarTabs::new(
                vec![
                    (parts, "分 P".into()),
                    (collection, "合集".into()),
                    (danmaku, "弹幕列表".into()),
                ],
                requested,
                Some(collection),
                false,
                true,
            )
        };
        assert!(tabs(None).selected == Some(collection));
        assert!(tabs(Some(danmaku)).selection_after_click(danmaku) == Some(danmaku));
    }

    #[test]
    fn narrow_sidebar_navigation_ignores_related_cards_and_a_stale_related_cursor() {
        let first = SidebarRow::Episode(EpisodeList::Parts, 0);
        let playing = SidebarRow::Episode(EpisodeList::Parts, 1);
        let bvid = Bvid::parse("BV1xx411c7mD").unwrap();
        let related = SidebarRow::Related(bvid.clone());
        let rows = |in_column| {
            SidebarRows::new(
                vec![first.clone(), playing.clone()],
                std::iter::once(bvid.clone()),
                in_column,
                Some(&playing),
                Some(&related),
            )
        };
        let narrow = rows(false);
        assert!(narrow.items.as_slice() == [first.clone(), playing.clone()]);
        assert_eq!(narrow.current, 1);
        assert!(narrow.jump_target(SidebarSection::Recommendations).is_none());

        let wide = rows(true);
        assert_eq!(wide.current, 2);
        assert!(wide.jump_target(SidebarSection::Recommendations) == Some(related));
    }

    #[test]
    fn session_restores_the_current_video_and_playlist_order_without_a_history_snapshot() {
        let entries = (1..=3)
            .map(|index| Episode {
                cover: None,
                link: VideoLink {
                    id: VideoId::Av(NonZeroU64::new(index).unwrap()),
                    part: None,
                    start: None,
                },
                cid: None,
                title: index.to_string(),
                duration: None,
            })
            .collect();
        let queue = EpisodeQueue::new(Playlist::new(entries, 1, Order::Reverse), true);
        let mut visit = queue.visit();
        queue.save_playlist(&mut visit);
        let restored = EpisodeQueue::restore(&visit, None).playlist.unwrap();
        assert_eq!(restored.current().title, "2");
        assert_eq!(restored.order(), Order::Reverse);
        assert_eq!(restored.entries().len(), 3);
    }

    #[test]
    fn reopening_then_leaving_before_metadata_keeps_queue_orientation() {
        let mut visit = EpisodeQueue::new(None, false).visit();
        visit.source = Some(EpisodeList::Collection);
        visit.autoplay = true;
        visit.order.collection = Order::Reverse;

        let archived_again = EpisodeQueue::restore(&visit, None).visit();

        assert!(archived_again.source == Some(EpisodeList::Collection));
        assert!(archived_again.autoplay);
        assert_eq!(archived_again.order.collection, Order::Reverse);
        assert_eq!(archived_again.order.parts, Order::Forward);
    }
}
