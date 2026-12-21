mod anchor;
mod chat;
mod info;
mod input;
mod messages;
#[cfg(target_os = "linux")]
mod notification;
mod presentation;
mod related;
mod render;
mod snapshot;

use ui_core::network::{Priority, ReadExecutor};
use std::{num::NonZeroU64, sync::Arc, time::Duration};

use app_core::{
    RequestError,
    accounts::{PlaybackAccount, Purpose},
    streams::{CdnEndpoint, LiveRoom, LiveRoomInfo},
};
use gpui_kit::{
    App, Context, Entity, EventEmitter, FocusHandle, ScrollHandle, Subscription, Task, Window,
    prelude::*,
};
use media_core::playback::{Command, Phase, PictureFit, Player, Status, Update, VideoOptions};
use ui_core::{
    accounts::AccountChanges,
    media_session::{self, Command as MediaCommand, MenuAction, MenuControls, TrackCommand},
    playback::{
        AutoFullscreen, Departure, PlaybackSurface, PlaybackTitlePlacement, Presentation,
        PlaybackWindow, update_in_owner_window,
    },
    preferences::media::{CdnChoice, CdnKind, MediaChange, MediaPrefs},
    services::{CurrentSettings, LocalHistory, application, playback_backend},
};
use ui_kit::ui::{
    Palette,
    cdn::{CdnProbe, playing_cdn},
    player::{
        BackgroundAudio, Hint, MiniPlayerToggle,
        frame::VideoFrame,
        input::{FullscreenMode, PressedKeys},
        menu::{ControlMenu, MenuPanel},
        pip::PlayerWindow,
        shutdown, statistics,
        volume::{VolumeAction, VolumeControl},
    },
};

use self::{anchor::Anchor, chat::Chat, messages::Messages};
pub use presentation::RoomStatus;
use presentation::ExpandedChat;
use ui_kit::ui::player::overlay::ControlsOverlay;
use related::RelatedRooms;
pub use snapshot::{LiveSnapshot, LiveVisit};

const RECONNECT_LIMIT: u8 = 2;

enum State {
    Idle,
    Loading { paused: bool, retry: u8, _task: Task<()> },
    Active(Box<Active>),
    Offline,
    Failed(RequestError),
    Dismissed(RoomStatus),
}

struct Active {
    player: Box<dyn Player>,
    media_track: media_session::Track,
    status: Status,
    paused: bool,
    startup_frames: StartupFrames,
    _updates: Task<()>,
}

struct StartupFrames(u8);

impl StartupFrames {
    fn new() -> Self {
        Self(2)
    }

    fn take_layout(&mut self) -> bool {
        let needs_layout = self.0 != 0;
        self.0 = self.0.saturating_sub(1);
        needs_layout
    }
}

struct AvailableStreams {
    quality: u32,
    qualities: Vec<(u32, String)>,
    endpoints: Vec<CdnEndpoint>,
    probe: CdnProbe,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Stream,
    Lines,
    Volume,
    Danmaku,
    SuperChat,
    Tools(ToolPage),
}

impl Panel {
    fn for_audio_mode(self, audio_only: bool) -> Self {
        match self {
            Self::Stream if audio_only => Self::Lines,
            panel => panel,
        }
    }
}

impl MenuPanel for Panel {
    fn trigger(self) -> Self {
        match self {
            Self::Lines => Self::Stream,
            Self::SuperChat => Self::Danmaku,
            Self::Tools(_) => Self::Tools(ToolPage::Menu),
            panel => panel,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolPage {
    Menu,
    Picture,
    Timer,
    Info,
    Share,
}

#[derive(Clone, Copy)]
enum VisibleStatusPanel {
    None,
    Lines,
    Info,
}

impl VisibleStatusPanel {
    fn changed(self, previous: &Status, current: &Status, audio_only: bool) -> bool {
        if previous.phase != current.phase
            || (!audio_only && previous.display_size != current.display_size)
        {
            return true;
        }
        match self {
            Self::None => false,
            Self::Lines => playing_cdn(previous, audio_only) != playing_cdn(current, audio_only),
            Self::Info => statistics::changed(previous, current),
        }
    }
}

pub struct LiveView {
    shortcut_hints: ui_kit::ui::keycaps::ShortcutHints,
    room: NonZeroU64,
    surface: PlaybackSurface,
    window_visible: bool,
    info: Option<Arc<LiveRoomInfo>>,
    anchor: Option<Anchor>,
    state: State,
    focus: FocusHandle,
    interaction_focus: FocusHandle,
    expanded_chat: ExpandedChat,
    theater: bool,
    title_placement: PlaybackTitlePlacement,
    details_open: bool,
    details_focus: FocusHandle,
    scroll: ScrollHandle,
    frame: Entity<VideoFrame>,
    player_window: PlayerWindow<Self>,
    fullscreen: Option<FullscreenMode>,
    auto_fullscreen: AutoFullscreen,
    pressed_keys: PressedKeys,
    controls_locked: bool,
    overlay: ControlsOverlay,
    controls_focus: FocusHandle,
    danmaku_settings_focus: FocusHandle,
    fullscreen_button_focus: FocusHandle,
    fullscreen_focus: Option<FocusHandle>,
    hint: Hint,
    volume: VolumeControl,
    screenshot: Option<Task<()>>,
    fit: PictureFit,
    streams: Option<AvailableStreams>,
    quality: Option<u32>,
    cdn: CdnChoice,
    audio_only: bool,
    control_menu: ControlMenu<Panel>,
    chat_panel: ui_kit::ui::player::CachedPanel<Self>,
    messages: Messages,
    chat: Chat,
    related: RelatedRooms,
    #[cfg(target_os = "linux")]
    media_notification: Option<async_channel::Sender<()>>,
    prefs: MediaPrefs,
    accounts: LiveAccounts,
    palette: Palette,
    width: f32,
    height: f32,
    chat_width: Option<f32>,
    timer: Entity<shutdown::Timer>,
    _timer_events: Subscription,
    _browse_changes: [Subscription; 2],
    _input_events: [Subscription; 6],
}

#[derive(Clone, Copy)]
struct LiveAccounts {
    main: u64,
    recommendations: ui_core::feed::BrowseIdentity,
    playback: u64,
    history: u64,
}

impl LiveAccounts {
    fn current(cx: &gpui_kit::App) -> Self {
        Self {
            main: AccountChanges::revision(cx, Purpose::Main),
            recommendations: ui_core::feed::BrowseIdentity::recommendations(cx),
            playback: AccountChanges::revision(cx, Purpose::Playback),
            history: AccountChanges::revision(cx, Purpose::History),
        }
    }
}

impl EventEmitter<MediaChange> for LiveView {}

impl LiveView {
    pub fn restore_with_snapshot(
        visit: LiveVisit,
        snapshot: Option<&LiveSnapshot>,
        prefs: MediaPrefs,
        timer: Entity<shutdown::Timer>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let volume = VolumeControl::new(prefs.volume, window, cx, Self::on_volume_action);
        let timer_events = cx.observe(&timer, |_, _, cx| cx.notify());
        let focus = cx.focus_handle().tab_stop(true);
        let controls_focus = cx.focus_handle();
        let input_events = [
            cx.on_release(|view, cx| view.overlay.cursor.restore(cx)),
            cx.on_focus_in(&controls_focus, window, |view, window, cx| {
                view.show_controls(window, cx);
            }),
            cx.on_focus_out(&controls_focus, window, |view, _, window, cx| {
                view.refresh_controls(window, cx);
            }),
            cx.on_blur(&focus, window, |view, _, _| view.player_focus_lost()),
            cx.observe_window_activation(window, |view, window, cx| {
                if !window.is_window_active() {
                    view.player_focus_lost();
                }
                view.refresh_controls(window, cx);
            }),
            cx.observe_window_bounds(window, |view, window, cx| {
                FullscreenMode::sync(&mut view.fullscreen, window);
                view.sync_menu_controls(window, cx);
            }),
        ];
        let chat = Chat::new(window, cx);
        let (room, theater) = visit.presentation(prefs.layouts.live);
        let snapshot = snapshot.filter(|snapshot| snapshot.room == room);
        let (info, anchor, messages) = if let Some(snapshot) = snapshot {
            let info = &snapshot.info;
            (
                Some(info.clone()),
                info.anchor.map(|uid| Anchor::new(uid, snapshot.anchor.clone())),
                Messages::restore(info.id, &snapshot.chat_rows),
            )
        } else {
            (None, None, Messages::default())
        };
        Self {
            room,
            surface: PlaybackSurface::Hidden,
            window_visible: window.is_visible(),
            info,
            anchor,
            state: State::Idle,
            focus,
            interaction_focus: cx.focus_handle().tab_stop(true),
            expanded_chat: ExpandedChat::new(cx),
            theater,
            title_placement: PlaybackTitlePlacement::Page,
            details_open: false,
            details_focus: cx.focus_handle().tab_stop(true),
            scroll: ScrollHandle::new(),
            frame: cx.new(|_| VideoFrame::default()),
            player_window: PlayerWindow::default(),
            fullscreen: None,
            auto_fullscreen: AutoFullscreen::new(matches!(visit, LiveVisit::Open(_))),
            pressed_keys: PressedKeys::default(),
            controls_locked: false,
            overlay: ControlsOverlay::default(),
            controls_focus,
            danmaku_settings_focus: cx.focus_handle().tab_stop(true),
            fullscreen_button_focus: cx.focus_handle().tab_stop(true),
            fullscreen_focus: None,
            hint: Default::default(),
            volume,
            screenshot: None,
            fit: PictureFit::Auto,
            streams: None,
            quality: None,
            cdn: CdnChoice::Preferred,
            audio_only: false,
            shortcut_hints: Default::default(),
            control_menu: ControlMenu::default(),
            chat_panel: ui_kit::ui::player::CachedPanel::new(cx, |view, _, cx| view.chat_panel(cx)),
            messages,
            chat,
            related: RelatedRooms::default(),
            #[cfg(target_os = "linux")]
            media_notification: None,
            prefs,
            accounts: LiveAccounts::current(cx),
            palette: Palette::LIGHT,
            width: f32::from(window.viewport_size().width),
            height: f32::from(window.viewport_size().height),
            chat_width: None,
            timer,
            _timer_events: timer_events,
            _browse_changes: [
                cx.observe_global::<ui_core::incognito::Incognito>(Self::browse_changed),
                cx.observe_global::<AccountChanges>(Self::browse_changed),
            ],
            _input_events: input_events,
        }
    }

    fn player_focus_lost(&mut self) {
        if !self.player_window.in_pip() {
            self.pressed_keys.clear();
        }
    }

    pub fn awaits_history_activation(&self) -> bool {
        self.surface == PlaybackSurface::Hidden
    }

    pub fn sync_picture_preferences(&mut self, prefs: &MediaPrefs) {
        if let State::Active(active) = &self.state {
            if self.prefs.enhancement.general != prefs.enhancement.general {
                active
                    .player
                    .send(Command::SetSuperResolution(prefs.enhancement.resolve(None, None)));
            }
            if self.prefs.hdr != prefs.hdr {
                active.player.send(Command::SetHdrOutput(prefs.hdr));
            }
        }
        self.prefs.enhancement = prefs.enhancement;
        self.prefs.hdr = prefs.hdr;
    }

    pub fn activate(&mut self, prefs: MediaPrefs, window: &mut Window, cx: &mut Context<Self>) {
        self.surface = PlaybackSurface::Page;
        self.window_visible = window.is_visible();
        if let State::Active(active) = &self.state {
            active.media_track.set_on_playback_page(true);
        }
        self.sync_picture_preferences(&prefs);
        self.prefs = prefs;
        let options = cx
            .global::<LocalHistory>()
            .store()
            .ok()
            .and_then(|store| store.player_options().ok())
            .unwrap_or_default();
        if !options.enter_fullscreen {
            self.auto_fullscreen.cancel();
        }
        self.accounts = LiveAccounts::current(cx);
        self.volume.sync_slider(self.prefs.volume, window, cx);
        if !self.chat_composer_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        if matches!(self.state, State::Idle) {
            self.load(window, cx);
        } else {
            self.sync_playback_resources(window, cx);
            if window.is_window_active() {
                self.focus_player(window, cx);
            }
        }
        self.load_related_rooms(false, cx);
        self.schedule_super_chat_tick(cx);
    }

    pub fn deactivate(
        &mut self,
        departure: Departure,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Presentation> {
        let active = matches!(self.state, State::Loading { .. } | State::Active(_));
        let presentation =
            departure.presentation(self.player_window.in_pip() || self.audio_only && active, active);
        self.surface = PlaybackSurface::on_departure(presentation);
        self.auto_fullscreen.cancel();
        self.schedule_super_chat_tick(cx);
        self.expanded_chat.clear();
        self.details_open = false;
        self.related = RelatedRooms::default();
        if self.player_pinned() {
            self.toggle_player_pin(window, cx);
        }
        if let State::Active(active) = &self.state {
            active.media_track.set_on_playback_page(false);
        }
        if let Some(presentation) = presentation {
            self.sync_playback_resources(window, cx);
            self.player_focus_lost();
            self.close_control_panel();
            self.hide_overlay(cx);
            if presentation == Presentation::Embedded {
                self.fullscreen = None;
                self.fullscreen_focus = None;
                self.controls_locked = false;
                self.sync_menu_controls(window, cx);
            }
        } else {
            self.stop(Some(window), cx);
        }
        presentation
    }

    fn browse_changed(&mut self, cx: &mut Context<Self>) {
        let next = ui_core::feed::BrowseIdentity::recommendations(cx);
        if self.accounts.recommendations != next {
            self.accounts.recommendations = next;
            self.refresh_nearby_rooms(cx);
        }
    }

    pub fn accounts_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.browse_changed(cx);
        let next = LiveAccounts::current(cx);
        let previous = std::mem::replace(&mut self.accounts, next);
        if self.waiting_for_activation() {
            return;
        }
        let room = self.info.as_ref().map(|info| info.id);
        if previous.main != next.main {
            self.refresh_followed_rooms(cx);
            self.refresh_anchor_follow(cx);
            self.chat.reset(Some(window), cx);
            self.refresh_live_cues();
            if let Some(room) = room {
                self.start_chat(room, window, cx);
            }
        } else if previous.history != next.history
            && let Some(room) = room
        {
            self.refresh_history(room, window, cx);
        }
        if previous.playback != next.playback {
            self.messages.stop_events(room);
            self.load(window, cx);
        }
        cx.notify();
    }

    pub fn set_layout(
        &mut self,
        width: f32,
        height: f32,
        title_placement: PlaybackTitlePlacement,
        palette: Palette,
        cx: &mut Context<Self>,
    ) {
        if self.width != width
            || self.height != height
            || self.palette != palette
            || self.title_placement != title_placement
        {
            self.width = width;
            self.height = height;
            self.palette = palette;
            self.title_placement = title_placement;
            cx.notify();
        }
    }

    pub fn stop(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        if self.surface == PlaybackSurface::Embedded {
            self.surface = PlaybackSurface::Hidden;
        }
        self.player_window.reset(window.as_deref(), cx);
        self.fullscreen = None;
        self.theater = false;
        self.controls_locked = false;
        self.overlay.reset(cx);
        self.fullscreen_focus = None;
        self.expanded_chat.clear();
        self.details_open = false;
        self.hint.clear();
        self.volume.reset_input();
        self.screenshot.take();
        self.state = State::Idle;
        self.streams = None;
        self.close_control_panel();
        self.messages = Messages::default();
        self.chat.reset(window.as_deref_mut(), cx);
        self.related = RelatedRooms::default();
        #[cfg(target_os = "linux")]
        self.media_notification.take();
        self.frame.update(cx, |frame, cx| frame.clear(window, cx));
    }

    pub fn pause_for_timer(&mut self, cx: &mut Context<Self>) {
        self.set_paused(true, cx);
    }

    fn title(&self) -> String {
        self.info
            .as_ref()
            .map(|info| info.title.trim())
            .filter(|title| !title.is_empty())
            .map_or_else(|| format!("直播间 {}", self.canonical_room()), str::to_owned)
    }

    fn canonical_room(&self) -> NonZeroU64 {
        self.info.as_ref().map_or(self.room, |info| info.id)
    }

    fn url(&self) -> String {
        format!("https://live.bilibili.com/{}", self.canonical_room())
    }

    fn active(&self) -> Option<&Active> {
        match &self.state {
            State::Active(active) => Some(active),
            _ => None,
        }
    }

    fn close_control_panel(&mut self) -> bool {
        self.control_menu.close().is_some()
    }

    pub fn audio_cover(&self) -> Option<gpui_kit::Div> {
        self.info
            .as_ref()?
            .cover
            .as_ref()
            .map(|url| ui_kit::ui::cover(Some(url), gpui_kit::ObjectFit::Cover))
    }

    pub fn close_audio(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.audio_only = false;
        self.request(true, 0, window, cx);
    }

    pub fn audio_meter(&self) -> Option<media_core::playback::OutputGate> {
        let active = self.active()?;
        (self.audio_only && !active.paused && active.status.phase == Phase::Playing)
            .then(|| active.player.output_gate())
    }

    pub fn background_audio(&self) -> Option<BackgroundAudio> {
        if !self.audio_only || self.player_window.in_pip() {
            return None;
        }
        let status = match &self.state {
            State::Active(active) if active.paused => "已暂停",
            State::Active(active) => match active.status.phase {
                Phase::Loading => "连接中",
                Phase::Buffering => "缓冲中",
                _ => "直播音频",
            },
            State::Loading { retry: 0, .. } => "连接中",
            State::Loading { .. } => "重新连接中",
            State::Failed(_) => "连接失败",
            State::Offline => "直播已结束",
            _ => return None,
        };
        Some(BackgroundAudio {
            episode_label: None,
            rate: None,
            volume: self.player_volume().level,
            timeline: None,
            episodes: None,
            restore: true,
            title: self.title(),
            subtitle: self
                .anchor
                .as_ref()
                .and_then(|anchor| anchor.profile.as_ref())
                .map(|profile| profile.name.trim())
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
            status,
            toggle: self.mini_player_toggle(),
        })
    }

    fn mini_player_toggle(&self) -> Option<MiniPlayerToggle> {
        let active = self.active()?;
        if active.paused {
            Some(MiniPlayerToggle::Resume)
        } else if matches!(active.status.phase, Phase::Playing | Phase::Buffering) {
            Some(MiniPlayerToggle::Pause)
        } else {
            None
        }
    }

    pub fn toggle_mini_player(&mut self, cx: &mut Context<Self>) {
        if self.mini_player_toggle().is_some() {
            self.toggle_pause(cx);
        }
    }

    pub fn set_audio_only(&mut self, enabled: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.audio_only == enabled {
            return;
        }
        if enabled && self.is_theater(window) {
            self.toggle_theater(window, cx);
        }
        if enabled {
            self.theater = false;
        }
        if enabled && self.is_player_fullscreen(window) {
            self.toggle_fullscreen(window, cx);
        }
        self.audio_only = enabled;
        self.dismiss_control_menu(window, cx);
        window.focus(&self.focus, cx);
        self.load(window, cx);
    }

    fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.active() {
            self.set_paused(!active.paused, cx);
        }
    }

    fn media_command(&mut self, command: TrackCommand, window: &mut Window, cx: &mut Context<Self>) {
        let command = match command {
            TrackCommand::System(command) => command,
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            TrackCommand::OutputDisconnected => {
                self.set_paused(true, cx);
                return;
            }
            TrackCommand::Menu(MenuAction::PlayPause) => MediaCommand::Toggle,
            TrackCommand::Menu(MenuAction::Mute) => {
                self.on_volume_action(VolumeAction::ToggleMute, window, cx);
                return;
            }
            TrackCommand::Menu(MenuAction::PictureInPicture) => {
                match self.menu_pip(window, cx) {
                    Some(true) => self.player_window.leave(cx),
                    Some(false) => self.player_window.enter(window, cx),
                    None => {}
                }
                return;
            }
            #[cfg(target_os = "macos")]
            TrackCommand::Menu(MenuAction::Danmaku) => {
                self.toggle_danmaku(cx);
                return;
            }
            #[cfg(target_os = "macos")]
            TrackCommand::Menu(MenuAction::Pin) => {
                self.toggle_player_pin(window, cx);
                return;
            }
            #[cfg(target_os = "macos")]
            TrackCommand::Menu(MenuAction::Theater) => {
                self.toggle_theater(window, cx);
                return;
            }
            #[cfg(target_os = "macos")]
            TrackCommand::Menu(
                MenuAction::Captions
                | MenuAction::Rate(_)
                | MenuAction::Repeat
                | MenuAction::Screenshot
                | MenuAction::Rotate
                | MenuAction::CopyTimeLink
                | MenuAction::Stats,
            ) => return,
        };
        match command {
            MediaCommand::Play => self.set_paused(false, cx),
            MediaCommand::Pause => self.set_paused(true, cx),
            MediaCommand::Toggle => self.toggle_pause(cx),
            MediaCommand::Previous
            | MediaCommand::Next
            | MediaCommand::SeekBy(_)
            | MediaCommand::SeekTo(_) => {}
        }
    }

    fn set_paused(&mut self, value: bool, cx: &mut Context<Self>) {
        match &mut self.state {
            State::Loading { paused, .. } => *paused = value,
            State::Active(active) => {
                active.paused = value;
                active.player.send(Command::SetPaused(value));
            }
            _ => return,
        }
        if value {
            self.stop_trace();
        }
        cx.notify();
    }

    fn player_volume(&self) -> media_core::playback::Volume {
        self.volume.effective(self.prefs.volume)
    }

    fn on_volume_action(&mut self, action: VolumeAction, window: &mut Window, cx: &mut Context<Self>) {
        let change = self.volume.apply(action, &mut self.prefs.volume, window, cx);
        if let Some(level) = change.level {
            if let Some(active) = self.active() {
                active.player.send(Command::SetVolume(level));
                active
                    .media_track
                    .update_menu_controls(|controls| controls.muted = level == 0);
            }
            self.player_window.refresh(cx);
            if self.audio_only {
                cx.notify();
            }
        }
        if let Some(level) = change.committed {
            cx.emit(MediaChange::Volume(level));
        }
    }

    fn preferred_cdn<'a>(&self, cx: &'a Context<Self>) -> Option<&'a str> {
        CdnKind::Live.preferred(&cx.global::<CurrentSettings>().0.media)
    }

    fn current_cdn(&self) -> Option<&str> {
        playing_cdn(&self.active()?.status, self.audio_only)
    }

    fn start_cdn_probe(&mut self, cx: &mut Context<Self>) {
        if let Some(streams) = &mut self.streams
            && streams.probe.lines().is_empty()
        {
            streams.probe = CdnProbe::start(
                streams.endpoints.clone(),
                |view: &mut LiveView| view.streams.as_mut().map(|streams| &mut streams.probe),
                cx,
            );
        }
    }

    fn has_notice(&self) -> bool {
        matches!(self.state, State::Offline | State::Failed(_))
    }

    fn dismiss_notice(&mut self, cx: &mut Context<Self>) {
        if self.has_notice() {
            self.state = State::Dismissed(self.room_status());
            cx.notify();
        }
    }

    pub fn refresh_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.awaits_history_activation() {
            self.activate(self.prefs.clone(), window, cx);
            return;
        }
        self.load(window, cx);
    }

    fn waiting_for_activation(&self) -> bool {
        self.surface == PlaybackSurface::Hidden && matches!(self.state, State::Idle)
    }

    fn load(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.waiting_for_activation() {
            return;
        }
        if self.audio_only {
            self.auto_fullscreen.cancel();
        }
        let paused = match &self.state {
            State::Active(active) => active.paused,
            State::Loading { paused, .. } => *paused,
            _ => false,
        };
        self.request(paused, 0, window, cx);
    }

    fn request(&mut self, paused: bool, retry: u8, window: &mut Window, cx: &mut Context<Self>) {
        let api = application(cx);
        let room = self.info.as_ref().map_or(self.room, |info| info.id);
        self.stop_trace();
        let quality = self.quality.or_else(|| self.prefs.stream.live.code());
        let audio_only = self.audio_only;
        if audio_only {
            self.frame.update(cx, |frame, cx| frame.clear(Some(window), cx));
        } else if let Some(active) = self.active() {
            self.frame
                .update(cx, |frame, cx| frame.hold(active.status.display_size, cx));
        }
        let mut owner = PlaybackWindow::new(window, cx);
        self.state = State::Loading {
            paused,
            retry,
            _task: cx.spawn_in(window, async move |view, cx| {
                if retry > 0 {
                    cx.background_executor()
                        .timer(Duration::from_secs(u64::from(retry)))
                        .await;
                }
                let result = cx
                    .background_executor()
                    .spawn_read(Priority::Playback, async move {
                        let account = api.playback_account()?;
                        let room = api.streams().live_room(
                            room,
                            quality,
                            audio_only,
                            account.cookie.as_ref(),
                        )?;
                        Ok::<_, RequestError>((room, account))
                    })
                    .await;
                owner.reattach(cx).await;
                let _ = update_in_owner_window(&view, cx, |view, window, cx| {
                    let State::Loading { paused, retry, .. } = view.state else {
                        return;
                    };
                    let started = result.and_then(|(room, account)| {
                        view.start(room, account, paused, retry, window, cx)
                    });
                    if let Err(error) = started {
                        view.failed(error, paused, retry, window, cx);
                    }
                    cx.notify();
                });
            }),
        };
        cx.notify();
    }

    fn start(
        &mut self,
        room: LiveRoom,
        account: PlaybackAccount,
        paused: bool,
        retry: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), RequestError> {
        let id = room.info.id;
        self.info = Some(Arc::new(room.info));
        self.load_related_rooms(false, cx);
        self.sync_anchor(cx);
        self.start_chat(id, window, cx);
        let Some(mut stream) = room.stream else {
            self.frame.update(cx, |frame, cx| frame.clear(Some(window), cx));
            self.state = State::Offline;
            self.streams = None;
            if self.control_menu.is_open_for(Panel::Stream) {
                self.dismiss_control_menu(window, cx);
            }
            self.messages.stop_events(Some(id));
            return Ok(());
        };
        self.streams = Some(AvailableStreams {
            quality: stream.quality,
            qualities: std::mem::take(&mut stream.qualities),
            endpoints: stream.cdn_probes(),
            probe: CdnProbe::default(),
        });
        if self.control_menu.active() == Some(Panel::Lines) {
            self.start_cdn_probe(cx);
        }
        let mut output = self.prefs.output(true, self.prefs.enhancement.resolve(None, None));
        output.volume = self.player_volume();
        let options = media_core::playback::Options {
            start: media_core::playback::Start { position: None, paused },
            mode: media_core::playback::Mode::Live { audio_only: self.audio_only },
            video: VideoOptions::default(),
            output,
            target: window.video_target(),
            mode_switch: false,
            startup_trace: None,
        };
        let mode = options.mode;
        let title = self.title();
        let backend = playback_backend(cx);
        let (player, mut updates) = backend
            .start(
                media_core::source::Source::Online(
                    stream.into_media(self.cdn.host(self.preferred_cdn(cx))),
                ),
                title.clone(),
                options,
                application(cx).catalog().user_agent(),
            )
            .map_err(|error| RequestError::Unavailable(format!("无法启动播放器（{error}）。")))?;
        if !self.audio_only && !self.player_window.in_pip() {
            VideoFrame::bind_display(&self.frame, player.as_ref(), window, cx);
        }
        let media_track = media_session::Track::new(
            media_session::Metadata {
                title: title.into(),
                artist: self
                    .anchor
                    .as_ref()
                    .and_then(|anchor| anchor.profile.as_ref())
                    .map(|profile| profile.name.as_str().into()),
                cover_url: self
                    .info
                    .as_ref()
                    .and_then(|info| info.cover.as_deref())
                    .map(Into::into),
            },
            self.surface == PlaybackSurface::Page,
            mode,
            player.as_ref(),
            window,
            cx,
            Self::media_command,
        )
        .with_online_playback(true, cx);
        let mut owner = PlaybackWindow::new(window, cx);
        let track_id = media_track.id();
        self.state = State::Active(Box::new(Active {
            player,
            media_track,
            status: Status::default(),
            paused,
            startup_frames: StartupFrames::new(),
            _updates: cx.spawn_in(window, async move |view, cx| {
                while let Some(update) = updates.next().await {
                    owner.reattach(cx).await;
                    let advanced = update_in_owner_window(&view, cx, |view, window, cx| {
                        view.update_playback(update, retry, window, cx)
                    });
                    if !matches!(advanced, Ok(true)) {
                        return;
                    }
                }
                owner.reattach(cx).await;
                let _ = update_in_owner_window(&view, cx, |view, _, _| {
                    if let State::Active(active) = &mut view.state
                        && active.media_track.id() == track_id
                    {
                        active.media_track.release_resources();
                    }
                });
            }),
        }));
        self.start_messages(id, account, window, cx);
        Ok(())
    }

    pub fn focus_player(&self, window: &Window, cx: &mut Context<Self>) {
        if let State::Active(active) = &self.state {
            active.media_track.focus(window, cx);
        }
    }

    #[cfg(target_os = "linux")]
    pub fn set_video_window(&self, window: Option<&Window>, cx: &App) {
        if let State::Active(active) = &self.state
            && !self.audio_only
            && !self.player_window.in_pip()
        {
            VideoFrame::set_window(&self.frame, active.player.as_ref(), window, cx);
        }
    }

    pub fn keyboard_focus(&self) -> &FocusHandle {
        &self.focus
    }

    fn can_open_pip(&self, window: &Window) -> bool {
        !self.audio_only
            && self.surface != PlaybackSurface::Embedded
            && !self.player_window.in_pip()
            && !self.is_player_fullscreen(window)
    }

    fn menu_pip(&self, window: &Window, cx: &App) -> Option<bool> {
        self.player_window
            .menu_state(self.can_open_pip(window) && self.frame.read(cx).current.is_some())
    }

    fn sync_playback_resources(&mut self, window: &Window, cx: &App) {
        if let State::Active(active) = &mut self.state {
            let video_window = self.player_window.video_window(window, self.surface);
            active.media_track.sync_resources(&active.status, video_window, cx);
        }
    }

    fn sync_menu_controls(&self, window: &Window, cx: &App) {
        if let Some(active) = self.active() {
            let pip = self.menu_pip(window, cx);
            active.media_track.update_menu_controls(|controls| {
                controls.pip = pip;
                #[cfg(target_os = "macos")]
                {
                    controls.theater = self.theater_shortcut_available(window).then_some(self.theater);
                }
            });
        }
    }

    fn visible_status_panel(&self) -> VisibleStatusPanel {
        if self.surface != PlaybackSurface::Page
            || self.controls_locked
            || self.player_window.shows_placeholder()
        {
            return VisibleStatusPanel::None;
        }
        match self.control_menu.active() {
            Some(Panel::Lines) => VisibleStatusPanel::Lines,
            Some(Panel::Tools(ToolPage::Info)) => VisibleStatusPanel::Info,
            _ => VisibleStatusPanel::None,
        }
    }

    fn update_playback(
        &mut self,
        update: Update,
        retry: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let State::Active(active) = &mut self.state else {
            return false;
        };
        let first_frame = self.frame.read(cx).current.is_none() && update.frame.is_some();
        if let Some(frame) = update.frame {
            let needs_layout = active.startup_frames.take_layout();
            self.frame.update(cx, |entity, cx| {
                if needs_layout {
                    entity.replace_for_layout(frame, window, cx);
                } else {
                    entity.replace(Some(frame), window, cx);
                }
            });
        }
        if update.status.is_none() && !first_frame {
            return true;
        }
        let panel = self.visible_status_panel();
        let level = self.player_volume().level;
        let pip = self.menu_pip(window, cx);
        #[cfg(target_os = "macos")]
        let theater = self.theater_shortcut_available(window).then_some(self.theater);
        let State::Active(active) = &mut self.state else {
            return false;
        };
        let mut changed = first_frame;
        if let Some(status) = update.status {
            let error = match &status.phase {
                Phase::Failed(message) => Some(message.clone()),
                Phase::Ended => Some("直播连接已结束。".into()),
                _ => None,
            };
            if let Some(error) = error {
                let paused = active.paused;
                self.failed(RequestError::Retryable(error), paused, retry, window, cx);
                return false;
            }
            changed |= panel.changed(&active.status, &status, self.audio_only);
            active.media_track.publish(
                &status,
                None,
                true,
                MenuControls {
                    muted: level == 0,
                    pip,
                    #[cfg(target_os = "macos")]
                    theater,
                    danmaku: (!self.audio_only).then_some(self.prefs.live_display.danmaku),
                    #[cfg(target_os = "macos")]
                    pinned: self.player_window.is_pinned(),
                    ..Default::default()
                },
                None,
            );
            let started = self.auto_fullscreen.take_on_start(&status.phase);
            active.status = status;
            if started
                && !self.audio_only
                && !self.is_player_fullscreen(window)
                && self.player_window.allows_auto_fullscreen(self.surface, window)
            {
                self.toggle_fullscreen(window, cx);
            }
            self.sync_playback_resources(window, cx);
            self.sync_trace(window, cx);
        } else {
            active.media_track.update_menu_controls(|controls| controls.pip = pip);
        }
        if changed {
            cx.notify();
        }
        true
    }

    fn failed(
        &mut self,
        error: RequestError,
        paused: bool,
        retry: u8,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.stop_trace();
        if error.can_retry() && retry < RECONNECT_LIMIT {
            self.request(paused, retry + 1, window, cx);
        } else {
            if let Some(active) = self.active() {
                self.frame
                    .update(cx, |frame, cx| frame.hold(active.status.display_size, cx));
            }
            self.state = State::Failed(error);
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use media_core::playback::{CdnEndpoint, PlaybackInfo, PlaybackStats, VideoStreamInfo};

    use super::*;

    #[test]
    fn live_audio_opens_lines_with_the_same_trigger_as_video_quality() {
        let mut menu = ControlMenu::default();
        menu.open(Panel::Stream.for_audio_mode(false));
        assert!(menu.active() == Some(Panel::Stream));
        menu.open(Panel::Stream.for_audio_mode(true));
        assert!(menu.active() == Some(Panel::Lines));
        assert!(menu.is_open_for(Panel::Stream));
        assert!(Panel::Volume.for_audio_mode(true) == Panel::Volume);
    }

    #[test]
    fn each_live_start_requires_layout_for_its_first_two_frames() {
        let mut startup_frames = super::StartupFrames::new();
        assert!(startup_frames.take_layout());
        assert!(startup_frames.take_layout());
        assert!(!startup_frames.take_layout());
        assert!(!startup_frames.take_layout());

        let mut restarted = super::StartupFrames::new();
        assert!(restarted.take_layout());
        assert!(restarted.take_layout());
        assert!(!restarted.take_layout());
    }

    #[test]
    fn only_visible_live_status_changes_require_redraw() {
        let previous = Status {
            phase: Phase::Playing,
            display_size: Some([1920, 1080]),
            info: Some(Arc::new(PlaybackInfo {
                video: Some(VideoStreamInfo::default()),
                video_cdn: Some(CdnEndpoint {
                    host: "media.example".into(),
                    url: "https://media.example/initial".into(),
                }),
                ..PlaybackInfo::default()
            })),
            stats: PlaybackStats {
                render_fps: Some(59.91),
                ..PlaybackStats::default()
            },
            ..Status::default()
        };
        let mut current = previous.clone();
        current.position = 1.;
        current.stats.render_fps = Some(59.92);
        let mut info = previous.info.as_deref().unwrap().clone();
        let endpoint = info.video_cdn.as_mut().unwrap();
        endpoint.url = "https://media.example/new-url".into();
        current.info = Some(Arc::new(info.clone()));
        for panel in [
            VisibleStatusPanel::None,
            VisibleStatusPanel::Lines,
            VisibleStatusPanel::Info,
        ] {
            assert!(!panel.changed(&previous, &current, false));
        }

        current.stats.render_fps = Some(59.99);
        assert!(VisibleStatusPanel::Info.changed(&previous, &current, false));
        assert!(!VisibleStatusPanel::None.changed(&previous, &current, false));

        info.video_cdn.as_mut().unwrap().host = "other.example".into();
        current.info = Some(Arc::new(info));
        assert!(VisibleStatusPanel::Lines.changed(&previous, &current, false));
        assert!(!VisibleStatusPanel::None.changed(&previous, &current, false));

        current.display_size = Some([1280, 720]);
        assert!(VisibleStatusPanel::None.changed(&previous, &current, false));
        assert!(!VisibleStatusPanel::None.changed(&previous, &current, true));

        current.phase = Phase::Buffering;
        assert!(VisibleStatusPanel::None.changed(&previous, &current, true));
    }
}
