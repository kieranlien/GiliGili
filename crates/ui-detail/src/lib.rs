#[cfg(feature = "playback-test")]
pub mod playback_test;
mod cast;
mod chrome;
mod commands;
mod danmaku;
mod episodes;
mod fullscreen;
mod fullscreen_header;
mod gestures;
mod guide;
mod history;
mod input;
mod interactive;
mod layout;
mod media;
mod mode;
mod offline;
mod options;
mod overlay;
pub use ui_kit::ui::player::rate_label;
mod pgc;
mod pip;
mod player_sidebar;
mod progress;
mod screenshot;
mod scroll_mini_player;
mod seek;
mod segments;
mod startup;
mod subtitles;
mod suspended;
pub use subtitles::caption as subtitle_caption;
mod timeline;
mod video;
mod watch;
mod watched;

use ui_core::network::{Priority, ReadExecutor};
use std::{
    num::{NonZeroU32, NonZeroU64},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui_kit::{
    Animation, AnimationExt, AnyElement, App, ClipboardItem, Context, Div, ElementId, Entity,
    EventEmitter, FocusHandle, MouseButton, ObjectFit, Pixels, ScrollAnchor, ScrollEvent, ScrollHandle,
    SharedString, Size, Subscription, Task, UniformListScrollHandle, Window, WindowVisibility,
    base::{ElementExt, SelectableText, TextSelection},
    component::{
        WindowExt,
        menu::{ContextMenuExt, PopupMenuItem},
        slider::{SliderEvent, SliderState, SliderValue},
        text::TextView,
    },
    div, img,
    prelude::*,
    px, relative, rgb,
};

use app_core::{
    Application, Episode, RequestError, VideoCard, VideoDetail,
    accounts::Purpose,
    comments::{Content, Subject, SubjectKind},
    history::{PlaybackSettings, ResumePoint, WatchProgress, WatchedMedia},
    links::{Bvid, CommentAnchor, VideoId, VideoLink},
    pgc::SeasonLink,
    streams::CatalogRequest,
};

use media_core::{
    playback::{
        Command, Phase, Player, PlayerOptions, Start, StartupStage, StartupTrace, Status, Update,
    },
    source::Source,
};
use ui_comments::{CommentsPresentation, CommentsView, HistoryComments};
use ui_core::{
    accounts::{AccountChanges, VideoIdentity},
    actions::{OpenContentLink, SearchText},
    content_links,
    incognito::Incognito,
    media_session::{
        self, Command as MediaCommand, MenuAction, MenuControls, MenuItemState, TrackCommand,
    },
    playback::{
        Departure, FrameOutput, PlaybackSurface, PlaybackTitlePlacement, Presentation, ResumeScope,
        PlaybackWindow, SuspendedPlayback, VideoOpen, update_in_owner_window,
    },
    preferences::{
        CommentPrefs, FeedWidth, InteractionPrefs, Settings, VideoPrefs,
        feed::Filters,
        media::{MediaChange, MediaPrefs},
    },
    services::{CurrentSettings, LocalHistory, WatchedCleared, application, playback_backend},
    snapshot::Load,
    watch_sync,
};
use ui_downloads::{DownloadPanel, cache_cover};
use ui_kit::ui::{
    self, Palette,
    player::{
        self,
        frame::{VideoFrame, render_frame},
        input::{FullscreenMode, PressedKeys},
        pip::PlayerWindow,
        shutdown,
        volume::VolumeControl,
    },
    scroll_latch::{ScrollFrame, ScrollLatch, WheelLatch},
    theme::player as player_color,
};

use overlay::PlayerLayout;
pub use commands::VideoCommand;
pub use danmaku::DanmakuPreferences;
use danmaku::DanmakuState;
use episodes::{EpisodeQueue, SidebarRow, SidebarTab};
pub use fullscreen::PlayerContinuation;
use fullscreen::{Fullscreen, HoldTrigger, SpeedHold};
use gestures::PendingStageClick;
use history::HistoryPoster;
pub use history::{DetailSnapshot, DetailVisit, SavedPlayback};
use input::{HeldKey, PlaybackScroll, SeekJump};
use interactive::InteractiveState;
use layout::NarrowContentTab;
use media::{MediaState, ResolvedPlayback};
use mode::{LayoutChoice, PlaybackKind, PlaybackMode};
use offline::LocalInfo;
pub use pgc::{SeasonEvent, SeasonPlayback};
use screenshot::Screenshot;
use seek::SeekInput;
use segments::Segments;
use startup::{PrefetchedCatalog, fetch_catalog, resolve_catalog, traced};
use subtitles::Subtitles;
use timeline::Timeline;
use video::VideoTools;
use watched::{PlaybackItem, WatchedPlayback};

const SAVE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum StartPosition {
    Beginning,
    Link(Duration),
    Resume(Duration),
}

impl StartPosition {
    fn time(self) -> Option<Duration> {
        match self {
            Self::Beginning => None,
            Self::Link(position) | Self::Resume(position) => Some(position),
        }
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct PlaybackStart {
    cid: NonZeroU64,
    part: NonZeroU32,
    position: StartPosition,
}

pub enum Deactivation {
    Continued(Presentation),
    Suspended,
    Stopped,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct RestartPlayback {
    start: Start,
    selection: Option<PlaybackStart>,
    private: bool,
}

impl PlaybackStart {
    fn resolve(
        detail: &VideoDetail,
        link: &VideoLink,
        saved: Option<ResumePoint>,
    ) -> Result<Self, String> {
        if !detail.interactive
            && let Some(saved) = saved
            && link.start.is_none()
            && link.part.is_none_or(|number| number == saved.part)
            && let Ok(part) = detail.part(Some(saved.part))
            && part.cid == saved.cid
        {
            return Ok(Self {
                cid: part.cid,
                part: part.number,
                position: StartPosition::Resume(saved.position),
            });
        }
        let part = detail.part(link.part)?;
        Ok(Self {
            cid: part.cid,
            part: part.number,
            position: link.start.map_or(StartPosition::Beginning, StartPosition::Link),
        })
    }
}

const PLAYBACK_ACCOUNT_HINT: &str = "可仅将账号用于「视频取流」，推荐和观看记录可保持游客模式。";

#[derive(Clone)]
struct ReadyVideo {
    detail: Arc<VideoDetail>,
    start: Result<PlaybackStart, String>,
    saved: Result<Option<ResumePoint>, String>,
    saved_revision: u64,
    metadata_saved: Option<NonZeroU32>,
}

impl ReadyVideo {
    fn new(detail: VideoDetail, link: &VideoLink, private: bool, cx: &gpui_kit::App) -> Self {
        let saved = if private {
            Ok(None)
        } else {
            Self::read_position(&detail.bvid, cx)
        };
        let start = PlaybackStart::resolve(&detail, link, saved.as_ref().ok().copied().flatten());
        Self {
            detail: Arc::new(detail),
            start,
            saved,
            metadata_saved: None,
            saved_revision: AccountChanges::revision(cx, Purpose::History),
        }
    }

    fn read_position(bvid: &Bvid, cx: &gpui_kit::App) -> Result<Option<ResumePoint>, String> {
        if cx.global::<Incognito>().is_enabled() {
            return Ok(None);
        }
        watch::local_position(bvid, cx).map_err(|error| format!("无法读取本地播放进度。{error}"))
    }

    fn select_start(&mut self, link: &VideoLink) {
        self.start = self.start_for(link);
    }

    fn start_for(&self, link: &VideoLink) -> Result<PlaybackStart, String> {
        PlaybackStart::resolve(&self.detail, link, self.saved.as_ref().ok().copied().flatten())
    }

    fn save_position(&mut self, progress: WatchProgress, history: &LocalHistory) -> Option<String> {
        let Ok(start) = self.start else { return None };
        let position = position_of(progress);
        let point = ResumePoint { cid: start.cid, part: start.part, position };
        if progress != WatchProgress::Completed
            && let Ok(saved) = self.saved
            && if position.is_zero() {
                saved.is_none_or(|saved| saved.cid != point.cid)
            } else {
                saved == Some(point)
            }
        {
            return None;
        }
        self.saved = history
            .store()
            .and_then(|store| {
                match progress {
                    WatchProgress::At(_) => store.save_resume(&self.detail.bvid, point),
                    WatchProgress::Completed => {
                        store.save_guest_completion(&self.detail.bvid, start.cid, start.part)
                    }
                }
                .map_err(|error| error.to_string())
            })
            .map(|()| (!position.is_zero()).then_some(point))
            .map_err(|error| format!("无法保存本地播放进度。{error}"));
        self.saved.as_ref().err().cloned()
    }
}

struct Checkpoint {
    latest: Option<WatchProgress>,
    next_save: Instant,
}

impl Checkpoint {
    fn new() -> Self {
        Self {
            latest: None,
            next_save: Instant::now() + SAVE_INTERVAL,
        }
    }

    fn position(&self) -> Option<Duration> {
        self.latest.map(position_of)
    }

    fn update(&mut self, previous: &Status, current: &Status) -> Option<WatchProgress> {
        let position = current.confirmed_position?;
        if current.phase == Phase::Ended {
            self.latest = Some(WatchProgress::Completed);
            return (previous.phase != Phase::Ended || previous.confirmed_position.is_none())
                .then_some(WatchProgress::Completed);
        }
        if position.is_zero() && current.seek_revision == 0 {
            return None;
        }
        let progress = WatchProgress::At(position);
        self.latest = Some(progress);
        let now = Instant::now();
        if now >= self.next_save
            || (current.phase == Phase::Paused
                && (previous.phase != Phase::Paused
                    || previous.confirmed_position != current.confirmed_position))
            || (position.is_zero() && previous.seek_revision != current.seek_revision)
        {
            self.next_save = now + SAVE_INTERVAL;
            Some(progress)
        } else {
            None
        }
    }
}

trait StatusPresentation {
    fn presentation_changed(&self, next: &Self) -> bool;
}

impl StatusPresentation for Status {
    fn presentation_changed(&self, next: &Self) -> bool {
        self.phase != next.phase
            || self.duration != next.duration
            || self.seekable != next.seekable
            || self.seek_revision != next.seek_revision
            || self.confirmed_position.is_some() != next.confirmed_position.is_some()
            || self.display_size != next.display_size
            || self.info != next.info
            || self.subtitle_revision != next.subtitle_revision
            || self.subtitle_text != next.subtitle_text
            || self.subtitle_error != next.subtitle_error
            || self.speed != next.speed
            || self.super_resolution != next.super_resolution
            || self.supports_super_resolution != next.supports_super_resolution
    }
}

fn position_of(progress: WatchProgress) -> Duration {
    match progress {
        WatchProgress::At(position) => position,
        WatchProgress::Completed => Duration::ZERO,
    }
}

enum Progress {
    Following,
    Dragging(f64),
    Seeking { position: f64, revision: u64 },
}

impl Progress {
    fn position(&self, current: f64) -> f64 {
        match *self {
            Self::Following => current,
            Self::Dragging(position) | Self::Seeking { position, .. } => position,
        }
    }
}

#[derive(Clone, Copy)]
enum PlaybackLoad {
    New { start: Start, merge_resume: bool },
    AccountSwitch(Start),
}

enum Playback {
    Idle,
    Resolving(Start),
    Active {
        player: Box<dyn Player>,
        media_track: Box<media_session::Track>,
        status: Box<Status>,
        progress: Progress,
        checkpoint: Checkpoint,
        initial: media_core::playback::Start,
        quality_switch: Option<SharedString>,
        _updates: Task<()>,
    },
    Failed {
        error: RequestError,
        retry: Option<media_core::playback::Start>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContentAccess {
    Automatic,
    Requested,
}

impl Playback {
    fn failed(error: RequestError) -> Self {
        Self::Failed { error, retry: None }
    }
}

pub struct OpenRelated {
    pub card: VideoCard,
    pub action: RelatedAction,
}

#[derive(Clone, Copy)]
pub enum RelatedAction {
    Open,
    Play,
    ContinueInPlayer,
}

const COVER_FADE: Duration = Duration::from_millis(130);

fn detail_preview(
    link: &VideoLink,
    episode: Option<&Episode>,
    card: Option<VideoCard>,
) -> (Option<VideoCard>, Option<NonZeroU64>) {
    let episode = episode.filter(|episode| episode.link.id == link.id && episode.link.part == link.part);
    let card = card
        .filter(|card| link.id.bvid().as_deref() == Some(&card.bvid))
        .or_else(|| {
            let episode = episode?;
            let mut card = content_links::video_card_preview(
                link,
                &episode.title,
                "",
                None,
                episode.cover.as_deref(),
            )?;
            card.duration = episode.duration;
            Some(card)
        });
    (card, episode.and_then(|episode| episode.cid))
}

enum DetailMetadata {
    Video(Box<VideoDetail>, Option<PrefetchedCatalog>),
    Season(app_core::pgc::Season),
}

pub struct DetailView {
    shortcut_hints: ui_kit::ui::keycaps::ShortcutHints,
    list_hints: ui_kit::ui::keycaps::FixedHints,
    api: Application,
    mode: PlaybackMode,
    title_placement: PlaybackTitlePlacement,
    surface: PlaybackSurface,
    card: Option<VideoCard>,
    focus: FocusHandle,
    interaction_anchor: ScrollAnchor,
    episodes_anchor: ScrollAnchor,
    sidebar_anchor: ScrollAnchor,
    sidebar_panel: player::CachedPanel<Self>,
    player_sidebar_panel: player::CachedPanel<Self>,
    sidebar_scroll: ScrollHandle,
    sidebar_scroll_latch: ScrollLatch<ElementId>,
    episodes_focus: FocusHandle,
    sidebar_cursor: Option<SidebarRow>,
    reveal_related_row: std::rc::Rc<std::cell::Cell<bool>>,
    episode_scroll: UniformListScrollHandle,
    detail: Load<ReadyVideo>,
    media: MediaState,
    media_prefs: MediaPrefs,
    download_panel: Option<Entity<DownloadPanel>>,
    download_focus: FocusHandle,
    episode_queue: EpisodeQueue,
    sidebar_tab: Option<SidebarTab>,
    play_on_load: bool,
    return_playback: Option<RestartPlayback>,
    playback_scope: Option<ResumeScope>,
    history_pending: bool,
    history_poster: Option<HistoryPoster>,
    opening_cover: Option<Arc<gpui_kit::RenderImage>>,
    cover_fade: Option<Task<()>>,
    history_comments: Option<Arc<HistoryComments>>,
    playback: Playback,
    watch: Option<watch::Tracking>,
    watched: WatchedPlayback,
    startup_trace: Option<StartupTrace>,
    private_playback: bool,
    settings: PlaybackSettings,
    options: PlayerOptions,
    picture: options::Picture,
    current_rate: Option<u16>,
    repeat_current: Option<bool>,
    speed_hold: SpeedHold,
    pending_stage_click: Option<PendingStageClick>,
    held_key: HeldKey,
    pressed_keys: PressedKeys,
    speed_wheel: chrome::SpeedWheel,
    playback_scroll: PlaybackScroll,
    volume: VolumeControl,
    fullscreen: Fullscreen,
    overlay: player::overlay::ControlsOverlay,
    hint: ui::player::Hint,
    layout: LayoutChoice,
    player_window: PlayerWindow<Self>,
    screenshot: screenshot::Screenshot,
    cast: cast::Cast,
    paused_while_hidden: bool,
    control_menu: player::menu::ControlMenu<chrome::ControlPanel>,
    keyboard_picker: Option<chrome::KeyboardPicker>,
    settings_error: Option<String>,
    frame: Entity<VideoFrame>,
    slider: Entity<SliderState>,
    controls: Entity<chrome::ControlStrip>,
    controls_focus: FocusHandle,
    progress_meter: Entity<progress::ProgressMeter>,
    fullscreen_focus: FocusHandle,
    player_sidebar: player_sidebar::Sidebar,
    player_sidebar_focus: FocusHandle,
    player_related_scroll: ScrollHandle,
    control_picker_focus: FocusHandle,
    timer: Entity<shutdown::Timer>,
    seek_input: SeekInput,
    timeline: Timeline,
    segments: Segments,
    danmaku: DanmakuState,
    subtitles: Subtitles,
    interaction: InteractiveState,
    #[cfg(feature = "playback-test")]
    probe: Option<playback_test::Sample>,
    #[cfg(feature = "memory-soak")]
    pub on_detail_paint: Option<Box<dyn FnOnce()>>,
    seek_revision: u64,
    metadata_request: Option<Task<()>>,
    playback_request: Option<Task<()>>,
    prefetched_catalog: Option<PrefetchedCatalog>,
    next_episode: Option<startup::NextEpisode>,
    scroll: ScrollHandle,
    page_scroll_latch: ScrollLatch<ElementId>,
    scroll_mini_player: scroll_mini_player::ScrollMiniPlayer,
    comments: Option<Entity<CommentsView>>,
    narrow_content_tab: NarrowContentTab,
    narrow_tabs_focus: FocusHandle,
    comment_link: Option<(VideoId, CommentAnchor)>,
    comment_prefs: CommentPrefs,
    comment_width: FeedWidth,
    comment_resize: ui::width::WidthResize<()>,
    interactions: InteractionPrefs,
    video_prefs: VideoPrefs,
    related_filters: Filters,
    recommendations: ui_core::feed::BrowseIdentity,
    metadata_identity: ui_core::feed::BrowseIdentity,
    tools: VideoTools,
    content_width: f32,
    content_height: f32,
    sidebar_width: Option<f32>,
    palette: Palette,
    _slider_events: Subscription,
    _shutdown_events: Subscription,
    _watched_events: [Subscription; 7],
    _sponsor: Subscription,
    _input_events: [Subscription; 7],
}

pub struct CommentWidthChanged(pub FeedWidth);
impl EventEmitter<CommentWidthChanged> for DetailView {}
impl EventEmitter<SearchText> for DetailView {}
impl EventEmitter<OpenRelated> for DetailView {}
impl EventEmitter<DanmakuPreferences> for DetailView {}
impl EventEmitter<MediaChange> for DetailView {}
impl EventEmitter<SeasonEvent> for DetailView {}

impl DetailView {
    pub fn new(
        link: VideoLink,
        mut open: VideoOpen,
        timer: Entity<shutdown::Timer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let card = open
            .card
            .or_else(|| ui_core::feed::VideoIntent::card(&link.id, window, cx));
        let (card, hint) =
            detail_preview(&link, open.playlist.as_ref().map(|list| list.current()), card);
        open.card = card;
        let mut view = Self::build(PlaybackMode::vod(link), open, timer, window, cx);
        view.play_on_load |= view.options.autoplay;
        view.fetch_detail_with_hint(hint, window, cx);
        view
    }

    pub fn local(
        path: PathBuf,
        timer: Entity<shutdown::Timer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let view = Self::build(
            PlaybackMode::LocalFile { path, info: LocalInfo::new(cx) },
            VideoOpen { play_now: true, ..Default::default() },
            timer,
            window,
            cx,
        );
        cx.defer_in(window, |view, window, cx| {
            if std::mem::take(&mut view.play_on_load) {
                view.play(window, cx);
            }
        });
        view
    }

    pub fn season(
        (season, mut link): (SeasonPlayback, VideoLink),
        start: Option<Duration>,
        open: ui_core::content_links::SeasonOpen,
        timer: Entity<shutdown::Timer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        link.start = start;
        let mut view = Self::build(
            PlaybackMode::Season { link, playback: season },
            VideoOpen {
                play_now: start.is_some() || matches!(open, content_links::SeasonOpen::Resume(_)),
                ..Default::default()
            },
            timer,
            window,
            cx,
        );
        view.prepare_season_episode(cx);
        if matches!(open, ui_core::content_links::SeasonOpen::Episodes) {
            view.sidebar_tab = Some(SidebarTab::Season);
            if view.is_theater(window) && view.player_sidebar_episode_tab().is_some() {
                view.player_sidebar.show_episodes();
                view.focus_player_sidebar(window, cx);
            }
        }
        view.refresh_season_follow(false, cx);
        if view.play_on_load
            || (view.options.autoplay && !matches!(open, ui_core::content_links::SeasonOpen::Episodes))
        {
            view.play_on_load = true;
            cx.defer_in(window, |view, window, cx| {
                if std::mem::take(&mut view.play_on_load) {
                    view.play(window, cx);
                }
            });
        }
        view
    }

    fn build(
        mode: PlaybackMode,
        VideoOpen { card, playlist, anchor, play_now }: VideoOpen,
        timer: Entity<shutdown::Timer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let slider = cx.new(|_| SliderState::new().max(1.).step(0.));
        let progress_focus = cx.focus_handle().tab_stop(true);
        let owner = cx.weak_entity();
        let controls = cx.new(|cx| chrome::ControlStrip::new(owner, &slider, &progress_focus, cx));
        let controls_focus = cx.focus_handle();
        let slider_events = cx.subscribe_in(&slider, window, |view, _, event, window, cx| {
            if window.last_input_was_touch()
                && matches!(event, SliderEvent::Release(_))
                && !matches!(view.playback, Playback::Active { progress: Progress::Dragging(_), .. })
            {
                return;
            }
            view.scrub(event, cx);
            view.warm_finished_recommendations(cx);
            view.refresh_controls(window, cx);
            view.sync_progress(true, window, cx);
            if matches!(event, SliderEvent::Release(SliderValue::Single(_)))
                && !window.last_input_was_keyboard()
            {
                window.focus(&view.focus, cx);
            }
        });
        let focus = cx.focus_handle().tab_stop(true);
        window.focus(&focus, cx);
        let control_picker_focus = cx.focus_handle();
        let input_events = [
            cx.on_release(|view, cx| view.overlay.cursor.restore(cx)),
            cx.on_focus_in(&controls_focus, window, |view, window, cx| {
                view.refresh_controls(window, cx);
            }),
            cx.on_focus_out(&controls_focus, window, |view, _, window, cx| {
                view.refresh_controls(window, cx);
            }),
            cx.on_focus_out(&control_picker_focus, window, |view, _, window, cx| {
                if view.keyboard_picker.is_some()
                    || view.control_menu.active() == Some(chrome::ControlPanel::DanmakuStyle)
                {
                    view.close_control_panel();
                    view.show_controls(window, cx);
                    cx.notify();
                }
            }),
            cx.on_focus_out(&focus, window, |view, _, _, cx| view.player_focus_lost(cx)),
            cx.observe_window_activation(window, |view, window, cx| {
                if view.surface == PlaybackSurface::Page {
                    view.sync_online_viewers(window.is_visible() && window.is_window_active(), cx);
                }
                if !window.is_window_active() {
                    if view.keyboard_picker.is_some()
                        || view.control_menu.active() == Some(chrome::ControlPanel::DanmakuStyle)
                    {
                        view.close_control_panel();
                        cx.notify();
                    }
                    view.player_focus_lost(cx);
                }
                view.refresh_controls(window, cx);
            }),
            cx.observe_window_bounds(window, |view, window, cx| view.sync_menu_controls(window, cx)),
        ];
        let comment_link = anchor
            .zip(mode.video_link())
            .map(|(anchor, link)| (link.id.clone(), anchor));
        let media_prefs = cx.global::<CurrentSettings>().0.media.clone();
        let layout = mode.opening_layout(media_prefs.layouts);
        let volume = VolumeControl::new(media_prefs.volume, window, cx, Self::on_volume_action);
        let shutdown_events = cx.observe(&timer, |_, _, cx| cx.notify());
        let sponsor = cx.observe(&ui_core::sponsor::connection(cx), Self::sponsor_changed);
        let cloud_history = watch_sync::global(cx).clone();
        let watched_events = [
            cx.observe_global::<ui_core::danmaku::RuleSync>(Self::cloud_rules_changed),
            cx.observe_global::<ui_core::feed::PlatformBlocks>(|view, cx| {
                view.episode_queue.cancel_related();
                view.reset_related_videos();
                cx.notify();
            }),
            cx.observe_global::<ui_core::services::ReclaimCaches>(|view, _| view.next_episode = None),
            cx.observe_global::<Incognito>(Self::browse_context_changed),
            cx.observe_global::<AccountChanges>(Self::browse_context_changed),
            cx.observe_global::<WatchedCleared>(Self::watched_context_changed),
            cx.observe(&cloud_history, |view, _, cx| view.collection_sync_changed(cx)),
        ];
        let scroll = ScrollHandle::new();
        let sidebar_scroll = ScrollHandle::new();
        let mut view = Self {
            api: application(cx),
            mode,
            opening_cover: card
                .as_ref()
                .and_then(|card| ui::decoded_poster(card.cover.as_deref()?, cx)),
            cover_fade: None,
            title_placement: PlaybackTitlePlacement::Page,
            surface: PlaybackSurface::Page,
            card,
            focus,
            interaction_anchor: ScrollAnchor::for_handle(scroll.clone()),
            episodes_anchor: ScrollAnchor::for_handle(scroll.clone()),
            sidebar_anchor: ScrollAnchor::for_handle(sidebar_scroll.clone()),
            sidebar_panel: player::CachedPanel::new(cx, Self::page_sidebar),
            player_sidebar_panel: player::CachedPanel::new(cx, Self::player_sidebar_content),
            sidebar_scroll,
            sidebar_scroll_latch: ScrollLatch::default(),
            episodes_focus: cx.focus_handle().tab_stop(true),
            sidebar_cursor: None,
            reveal_related_row: Default::default(),
            episode_scroll: UniformListScrollHandle::new(),
            detail: Load::Loading,
            media: MediaState::default(),
            media_prefs,
            download_panel: None,
            download_focus: cx.focus_handle().tab_stop(true),
            episode_queue: EpisodeQueue::new(playlist, play_now),
            sidebar_tab: None,
            play_on_load: play_now,
            return_playback: None,
            playback_scope: None,
            history_pending: false,
            history_poster: None,
            history_comments: None,
            playback: Playback::Idle,
            watch: None,
            watched: WatchedPlayback::default(),
            startup_trace: None,
            private_playback: false,
            settings: PlaybackSettings::default(),
            options: PlayerOptions::default(),
            picture: options::Picture::default(),
            current_rate: None,
            repeat_current: None,
            speed_hold: SpeedHold::default(),
            pending_stage_click: None,
            held_key: HeldKey::default(),
            pressed_keys: PressedKeys::default(),
            speed_wheel: chrome::SpeedWheel::default(),
            playback_scroll: PlaybackScroll::default(),
            volume,
            fullscreen: Fullscreen::default(),
            overlay: player::overlay::ControlsOverlay::default(),
            hint: ui::player::Hint::default(),
            layout,
            player_window: PlayerWindow::default(),
            screenshot: screenshot::Screenshot::default(),
            cast: cast::Cast::default(),
            paused_while_hidden: false,
            shortcut_hints: Default::default(),
            list_hints: Default::default(),
            control_menu: player::menu::ControlMenu::default(),
            keyboard_picker: None,
            settings_error: None,
            frame: cx.new(|_| VideoFrame::default()),
            slider,
            controls,
            controls_focus,
            progress_meter: cx.new(|_| progress::ProgressMeter::default()),
            fullscreen_focus: cx.focus_handle().tab_stop(true),
            player_sidebar: player_sidebar::Sidebar::default(),
            player_sidebar_focus: cx.focus_handle(),
            player_related_scroll: ScrollHandle::new(),
            control_picker_focus,
            timer,
            seek_input: SeekInput::new(window, cx),
            timeline: Timeline::default(),
            segments: Segments::default(),
            danmaku: DanmakuState::new(Default::default(), cx),
            subtitles: Subtitles::default(),
            interaction: InteractiveState::default(),
            #[cfg(feature = "playback-test")]
            probe: None,
            #[cfg(feature = "memory-soak")]
            on_detail_paint: None,
            seek_revision: 0,
            metadata_request: None,
            playback_request: None,
            prefetched_catalog: None,
            next_episode: None,
            scroll,
            page_scroll_latch: ScrollLatch::new(WheelLatch::KeepOuterUnderPointer),
            scroll_mini_player: scroll_mini_player::ScrollMiniPlayer::default(),
            comments: None,
            narrow_content_tab: NarrowContentTab::default(),
            narrow_tabs_focus: cx.focus_handle(),
            comment_link,
            comment_prefs: CommentPrefs::default(),
            comment_width: cx.global::<CurrentSettings>().0.player_comment_width,
            comment_resize: Default::default(),
            interactions: InteractionPrefs::default(),
            video_prefs: VideoPrefs::default(),
            related_filters: Filters::default(),
            recommendations: ui_core::feed::BrowseIdentity::recommendations(cx),
            metadata_identity: ui_core::feed::BrowseIdentity::playback(cx),
            tools: VideoTools::default(),
            content_height: 720.,
            content_width: f32::from(window.viewport_size().width),
            sidebar_width: None,
            palette: Palette::LIGHT,
            _slider_events: slider_events,
            _shutdown_events: shutdown_events,
            _watched_events: watched_events,
            _sponsor: sponsor,
            _input_events: input_events,
        };
        view.refresh_settings(cx);
        view.refresh_options(cx);
        view.fullscreen.on_start = ui_core::playback::AutoFullscreen::new(view.options.enter_fullscreen);
        view.init_file_information(cx);
        view
    }

    fn fetch_detail(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.fetch_detail_with_hint(None, window, cx);
    }

    fn fetch_detail_with_hint(
        &mut self,
        hint: Option<NonZeroU64>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.playback_kind().is_online() {
            return;
        }
        let Some(link) = self.mode.video_link().cloned() else {
            return;
        };
        self.history_pending = false;
        self.narrow_content_tab = NarrowContentTab::Comments;
        self.detail = Load::Loading;
        self.prefetched_catalog = None;
        self.reset_session_controls();
        self.tools = VideoTools::default();
        let trace = self.play_on_load.then(StartupTrace::begin).flatten();
        self.startup_trace = trace;
        if self.play_on_load || self.return_playback.is_some() {
            self.prepare_player(window, cx);
        }
        let api = self.api.clone();
        let id = link.id.clone();
        let start = link.start;
        let season_visit = self.mode.season_to_restore();
        let next = self.next_episode.take().filter(|next| next.matches(&link));
        let prepared = ui_core::feed::VideoIntent::detail(&id, window, cx);
        ui_core::feed::VideoIntent::clear(cx);
        let hint = hint
            .filter(|_| {
                self.play_on_load
                    && (start.is_some() || link.part.is_some() || !cx.global::<Incognito>().is_enabled())
            })
            .and_then(|cid| {
                let bvid = self.card.as_ref()?.bvid.clone();
                let cid = if start.is_some() || link.part.is_some() {
                    cid
                } else {
                    ReadyVideo::read_position(&bvid, cx)
                        .ok()?
                        .map_or(cid, |saved| saved.cid)
                };
                Some((bvid, cid))
            });
        let handle = window.window_handle();
        let executor = cx.background_executor().clone();
        let metadata = cx.background_executor().spawn_read(Priority::Playback, async move {
            let account = api.playback_account()?;
            if let Some(season) = season_visit {
                return api
                    .seasons()
                    .season(season.episode, account.cookie.as_ref())
                    .map(DetailMetadata::Season);
            }
            if let Some(next) = next
                && let Some(startup::PreparedEpisode { detail: Some(detail), catalog }) =
                    next.resolve().await
                && catalog.request.account == account
                && detail.matches_id(&id)
            {
                return Ok(DetailMetadata::Video(Box::new(detail), Some(catalog)));
            }
            let prefetched = hint.map(|(bvid, cid)| {
                PrefetchedCatalog::spawn(
                    CatalogRequest {
                        bvid,
                        cid,
                        episode: None,
                        episode_restriction: None,
                        account: account.clone(),
                        translation: None,
                    },
                    api.clone(),
                    trace,
                    &executor,
                    Priority::Playback,
                )
            });
            let prepared = match prepared {
                Some(task) => task
                    .await
                    .filter(|(reader, detail)| reader == &account && detail.matches_id(&id)),
                None => None,
            };
            let detail = traced(
                trace,
                StartupStage::DetailRequested,
                StartupStage::DetailResolved,
                StartupStage::DetailFailed,
                || {
                    if let Some((_, detail)) = prepared {
                        return Ok(detail);
                    }
                    api.catalog().detail_for_playback(
                        &id,
                        account.cookie.as_ref(),
                        account.authenticated,
                    )
                },
            )?;
            let season = detail
                .redirected_episode
                .map(|episode| {
                    api.seasons()
                        .season(SeasonLink::Episode(episode), account.cookie.as_ref())
                })
                .transpose()?;
            Ok(match season {
                Some(season) => DetailMetadata::Season(season),
                None => DetailMetadata::Video(Box::new(detail), prefetched),
            })
        });
        self.metadata_request = Some(cx.spawn(async move |view, cx| {
            let detail = metadata.await;
            let autoplay = view
                .update(cx, |view, cx| {
                    match detail {
                        Ok(DetailMetadata::Season(work)) => {
                            if let Some((mut season, mut link)) = SeasonPlayback::new(work) {
                                if let Some(visit) = view.mode.season_to_restore() {
                                    season.queue.set_order(visit.order);
                                }
                                link.start = start;
                                view.mode = PlaybackMode::Season { link, playback: season };
                                view.prepare_season_episode(cx);
                                view.refresh_season_follow(false, cx);
                            } else {
                                view.detail = Load::Failed(RequestError::Unavailable(
                                    "哔哩哔哩未提供所选分集的播放地址。".into(),
                                ));
                            }
                        }
                        Ok(DetailMetadata::Video(detail, prefetched)) => {
                            let video = ReadyVideo::new(*detail, &link, view.restart_is_private(), cx);
                            if view.play_on_load
                                && !video.detail.interactive
                                && let Ok(start) = video.start
                            {
                                view.prefetched_catalog = prefetched.filter(|prefetch| {
                                    prefetch.request.bvid == video.detail.bvid
                                        && prefetch.request.cid == start.cid
                                });
                            }
                            view.detail = Load::Ready(video);
                            view.update_lists(cx);
                            view.refresh_video_relation(cx);
                        }
                        Err(error) => view.detail = Load::Failed(error),
                    }
                    let ready = matches!(view.detail, Load::Ready(_));
                    if ready {
                        view.layout.resolve(view.playback_kind());
                    }
                    if !ready || matches!(&view.detail, Load::Ready(video) if video.start.is_err()) {
                        view.end_startup(StartupStage::PlaybackFailed);
                    }
                    cx.notify();
                    ready && (view.play_on_load || view.return_playback.is_some())
                })
                .unwrap_or(false);
            if autoplay {
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        if view.restart_if_ready(window, cx) {
                            view.play_on_load = false;
                        } else if std::mem::take(&mut view.play_on_load) {
                            view.play(window, cx);
                        }
                    });
                });
            }
        }));
        cx.notify();
    }

    fn play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history_pending {
            if let Some(restart) = &mut self.return_playback {
                restart.start.paused = false;
            } else {
                self.play_on_load = true;
            }
            self.activate(window, cx);
            return;
        }
        self.play_from(Start::default(), window, cx);
    }

    fn play_from(&mut self, mut start: Start, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.playback, Playback::Resolving(_) | Playback::Active { .. }) {
            return;
        }
        self.playback_scope = Some(ResumeScope::read(cx));
        if matches!(self.playback, Playback::Failed { retry: None, .. }) && self.private_playback
            || matches!(&self.detail, Load::Ready(video)
                if video.saved_revision != AccountChanges::revision(cx, Purpose::History))
        {
            self.refresh_position(cx);
        }
        if let Some(path) = self.mode.file_path() {
            let title = local_title(path);
            let source = Source::File(path.to_owned());
            let retry = match self.playback {
                Playback::Failed { retry, .. } => retry,
                _ => None,
            };
            let start = retry.unwrap_or(start);
            let item = PlaybackItem::file(path);
            self.private_playback =
                cx.global::<Incognito>().is_enabled() || (retry.is_some() && self.private_playback);
            if self.surface == PlaybackSurface::Page {
                window.focus(&self.focus, cx);
            }
            self.watched.select(item);
            self.start_player(source, title, start, None, window, cx);
            return;
        }
        let Load::Ready(video) = &self.detail else {
            return;
        };
        let Ok(selection) = video.start else {
            return;
        };
        let bvid = video.detail.bvid.clone();
        if let Some(link) = self.mode.video_link_mut()
            && link.start == Some(Duration::ZERO)
        {
            link.start = None;
        }
        if video.detail.interactive {
            self.play_interactive(bvid, selection.cid, window, cx);
        } else {
            let merge_resume =
                start.position.is_none() && !matches!(selection.position, StartPosition::Link(_));
            start.position = start.position.or_else(|| selection.position.time());
            self.load_media(bvid, selection.cid, PlaybackLoad::New { start, merge_resume }, window, cx);
        }
    }

    fn play_media(
        &mut self,
        bvid: Bvid,
        cid: NonZeroU64,
        start: Start,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_media(bvid, cid, PlaybackLoad::New { start, merge_resume: false }, window, cx);
    }

    fn load_media(
        &mut self,
        bvid: Bvid,
        cid: NonZeroU64,
        load: PlaybackLoad,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let prefetched = self.prefetched_catalog.take();
        let next = self
            .next_episode
            .take()
            .filter(|next| self.mode.video_link().is_some_and(|link| next.matches(link)));
        let Load::Ready(video) = &self.detail else {
            return;
        };
        let title = video.detail.title.clone();
        let aid = video.detail.aid();
        let episode = self.mode.season().and_then(SeasonPlayback::playback_episode);
        let episode_restriction = self.mode.season().and_then(|season| season.episode().restriction);
        let local = if self.playback_kind().is_offline() {
            let Some(entry) = self.cached_entry(cx).cloned() else {
                self.playback = Playback::failed(RequestError::Unavailable("本集缓存已删除。".into()));
                cx.notify();
                return;
            };
            Some(entry)
        } else {
            None
        };
        let switching = matches!(load, PlaybackLoad::AccountSwitch(_));
        let (start, retry, merge_resume) = match load {
            PlaybackLoad::AccountSwitch(start) => (start, Some(start), false),
            PlaybackLoad::New { start, merge_resume } => {
                let retry = match self.playback {
                    Playback::Failed { retry, .. } => retry,
                    _ => None,
                };
                (retry.unwrap_or(start), retry, merge_resume && retry.is_none())
            }
        };
        let watch_plan = (self.playback_kind().supports_online_history_sync()
            && !video.detail.interactive
            && !cx.global::<Incognito>().is_enabled()
            && !(retry.is_some() && self.private_playback))
            .then(|| {
                watch::Plan::new(
                    &video.detail,
                    cid,
                    self.mode.video_link().is_some_and(|link| link.part.is_some()),
                    merge_resume,
                    cx,
                )
            });
        let resume_online = self.playback_kind().is_online()
            && retry.is_none()
            && cx.global::<Incognito>().is_enabled()
            && !video.detail.interactive
            && start.position.is_none();
        let parts = video.detail.parts();
        let part_candidates = if resume_online
            && episode.is_none()
            && self.mode.video_link().is_some_and(|link| link.part.is_none())
            && parts.len() > 1
        {
            parts.iter().map(|part| (part.cid, part.number)).collect()
        } else {
            Vec::new()
        };
        let lookup_part = !part_candidates.is_empty();
        let watch_revision = watch_plan
            .as_ref()
            .map(watch::Plan::revision)
            .or_else(|| resume_online.then(|| AccountChanges::revision(cx, Purpose::History)));
        let resolve_context = lookup_part || watch_plan.as_ref().is_some_and(watch::Plan::can_merge);
        if let Some(mut tracking) = self.watch.take() {
            tracking.flush(cx);
        }
        self.cancel_player_input(cx);
        self.volume.reset_input();
        self.paused_while_hidden = false;
        if switching {
            self.fullscreen.on_start.cancel();
        }
        self.cancel_segment_preview();
        self.release_segment_effects();
        self.save_watched(true, cx);
        self.watched.break_continuity();
        if switching || retry.is_some() {
            self.hold_frame(window, cx);
        } else {
            self.frame.update(cx, |frame, cx| frame.clear(Some(window), cx));
            self.slider.update(cx, |slider, cx| slider.set_value(0., window, cx));
        }
        self.playback = Playback::Resolving(start);
        if self.surface == PlaybackSurface::Page
            && !self.player_sidebar_open()
            && !player::input::editing_input(window)
        {
            window.focus(&self.focus, cx);
        }
        let api = self.api.clone();
        let profile = self.media_prefs.stream.clone();
        if retry.is_none() {
            self.media.clear_streams();
            self.private_playback = cx.global::<Incognito>().is_enabled();
        }
        if switching {
            self.media.cancel_translation();
        }
        let translation = self.media.selected_translation();
        let trace = self.startup_trace.or_else(StartupTrace::begin);
        self.startup_trace = trace;
        self.prepare_player(window, cx);
        let request_bvid = bvid.clone();
        let executor = cx.background_executor().clone();
        let media = cx.background_executor().spawn_read(Priority::Playback, async move {
            match local {
                Some(entry) => {
                    let item = entry.key();
                    api.offline()
                        .media(&entry)
                        .map(|media| {
                            (ResolvedPlayback::Local(Box::new(media)), item.bvid, item.cid, None, None)
                        })
                        .map_err(|error| RequestError::Retryable(format!("无法读取缓存媒体。{error}")))
                }
                None => {
                    let account = api.playback_account()?;
                    let request_for =
                        |account: app_core::accounts::PlaybackAccount, cid| CatalogRequest {
                            bvid: request_bvid.clone(),
                            cid,
                            episode,
                            episode_restriction,
                            translation: translation
                                .as_ref()
                                .filter(|(uid, _)| *uid == account.uid)
                                .map(|(_, language)| language.clone()),
                            account,
                        };
                    let prefetched = match next {
                        Some(next) => next.resolve().await.map(|prepared| prepared.catalog),
                        None => prefetched,
                    };
                    let prefetched = prefetched.or_else(|| {
                        resolve_context.then(|| {
                            PrefetchedCatalog::spawn(
                                request_for(account.clone(), cid),
                                api.clone(),
                                trace,
                                &executor,
                                Priority::Playback,
                            )
                        })
                    });
                    let watch = match watch_plan {
                        Some(plan) => plan.resolve(&api, &executor).await,
                        None => None,
                    };
                    let history = resume_online
                        .then(|| api.playback_account_for(Purpose::History).ok())
                        .flatten()
                        .filter(|account| account.authenticated);
                    let last_part = if lookup_part {
                        history
                            .as_ref()
                            .and_then(|account| account.cookie.as_ref())
                            .and_then(|cookie| {
                                api.subtitles()
                                    .last_watched_part(&request_bvid, cid, cookie)
                                    .ok()
                                    .flatten()
                            })
                            .and_then(|last_cid| {
                                part_candidates.into_iter().find(|&(part_cid, _)| part_cid == last_cid)
                            })
                    } else {
                        None
                    };
                    if let Some(trace) = trace {
                        trace.mark(StartupStage::ResumeResolved);
                    }
                    let selected = watch.as_ref().and_then(|watch| watch.resume).map_or_else(
                        || last_part.map_or(cid, |(cid, _)| cid),
                        |selection| selection.cid,
                    );
                    let account = if resolve_context {
                        api.playback_account()?
                    } else {
                        account
                    };
                    let request = request_for(account, selected);
                    let mut catalog = resolve_catalog(prefetched, &request, trace, || {
                        fetch_catalog(&request, &api, trace)
                    })
                    .await?;
                    if resume_online
                        && !history.is_some_and(|account| account.uid == catalog.account_uid)
                    {
                        catalog.resume_position = None;
                    }
                    Ok((
                        ResolvedPlayback::Online(Box::new(catalog), profile),
                        request.bvid,
                        request.cid,
                        last_part,
                        watch,
                    ))
                }
            }
        });
        if !resume_online && !resolve_context {
            self.prefetch_danmaku_target(start.position.unwrap_or_default(), cx);
        }
        if !resolve_context && self.playback_kind() != PlaybackKind::OfflineAudio {
            self.load_playback_context(&bvid, aid, cid, episode.is_some(), cx);
        }
        let mut owner = PlaybackWindow::new(window, cx);
        self.playback_request = Some(cx.spawn_in(window, async move |view, cx| {
            let media = media.await;
            if let Some(trace) = trace {
                trace.mark(StartupStage::MediaReceived);
            }
            owner.reattach(cx).await;
            let _ = update_in_owner_window(&view, cx, |view, window, cx| {
                match media {
                    Ok((media, bvid, cid, last_part, mut watch)) => {
                        let account_changed = watch_revision.is_some_and(|revision| {
                            revision != AccountChanges::revision(cx, Purpose::History)
                        });
                        if account_changed
                            || watch
                                .as_ref()
                                .is_some_and(|decision| !decision.tracking.load_is_current(cx))
                        {
                            if merge_resume || resume_online {
                                view.playback = Playback::Idle;
                                view.refresh_position(cx);
                                view.play_from(Start { position: None, ..start }, window, cx);
                                return;
                            }
                            watch = None;
                        }
                        let mut start = start;
                        let watch_resume = watch.as_ref().and_then(|decision| decision.resume);
                        if let Some(selection) = watch_resume {
                            start.position = selection.position.time();
                        }
                        if let ResolvedPlayback::Online(catalog, _) = &media {
                            if episode.is_some() {
                                view.set_pgc_segments(catalog.pgc_segments.clone());
                            }
                            if resume_online {
                                start.position = catalog.resume_position;
                            }
                            start.position = catalog.access.start_position(start.position);
                        }
                        let selected_part = watch_resume
                            .map(|selection| (selection.cid, selection.part))
                            .or(last_part);
                        if let Some((cid, part)) = selected_part
                            && let Load::Ready(video) = &mut view.detail
                        {
                            video.start = Ok(PlaybackStart {
                                cid,
                                part,
                                position: start
                                    .position
                                    .map_or(StartPosition::Beginning, StartPosition::Resume),
                            });
                            view.update_lists(cx);
                        }
                        if resolve_context {
                            view.load_playback_context(&bvid, aid, cid, episode.is_some(), cx);
                        }
                        let source = view.media.resolve(
                            media,
                            &cx.global::<CurrentSettings>().0.media,
                            &view.api,
                        );
                        if watch.as_ref().is_some_and(|decision| decision.conflict) {
                            window.push_notification(
                                "本机和 B 站的观看进度都有更新，本次从本机进度继续。",
                                cx,
                            );
                        }
                        view.watch = watch.map(|decision| decision.tracking);
                        view.watched
                            .select(PlaybackItem::Versioned(WatchedMedia::Part { bvid, cid }));
                        view.start_player(source, title, start, None, window, cx);
                    }
                    Err(error) => {
                        view.end_startup(StartupStage::PlaybackFailed);
                        view.clear_timeline(cx);
                        if switching {
                            view.media.clear_streams();
                        }
                        view.playback = Playback::Failed { error, retry };
                    }
                };
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn load_playback_context(
        &mut self,
        bvid: &Bvid,
        aid: Option<NonZeroU64>,
        cid: NonZeroU64,
        episodic: bool,
        cx: &mut Context<Self>,
    ) {
        self.load_subtitle_tracks(bvid, aid, cid, cx);
        if self.playback_kind().is_offline() {
            self.load_cached_timeline(cx);
        } else if self.playback_kind().supports_online_timeline() {
            self.select_segment_video(bvid.clone(), cid, episodic, cx);
            self.load_timeline(bvid.clone(), cid, aid, cx);
        }
    }

    fn system_media_metadata(&self, title: String) -> media_session::Metadata {
        if let Some(season) = self.mode.season() {
            let episode = season.episode();
            return media_session::Metadata {
                title: format!("{} · {}", season.work.title, episode.title).into(),
                artist: None,
                cover_url: episode
                    .cover
                    .as_deref()
                    .or(season.work.cover.as_deref())
                    .map(Into::into),
            };
        }
        let detail = match &self.detail {
            Load::Ready(video) if !self.playback_kind().is_local_file() => Some(&video.detail),
            _ => None,
        };
        media_session::Metadata {
            title: title.into(),
            artist: detail.map(|detail| detail.owner.as_str().into()),
            cover_url: detail.and_then(|detail| detail.cover.as_deref()).map(Into::into),
        }
    }

    fn player_options(
        &self,
        start: Start,
        window: &Window,
        cx: &Context<Self>,
    ) -> media_core::playback::Options {
        let mut output = self.media_prefs.output(false, self.super_resolution(cx));
        output.volume = self.player_volume();
        media_core::playback::Options {
            start,
            mode: if self.media.audio_only {
                media_core::playback::Mode::Audio
            } else {
                media_core::playback::Mode::Video
            },
            video: self.video_options(),
            output,
            target: window.video_target(),
            startup_trace: self.startup_trace,
        }
    }

    fn prepare_player(&self, window: &Window, cx: &Context<Self>) {
        if self.playback_kind().is_online() && !self.media.audio_only {
            let options = self.player_options(Start::default(), window, cx);
            if let Err(error) =
                playback_backend(cx).prepare_video(options, self.api.catalog().user_agent())
            {
                eprintln!("无法预先初始化视频播放器（{error}）");
            }
        }
    }

    fn hold_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.media.audio_only {
            self.frame.update(cx, |frame, cx| frame.clear(Some(window), cx));
        } else if let Playback::Active { status, .. } = &self.playback {
            if self.cover_fade.take().is_some() {
                self.opening_cover = None;
            }
            self.frame.update(cx, |frame, cx| frame.hold(status.display_size, cx));
        }
    }

    fn start_player(
        &mut self,
        source: Source,
        title: String,
        start: media_core::playback::Start,
        quality_switch: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cancel_player_input(cx);
        if self.media.audio_only {
            self.danmaku.release_overlay(cx);
        } else if self.playback_kind().supports_danmaku_controls() {
            self.start_danmaku(start.position.unwrap_or_default(), cx);
        }
        self.startup_trace = self.startup_trace.or_else(StartupTrace::begin);
        let options = self.player_options(start, window, cx);
        let mode = options.mode;
        let previous_checkpoint = match &self.playback {
            Playback::Active { checkpoint, .. } => checkpoint.latest,
            _ => None,
        };
        self.cancel_segment_preview();
        self.release_segment_effects();
        self.watched.start(start);
        self.hold_frame(window, cx);
        self.playback = Playback::Idle;
        let online = matches!(source, Source::Online(_));
        self.playback = match playback_backend(cx).start(
            source,
            title.clone(),
            options,
            application(cx).catalog().user_agent(),
        ) {
            Ok((player, mut updates)) => {
                if !self.media.audio_only {
                    if !self.player_window.in_pip() {
                        VideoFrame::bind_display(&self.frame, player.as_ref(), window, cx);
                    }
                    #[cfg(feature = "playback-test")]
                    if let Some(sample) = &mut self.probe {
                        sample.player_started = true;
                        player.output_gate().set_video_visible(true);
                    }
                    self.subtitles.restore(player.as_ref());
                }
                let mut checkpoint = Checkpoint::new();
                checkpoint.latest = previous_checkpoint;
                let media_track = media_session::Track::new(
                    self.system_media_metadata(title),
                    self.surface == PlaybackSurface::Page,
                    mode,
                    player.as_ref(),
                    window,
                    cx,
                    Self::media_command,
                )
                .with_online_playback(online, cx);
                let mut owner = PlaybackWindow::new(window, cx);
                let track_id = media_track.id();
                Playback::Active {
                    player,
                    media_track: Box::new(media_track),
                    status: Box::default(),
                    progress: Progress::Following,
                    checkpoint,
                    initial: start,
                    quality_switch,
                    _updates: cx.spawn_in(window, async move |view, cx| {
                        while let Some(update) = updates.next().await {
                            owner.reattach(cx).await;
                            let received = update_in_owner_window(&view, cx, |view, window, cx| {
                                view.receive(update, window, cx);
                            });
                            if received.is_err() {
                                return;
                            }
                        }
                        owner.reattach(cx).await;
                        let _ = update_in_owner_window(&view, cx, |view, _, _| {
                            if let Playback::Active { media_track, .. } = &mut view.playback
                                && media_track.id() == track_id
                            {
                                media_track.release_resources();
                            }
                        });
                    }),
                }
            }
            Err(error) => {
                self.end_startup(StartupStage::PlaybackFailed);
                self.clear_timeline(cx);
                Playback::Failed {
                    error: RequestError::Retryable(format!("无法启动播放器（{error}）。")),
                    retry: Some(start),
                }
            }
        };
        cx.notify();
    }

    fn end_startup(&mut self, stage: StartupStage) -> Option<StartupTrace> {
        let trace = self.startup_trace.take()?;
        trace.mark(stage);
        Some(trace)
    }

    #[cfg(any(feature = "memory-soak", feature = "playback-test"))]
    pub fn sample_status(&self) -> Option<&media_core::playback::Status> {
        match &self.playback {
            Playback::Active { status, .. } => Some(status),
            _ => None,
        }
    }

    pub fn focus_player(&self, window: &Window, cx: &mut Context<Self>) {
        if let Playback::Active { media_track, .. } = &self.playback {
            media_track.focus(window, cx);
        }
    }

    #[cfg(target_os = "linux")]
    pub fn set_video_window(&self, window: Option<&Window>, cx: &App) {
        if let Playback::Active { player, .. } = &self.playback
            && !self.media.audio_only
            && !self.player_window.in_pip()
        {
            VideoFrame::set_window(&self.frame, player.as_ref(), window, cx);
        }
    }

    pub fn keyboard_focus(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn is_theater(&self, window: &Window) -> bool {
        self.layout.is_theater() && self.theater_available(window)
    }

    fn theater_available(&self, window: &Window) -> bool {
        self.surface == PlaybackSurface::Page
            && !self.is_player_fullscreen(window)
            && !self.media.audio_only
            && !self.player_window.in_pip()
            && (self.playback_kind().is_local_file()
                || self.layout.is_theater()
                || matches!(&self.detail, Load::Ready(video) if video.start.is_ok()))
    }

    fn toggle_theater(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_control_panel();
        self.layout.toggle();
        self.show_controls(window, cx);
        player::overlay::restore_after_shortcut(window, cx);
        self.scroll.set_offset(Default::default());
        if !window.last_input_was_keyboard() {
            window.focus(&self.focus, cx);
        }
        self.sync_menu_controls(window, cx);
        cx.notify();
    }

    pub fn set_layout(
        &mut self,
        width: f32,
        height: f32,
        title_placement: PlaybackTitlePlacement,
        palette: Palette,
        settings: &Settings,
        cx: &mut Context<Self>,
    ) {
        if self.content_width != width
            || self.content_height != height
            || self.title_placement != title_placement
            || self.palette != palette
            || self.comment_width != settings.player_comment_width
            || self.comment_prefs != settings.comments
            || self.interactions != settings.interactions
            || self.video_prefs != settings.video
        {
            self.content_width = width;
            self.content_height = height;
            self.title_placement = title_placement;
            self.palette = palette;
            self.comment_prefs = settings.comments.clone();
            self.comment_width = settings.player_comment_width;
            self.interactions = settings.interactions;
            self.video_prefs = settings.video.clone();
            cx.notify();
        }
    }

    pub fn set_related_filters(&mut self, filters: &Filters) {
        let previous = &self.related_filters;
        let changed = previous.apply_to_related != filters.apply_to_related
            || (filters.apply_to_related
                && (previous.titles != filters.titles
                    || previous.title_pattern.as_ref().map(|pattern| pattern.as_str())
                        != filters.title_pattern.as_ref().map(|pattern| pattern.as_str())
                    || previous.min_seconds != filters.min_seconds
                    || previous.min_views != filters.min_views));
        self.related_filters = filters.clone();
        if changed {
            self.reset_related_videos();
        }
    }

    pub fn has_external_presentation(&self) -> bool {
        self.player_window.in_pip()
            || self.media.audio_only
                && (self.play_on_load
                    || matches!(self.playback, Playback::Resolving(_) | Playback::Active { .. }))
    }

    pub fn activate(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.surface = PlaybackSurface::Page;
        if let Playback::Active { media_track, .. } = &self.playback {
            media_track.set_on_playback_page(true);
        }
        if self.history_pending
            && let Some(playback) = self.mode.cached_mut()
            && ui_downloads::global(cx).read(cx).opening()
        {
            playback.waiting_for_queue = true;
            return;
        }
        let history = std::mem::take(&mut self.history_pending);
        self.refresh_settings(cx);
        self.refresh_options(cx);
        self.refresh_video_relation(cx);
        self.refresh_season_follow(false, cx);
        self.request_collection_history(cx);
        if let Some(comments) = &self.comments {
            comments.update(cx, |comments, cx| comments.activate(cx));
        }
        if self.playback_kind().is_offline() && matches!(self.playback, Playback::Idle) {
            self.load_cached(cx);
        } else if history && self.playback_kind().is_online() && matches!(self.detail, Load::Loading) {
            self.fetch_detail(window, cx);
        } else if !history && matches!(self.playback, Playback::Idle) {
            self.refresh_position(cx);
        }
        if !self.danmaku_composer_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        if !self.restart_if_ready(window, cx)
            && history
            && (self.playback_kind().is_local_file() || matches!(self.detail, Load::Ready(_)))
            && std::mem::take(&mut self.play_on_load)
        {
            self.play(window, cx);
        }
        self.sync_playback_resources(window, cx);
        self.sync_menu_controls(window, cx);
        if window.is_window_active() {
            self.focus_player(window, cx);
        }
        cx.notify();
    }

    pub fn deactivate(
        &mut self,
        departure: Departure,
        can_suspend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Deactivation {
        if let Some(playback) = self.mode.cached_mut() {
            playback.waiting_for_queue = false;
        }
        self.comment_resize.cancel();
        let embeddable = match &self.playback {
            Playback::Resolving(_) => true,
            Playback::Active { status, .. } => !matches!(status.phase, Phase::Ended | Phase::Failed(_)),
            _ => false,
        };
        let presentation = departure
            .presentation(self.has_external_presentation(), embeddable && !self.previewing_segment());
        self.save_watched(true, cx);
        self.surface = PlaybackSurface::on_departure(presentation);
        if let Playback::Active { media_track, .. } = &self.playback {
            media_track.set_on_playback_page(false);
        }
        self.overlay.reset(cx);
        self.close_control_panel();
        self.sync_online_viewers(false, cx);
        if let Some(presentation) = presentation {
            self.cancel_player_input(cx);
            self.fullscreen = Fullscreen::default();
            self.player_sidebar.close();
            self.hint.clear();
            self.sync_playback_resources(window, cx);
            self.sync_menu_controls(window, cx);
            if presentation == Presentation::Embedded {
                self.end_cast(cx);
            }
            return Deactivation::Continued(presentation);
        }
        self.next_episode = None;
        let restart = self.restart_playback(cx);
        if can_suspend
            && let Some(restart) = restart
            && self.suspend_for_history(restart, window, cx)
        {
            return Deactivation::Suspended;
        }
        self.return_playback = restart;
        if restart.is_some() {
            self.stop_for_restart(Some(window), cx);
        } else {
            self.stop(Some(window), cx);
        }
        Deactivation::Stopped
    }

    fn detach_player_surface(&mut self, window: Option<&Window>, cx: &mut Context<Self>) {
        self.end_cast(cx);
        self.stop_player_window(window, cx);
        self.play_on_load = false;
        self.download_panel = None;
        self.cancel_player_input(cx);
        self.volume.reset_input();
        self.paused_while_hidden = false;
        self.fullscreen = Fullscreen::default();
        self.player_sidebar.close();
        self.overlay.reset(cx);
        self.hint.clear();
        self.clear_screenshot(cx);
        self.close_control_panel();
    }

    pub fn stop_background(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.surface = PlaybackSurface::Hidden;
        self.stop(window, cx);
    }

    pub fn stop(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.save_watched(true, cx);
        self.watched = WatchedPlayback::default();
        self.stop_player(window, cx);
    }

    fn stop_for_restart(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.save_watched(true, cx);
        self.watched.break_continuity();
        self.stop_player(window, cx);
    }

    fn stop_player(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.detach_player_surface(window.as_deref(), cx);
        self.cover_fade = None;
        self.opening_cover = None;
        self.clear_history_poster(window.as_deref_mut(), cx);
        self.episode_queue.cancel_related();
        self.next_episode = None;
        self.interaction = InteractiveState::default();
        self.clear_timeline(cx);
        self.clear_segments();
        self.danmaku.reset(cx);
        self.subtitles = Subtitles::default();
        let position = match &self.playback {
            Playback::Active { checkpoint, .. } => checkpoint.latest,
            _ => None,
        };
        self.playback_request.take();
        self.prefetched_catalog = None;
        self.playback = Playback::Idle;
        self.end_startup(StartupStage::PlaybackCancelled);
        self.media.clear_streams();
        self.media.reset_picture();
        self.frame.update(cx, |frame, cx| {
            frame.end_first_paint(StartupStage::PlaybackCancelled);
            frame.clear(window, cx);
        });
        if let Some(position) = position
            && let Some(error) = self.save_position(position, cx)
        {
            eprintln!("{error}");
        }
        if let Some(mut watch) = self.watch.take() {
            watch.flush(cx);
        }
        if std::mem::take(&mut self.private_playback)
            || matches!(&self.detail, Load::Ready(video)
            if video.saved_revision != AccountChanges::revision(cx, Purpose::History))
        {
            self.refresh_position(cx);
        } else if let Load::Ready(video) = &mut self.detail
            && let Some(link) = self.mode.video_link()
        {
            video.select_start(link);
        }
        cx.notify();
    }

    fn refresh_position(&mut self, cx: &mut Context<Self>) {
        if self.restart_is_private() {
            return;
        }
        let cached_position = self.playback_kind().is_offline().then(|| self.read_cached_position(cx));
        if let Load::Ready(video) = &mut self.detail
            && let Some(link) = self.mode.video_link()
        {
            video.saved =
                cached_position.map_or_else(|| ReadyVideo::read_position(&video.detail.bvid, cx), Ok);
            video.saved_revision = AccountChanges::revision(cx, Purpose::History);
            video.select_start(link);
            if self.playback_kind() == PlaybackKind::Vod {
                self.update_lists(cx);
            }
        }
    }

    pub fn incognito_changed(&mut self, cx: &mut Context<Self>) {
        let enabled = cx.global::<Incognito>().is_enabled();
        if matches!(self.playback, Playback::Idle | Playback::Failed { retry: None, .. }) {
            self.refresh_position(cx);
        } else if enabled {
            self.private_playback = true;
        }
        cx.notify();
    }

    fn save_position(&mut self, progress: WatchProgress, cx: &mut Context<Self>) -> Option<String> {
        if self.media.is_preview() || self.private_playback || cx.global::<Incognito>().is_enabled() {
            return None;
        }
        if self.playback_kind().is_offline() {
            return self.save_cached_position(position_of(progress), cx);
        }
        let Load::Ready(video) = &mut self.detail else {
            return None;
        };
        if !video.detail.interactive
            && let Ok(start) = &video.start
            && video.metadata_saved != Some(start.part)
            && !matches!(progress,WatchProgress::At(position) if position.is_zero())
        {
            let store = cx.global::<LocalHistory>().store();
            if let Ok(store) = store
                && let Ok(()) = store.save_metadata(&video.detail, start.part)
            {
                video.metadata_saved = Some(start.part);
            }
        }
        let error = if video.detail.interactive {
            None
        } else if let Some(watch) = &mut self.watch {
            video.saved = watch
                .save(progress, cx.global::<LocalHistory>())
                .map_err(|error| format!("无法保存本地播放进度。{error}"));
            video.saved.as_ref().err().cloned()
        } else {
            video.save_position(progress, cx.global::<LocalHistory>())
        };
        if error.is_none() {
            self.refresh_collection_history(cx);
        }
        error
    }

    fn receive(&mut self, update: Update, window: &mut Window, cx: &mut Context<Self>) {
        if self.waiting_in_hot_slot() {
            if update
                .status
                .as_ref()
                .is_some_and(|status| matches!(status.phase, Phase::Ended | Phase::Failed(_)))
            {
                SuspendedPlayback::forget(cx.entity_id(), cx);
                self.stop_for_restart(Some(window), cx);
            }
            return;
        }
        let previewing = self.previewing_segment();
        let trial = self.media.is_preview();
        if let Some(status) = update.status.as_ref().filter(|s| matches!(s.phase, Phase::Failed(_)))
            && self.fallback_quality(status, window, cx)
        {
            return;
        }
        let retry = update
            .status
            .as_ref()
            .filter(|status| matches!(status.phase, Phase::Failed(_)))
            .and_then(|_| self.selection_start());
        if !matches!(self.playback, Playback::Active { .. }) {
            return;
        }
        #[cfg(feature = "playback-test")]
        if let Some(sample) = &mut self.probe {
            sample.record(&update);
        }
        let mut first_frame = false;
        if let Some(frame) = update.frame {
            first_frame = self.frame.read(cx).current.is_none();
            if first_frame {
                self.clear_history_poster(Some(window), cx);
                if self.opening_cover.is_some() && !cx.reduce_motion() && !self.media.audio_only {
                    self.cover_fade = Some(cx.spawn(async move |view, cx| {
                        cx.background_executor().timer(COVER_FADE).await;
                        let _ = view.update(cx, |view, cx| {
                            view.opening_cover = None;
                            view.cover_fade = None;
                            cx.notify();
                        });
                    }));
                } else {
                    self.opening_cover = None;
                }
            }
            let trace = self.end_startup(StartupStage::FirstFrameReceived);
            let owner = cx.entity_id();
            self.frame.update(cx, |surface, cx| {
                surface.replace(Some(frame), window, cx);
                if first_frame || trace.is_some() {
                    surface.track_first_paint(trace, owner);
                }
            });
            if first_frame {
                self.load_timeline_after_draw(window, cx);
            }
            if first_frame && update.status.is_none() {
                self.sync_menu_controls(window, cx);
                cx.notify();
            }
        }
        let Some(current) = update.status else {
            return;
        };
        self.bind_watched(cx);
        let interaction_before = self.interaction.presentation(self.playback_position());
        let manual_segment_before = self.manual_segment();
        let seek_before = self.seek_revision;
        let Playback::Active { status, progress, checkpoint, .. } = &mut self.playback else {
            return;
        };
        let awaiting_seek = matches!(*progress, Progress::Seeking { revision, .. }
                if current.seek_revision < revision);
        let confirmed = current.confirmed_position.is_some() && !awaiting_seek;
        if confirmed
            && matches!(current.phase, Phase::Playing | Phase::Paused)
            && let Some(info) = &current.info
        {
            self.api.remember_vod_routes(info);
        }
        self.watched.observe(&current, awaiting_seek || previewing);
        if let Some(watch) = &mut self.watch {
            watch.observe(&current, confirmed && !previewing && !trial, cx);
        }
        let finished = confirmed
            && current.phase == Phase::Ended
            && (status.phase != Phase::Ended || status.confirmed_position.is_none());
        let started = self.fullscreen.on_start.take_on_start(&current.phase);
        let phase = current.phase.clone();
        let phase_changed = status.phase != phase;
        let transport_changed = status.presentation_changed(&current);
        let pip_progress_changed = self.player_window.in_pip()
            && (status.position != current.position || status.duration != current.duration);
        let stats_changed = self.control_menu.active() == Some(chrome::ControlPanel::Info)
            && (status.stats != current.stats || status.interpolation != current.interpolation);
        let interaction_status =
            (confirmed && self.interaction.active_cid().is_some()).then(|| current.clone());
        let position = if let Phase::Failed(message) = current.phase {
            let position = checkpoint.latest;
            self.frame.update(cx, |surface, cx| {
                surface.end_first_paint(StartupStage::PlaybackFailed);
                surface.hold(status.display_size, cx);
            });
            self.playback = Playback::Failed { error: RequestError::Retryable(message), retry };
            self.clear_timeline(cx);
            if let Some(position) = position
                && let Load::Ready(video) = &mut self.detail
                && let Ok(start) = &mut video.start
            {
                let position = position_of(position);
                start.position = if position.is_zero() {
                    StartPosition::Beginning
                } else {
                    StartPosition::Resume(position)
                };
            }
            position
        } else {
            let position = (confirmed && !previewing && !trial)
                .then(|| checkpoint.update(status, &current))
                .flatten();
            **status = current;
            if matches!(*progress, Progress::Seeking { revision, .. } if status.seek_revision >= revision)
            {
                *progress = Progress::Following;
            }
            position
        };
        self.sync_playback_resources(window, cx);
        if let Some(position) = position {
            self.save_position(position, cx);
        }
        self.save_watched(finished || matches!(phase, Phase::Failed(_)), cx);
        if matches!(phase, Phase::Failed(_)) {
            if let Some(watch) = &mut self.watch {
                watch.flush(cx);
            }
            self.end_startup(StartupStage::PlaybackFailed);
            self.cancel_player_input(cx);
            self.cancel_segment_preview();
            self.release_segment_effects();
            self.timer.update(cx, |timer, cx| timer.cancel_waiting(cx));
        } else if self.media.audio_only && !matches!(phase, Phase::Loading) {
            self.startup_trace = None;
        }
        if matches!(phase, Phase::Paused | Phase::Ended) {
            self.load_timeline_after_draw(window, cx);
        }
        let video_visible = !self.media.audio_only && self.frame.read(cx).visible();
        let danmaku_changed = if confirmed && !finished && video_visible {
            self.refresh_playback_danmaku(window, cx)
        } else {
            false
        };
        if started
            && !self.media.audio_only
            && !self.is_player_fullscreen(window)
            && self.player_window.allows_auto_fullscreen(self.surface, window)
        {
            self.toggle_fullscreen(window, cx);
        }
        if phase_changed {
            self.show_controls(window, cx);
        }
        if window.visibility() == WindowVisibility::Hidden && self.options.pause_hidden {
            self.visibility_changed(WindowVisibility::Hidden, cx);
        }
        if finished {
            self.cancel_player_input(cx);
        }
        let branching =
            interaction_status.is_some_and(|status| self.handle_interaction_status(&status, window, cx));
        if branching {
            self.cancel_segment_preview();
            self.release_segment_effects();
        } else {
            self.update_segments();
        }
        self.warm_finished_recommendations(cx);
        self.prepare_next_episode(cx);
        let behavior = self.end_behavior();
        if finished
            && !branching
            && !previewing
            && (self.timer.update(cx, |timer, cx| timer.finish_waiting(cx))
                || trial
                || !self.finish_episode(behavior, window, cx))
        {
            self.exit_fullscreen_on_completion(window, cx);
        }
        if let Playback::Active { status, media_track, .. } = &self.playback {
            let position = status.confirmed_position.filter(|_| confirmed);
            media_track.publish(
                status,
                position,
                !self.interaction_waiting(),
                self.menu_controls(window, cx),
                self.media_episode_neighbors(),
            );
        }
        let seeking = self.seek_revision != seek_before;
        let controls_changed = first_frame
            || transport_changed
            || stats_changed
            || seeking
            || danmaku_changed
            || self.previewing_segment() != previewing
            || self.manual_segment() != manual_segment_before
            || self.interaction.presentation(self.playback_position()) != interaction_before;
        if video_visible || self.media.audio_only {
            self.sync_progress(transport_changed || seeking, window, cx);
        }
        if controls_changed {
            cx.notify();
        } else if pip_progress_changed && video_visible {
            self.player_window.refresh(cx);
        }
    }

    fn playback_position(&self) -> f64 {
        match &self.playback {
            Playback::Active { status, .. } => status.position,
            _ => 0.,
        }
    }

    fn scrub(&mut self, event: &SliderEvent, cx: &mut Context<Self>) {
        if self.interaction_waiting() {
            return;
        }
        let Playback::Active { status, progress, .. } = &mut self.playback else {
            return;
        };
        match event {
            SliderEvent::Change(SliderValue::Single(value)) => {
                self.playback_scroll.seek_origin = None;
                *progress = Progress::Dragging(f64::from(*value) * status.duration);
                self.cancel_segment_preview();
                self.moving_segment_position();
            }
            SliderEvent::Release(SliderValue::Single(value)) => {
                let duration = status.duration;
                let position = f64::from(*value) * duration;
                let previous_revision = self.seek_revision;
                self.seek_to(position);
                if self.seek_revision != previous_revision
                    && let Playback::Active { progress: Progress::Seeking { position, .. }, .. } =
                        self.playback
                    && position < duration
                    && let Ok(position) = Duration::try_from_secs_f64(position)
                {
                    self.prefetch_danmaku_target(position, cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }

    fn toggle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.interaction_waiting() {
            return;
        }
        match &mut self.playback {
            Playback::Active { player, status, progress, .. } => match status.phase {
                Phase::Ended => {
                    self.playback_scroll.seek_origin = None;
                    self.episode_queue.cancel_related();
                    if self.interaction.active_cid().is_some() {
                        self.interaction = InteractiveState::default();
                        self.playback = Playback::Idle;
                        self.play(window, cx);
                        return;
                    }
                    self.private_playback = cx.global::<Incognito>().is_enabled();
                    self.watched.break_continuity();
                    self.seek_revision += 1;
                    let revision = self.seek_revision;
                    *progress = Progress::Seeking { position: 0., revision };
                    player.send(Command::Replay { revision });
                    cx.notify();
                }
                Phase::Playing | Phase::Paused | Phase::Buffering => {
                    player.send(Command::TogglePause);
                }
                _ => {}
            },
            Playback::Idle
            | Playback::Failed {
                error:
                    RequestError::Network(_) | RequestError::Retryable(_) | RequestError::InvalidResponse(_),
                ..
            } => self.play(window, cx),
            _ => {}
        }
    }

    fn media_command(&mut self, command: TrackCommand, window: &mut Window, cx: &mut Context<Self>) {
        let command = match command {
            TrackCommand::System(command) => command,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            TrackCommand::OutputDisconnected => {
                self.paused_while_hidden = false;
                if let Playback::Active { status, player, .. } = &self.playback
                    && matches!(status.phase, Phase::Loading | Phase::Playing | Phase::Buffering)
                {
                    player.send(Command::SetPaused(true));
                }
                return;
            }
            TrackCommand::Menu(MenuAction::PlayPause) => MediaCommand::Toggle,
            TrackCommand::Menu(action) => {
                self.run_media_menu(action, window, cx);
                return;
            }
        };
        let Playback::Active { status, player, .. } = &self.playback else {
            return;
        };
        if self.interaction_waiting() {
            return;
        }
        match command {
            MediaCommand::Play if status.phase == Phase::Ended => self.toggle(window, cx),
            MediaCommand::Play => player.send(Command::SetPaused(false)),
            MediaCommand::Pause => {
                self.paused_while_hidden = false;
                player.send(Command::SetPaused(true));
            }
            MediaCommand::Toggle => {
                if matches!(status.phase, Phase::Playing | Phase::Buffering) {
                    self.paused_while_hidden = false;
                }
                self.toggle(window, cx);
            }
            MediaCommand::Previous | MediaCommand::Next => {
                use app_core::system_media::{TrackButton, TrackButtonAction};
                use input::Direction::{Backward, Forward};
                let (button, direction, seconds) = if matches!(command, MediaCommand::Next) {
                    (TrackButton::Next, Forward, self.settings.seek_seconds)
                } else {
                    (TrackButton::Previous, Backward, -self.settings.seek_seconds)
                };
                let preference = cx.global::<CurrentSettings>().0.media.system_media.track_buttons;
                match preference.action(button, self.media_episode_neighbors(), status.seekable) {
                    Some(TrackButtonAction::Episode) => self.step_episode(direction, window, cx),
                    Some(TrackButtonAction::Seek) => self.seek(seconds, cx),
                    None => {}
                }
            }
            MediaCommand::SeekBy(seconds) => {
                self.seek_relative(seconds, cx);
            }
            MediaCommand::SeekTo(position) => {
                self.seek_to(position);
                cx.notify();
            }
        }
    }

    fn menu_controls(&self, window: &Window, cx: &App) -> MenuControls {
        let frame_ready = self.frame.read(cx).current.is_some();
        #[cfg(target_os = "macos")]
        let in_pip = self.player_window.in_pip();
        let video = !self.media.audio_only;
        MenuControls {
            muted: self.player_volume().level == 0,
            pip: self.player_window.menu_state(
                video
                    && frame_ready
                    && self.surface != PlaybackSurface::Embedded
                    && !self.is_player_fullscreen(window),
            ),
            danmaku: (self.playback_kind().supports_danmaku_controls() && video)
                .then_some(self.danmaku.is_enabled()),
            captions: self.captions_menu_state(),
            rate: Some(self.video_options().rate),
            #[cfg(target_os = "macos")]
            pinned: self.player_window.is_pinned(),
            #[cfg(target_os = "macos")]
            theater: (video && self.theater_available(window)).then_some(self.layout.is_theater()),
            #[cfg(target_os = "macos")]
            repeat: self.repeat_menu_state(),
            #[cfg(target_os = "macos")]
            copy_time_link: self.share_position().is_some(),
            #[cfg(target_os = "macos")]
            video: video.then(|| media_session::VideoMenuControls {
                screenshot: frame_ready,
                stats: self.surface == PlaybackSurface::Page && !in_pip && !self.controls_locked(window),
            }),
        }
    }

    fn sync_playback_resources(&mut self, window: &Window, cx: &App) {
        if let Playback::Active { media_track, status, .. } = &mut self.playback {
            let video_window = self.player_window.video_window(window, self.surface);
            media_track.sync_resources(status, video_window, cx);
        }
    }

    fn sync_menu_controls(&self, window: &Window, cx: &App) {
        if let Playback::Active { media_track, .. } = &self.playback {
            let state = self.menu_controls(window, cx);
            media_track.update_menu_controls(|controls| *controls = state);
        }
    }

    fn run_media_menu(&mut self, action: MenuAction, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.playback, Playback::Active { .. })
            || self.interaction_waiting()
            || self.menu_controls(window, cx).item(action) == MenuItemState::Unavailable
        {
            return;
        }
        match action {
            MenuAction::Mute => {
                self.on_volume_action(player::volume::VolumeAction::ToggleMute, window, cx)
            }
            MenuAction::PictureInPicture if self.player_window.in_pip() => self.player_window.leave(cx),
            MenuAction::PictureInPicture => self.enter_pip(window, cx),
            #[cfg(target_os = "macos")]
            MenuAction::Danmaku => self.toggle_danmaku(cx),
            #[cfg(target_os = "macos")]
            MenuAction::Captions => self.toggle_captions(cx),
            #[cfg(target_os = "macos")]
            MenuAction::Rate(rate) => self.set_shortcut_rate(rate, cx),
            #[cfg(target_os = "macos")]
            MenuAction::Pin => self.toggle_player_pin(window, cx),
            #[cfg(target_os = "macos")]
            MenuAction::Theater => self.toggle_theater(window, cx),
            #[cfg(target_os = "macos")]
            MenuAction::Repeat => self.toggle_repeat(cx),
            #[cfg(target_os = "macos")]
            MenuAction::Screenshot => self.save_screenshot(window, cx),
            #[cfg(target_os = "macos")]
            MenuAction::Rotate => self.rotate_clockwise(cx),
            #[cfg(target_os = "macos")]
            MenuAction::CopyTimeLink => {
                self.copy_time_link(window, cx);
            }
            #[cfg(target_os = "macos")]
            MenuAction::Stats => self.toggle_stats(window, cx),
            MenuAction::PlayPause => {}
        }
    }

    fn seek(&mut self, seconds: i32, cx: &mut Context<Self>) {
        self.seek_relative(f64::from(seconds), cx);
    }

    fn seek_relative(&mut self, seconds: f64, cx: &mut Context<Self>) -> Option<SeekJump> {
        let Playback::Active { status, progress, .. } = &self.playback else {
            return None;
        };
        let position = match *progress {
            Progress::Seeking { position, .. } => position,
            _ => status.position,
        };
        let target = self.seek_to(position + seconds);
        cx.notify();
        target.map(|to| SeekJump { from: position, to })
    }

    fn seek_to(&mut self, position: f64) -> Option<f64> {
        self.playback_scroll.seek_origin = None;
        if self.interaction_waiting() {
            return None;
        }
        self.cancel_segment_preview();
        self.moving_segment_position();
        if let Playback::Active { player, status, progress, .. } = &mut self.playback
            && status.duration > 0.
        {
            self.episode_queue.cancel_related();
            self.watched.break_continuity();
            let position = position.clamp(0., status.duration);
            self.seek_revision += 1;
            let revision = self.seek_revision;
            *progress = Progress::Seeking { position, revision };
            player.send(Command::SeekTo { position, revision });
            return Some(position);
        }
        None
    }
}

impl DetailView {
    fn comments_enabled(&self) -> bool {
        let kind = self.playback_kind();
        kind.supports_automatic_comments()
            && if kind == PlaybackKind::Vod {
                self.comment_prefs.show_video
            } else {
                self.comment_prefs.show_bangumi
            }
    }

    fn starting_video(&self, cx: &App) -> bool {
        !self.media.audio_only
            && match &self.playback {
                Playback::Idle => {
                    self.play_on_load
                        && match &self.detail {
                            Load::Ready(video) => video.start.is_ok(),
                            Load::Loading => true,
                            Load::Failed(_) => false,
                        }
                }
                Playback::Resolving(_) => true,
                Playback::Active { status, .. } => {
                    status.phase != Phase::Ended && self.frame.read(cx).waiting_for_first_paint()
                }
                Playback::Failed { .. } => false,
            }
    }

    fn comments_for_video(
        &mut self,
        width: f32,
        frame: &ScrollFrame<ElementId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<CommentsView>> {
        let comments = self.video_comments(ContentAccess::Automatic, window, cx)?;
        comments.update(cx, |comments, cx| {
            comments.set_presentation(CommentsPresentation::Page, cx);
            comments.set_page_scroll_frame(frame.clone());
            comments.set_layout(width, self.palette, &self.comment_prefs, self.interactions, cx);
        });
        Some(comments)
    }

    fn video_comment_target(&self) -> Option<(Subject, Option<CommentAnchor>)> {
        if !self.playback_kind().supports_comments() {
            return None;
        }
        let link = self.mode.video_link()?;
        let anchor = self
            .comment_link
            .as_ref()
            .filter(|(video, _)| video == &link.id)
            .map(|(_, anchor)| *anchor);
        if !self.comments_enabled() && anchor.is_none() {
            return None;
        }
        let Load::Ready(video) = &self.detail else {
            return None;
        };
        let subject = Subject { kind: SubjectKind::Video, oid: video.detail.aid()? };
        Some((subject, anchor))
    }

    fn video_comment_count(&self, cx: &App) -> Option<u64> {
        let (subject, _) = self.video_comment_target()?;
        let comments = self.comments.as_ref()?.read(cx);
        comments.total_count().filter(|_| comments.subject() == Some(subject))
    }

    fn video_comments(
        &mut self,
        access: ContentAccess,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<CommentsView>> {
        let (subject, anchor) = self.video_comment_target()?;
        let Load::Ready(video) = &self.detail else {
            return None;
        };
        if self
            .comments
            .as_ref()
            .is_none_or(|view| view.read(cx).subject() != Some(subject))
        {
            let automatic = matches!(access, ContentAccess::Automatic);
            if automatic
                && self.history_comments.is_none()
                && (self.history_pending || (anchor.is_none() && !self.tools.load_secondary_content))
            {
                return None;
            }
            let history = self.history_comments.take();
            let content = Content {
                subject,
                title: video.detail.title.clone(),
                owner: video.detail.owner_id,
                description: video.detail.description.clone(),
                emotes: Default::default(),
                episodes: Vec::new(),
            };
            let url = VideoLink {
                id: VideoId::Bv(video.detail.bvid.clone()),
                part: None,
                start: None,
            }
            .to_url();
            let owner = cx.weak_entity();
            let view = cx.new(|cx| {
                let mut comments = match &history {
                    Some(history) => CommentsView::inline_history(
                        content,
                        url,
                        anchor,
                        self.scroll.clone(),
                        history,
                        window,
                        cx,
                    ),
                    None => CommentsView::inline(content, url, anchor, self.scroll.clone(), window, cx),
                };
                if history.is_some() && (!self.history_pending || !automatic) {
                    comments.activate(cx);
                }
                let player = owner.clone();
                comments.set_timestamp_handler(move |seconds, window, cx| {
                    let _ = player.update(cx, |view, cx| view.seek_to_timestamp(seconds, window, cx));
                });
                comments.set_section_heading(move |count, window, cx| {
                    let view = owner.upgrade()?;
                    let view = view.read(cx);
                    (view.narrow_content_tab.visible(
                        view.narrow_page(window, cx),
                        true,
                        view.has_page_related(),
                    ) == Some(NarrowContentTab::Comments))
                    .then(|| view.narrow_content_tabs(count, owner.clone()).into_any_element())
                });
                comments.as_player_pane()
            });
            let mut count = view.read(cx).total_count();
            cx.observe(&view, move |view, comments, cx| {
                let next = comments.read(cx).total_count();
                if count != next {
                    count = next;
                    if view.player_sidebar_open() || view.narrow_content_tab == NarrowContentTab::Related
                    {
                        cx.notify();
                    }
                }
            })
            .detach();
            if anchor.is_some() && history.is_none() {
                self.narrow_content_tab = NarrowContentTab::Comments;
                let view = view.downgrade();
                window.on_next_frame(move |window, cx| {
                    let _ = view.update(cx, |comments, cx| comments.scroll_to_top(window, cx));
                });
            }
            self.comments = Some(view);
        }
        self.comments.clone()
    }

    fn description(&self, description: &str, cx: &Context<Self>) -> impl IntoElement {
        let text = div().text_sm().max_w(px(720.)).when_else(
            self.is_anime(),
            |text| {
                text.font_weight(gpui_kit::FontWeight::NORMAL)
                    .line_height(relative(1.65))
                    .text_color(rgb(self.palette.ink).opacity(0.82))
            },
            |text| text.line_height(relative(1.6)).text_color(rgb(self.palette.ink)),
        );
        if description.is_empty() {
            return text.child("暂无简介").into_any_element();
        }

        let view = cx.weak_entity();
        let open_link = view.clone();
        let body = if let Some(markup) = content_links::description_markup(description) {
            TextView::html("description-text", markup)
                .selectable(true)
                .on_link_click(move |link, _, window, cx| {
                    if let Some(seconds) =
                        link.strip_prefix("#time-").and_then(|value| value.parse().ok())
                    {
                        let _ =
                            open_link.update(cx, |view, cx| view.seek_to_timestamp(seconds, window, cx));
                    } else if let Some(url) = content_links::parse(link) {
                        window.dispatch_action(Box::new(OpenContentLink(url)), cx);
                    }
                })
                .into_any_element()
        } else {
            SelectableText::new("description-text", description.to_owned()).into_any_element()
        };
        text.id("video-description")
            .child(body)
            .context_menu(move |menu, window, cx| {
                let selected = TextSelection::selected_text(window, cx);
                let query = selected.trim();
                if query.is_empty() {
                    return menu;
                }

                let view = view.clone();
                let query = query.to_owned();
                menu.item(PopupMenuItem::new("复制").on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(selected.clone()));
                }))
                .item(PopupMenuItem::new("站内搜索").on_click(move |_, _, cx| {
                    let _ = view.update(cx, |_, cx| cx.emit(SearchText(query.clone())));
                }))
            })
            .into_any_element()
    }

    fn seek_to_timestamp(&mut self, seconds: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.seek_to_time(Duration::from_secs(seconds), window, cx);
        self.scroll.set_offset(Default::default());
        cx.notify();
    }

    fn seek_to_time(&mut self, position: Duration, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(&self.playback, Playback::Active { status, .. } if status.duration > 0.) {
            self.seek_to(position.as_secs_f64());
        } else if let Some(link) = self.share_link(self.selected_part(), Some(position)) {
            self.open_episode(link, window, cx);
        }
    }

    fn player_cover(&self) -> Option<&String> {
        let detail = match &self.detail {
            Load::Ready(video) => Some(&video.detail),
            _ => None,
        };
        self.card
            .as_ref()
            .filter(|card| detail.is_none_or(|detail| card.bvid == detail.bvid))
            .and_then(|card| card.cover.as_ref())
            .or_else(|| detail?.cover.as_ref())
    }

    fn player_poster(&self, cover: Option<&String>, fullscreen: bool) -> Div {
        if let Some(poster) = &self.history_poster {
            return div()
                .absolute()
                .inset_0()
                .child(img(poster.image.clone()).size_full().object_fit(if fullscreen {
                    ObjectFit::Cover
                } else {
                    ObjectFit::Contain
                }));
        }
        if let Some(image) = &self.opening_cover {
            return player::poster(img(image.clone()).size_full().object_fit(ObjectFit::Cover));
        }
        player::poster(self.player_cover_image(cover))
    }

    fn player_cover_image(&self, cover: Option<&String>) -> Div {
        match self.mode.cached() {
            Some(cached) => cache_cover(cached.cover.clone(), ObjectFit::Cover),
            None => ui::player_cover(cover),
        }
    }

    fn positioned_frame(
        &self,
        player: &dyn Player,
        status: &Status,
        layout: PlayerLayout,
        window: &Window,
        cx: &App,
    ) -> (Div, Size<Pixels>) {
        let (frame, picture) = render_frame(
            player,
            self.video_options().fit,
            status.display_size,
            &self.frame,
            layout.stage(),
            FrameOutput::Window(window),
            cx,
        );
        (
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(frame)
                .children(self.overlay.brightness.shade()),
            picture,
        )
    }

    fn player(&self, layout: PlayerLayout, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let size = layout.stage();
        let fullscreen_layout = layout.fullscreen();
        let fullscreen = fullscreen_layout.is_some();
        let theater = self.is_theater(window);
        let embedded = !fullscreen && !theater;
        let frame = if embedded {
            player::frame(self.palette.player()).w(px(size[0]))
        } else if fullscreen {
            div().relative().size_full()
        } else {
            div().relative().bg(rgb(player_color::STRIP))
        };
        let frame = frame.when(fullscreen, |frame| frame.size_full());
        if self.player_window.shows_placeholder() {
            return ui::theme::PlayerTheme::scope(frame.child(self.pip_placeholder(cx)), cx);
        }
        let start = match &self.detail {
            Load::Ready(video) => video.start.as_ref().ok().copied(),
            _ => None,
        };
        if start.is_none() && !self.playback_kind().is_local_file() {
            let stage = self.opening_stage(layout, window, cx).id("player-stage");
            return ui::theme::PlayerTheme::scope(frame.child(stage), cx);
        }
        let cover = self.player_cover();
        let card = div()
            .relative()
            .id(("player-surface", usize::from(fullscreen)))
            .hover_listener_mode(gpui_kit::HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|view, hovered, window, cx| {
                view.overlay.cursor.hovered = *hovered;
                if *hovered && !window.last_input_was_touch() {
                    view.show_controls(window, cx);
                } else {
                    view.refresh_controls(window, cx);
                }
            }))
            .on_mouse_move(cx.listener(|view, event, window, cx| {
                view.move_subtitle(event, cx);
                view.show_controls(window, cx);
            }))
            .capture_any_mouse_up(cx.listener(|view, event: &gpui_kit::MouseUpEvent, window, cx| {
                if event.button == MouseButton::Left && view.subtitles.dragging() {
                    view.finish_subtitle_drag(cx);
                    view.refresh_controls(window, cx);
                }
            }));
        let controls_width = fullscreen_layout
            .filter(|_| !self.media.audio_only)
            .map_or(size[0], |layout| layout.dock_width());
        self.controls
            .update(cx, |controls, _| controls.layout(controls_width, size[1], fullscreen));
        self.sync_progress(false, window, cx);
        let stage = player::stage(size[1], embedded)
            .id("player-stage")
            .when(embedded && !self.media.audio_only, |stage| {
                stage.on_prepaint(self.scroll_mini_player.observe_stage(&self.scroll))
            })
            .when(
                embedded && window.last_input_was_keyboard() && self.focus.is_focused(window),
                |stage| stage.border_1().border_color(rgb(self.palette.accent).opacity(0.7)),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, _, window, cx| window.focus(&view.focus, cx)),
            )
            .on_mouse_up(
                MouseButton::Middle,
                cx.listener(|view, _, window, cx| {
                    if !view.media.audio_only {
                        view.toggle_fullscreen(window, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .when(fullscreen, |stage| {
                stage.on_scroll(cx.listener(move |view, event: &ScrollEvent, window, cx| {
                    if view.player_scroll(event, size, window, cx) {
                        if event.source.is_trackpad() {
                            window.prevent_default();
                        }
                        cx.stop_propagation();
                    }
                }))
            });
        let held = self
            .frame
            .read(cx)
            .held(self.video_options().fit, size, FrameOutput::Window(window));
        let holding = held.is_some();
        let stage =
            stage
                .children(held)
                .when(matches!(self.playback, Playback::Failed { .. }), |stage| {
                    stage
                        .children(
                            (!holding && cover.is_some()).then(|| self.player_poster(cover, fullscreen)),
                        )
                        .child(div().absolute().inset_0().bg(gpui_kit::rgba(player_color::OVERLAY)))
                });
        let content = match &self.playback {
            Playback::Idle => {
                let hint = match start.map(|start| (start.position, start.part)) {
                    Some((StartPosition::Resume(position), _))
                        if !self.playback_kind().uses_numbered_resume_hint() =>
                    {
                        Some(format!("继续播放 · {}", timestamp(position.as_secs_f64())))
                    }
                    Some((StartPosition::Resume(position), part)) => {
                        Some(format!("继续播放第 {} P · {}", part, timestamp(position.as_secs_f64())))
                    }
                    _ if self.media.audio_only => Some("播放音频".into()),
                    _ => None,
                };
                stage
                    .children((!holding).then(|| self.player_poster(cover, fullscreen)))
                    .child(self.stage_clicks(cx))
                    .child(self.poster_play(hint, cx))
                    .into_any_element()
            }
            Playback::Resolving(_) => stage
                .children(
                    (!holding && (cover.is_some() || self.history_poster.is_some()))
                        .then(|| self.player_poster(cover, fullscreen)),
                )
                .child(player::Waiting::loading())
                .into_any_element(),
            Playback::Active { player, status, progress, .. }
                if status.phase == Phase::Ended
                    && matches!(progress, Progress::Following)
                    && !self.media.audio_only
                    && !self.interaction_waiting()
                    && !self.previewing_segment() =>
            {
                let frame = if self.frame.read(cx).current.is_some() {
                    self.positioned_frame(player.as_ref(), status, layout, window, cx).0
                } else {
                    self.player_poster(cover, fullscreen)
                };
                stage
                    .child(frame)
                    .child(self.playback_finished(layout, cx))
                    .into_any_element()
            }
            Playback::Active { status, .. } if self.media.audio_only => {
                let label = match status.phase {
                    Phase::Loading => "正在加载音频…",
                    Phase::Buffering => "正在缓冲音频…",
                    _ => "音频播放",
                };
                stage
                    .child(player::audio_card(
                        self.palette.player(),
                        self.player_cover_image(cover),
                        label,
                        match &self.detail {
                            Load::Ready(video) => Some(video.detail.title.clone()),
                            _ => None,
                        },
                    ))
                    .into_any_element()
            }
            Playback::Active { player, status, progress, quality_switch, .. } => {
                let waiting = player::Waiting::video(
                    &status.phase,
                    self.frame.read(cx).waiting_for_first_paint(),
                    quality_switch.as_ref(),
                );
                let (video, picture) =
                    self.positioned_frame(player.as_ref(), status, layout, window, cx);
                let danmaku_interaction = (self.controls_locked(window) || self.controls_shown(window))
                    .then(|| cx.weak_entity());
                let danmaku = self
                    .danmaku_overlay(status, progress, fullscreen, picture, danmaku_interaction, cx)
                    .map(|overlay| div().absolute().inset_0().child(overlay));
                stage
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            if !window.last_input_was_touch() {
                                view.begin_speed_hold(HoldTrigger::Pointer, window, cx);
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.release_speed_hold_from(HoldTrigger::Pointer, cx);
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|view, _, _, cx| {
                            view.release_speed_hold_from(HoldTrigger::Pointer, cx);
                        }),
                    )
                    .children(
                        (!holding
                            && self.frame.read(cx).current.is_none()
                            && (cover.is_some() || self.history_poster.is_some()))
                        .then(|| self.player_poster(cover, fullscreen)),
                    )
                    .child(video)
                    .children(self.cover_fade.as_ref().map(|_| {
                        self.player_poster(cover, fullscreen).with_animation(
                            "opening-cover",
                            Animation::new(COVER_FADE)
                                .with_easing(gpui_kit::base::animation::ease_out_cubic),
                            |poster, progress| poster.opacity(1. - progress),
                        )
                    }))
                    .child(self.stage_clicks(cx))
                    .children(danmaku)
                    .child(waiting)
                    .children(self.speed_hold.applied().then(|| {
                        div()
                            .absolute()
                            .top_4()
                            .left_0()
                            .right_0()
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .rounded_md()
                                    .px_3()
                                    .py_2()
                                    .bg(gpui_kit::rgba(player_color::OVERLAY))
                                    .text_color(rgb(player_color::INK))
                                    .child(format!("长按 {}", rate_label(self.hold_rate()))),
                            )
                    }))
                    .into_any_element()
            }
            Playback::Failed {
                error:
                    error @ (RequestError::Network(_)
                    | RequestError::Retryable(_)
                    | RequestError::InvalidResponse(_)),
                ..
            } => stage
                .child(
                    ui::status(Palette::DARK, ui::Notice::Error, "播放失败", Some(&error.to_string()))
                        .child(
                            ui::button("retry-play", "重试", true)
                                .on_click(cx.listener(|this, _, window, cx| this.play(window, cx))),
                        )
                        .size_full(),
                )
                .into_any_element(),
            Playback::Failed {
                error: error @ (RequestError::Unavailable(_) | RequestError::PermissionDenied),
                ..
            } => stage
                .child(
                    ui::notice(Palette::DARK, error.to_string().trim_end_matches('。'), None)
                        .children(self.official_episode_button())
                        .size_full(),
                )
                .into_any_element(),
            Playback::Failed {
                error: RequestError::PlaybackRestricted(restriction),
                ..
            } => {
                let restriction = self.episode_restriction(*restriction);
                stage
                    .child(
                        ui::notice(
                            Palette::DARK,
                            restriction.explanation().trim_end_matches('。'),
                            matches!(
                                restriction,
                                app_core::streams::PlaybackRestriction::Membership
                                    | app_core::streams::PlaybackRestriction::EarlyAccess
                            )
                            .then_some(PLAYBACK_ACCOUNT_HINT),
                        )
                        .children(self.preview_account_action(restriction, cx))
                        .children(self.official_episode_button())
                        .size_full(),
                    )
                    .into_any_element()
            }
            Playback::Failed { error: RequestError::SignIn(_), .. } => stage
                .child(
                    ui::status(
                        Palette::DARK,
                        ui::Notice::SignIn,
                        "登录后播放",
                        Some(PLAYBACK_ACCOUNT_HINT),
                    )
                    .child(ui_account::login_button("login-play", Purpose::Playback, cx, Self::play))
                    .children(self.official_episode_button())
                    .size_full(),
                )
                .into_any_element(),
        };
        let card = card
            .child(self.stage_menu(content, window, cx))
            .children(self.preview_banner(cx));
        let card = card.children(shutdown::Timer::badge(&self.timer, cx).map(|badge| {
            div()
                .absolute()
                .top_2()
                .right_2()
                .child(badge.bg(gpui_kit::rgba(player_color::OVERLAY)))
        }));
        let foreground = [
            self.interaction_controls(cx),
            self.cast_panel(cx),
            self.screenshot_overlay(cx),
        ];
        let foreground_clear = foreground.iter().all(Option::is_none);
        let content = card
            .when(fullscreen, |card| card.size_full())
            .children(
                self.media
                    .audio_only
                    .then(|| div().track_focus(&self.controls_focus).child(self.control_strip())),
            )
            .children(
                (!self.media.audio_only).then(|| self.vod_overlay(layout, foreground_clear, window, cx)),
            )
            .children(self.hint.render(window, cx))
            .children(self.danmaku_feedback(cx))
            .children(foreground.into_iter().flatten());
        ui::theme::PlayerTheme::scope(
            frame
                .child(content)
                .children((!fullscreen).then(|| self.player_window_notice()).flatten()),
            cx,
        )
    }
}

fn local_title(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn join_metadata(fields: impl IntoIterator<Item = Option<String>>) -> Option<String> {
    let text = fields
        .into_iter()
        .flatten()
        .filter(|field| !field.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    (!text.is_empty()).then_some(text)
}

fn timestamp(seconds: f64) -> String {
    let total = seconds.max(0.) as u64;
    let hours = total / 3600;
    let minutes = total / 60 % 60;
    let seconds = total % 60;
    if hours == 0 {
        format!("{minutes:02}:{seconds:02}")
    } else {
        format!("{hours}:{minutes:02}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::{ContentAccess, NarrowContentTab};

    #[test]
    fn playlist_hint_requires_the_requested_video_and_part_even_with_a_card() {
        use super::*;
        let link = VideoLink {
            id: VideoId::Av(NonZeroU64::MIN),
            part: None,
            start: None,
        };
        let mut episode = Episode {
            link: link.clone(),
            title: "列表标题".into(),
            cid: Some(NonZeroU64::MIN),
            duration: None,
            cover: None,
        };
        let card = content_links::video_card_preview(&link, "卡片标题", "作者", None, None);
        let (card, cid) = detail_preview(&link, Some(&episode), card);
        assert_eq!(card.unwrap().owner, "作者");
        assert_eq!(cid, episode.cid);
        episode.link.part = Some(std::num::NonZeroU32::MIN);
        let (card, cid) = detail_preview(&link, Some(&episode), None);
        assert!(card.is_none() && cid.is_none());
        episode.link.part = None;
        episode.link.id = VideoId::Av(NonZeroU64::new(2).unwrap());
        let wrong = content_links::video_card_preview(&episode.link, "错误标题", "", None, None);
        let (card, cid) = detail_preview(&link, Some(&episode), wrong);
        assert!(card.is_none() && cid.is_none());
    }

    #[test]
    fn playback_clock_and_volume_acknowledgements_leave_the_page_unchanged() {
        use super::{Status, StatusPresentation};
        let previous = Status::default();
        let mut next = previous.clone();
        next.position = 12.;
        next.volume = Some(42);
        assert!(!previous.presentation_changed(&next));
        next.duration = 80.;
        assert!(previous.presentation_changed(&next));
    }

    #[test]
    fn narrow_recommendations_wait_for_video_unless_explicitly_selected() {
        let comments = NarrowContentTab::Comments;
        let related = NarrowContentTab::Related;
        assert_eq!(comments.recommendations(true), None);
        assert_eq!(related.recommendations(true), Some(ContentAccess::Requested));
        for selected in [comments, related] {
            assert_eq!(selected.recommendations(false), Some(ContentAccess::Automatic));
        }
    }

    #[test]
    fn narrow_content_defaults_to_comments_and_preserves_selection_across_resize() {
        assert_eq!(
            NarrowContentTab::default().visible(true, true, true),
            Some(NarrowContentTab::Comments)
        );
        let selected = NarrowContentTab::Related;
        assert_eq!(selected.visible(true, true, true), Some(selected));
        assert_eq!(selected.visible(false, true, true), None);
        assert_eq!(selected.visible(true, true, true), Some(selected));
    }

    #[test]
    fn a_single_available_section_does_not_show_tabs() {
        for tab in [NarrowContentTab::Comments, NarrowContentTab::Related] {
            assert_eq!(tab.visible(true, false, true), None);
            assert_eq!(tab.visible(true, true, false), None);
            assert_eq!(tab.visible(true, false, false), None);
        }
    }
}
