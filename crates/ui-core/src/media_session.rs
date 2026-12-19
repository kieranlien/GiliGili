use std::{
    future::pending,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use app_core::system_media::{EpisodeNeighbors, TrackButton};
use async_channel::{Receiver, Sender};
use gpui_kit::{AnyWindowHandle, App, Context, Global, Task, Window};

use media_core::playback::{OutputGate, Mode, Phase, Player, Status};
use platform::media_session::{self, Snapshot, Source};

pub use platform::media_session::{Command, Metadata, Playback};

pub use crate::actions::MenuAction;
use crate::{
    playback::{PlaybackWindow, update_in_owner_window},
    preferences::media::SystemMedia,
};

pub enum TrackCommand {
    System(Command),
    Menu(MenuAction),
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    OutputDisconnected,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct MenuControls {
    pub muted: bool,
    pub pip: Option<bool>,
    pub danmaku: Option<bool>,
    pub captions: Option<bool>,
    pub rate: Option<u16>,
    #[cfg(target_os = "macos")]
    pub pinned: bool,
    #[cfg(target_os = "macos")]
    pub theater: Option<bool>,
    #[cfg(target_os = "macos")]
    pub repeat: Option<bool>,
    #[cfg(target_os = "macos")]
    pub copy_time_link: bool,
    #[cfg(target_os = "macos")]
    pub video: Option<VideoMenuControls>,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VideoMenuControls {
    pub screenshot: bool,
    pub stats: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MenuItemState {
    Unavailable,
    Command,
    Toggle(bool),
}

impl MenuControls {
    pub fn item(&self, action: MenuAction) -> MenuItemState {
        use MenuItemState::{Command, Toggle, Unavailable};

        let toggle = |state: Option<bool>| state.map_or(Unavailable, Toggle);
        #[cfg(target_os = "macos")]
        let command = |available: bool| if available { Command } else { Unavailable };
        match action {
            MenuAction::PlayPause => Command,
            MenuAction::Mute => Toggle(self.muted),
            MenuAction::PictureInPicture => toggle(self.pip),
            #[cfg(target_os = "macos")]
            MenuAction::Danmaku => toggle(self.danmaku),
            #[cfg(target_os = "macos")]
            MenuAction::Captions => toggle(self.captions),
            #[cfg(target_os = "macos")]
            MenuAction::Rate(rate) => toggle(self.rate.map(|current| rate == current)),
            #[cfg(target_os = "macos")]
            MenuAction::Pin => Toggle(self.pinned),
            #[cfg(target_os = "macos")]
            MenuAction::Theater => toggle(self.theater),
            #[cfg(target_os = "macos")]
            MenuAction::Repeat => toggle(self.repeat),
            #[cfg(target_os = "macos")]
            MenuAction::Screenshot => command(self.video.is_some_and(|video| video.screenshot)),
            #[cfg(target_os = "macos")]
            MenuAction::Rotate => command(self.video.is_some()),
            #[cfg(target_os = "macos")]
            MenuAction::CopyTimeLink => command(self.copy_time_link),
            #[cfg(target_os = "macos")]
            MenuAction::Stats => command(self.video.is_some_and(|video| video.stats)),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct MenuPlayback {
    pub id: u64,
    pub title: Arc<str>,
    pub playback: Playback,
    pub controls: MenuControls,
}

struct Active {
    id: u64,
    metadata: Metadata,
    neighbors: Option<EpisodeNeighbors>,
    on_playback_page: bool,
    commands: Sender<TrackCommand>,
    snapshot: Option<Snapshot>,
    controls: MenuControls,
    audio: OutputGate,
}

impl Active {
    fn menu_playback(&self) -> Option<MenuPlayback> {
        let snapshot = self.snapshot.as_ref()?;
        Some(MenuPlayback {
            id: self.id,
            title: self.metadata.title.clone(),
            playback: snapshot.playback,
            controls: self.controls,
        })
    }
}

#[derive(Default)]
struct Tracks {
    by_focus: Vec<Active>,
    preferences: SystemMedia,
}

impl Tracks {
    fn system_track(&self) -> Option<(&Active, &Snapshot)> {
        let active = self.by_focus.last()?;
        let snapshot = active.snapshot.as_ref()?;
        (self.preferences.enabled
            && active.on_playback_page
            && !active.controls.muted
            && snapshot.controllable)
            .then_some((active, snapshot))
    }

    fn system_snapshot(&self) -> Option<Snapshot> {
        let (active, snapshot) = self.system_track()?;
        let mut snapshot = snapshot.clone();
        let seekable = snapshot.can_seek();
        let allowed = |button| {
            self.preferences
                .track_buttons
                .action(button, active.neighbors, seekable)
                .is_some()
        };
        snapshot.can_previous = allowed(TrackButton::Previous);
        snapshot.can_next = allowed(TrackButton::Next);
        if self.preferences.hide_metadata {
            snapshot.metadata = Metadata {
                title: platform::APP_NAME.into(),
                artist: None,
                cover_url: None,
            };
        }
        Some(snapshot)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn output_disconnected(&self) {
        if !self.preferences.pause_on_disconnect {
            return;
        }
        for track in &self.by_focus {
            if !track.audio.muted() {
                let _ = track.commands.try_send(TrackCommand::OutputDisconnected);
            }
        }
    }
}

impl Tracks {
    fn menu_track(&self) -> Option<&Active> {
        self.by_focus
            .iter()
            .rev()
            .find(|track| track.snapshot.as_ref().is_some_and(|state| state.controllable))
    }

    fn menu_playback(&self) -> Option<MenuPlayback> {
        self.menu_track()?.menu_playback()
    }

    fn menu_track_for(&self, id: u64, action: MenuAction) -> Option<&Active> {
        self.menu_track()
            .filter(|track| track.id == id && track.controls.item(action) != MenuItemState::Unavailable)
    }

    fn sync_audio(&self) {
        if let Some((active, others)) = self.by_focus.split_last() {
            for track in others {
                track.audio.set_muted(true);
            }
            active.audio.set_muted(false);
        }
    }
}

#[derive(Clone)]
struct Shared {
    tracks: Arc<Mutex<Tracks>>,
    changed: Sender<()>,
    menu_changed: Sender<()>,
    #[cfg(any(target_os = "macos", windows))]
    output_changed: Sender<()>,
    #[cfg(target_os = "macos")]
    api: app_core::Application,
}

impl Shared {
    fn lock_tracks(&self) -> MutexGuard<'_, Tracks> {
        use std::io::Write as _;

        self.tracks.lock().unwrap_or_else(|error| {
            let tracks = error.into_inner();
            tracks.sync_audio();
            self.tracks.clear_poison();
            let _ = self.changed.try_send(());
            let _ = self.menu_changed.try_send(());
            let _ = writeln!(std::io::stderr(), "系统媒体会话状态更新中断，已重新同步音频路由。");
            tracks
        })
    }

    fn insert(&self, track: Active, window: &Window, cx: &mut App) {
        let foreground = {
            let mut tracks = self.lock_tracks();
            let foreground = tracks.by_focus.is_empty() || window.is_window_active();
            let before = tracks.menu_playback();
            let index = tracks.by_focus.len() - usize::from(!foreground);
            tracks.by_focus.insert(index, track);
            tracks.sync_audio();
            if before != tracks.menu_playback() {
                let _ = self.menu_changed.try_send(());
            }
            foreground
        };
        if foreground {
            #[cfg(any(target_os = "macos", windows))]
            let _ = self.output_changed.try_send(());
            ensure_backend(window, cx);
            let _ = self.changed.try_send(());
        }
    }

    fn remove(&self, id: u64) -> Option<Active> {
        let mut tracks = self.lock_tracks();
        let index = tracks.by_focus.iter().position(|track| track.id == id)?;
        let before = tracks.menu_playback();
        let track = tracks.by_focus.remove(index);
        track.audio.set_muted(true);
        tracks.sync_audio();
        #[cfg(any(target_os = "macos", windows))]
        let _ = self.output_changed.try_send(());
        let _ = self.changed.try_send(());
        if before != tracks.menu_playback() {
            let _ = self.menu_changed.try_send(());
        }
        Some(track)
    }
}

impl Source for Shared {
    #[cfg(target_os = "macos")]
    fn artwork(&self, url: &str) -> Option<Vec<u8>> {
        self.api.catalog().original_cover(url).ok().map(|bytes| bytes.to_vec())
    }

    fn snapshot(&self) -> Option<Snapshot> {
        self.lock_tracks().system_snapshot()
    }

    fn dispatch(&self, command: Command, matches_track: impl FnOnce(u64) -> bool) {
        let target = self.lock_tracks().system_track().map(|(active, _)| active.id);
        let Some(target) = target.filter(|&id| matches_track(id)) else {
            return;
        };
        let tracks = self.lock_tracks();
        let Some((active, snapshot)) = tracks.system_track().filter(|(active, _)| active.id == target)
        else {
            return;
        };
        let allowed = |button| {
            tracks
                .preferences
                .track_buttons
                .action(button, active.neighbors, snapshot.can_seek())
                .is_some()
        };
        let allowed = match command {
            Command::Play | Command::Toggle => snapshot.controllable,
            Command::Pause => snapshot.can_pause(),
            Command::Previous => allowed(TrackButton::Previous),
            Command::Next => allowed(TrackButton::Next),
            Command::SeekBy(seconds) => snapshot.can_seek() && seconds.is_finite(),
            Command::SeekTo(position) => {
                snapshot.can_seek()
                    && snapshot
                        .duration
                        .is_some_and(|duration| (0. ..=duration.as_secs_f64()).contains(&position))
            }
        };
        if allowed {
            let _ = active.commands.try_send(TrackCommand::System(command));
        }
    }
}

struct Session {
    shared: Shared,
    changes: Receiver<()>,
    menu_changes: Receiver<()>,
    last_id: u64,
    backend: Option<(Option<AnyWindowHandle>, Task<()>)>,
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    _output_monitor: Task<()>,
}

impl Global for Session {}

pub fn init(preferences: SystemMedia, cx: &mut App) {
    let (changed, changes) = async_channel::bounded(1);
    let (menu_changed, menu_changes) = async_channel::bounded(1);
    #[cfg(any(target_os = "macos", windows))]
    let (output_changed, output_changes) = async_channel::bounded(1);
    #[cfg(target_os = "macos")]
    let api = crate::services::application(cx);
    cx.set_global(Session {
        shared: Shared {
            tracks: Arc::new(Mutex::new(Tracks { preferences, ..Tracks::default() })),
            changed,
            menu_changed,
            #[cfg(any(target_os = "macos", windows))]
            output_changed,
            #[cfg(target_os = "macos")]
            api,
        },
        changes,
        menu_changes,
        last_id: 0,
        backend: None,
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        _output_monitor: cx.spawn(async move |cx| {
            let mut monitor = None;
            while output_changes.recv().await.is_ok() {
                cx.update(|cx| {
                    let shared = &cx.global::<Session>().shared;
                    let needed = {
                        let tracks = shared.lock_tracks();
                        tracks.preferences.pause_on_disconnect
                            && tracks
                                .by_focus
                                .last()
                                .and_then(|active| active.snapshot.as_ref())
                                .is_some_and(|snapshot| snapshot.playback == Playback::Playing)
                    };
                    if !needed {
                        monitor = None;
                    } else if monitor.is_none() {
                        let shared = shared.clone();
                        monitor = Some(platform::audio_output::watch(cx, move || {
                            shared.lock_tracks().output_disconnected()
                        }));
                    }
                });
            }
        }),
    });
}

pub fn menu_changes(cx: &App) -> Receiver<()> {
    cx.global::<Session>().menu_changes.clone()
}

pub fn menu_playback(cx: &App) -> Option<MenuPlayback> {
    cx.global::<Session>().shared.lock_tracks().menu_playback()
}

pub fn run_menu_action(id: u64, action: MenuAction, cx: &App) {
    let tracks = cx.global::<Session>().shared.lock_tracks();
    if let Some(active) = tracks.menu_track_for(id, action) {
        let _ = active.commands.try_send(TrackCommand::Menu(action));
    }
}

pub fn set_preferences(preferences: SystemMedia, cx: &mut App) {
    let shared = &cx.global::<Session>().shared;
    shared.lock_tracks().preferences = preferences;
    let _ = shared.changed.try_send(());
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    let _ = shared.output_changed.try_send(());
}

fn ensure_backend(window: &Window, cx: &mut App) {
    let scope = cfg!(target_os = "windows").then(|| window.window_handle());
    let session = cx.global_mut::<Session>();
    if session.backend.as_ref().is_none_or(|(window, _)| *window != scope) {
        session.backend = None;
        let shared = session.shared.clone();
        let changes = session.changes.clone();
        let backend = media_session::start(shared, changes, window, cx);
        cx.global_mut::<Session>().backend = Some((scope, backend));
    }
}

#[derive(Default)]
struct IdleSleepInhibition {
    system: Option<Task<()>>,
    display: Option<(AnyWindowHandle, Task<()>)>,
}

impl IdleSleepInhibition {
    fn sync(&mut self, mode: Mode, status: &Status, video_window: Option<AnyWindowHandle>, cx: &App) {
        if !matches!(status.phase, Phase::Playing | Phase::Buffering) {
            *self = Self::default();
            return;
        }
        self.system.get_or_insert_with(|| {
            let request = cx.prevent_idle_sleep("GiliGili 正在播放媒体");
            cx.spawn(async move |_| match request.await {
                Ok(_guard) => pending::<()>().await,
                Err(error) => eprintln!("无法阻止播放期间的系统自动休眠（{error:#}）。"),
            })
        });
        let target = video_window.filter(|_| !mode.audio_only() && status.display_size.is_some());
        if self.display.as_ref().map(|(window, _)| *window) == target {
            return;
        }
        self.display = target.map(|window| {
            let task = cx.spawn(async move |cx| {
                let Ok(request) = window.update(cx, |_, window, cx| {
                    window.prevent_display_sleep("GiliGili 正在播放视频", cx)
                }) else {
                    return;
                };
                match request.await {
                    Ok(_guard) => pending::<()>().await,
                    Err(error) => eprintln!("无法阻止视频播放期间的自动熄屏（{error:#}）。"),
                }
            });
            (window, task)
        });
    }
}

pub struct Track {
    id: u64,
    mode: Mode,
    shared: Shared,
    suspended: Option<Active>,
    idle_sleep_inhibition: IdleSleepInhibition,
    online: Option<app_core::offline::OnlinePlayback>,
    _commands: Task<()>,
}

impl Track {
    pub fn update_menu_controls(&self, update: impl FnOnce(&mut MenuControls)) {
        let mut tracks = self.shared.lock_tracks();
        let before = tracks.menu_playback();
        if let Some(active) = tracks.by_focus.iter_mut().find(|active| active.id == self.id) {
            let mut controls = active.controls;
            update(&mut controls);
            let mute_changed = active.controls.muted != controls.muted;
            active.controls = controls;
            if mute_changed {
                let _ = self.shared.changed.try_send(());
            }
            if before != tracks.menu_playback() {
                let _ = self.shared.menu_changed.try_send(());
            }
        }
    }

    pub fn set_on_playback_page(&self, visible: bool) {
        let mut tracks = self.shared.lock_tracks();
        if let Some(active) = tracks.by_focus.iter_mut().find(|active| active.id == self.id) {
            active.on_playback_page = visible;
            let _ = self.shared.changed.try_send(());
        }
    }

    pub fn update_neighbors(&self, neighbors: Option<EpisodeNeighbors>) {
        let mut tracks = self.shared.lock_tracks();
        if let Some(active) = tracks.by_focus.iter_mut().find(|active| active.id == self.id)
            && active.neighbors != neighbors
        {
            active.neighbors = neighbors;
            let _ = self.shared.changed.try_send(());
        }
    }

    pub fn update_artist(&self, artist: Arc<str>) {
        let mut tracks = self.shared.lock_tracks();
        if let Some(active) = tracks.by_focus.iter_mut().find(|active| active.id == self.id) {
            active.metadata.artist = Some(artist.clone());
            if let Some(snapshot) = &mut active.snapshot {
                snapshot.metadata.artist = Some(artist);
            }
            let _ = self.shared.changed.try_send(());
        }
    }

    pub fn new<T: 'static>(
        metadata: Metadata,
        on_playback_page: bool,
        mode: Mode,
        player: &dyn Player,
        window: &Window,
        cx: &mut Context<T>,
        handle: fn(&mut T, TrackCommand, &mut Window, &mut Context<T>),
    ) -> Self {
        let session = cx.global_mut::<Session>();
        session.last_id += 1;
        let id = session.last_id;
        let shared = session.shared.clone();
        let (commands, receiver) = async_channel::unbounded();
        let track = Active {
            id,
            metadata,
            neighbors: None,
            on_playback_page,
            commands,
            snapshot: None,
            controls: MenuControls::default(),
            audio: player.output_gate(),
        };
        shared.insert(track, window, cx);
        let system_session = shared.clone();
        let mut owner = PlaybackWindow::new(window, cx);
        let commands = cx.spawn_in(window, async move |view, cx| {
            while let Ok(command) = receiver.recv().await {
                let selected = {
                    let tracks = system_session.lock_tracks();
                    match command {
                        TrackCommand::System(_) => {
                            tracks.system_track().is_some_and(|(track, _)| track.id == id)
                        }
                        #[cfg(any(target_os = "macos", target_os = "windows"))]
                        TrackCommand::OutputDisconnected => {
                            tracks.preferences.pause_on_disconnect
                                && tracks.by_focus.iter().any(|track| track.id == id)
                        }
                        TrackCommand::Menu(action) => tracks.menu_track_for(id, action).is_some(),
                    }
                };
                if !selected {
                    continue;
                }
                owner.reveal(cx);
                owner.reattach(cx).await;
                let dispatched = update_in_owner_window(&view, cx, |view, window, cx| {
                    handle(view, command, window, cx);
                });
                if dispatched.is_err() {
                    break;
                }
            }
        });
        Self {
            id,
            mode,
            shared,
            suspended: None,
            idle_sleep_inhibition: IdleSleepInhibition::default(),
            online: None,
            _commands: commands,
        }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn with_online_playback(mut self, online: bool, cx: &App) -> Self {
        self.online = online.then(|| crate::services::application(cx).online_playback());
        self
    }

    pub fn mode(&self) -> Mode {
        self.mode
    }

    pub fn set_vod_mode(&mut self, audio_only: bool) {
        self.mode = Mode::vod(audio_only);
    }

    pub fn sync_resources(&mut self, status: &Status, video_window: Option<AnyWindowHandle>, cx: &App) {
        if self.suspended.is_some() {
            return;
        }
        if let Some(playback) = &mut self.online {
            playback.update(&status.phase);
        }
        self.idle_sleep_inhibition.sync(self.mode, status, video_window, cx);
    }

    pub fn release_resources(&mut self) {
        if let Some(playback) = &mut self.online {
            playback.suspend();
        }
        self.idle_sleep_inhibition = IdleSleepInhibition::default();
    }

    pub fn suspend(&mut self) {
        self.release_resources();
        if self.suspended.is_none() {
            self.suspended = self.shared.remove(self.id);
        }
    }

    pub fn resume(&mut self, window: &Window, cx: &mut App) {
        if let Some(track) = self.suspended.take() {
            self.shared.insert(track, window, cx);
        }
    }

    pub fn focus(&self, window: &Window, cx: &mut App) {
        {
            let mut tracks = self.shared.lock_tracks();
            let Some(index) = tracks.by_focus.iter().position(|track| track.id == self.id) else {
                return;
            };
            let before = tracks.menu_playback();
            tracks.by_focus[index..].rotate_left(1);
            tracks.sync_audio();
            if before != tracks.menu_playback() {
                let _ = self.shared.menu_changed.try_send(());
            }
        }
        ensure_backend(window, cx);
        #[cfg(any(target_os = "macos", windows))]
        let _ = self.shared.output_changed.try_send(());
        let _ = self.shared.changed.try_send(());
    }

    pub fn publish(
        &self,
        status: &Status,
        confirmed: Option<Duration>,
        controllable: bool,
        controls: MenuControls,
        neighbors: Option<EpisodeNeighbors>,
    ) {
        let playback = match status.phase {
            Phase::Playing | Phase::Buffering => Playback::Playing,
            Phase::Paused => Playback::Paused,
            Phase::Ended => Playback::Ended,
            Phase::Loading | Phase::Failed(_) => return,
        };
        let mut tracks = self.shared.lock_tracks();
        let focused = tracks.by_focus.last().is_some_and(|track| track.id == self.id);
        let before = tracks.menu_playback();
        let Some(active) = tracks.by_focus.iter_mut().find(|active| active.id == self.id) else {
            return;
        };
        let (duration, position, seek_revision) = match self.mode {
            Mode::Live { .. } => (None, Duration::ZERO, 0),
            Mode::Video | Mode::Audio => {
                let duration = Duration::try_from_secs_f64(status.duration)
                    .ok()
                    .filter(|duration| !duration.is_zero());
                let (position, revision) = confirmed
                    .map(|position| (position, status.seek_revision))
                    .or_else(|| {
                        active
                            .snapshot
                            .as_ref()
                            .map(|snapshot| (snapshot.position, snapshot.seek_revision))
                    })
                    .unwrap_or_default();
                (duration, position, revision)
            }
        };
        #[cfg(any(target_os = "macos", windows))]
        if focused
            && active
                .snapshot
                .as_ref()
                .is_none_or(|previous| previous.playback != playback)
        {
            let _ = self.shared.output_changed.try_send(());
        }
        active.snapshot = Some(Snapshot {
            id: self.id,
            metadata: active.metadata.clone(),
            playback,
            position,
            duration,
            seek_revision,
            controllable,
            seekable: duration.is_some() && status.seekable,
            can_previous: false,
            can_next: false,
            live: matches!(self.mode, Mode::Live { .. }),
            speed: status.speed,
        });
        active.controls = controls;
        active.neighbors = neighbors;
        if focused {
            let _ = self.shared.changed.try_send(());
        }
        if before != tracks.menu_playback() {
            let _ = self.shared.menu_changed.try_send(());
        }
    }
}

impl Drop for Track {
    fn drop(&mut self) {
        self.shared.remove(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn playback_keeps_only_visible_video_awake(cx: &mut gpui::TestAppContext) {
        let window = cx.add_empty_window().update(|window, _| window.window_handle());
        let mut inhibition = IdleSleepInhibition::default();
        let mut sync = |mode, phase, video_window, display_size, system, display| {
            let status = Status { phase, display_size, ..Status::default() };
            cx.update(|cx| inhibition.sync(mode, &status, video_window, cx));
            cx.run_until_parked();
            assert_eq!(cx.active_idle_sleep_preventions(), system);
            assert_eq!(cx.active_display_sleep_preventions(), display);
        };
        let size = Some([1280, 720]);
        sync(Mode::Video, Phase::Buffering, Some(window), None, 1, 0);
        sync(Mode::Video, Phase::Playing, Some(window), size, 1, 1);
        sync(Mode::Video, Phase::Buffering, Some(window), size, 1, 1);
        sync(Mode::Audio, Phase::Playing, Some(window), size, 1, 0);
        sync(Mode::Live { audio_only: false }, Phase::Playing, Some(window), size, 1, 1);
        sync(Mode::Live { audio_only: true }, Phase::Playing, Some(window), size, 1, 0);
        sync(Mode::Video, Phase::Playing, None, size, 1, 0);
        sync(Mode::Video, Phase::Playing, Some(window), size, 1, 1);
        sync(Mode::Video, Phase::Paused, Some(window), size, 0, 0);
        sync(Mode::Video, Phase::Playing, Some(window), size, 1, 1);
        sync(Mode::Video, Phase::Ended, Some(window), size, 0, 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_theater_is_available_without_enabling_vod_commands() {
        let controls = MenuControls { theater: Some(true), ..Default::default() };
        assert!(matches!(controls.item(MenuAction::Theater), MenuItemState::Toggle(true)));
        assert!(matches!(controls.item(MenuAction::Rotate), MenuItemState::Unavailable));
    }

    fn track(id: u64, controllable: Option<bool>) -> Active {
        let metadata = Metadata {
            title: format!("Track {id}").into(),
            artist: Some("Author".into()),
            cover_url: Some("https://example.com/cover.png".into()),
        };
        Active {
            id,
            metadata: metadata.clone(),
            neighbors: None,
            on_playback_page: true,
            commands: async_channel::unbounded().0,
            snapshot: controllable.map(|controllable| Snapshot {
                id,
                metadata,
                playback: Playback::Playing,
                position: Duration::ZERO,
                duration: None,
                seek_revision: 0,
                controllable,
                seekable: false,
                can_previous: false,
                can_next: false,
                live: false,
                speed: 1.,
            }),
            controls: MenuControls::default(),
            audio: OutputGate::default(),
        }
    }

    #[cfg(not(target_os = "macos"))]
    fn shared(tracks: Tracks) -> (Shared, Receiver<()>, Receiver<()>) {
        let (changed, changes) = async_channel::bounded(1);
        let (menu_changed, menu_changes) = async_channel::bounded(1);
        (
            Shared {
                tracks: Arc::new(Mutex::new(tracks)),
                changed,
                menu_changed,
                #[cfg(windows)]
                output_changed: async_channel::bounded(1).0,
            },
            changes,
            menu_changes,
        )
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn poisoned_audio_routing_is_repaired_without_losing_tracks() {
        let background = track(1, Some(true));
        let foreground = track(2, Some(true));
        let background_audio = background.audio.clone();
        let foreground_audio = foreground.audio.clone();
        let (session, changes, menu_changes) = shared(Tracks {
            by_focus: vec![background, foreground],
            ..Tracks::default()
        });
        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _tracks = session.tracks.lock().unwrap();
            foreground_audio.set_muted(true);
            std::panic::resume_unwind(Box::new(()));
        }));
        assert!(interrupted.is_err());

        assert_eq!(session.snapshot().map(|track| track.id), Some(2));
        assert!(background_audio.muted());
        assert!(!foreground_audio.muted());
        assert_eq!(changes.try_recv(), Ok(()));
        assert_eq!(menu_changes.try_recv(), Ok(()));
        assert_eq!(session.snapshot().map(|track| track.id), Some(2));
        assert_eq!(changes.try_recv(), Err(async_channel::TryRecvError::Empty));
        assert_eq!(menu_changes.try_recv(), Err(async_channel::TryRecvError::Empty));
        assert_eq!(session.remove(2).map(|track| track.id), Some(2));
        assert!(!background_audio.muted());
        assert!(foreground_audio.muted());
        assert_eq!(session.snapshot().map(|track| track.id), Some(1));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn interrupted_menu_update_keeps_the_published_controls() {
        let (session, _, _) = shared(Tracks {
            by_focus: vec![track(1, Some(true))],
            ..Tracks::default()
        });
        let track = Track {
            id: 1,
            mode: Mode::Video,
            shared: session.clone(),
            suspended: None,
            idle_sleep_inhibition: IdleSleepInhibition::default(),
            online: None,
            _commands: Task::ready(()),
        };
        let interrupted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            track.update_menu_controls(|controls| {
                controls.muted = true;
                std::panic::resume_unwind(Box::new(()));
            });
        }));
        assert!(interrupted.is_err());
        assert_eq!(session.snapshot().map(|track| track.id), Some(1));

        track.update_menu_controls(|controls| controls.muted = true);
        assert!(session.snapshot().is_none());
        drop(track);
        assert!(session.remove(1).is_none());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn system_command_does_not_follow_a_track_change_during_matching() {
        let mut first = track(1, Some(true));
        let mut second = track(2, Some(true));
        let (first_tx, first_rx) = async_channel::unbounded();
        let (second_tx, second_rx) = async_channel::unbounded();
        first.commands = first_tx;
        second.commands = second_tx;
        let (session, _, _) = shared(Tracks { by_focus: vec![first, second], ..Tracks::default() });

        session.dispatch(Command::Pause, |id| {
            assert!(session.tracks.try_lock().is_ok());
            assert_eq!(session.remove(id).map(|track| track.id), Some(2));
            true
        });

        assert!(first_rx.try_recv().is_err());
        assert!(second_rx.try_recv().is_err());
        session.dispatch(Command::Pause, |id| id == 1);
        assert!(matches!(first_rx.try_recv(), Ok(TrackCommand::System(Command::Pause))));
    }

    #[test]
    fn system_snapshot_respects_privacy_and_releases_without_removing_menu() {
        let mut tracks = Tracks {
            by_focus: vec![track(1, Some(true))],
            ..Tracks::default()
        };
        let published = tracks.system_snapshot().unwrap();
        assert_eq!(published.metadata.title.as_ref(), "Track 1");
        assert!(published.metadata.artist.is_some());
        assert!(published.metadata.cover_url.is_some());

        tracks.preferences.hide_metadata = true;
        let private = tracks.system_snapshot().unwrap();
        assert_eq!(private.metadata.title.as_ref(), platform::APP_NAME);
        assert_eq!(private.metadata.artist, None);
        assert_eq!(private.metadata.cover_url, None);
        assert_eq!(tracks.menu_playback().unwrap().title.as_ref(), "Track 1");

        tracks.by_focus[0].controls.muted = true;
        assert!(tracks.system_snapshot().is_none());
        tracks.by_focus[0].controls.muted = false;
        tracks.by_focus[0].on_playback_page = false;
        assert!(tracks.system_snapshot().is_none());
        tracks.by_focus[0].on_playback_page = true;
        tracks.preferences.enabled = false;
        assert!(tracks.system_snapshot().is_none());
        assert!(tracks.menu_playback().is_some());
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn output_pause_is_independent_and_only_targets_ungated_tracks() {
        let mut tracks = Tracks { by_focus: Vec::new(), ..Tracks::default() };
        let mut first = track(1, Some(true));
        let mut second = track(2, Some(true));
        let (first_tx, first_rx) = async_channel::unbounded();
        let (second_tx, second_rx) = async_channel::unbounded();
        first.commands = first_tx;
        second.commands = second_tx;
        tracks.by_focus = vec![first, second];
        tracks.sync_audio();
        tracks.preferences.enabled = false;
        tracks.output_disconnected();
        assert!(first_rx.try_recv().is_err());
        assert!(matches!(second_rx.try_recv(), Ok(TrackCommand::OutputDisconnected)));
        tracks.preferences.pause_on_disconnect = false;
        tracks.output_disconnected();
        assert!(second_rx.try_recv().is_err());
    }

    #[test]
    fn playback_menu_skips_pending_and_uncontrollable_tracks() {
        let mut tracks = Tracks {
            by_focus: vec![track(1, Some(true)), track(2, Some(false)), track(3, None)],
            ..Tracks::default()
        };
        assert_eq!(tracks.menu_playback().map(|state| state.id), Some(1));
        assert!(tracks.menu_track_for(1, MenuAction::Mute).is_some());
        assert!(tracks.menu_track_for(1, MenuAction::PictureInPicture).is_none());

        tracks.by_focus.push(track(4, Some(true)));
        assert_eq!(tracks.menu_playback().map(|state| state.id), Some(4));
        assert!(tracks.menu_track_for(1, MenuAction::Mute).is_none());
    }
}
