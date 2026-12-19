use ui_kit::ui::player::overlay::PlayerControls;
use std::time::{Duration, Instant};

use gpui_kit::{
    Along, Axis, Context, KeyContext, Pixels, Point, ScrollDelta, ScrollEvent, ScrollSource, Task,
    TouchPhase, Window, px,
};
use media_core::playback::NORMAL_RATE;

use ui_core::shortcuts::{MovePlayerPane, SeekInPlayerList, Shortcut, ShortcutBindings, release_key};
use ui_kit::ui::player::{
    input::{
        TouchSeek, ScrollAction, X11_RELEASE_DELAY, control_shortcuts_allowed, player_shortcuts_allowed,
    },
    volume::{STEP, VolumeAction},
};

use super::{
    DanmakuPreferences, DetailView, FullscreenMode, Playback, Screenshot, chrome::ControlPanel,
    fullscreen::HoldTrigger, overlay::ExpandedPlayerMode, timestamp,
};

const POINTER_SCROLL_IDLE: Duration = Duration::from_millis(250);
const SCROLL_AXIS_THRESHOLD: Pixels = px(8.);
const SCROLL_AXIS_DOMINANCE: f32 = 1.5;

fn accepts_shortcut_focus(
    panel: Option<ControlPanel>,
    shortcut: Option<Shortcut>,
    contexts: &[KeyContext],
) -> bool {
    match (panel, shortcut) {
        (Some(ControlPanel::Info), Some(Shortcut::Stats)) => control_shortcuts_allowed(contexts),
        _ => player_shortcuts_allowed(contexts),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Backward,
    Forward,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlayerPane {
    Player,
    Comments,
    Sidebar,
}

#[derive(Debug, PartialEq, Eq)]
enum DismissAction {
    FocusPlayer,
    ExitFullscreen,
    ExitTheater,
}

fn dismiss_action(
    pane: Option<PlayerPane>,
    editing: bool,
    mode: Option<ExpandedPlayerMode>,
) -> Option<DismissAction> {
    if matches!(pane, Some(PlayerPane::Comments | PlayerPane::Sidebar)) || (pane.is_some() && editing) {
        return Some(DismissAction::FocusPlayer);
    }
    match mode {
        Some(ExpandedPlayerMode::Fullscreen) => Some(DismissAction::ExitFullscreen),
        Some(ExpandedPlayerMode::Theater) => Some(DismissAction::ExitTheater),
        None => None,
    }
}

impl PlayerPane {
    fn permits_playback_shortcut(self, shortcut: Shortcut, in_theater: bool) -> bool {
        self == Self::Player
            || matches!(shortcut, Shortcut::PlayPause | Shortcut::Mute | Shortcut::AudioOnly)
            || self == Self::Sidebar && in_theater && shortcut == Shortcut::Theater
    }

    fn neighbor(self, direction: MovePlayerPane) -> Option<Self> {
        match (self, direction) {
            (Self::Player, MovePlayerPane::Down) => Some(Self::Comments),
            (Self::Player, MovePlayerPane::Right) => Some(Self::Sidebar),
            (Self::Comments, MovePlayerPane::Up) | (Self::Sidebar, MovePlayerPane::Left) => {
                Some(Self::Player)
            }
            _ => None,
        }
    }
}

pub(super) struct SeekJump {
    pub(super) from: f64,
    pub(super) to: f64,
}

#[derive(Clone, Copy)]
enum ScrollInput {
    Wheel(ScrollSource, Instant),
    PrecisePointer(Instant),
    Trackpad,
    Momentum,
}

impl ScrollInput {
    fn continues(self, next: Self, phase: TouchPhase) -> bool {
        match (self, next) {
            (Self::Trackpad | Self::Momentum, Self::Momentum) => true,
            (Self::Trackpad, Self::Trackpad) => phase != TouchPhase::Started,
            (Self::PrecisePointer(last), Self::PrecisePointer(now)) => {
                now.duration_since(last) < POINTER_SCROLL_IDLE
            }
            (Self::Wheel(source, last), Self::Wheel(next, now)) => {
                source == next
                    && phase != TouchPhase::Started
                    && now.duration_since(last) < POINTER_SCROLL_IDLE
            }
            _ => false,
        }
    }
}

enum ScrollMotion {
    Undecided(Point<Pixels>),
    Locked(Axis),
}

impl Default for ScrollMotion {
    fn default() -> Self {
        Self::Undecided(Point::default())
    }
}

impl ScrollMotion {
    fn project(&mut self, delta: Point<Pixels>, momentum: bool) -> Option<Point<Pixels>> {
        let (axis, movement) = match self {
            Self::Locked(axis) => (*axis, delta),
            Self::Undecided(_) if momentum => return None,
            Self::Undecided(accumulated) => {
                *accumulated += delta;
                let x = accumulated.x.abs();
                let y = accumulated.y.abs();
                let axis = if x >= SCROLL_AXIS_THRESHOLD && x >= y * SCROLL_AXIS_DOMINANCE {
                    Axis::Horizontal
                } else if y >= SCROLL_AXIS_THRESHOLD && y >= x * SCROLL_AXIS_DOMINANCE {
                    Axis::Vertical
                } else {
                    return None;
                };
                let movement = *accumulated;
                *self = Self::Locked(axis);
                (axis, movement)
            }
        };
        Some(movement.apply_along(axis.invert(), |_| Pixels::ZERO))
    }
}

enum ScrollDispatch {
    Pass,
    Consume,
    Action(ScrollAction),
}

#[derive(Default)]
pub(super) struct PlaybackScroll {
    input: Option<ScrollInput>,
    motion: ScrollMotion,
    pub(super) seek_origin: Option<f64>,
}

impl PlaybackScroll {
    fn update(&mut self, event: &ScrollEvent, now: Instant, size: [f32; 2]) -> ScrollDispatch {
        let input = match (event.source, event.touch_phase, event.delta) {
            (ScrollSource::Touch, _, _) | (_, TouchPhase::Cancelled, _) => {
                *self = Self::default();
                return ScrollDispatch::Pass;
            }
            (source, _, ScrollDelta::Lines(_)) => ScrollInput::Wheel(source, now),
            (ScrollSource::Pointer | ScrollSource::Wheel, _, _) => ScrollInput::PrecisePointer(now),
            (ScrollSource::Trackpad, _, _) => ScrollInput::Trackpad,
            (ScrollSource::TrackpadMomentum, _, _) => ScrollInput::Momentum,
        };
        if !self
            .input
            .is_some_and(|previous| previous.continues(input, event.touch_phase))
        {
            self.motion = ScrollMotion::default();
            self.seek_origin = None;
        }
        self.input = Some(input);
        if event.modifiers.modified() {
            return ScrollDispatch::Pass;
        }
        let ScrollDelta::Pixels(delta) = event.delta else {
            return ScrollAction::from_event(event, size)
                .map_or(ScrollDispatch::Pass, ScrollDispatch::Action);
        };
        let Some(delta) = self.motion.project(delta, matches!(input, ScrollInput::Momentum)) else {
            return ScrollDispatch::Consume;
        };
        let projected = ScrollEvent { delta: ScrollDelta::Pixels(delta), ..event.clone() };
        ScrollAction::from_event(&projected, size)
            .map_or(ScrollDispatch::Consume, ScrollDispatch::Action)
    }

    fn seek_hint(&mut self, origin: f64, position: f64) -> String {
        self.seek_origin = Some(origin);
        let target = timestamp(position);
        let delta = position - origin;
        if delta == 0. {
            return format!("定位至 {target}");
        }
        let direction = if delta > 0. { "快进" } else { "快退" };
        let magnitude = delta.abs();
        if magnitude < 1. {
            format!("{direction} <1 秒至 {target}")
        } else {
            format!("{direction} {} 秒至 {target}", magnitude.round() as u64)
        }
    }
}

#[derive(Default)]
pub(super) enum HeldKey {
    #[default]
    Released,
    Forward {
        key: String,
        release: Option<Task<()>>,
    },
}

impl DetailView {
    pub(super) fn capture_space_down(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self
            .pressed_keys
            .capture_playback_space_down(event, self.player_window.in_pip(), window, cx)
        {
            self.playback_key(Shortcut::PlayPause, event, window, cx);
        }
    }

    pub(super) fn capture_space_up(
        &mut self,
        event: &gpui_kit::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.pressed_keys
            .capture_playback_space_up(event, self.player_window.in_pip(), window, cx);
    }

    pub(super) fn on_key_down(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player_window.in_pip() {
            return;
        }
        let Some(pane) = self.keyboard_pane(window, cx) else {
            return;
        };
        let shortcut = ShortcutBindings::resolve(&event.keystroke, cx);
        if !accepts_shortcut_focus(self.control_menu.active(), shortcut, &window.context_stack()) {
            return;
        }
        let Some(shortcut) = shortcut else {
            if pane == PlayerPane::Player && self.seek_by_digit(event, window, cx) {
                cx.stop_propagation();
            }
            return;
        };
        if shortcut == Shortcut::PlayerSidebar {
            if !self.player_sidebar_shortcut_available(pane, window) {
                return;
            }
            if !event.is_held && self.pressed_keys.accept(event, shortcut, cx) {
                self.toggle_player_sidebar(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        if !pane.permits_playback_shortcut(shortcut, self.is_theater(window)) {
            return;
        }
        if self.handle_playback_key(shortcut, event, window, cx) {
            cx.stop_propagation();
        }
    }

    pub fn handle_playback_key(
        &mut self,
        shortcut: Shortcut,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        (shortcut != Shortcut::Like && !self.pressed_keys.accept(event, shortcut, cx))
            || self.playback_key(shortcut, event, window, cx)
    }

    pub fn rate_shortcut(&mut self, shortcut: Shortcut, cx: &mut Context<Self>) {
        match shortcut {
            Shortcut::RateDown => self.step_rate(Direction::Backward, cx),
            Shortcut::RateUp => self.step_rate(Direction::Forward, cx),
            Shortcut::RateNormal => self.set_shortcut_rate(NORMAL_RATE, cx),
            _ => {}
        }
    }

    pub(super) fn playback_key(
        &mut self,
        shortcut: Shortcut,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let fullscreen = self.is_player_fullscreen(window);
        if self.controls_locked(window)
            && !matches!(shortcut, Shortcut::Lock | Shortcut::Fullscreen | Shortcut::Screenshot)
        {
            return true;
        }
        match shortcut {
            Shortcut::PlayPause => {
                ui_kit::ui::player::overlay::restore_after_shortcut(window, cx);
                self.toggle(window, cx);
            }
            Shortcut::Fullscreen if !self.media.audio_only => {
                self.change_fullscreen(FullscreenMode::Native, window, cx)
            }
            Shortcut::Theater if self.theater_available(window) => self.toggle_theater(window, cx),
            Shortcut::VolumeUp => self.on_volume_action(VolumeAction::Step(STEP), window, cx),
            Shortcut::VolumeDown => self.on_volume_action(VolumeAction::Step(-STEP), window, cx),
            Shortcut::SeekBackward => self.seek(-self.settings.seek_seconds, cx),
            Shortcut::SeekForward
                if event.is_held || matches!(self.playback, Playback::Active { .. }) =>
            {
                match &mut self.held_key {
                    HeldKey::Released if !event.is_held => {
                        self.held_key = HeldKey::Forward {
                            key: release_key(&event.keystroke).to_owned(),
                            release: None,
                        };
                        self.begin_speed_hold(HoldTrigger::Keyboard, window, cx);
                    }
                    HeldKey::Forward { key, release } if key == release_key(&event.keystroke) => {
                        release.take();
                    }
                    _ => {}
                }
            }
            Shortcut::RateDown | Shortcut::RateUp | Shortcut::RateNormal => {
                self.rate_shortcut(shortcut, cx)
            }
            Shortcut::Danmaku if fullscreen => cx.emit(DanmakuPreferences::ToggleWithHint),
            Shortcut::Danmaku => self.toggle_danmaku(cx),
            Shortcut::Mute => self.on_volume_action(VolumeAction::ToggleMute, window, cx),
            Shortcut::Pip if !fullscreen => self.enter_pip(window, cx),
            Shortcut::Screenshot if !self.media.audio_only => self.save_screenshot(window, cx),
            Shortcut::Quality if self.keyboard_quality_available(window) => {
                self.open_keyboard_quality(window, cx);
            }
            Shortcut::Rotate if !self.media.audio_only => self.rotate_clockwise(cx),
            Shortcut::AudioOnly => self.toggle_audio_only(window, cx),
            Shortcut::Repeat => self.toggle_repeat(cx),
            Shortcut::Stats if matches!(self.playback, Playback::Active { .. }) => {
                self.toggle_stats(window, cx);
            }
            Shortcut::CopyTimeLink => {
                if !self.copy_time_link(window, cx) {
                    return false;
                }
            }
            Shortcut::Lock if fullscreen => self.toggle_control_lock(window, cx),
            Shortcut::ComposeDanmaku if !self.media.audio_only && !self.playback_kind().is_offline() => {
                self.focus_danmaku_input(window, cx);
            }
            Shortcut::SkipSegment if !self.media.audio_only => {
                if !self.skip_manual_segment() {
                    return false;
                }
                cx.notify();
            }
            Shortcut::Captions if self.captions_available() => self.toggle_captions(cx),
            Shortcut::Coin => {
                let origin = self.shortcut_panel_origin(window);
                self.open_coins(origin, window, cx);
            }
            Shortcut::Favorite => {
                let origin = self.shortcut_panel_origin(window);
                self.favorite_video(origin, window, cx);
            }
            Shortcut::ToggleOwnerFollow if self.owner_follow_shortcut_available() => {
                self.toggle_owner_follow(window, cx);
            }
            Shortcut::OwnerProfile if self.open_owner_profile(window, cx) => {}
            Shortcut::VideoDetails if !fullscreen && self.video_details_available() => {
                let origin = self.shortcut_panel_origin(window);
                if self.toggle_video_details(origin, window, cx) {
                    self.interaction_anchor.scroll_to(window, cx);
                }
            }
            Shortcut::WatchLater => self.toggle_watch_later(window, cx),
            Shortcut::PreviousEpisode => self.step_episode(Direction::Backward, window, cx),
            Shortcut::NextEpisode => self.step_episode(Direction::Forward, window, cx),
            Shortcut::Like => {
                self.begin_like_shortcut(release_key(&event.keystroke), event.is_held, window, cx)
            }
            _ => return false,
        }
        if fullscreen && self.is_player_fullscreen(window) {
            let hint = match shortcut {
                Shortcut::VolumeUp | Shortcut::VolumeDown | Shortcut::Mute => {
                    Some(format!("音量 {}%", self.player_volume().level))
                }
                Shortcut::RateDown | Shortcut::RateUp | Shortcut::RateNormal => {
                    Some(format!("倍速 {}", super::options::rate_label(self.video_options().rate)))
                }
                Shortcut::SeekBackward => Some(format!("后退 {} 秒", self.settings.seek_seconds)),
                Shortcut::SeekForward => Some(format!("快进 {} 秒", self.settings.seek_seconds)),
                _ => None,
            };
            if let Some(hint) = hint {
                self.player_hint(hint, window, cx);
            }
        }
        if fullscreen
            && matches!(
                shortcut,
                Shortcut::Coin | Shortcut::Favorite | Shortcut::WatchLater | Shortcut::Like
            )
        {
            self.show_controls(window, cx);
        }
        true
    }

    pub fn on_key_up(
        &mut self,
        event: &gpui_kit::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.release_like_shortcut(release_key(&event.keystroke), window, cx) {
            return true;
        }
        let released = self.pressed_keys.release(event);
        let HeldKey::Forward { key, release } = &mut self.held_key else {
            return released;
        };
        if key != release_key(&event.keystroke) {
            return released;
        }
        if cx.compositor_name() == "X11" {
            *release = Some(cx.spawn(async move |view, cx| {
                cx.background_executor().timer(X11_RELEASE_DELAY).await;
                let _ = view.update(cx, |view, cx| view.finish_forward_press(cx));
            }));
        } else {
            self.finish_forward_press(cx);
        }
        true
    }

    fn seek_by_digit(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.modifiers.modified() || self.controls_locked(window) {
            return false;
        }
        let Some(index) = ui_core::shortcuts::PERCENT_KEYS
            .iter()
            .position(|key| *key == event.keystroke.key)
        else {
            return false;
        };
        let Playback::Active { status, .. } = &self.playback else {
            return false;
        };
        if !self.percent_seek_available() {
            return false;
        }
        if !event.is_held {
            let position =
                (index as f64 / ui_core::shortcuts::PERCENT_KEYS.len() as f64) * status.duration;
            self.seek_to(position);
            self.sync_progress(true, window, cx);
            cx.notify();
        }
        true
    }

    fn percent_seek_available(&self) -> bool {
        matches!(&self.playback, Playback::Active { status, .. } if super::seek::can_seek(status))
            && !self.interaction_waiting()
    }

    fn finish_forward_press(&mut self, cx: &mut Context<Self>) {
        self.held_key = HeldKey::Released;
        if !self.release_speed_hold_from(HoldTrigger::Keyboard, cx) {
            self.seek(self.settings.seek_seconds, cx);
        }
    }

    pub(super) fn player_focus_lost(&mut self, cx: &mut Context<Self>) {
        if !self.player_window.in_pip() {
            self.pressed_keys.clear();
        }
        self.cancel_player_input(cx);
    }

    pub(super) fn cancel_player_input(&mut self, cx: &mut Context<Self>) {
        self.held_key = HeldKey::Released;
        self.pending_stage_click.take();
        self.playback_scroll = PlaybackScroll::default();
        self.overlay.cancel_pan();
        self.release_speed_hold(cx);
        self.cancel_triple_hold(cx);
    }

    pub(super) fn player_scroll(
        &mut self,
        event: &ScrollEvent,
        size: [f32; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.controls_locked(window) || !matches!(self.playback, Playback::Active { .. }) {
            return false;
        }
        if event.source == ScrollSource::Touch {
            if !self.is_player_fullscreen(window) || self.interaction_waiting() {
                self.overlay.cancel_pan();
                return false;
            }
            let Playback::Active { status, progress, .. } = &self.playback else {
                return false;
            };
            let duration = status.duration;
            let position = super::seek::can_seek(status).then_some(match *progress {
                super::Progress::Seeking { position, .. } => position,
                _ => status.position,
            });
            match self.touch_scroll(event, size, position, self.media.audio_only, window, cx) {
                Some(TouchSeek::Preview(position)) => {
                    self.player_hint(timestamp(position.clamp(0., duration)), window, cx);
                }
                Some(TouchSeek::Commit(position)) => {
                    self.seek_to(position);
                    self.sync_progress(true, window, cx);
                    cx.notify();
                }
                None => {}
            }
            return true;
        }
        match self.playback_scroll.update(event, Instant::now(), size) {
            ScrollDispatch::Action(ScrollAction::Volume(delta)) => {
                self.playback_scroll.seek_origin = None;
                self.on_volume_action(VolumeAction::Step(delta), window, cx);
                if !self.player_window.in_pip() {
                    self.player_hint(format!("音量 {}%", self.player_volume().level), window, cx);
                }
            }
            ScrollDispatch::Action(ScrollAction::Seek(seconds)) if !self.interaction_waiting() => {
                let previous = self.playback_scroll.seek_origin.take();
                if let Some(jump) = self.seek_relative(seconds, cx) {
                    self.sync_progress(true, window, cx);
                    if !self.player_window.in_pip() {
                        let hint =
                            self.playback_scroll.seek_hint(previous.unwrap_or(jump.from), jump.to);
                        self.player_hint(hint, window, cx);
                    }
                }
            }
            ScrollDispatch::Consume => return true,
            _ => return false,
        }
        true
    }

    pub(super) fn sidebar_available(&self, window: &Window) -> bool {
        !self.is_player_fullscreen(window)
            && !self.is_theater(window)
            && !self.media.audio_only
            && self.playback_kind().is_online()
            && !self.player_window.in_pip()
    }

    fn keyboard_pane(&self, window: &Window, cx: &gpui_kit::App) -> Option<PlayerPane> {
        if self.expanded_player_mode(window).is_some()
            && self.player_sidebar_open()
            && self.player_sidebar_focus.contains_focused(window, cx)
        {
            Some(PlayerPane::Sidebar)
        } else if self.focus.contains_focused(window, cx) {
            Some(PlayerPane::Player)
        } else if self
            .visible_keyboard_comments(window, cx)
            .is_some_and(|comments| comments.read(cx).keyboard_focus().contains_focused(window, cx))
        {
            Some(PlayerPane::Comments)
        } else if self.episodes_focus.contains_focused(window, cx) {
            Some(PlayerPane::Sidebar)
        } else {
            None
        }
    }

    fn keyboard_pane_available(&self, pane: PlayerPane, window: &Window, cx: &gpui_kit::App) -> bool {
        match pane {
            PlayerPane::Player => !self.player_window.in_pip(),
            PlayerPane::Comments => self.visible_keyboard_comments(window, cx).is_some(),
            PlayerPane::Sidebar => {
                if self.expanded_player_mode(window).is_some() {
                    self.player_sidebar_open()
                } else {
                    self.sidebar_available(window)
                        && self.keyboard_sidebar_available(self.has_sidebar_column(cx))
                }
            }
        }
    }

    fn focus_keyboard_pane(&mut self, pane: PlayerPane, window: &mut Window, cx: &mut Context<Self>) {
        match pane {
            PlayerPane::Player => {
                window.focus(&self.focus, cx);
                if !self.is_player_fullscreen(window) {
                    self.scroll.set_offset(Default::default());
                }
                self.show_controls(window, cx);
            }
            PlayerPane::Comments => {
                if let Some(comments) = self.visible_keyboard_comments(window, cx) {
                    comments.update(cx, |comments, cx| comments.focus_keyboard_list(window, cx));
                }
            }
            PlayerPane::Sidebar => {
                if self.expanded_player_mode(window).is_some() {
                    self.focus_player_sidebar(window, cx);
                } else {
                    window.focus(&self.episodes_focus, cx);
                    self.prepare_keyboard_sidebar(window, cx);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn move_keyboard_pane(
        &mut self,
        direction: &MovePlayerPane,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if *direction == MovePlayerPane::Recommendations {
            if let Some(row) = self.comment_recommendation_target(window, cx) {
                self.focus_sidebar_row(row, window, cx);
            } else {
                cx.propagate();
            }
            return;
        }
        if let Some(target) = self
            .keyboard_pane(window, cx)
            .and_then(|pane| pane.neighbor(*direction))
            && self.keyboard_pane_available(target, window, cx)
        {
            self.focus_keyboard_pane(target, window, cx);
        } else {
            cx.propagate();
        }
    }

    fn comment_recommendation_target(
        &self,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> Option<super::SidebarRow> {
        if !self
            .visible_keyboard_comments(window, cx)?
            .read(cx)
            .keyboard_focus()
            .is_focused(window)
            || !self.sidebar_available(window)
            || !self.has_sidebar_column(cx)
        {
            return None;
        }
        Some(super::SidebarRow::Related(self.related_cards().first()?.bvid.clone()))
    }

    pub fn can_move_keyboard_pane(
        &self,
        direction: MovePlayerPane,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> bool {
        if direction == MovePlayerPane::Recommendations {
            return self.comment_recommendation_target(window, cx).is_some();
        }
        self.keyboard_pane(window, cx)
            .and_then(|pane| pane.neighbor(direction))
            .is_some_and(|pane| self.keyboard_pane_available(pane, window, cx))
    }

    pub fn can_cycle_keyboard_pane(&self, window: &Window, cx: &gpui_kit::App) -> bool {
        self.keyboard_pane_available(PlayerPane::Player, window, cx)
            && [PlayerPane::Comments, PlayerPane::Sidebar]
                .into_iter()
                .any(|pane| self.keyboard_pane_available(pane, window, cx))
    }

    pub fn can_seek_from_list(&self, window: &Window, cx: &gpui_kit::App) -> bool {
        matches!(
            self.keyboard_pane(window, cx),
            Some(PlayerPane::Comments | PlayerPane::Sidebar)
        ) && self.percent_seek_available()
    }

    pub fn cycle_keyboard_region(
        &mut self,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player_window.in_pip() || ui_kit::ui::player::input::editing_input(window) {
            return;
        }
        let regions: Vec<_> = [PlayerPane::Player, PlayerPane::Comments, PlayerPane::Sidebar]
            .into_iter()
            .filter(|&pane| self.keyboard_pane_available(pane, window, cx))
            .collect();
        let focused = self.keyboard_pane(window, cx);
        let current = regions.iter().position(|&pane| focused == Some(pane));
        let next = match (current, backwards) {
            (Some(index), true) => (index + regions.len() - 1) % regions.len(),
            (Some(index), false) => (index + 1) % regions.len(),
            (None, true) => regions.len() - 1,
            (None, false) => 0,
        };
        if current != Some(next) {
            self.focus_keyboard_pane(regions[next], window, cx);
        }
    }

    pub(super) fn seek_from_list(
        &mut self,
        action: &SeekInPlayerList,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.percent_seek_available() {
            let seconds = match action {
                SeekInPlayerList::Backward => -self.settings.seek_seconds,
                SeekInPlayerList::Forward => self.settings.seek_seconds,
            };
            self.seek(seconds, cx);
        }
    }

    fn visible_keyboard_comments(
        &self,
        window: &Window,
        cx: &gpui_kit::App,
    ) -> Option<&gpui_kit::Entity<ui_comments::CommentsView>> {
        self.comments.as_ref().filter(|_| {
            self.video_comment_target().is_some()
                && !self.is_player_fullscreen(window)
                && !self.player_sidebar_comments_visible()
                && self.narrow_content_tab.visible(
                    self.narrow_page(window, cx),
                    true,
                    self.has_page_related(),
                ) != Some(super::NarrowContentTab::Related)
        })
    }

    pub fn refresh_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(
            self.detail,
            ui_core::snapshot::Load::Failed(_) | ui_core::snapshot::Load::Loading
        ) {
            if self.playback_kind().is_online() {
                self.fetch_detail(window, cx);
            } else if self.playback_kind().is_offline() {
                self.load_cached(cx);
            }
        }
        self.refresh_video_relation(cx);
        self.refresh_season_follow(true, cx);
        if let Some(comments) = &self.comments {
            comments.update(cx, |comments, cx| comments.refresh(cx));
        }
        match &self.playback {
            Playback::Active { .. } | Playback::Resolving(_) => self.reload_video(window, cx),
            Playback::Failed { error, .. } if error.can_retry() => self.play(window, cx),
            Playback::Idle | Playback::Failed { .. } => {}
        }
    }

    fn player_sidebar_shortcut_available(&self, pane: PlayerPane, window: &Window) -> bool {
        self.player_sidebar_toggle_available(window)
            && (pane == PlayerPane::Player
                || (pane == PlayerPane::Sidebar && self.player_sidebar_open()))
    }

    pub fn shortcut_available(&self, shortcut: Shortcut, window: &Window, cx: &gpui_kit::App) -> bool {
        let fullscreen = self.is_player_fullscreen(window);
        let active = matches!(self.playback, Playback::Active { .. });
        if self.player_window.in_pip()
            || !accepts_shortcut_focus(
                self.control_menu.active(),
                Some(shortcut),
                &window.context_stack(),
            )
        {
            return false;
        }
        let Some(pane) = self.keyboard_pane(window, cx) else {
            return false;
        };
        if shortcut == Shortcut::PlayerSidebar {
            return self.player_sidebar_shortcut_available(pane, window);
        }
        if !pane.permits_playback_shortcut(shortcut, self.is_theater(window)) {
            return false;
        }
        if self.controls_locked(window)
            && !matches!(shortcut, Shortcut::Lock | Shortcut::Fullscreen | Shortcut::Screenshot)
        {
            return false;
        }
        match shortcut {
            Shortcut::PlayPause => self.playback_available(),
            Shortcut::Fullscreen | Shortcut::Rotate => !self.media.audio_only,
            Shortcut::AudioOnly => self.can_toggle_audio(),
            Shortcut::Screenshot => !self.media.audio_only && self.frame.read(cx).current.is_some(),
            Shortcut::Quality => self.keyboard_quality_available(window),
            Shortcut::Theater => self.theater_available(window),
            Shortcut::SeekBackward | Shortcut::SeekForward => {
                matches!(&self.playback, Playback::Active { status, .. } if super::seek::can_seek(status))
                    && !self.interaction_waiting()
            }
            Shortcut::Stats => active,
            Shortcut::Lock => fullscreen,
            Shortcut::Pip => active && !fullscreen && !self.media.audio_only,
            Shortcut::ComposeDanmaku => self.danmaku_composer_available() && !self.media.audio_only,
            Shortcut::Captions => self.captions_available(),
            Shortcut::SkipSegment => self.manual_skip_available(),
            Shortcut::Like | Shortcut::Coin | Shortcut::Favorite | Shortcut::WatchLater => {
                self.video_shortcuts_available()
            }
            Shortcut::ToggleOwnerFollow => self.owner_follow_shortcut_available(),
            Shortcut::OwnerProfile => self.owner_profile_available(),
            Shortcut::VideoDetails => !fullscreen && self.video_details_available(),
            Shortcut::PreviousEpisode | Shortcut::NextEpisode => self.episode_step_available(),
            Shortcut::CopyTimeLink => self.share_position().is_some(),
            Shortcut::VolumeUp
            | Shortcut::VolumeDown
            | Shortcut::Mute
            | Shortcut::Danmaku
            | Shortcut::RateDown
            | Shortcut::RateUp
            | Shortcut::RateNormal
            | Shortcut::Repeat => true,
            _ => false,
        }
    }

    pub fn dismiss_player(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.comment_resize.pressed() {
            self.comment_resize.cancel();
            cx.notify();
            return true;
        }
        if matches!(self.screenshot, Screenshot::Preview(_)) {
            self.clear_screenshot(cx);
        } else if self.control_menu.active() == Some(super::chrome::ControlPanel::DanmakuStyle) {
            self.focus_danmaku_input(window, cx);
            return true;
        } else if self.control_menu.active().is_some() {
            self.close_control_panel();
        } else if self.dismiss_danmaku_input(window, cx) {
            self.show_controls(window, cx);
            return true;
        } else if self.tools.panel_open() {
            self.dismiss_video_panel(window, cx);
            self.show_controls(window, cx);
            return true;
        } else if self.download_panel.is_some() {
            self.download_panel.take();
        } else if !self.close_cast_panel() {
            if self.close_player_sidebar(window, cx) {
                return true;
            }
            match dismiss_action(
                self.keyboard_pane(window, cx),
                ui_core::shortcuts::has_context(window, "Input"),
                self.expanded_player_mode(window),
            ) {
                Some(DismissAction::FocusPlayer) => {
                    self.focus_keyboard_pane(PlayerPane::Player, window, cx)
                }
                Some(DismissAction::ExitFullscreen) => self.toggle_fullscreen(window, cx),
                Some(DismissAction::ExitTheater) => self.toggle_theater(window, cx),
                None => return false,
            }
            return true;
        }
        window.focus(&self.focus, cx);
        self.show_controls(window, cx);
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::point;

    use super::*;

    #[test]
    fn escape_restores_player_focus_before_exiting_theater_or_fullscreen() {
        use DismissAction::*;

        let player = Some(PlayerPane::Player);
        for (mode, exit) in [
            (Some(ExpandedPlayerMode::Theater), ExitTheater),
            (Some(ExpandedPlayerMode::Fullscreen), ExitFullscreen),
        ] {
            for pane in [PlayerPane::Comments, PlayerPane::Sidebar] {
                assert_eq!(dismiss_action(Some(pane), false, mode), Some(FocusPlayer));
            }
            assert_eq!(dismiss_action(player, true, mode), Some(FocusPlayer));
            assert_eq!(dismiss_action(player, false, mode), Some(exit));
        }
        assert_eq!(dismiss_action(player, false, None), None);
    }

    #[test]
    fn stats_shortcut_can_close_its_own_popover_only() {
        let mut focus = vec![KeyContext::parse("PlayerControls").unwrap()];
        let stats = Some(Shortcut::Stats);
        let info = Some(ControlPanel::Info);
        assert!(accepts_shortcut_focus(None, stats, &focus));
        focus.extend(
            ["PlayerControlPopover", "Popover", "PopoverContent"]
                .map(|id| KeyContext::parse(id).unwrap()),
        );
        assert!(accepts_shortcut_focus(info, stats, &focus));
        assert!(!accepts_shortcut_focus(info, Some(Shortcut::Mute), &focus));
        assert!(!accepts_shortcut_focus(Some(ControlPanel::Tools), stats, &focus));
        for overlay in ["Input", "PopupMenu", "Dialog", "PopoverContent"] {
            focus.push(KeyContext::parse(overlay).unwrap());
            assert!(!accepts_shortcut_focus(info, stats, &focus));
            focus.pop();
        }
    }

    #[test]
    fn focused_sidebar_can_exit_theater_without_stealing_other_shortcuts() {
        let pane = PlayerPane::Sidebar;
        assert!(pane.permits_playback_shortcut(Shortcut::Theater, true));
        assert!(!pane.permits_playback_shortcut(Shortcut::Theater, false));
        assert!(!pane.permits_playback_shortcut(Shortcut::SeekForward, true));
    }

    fn precise_scroll(source: ScrollSource, touch_phase: TouchPhase, x: f32, y: f32) -> ScrollEvent {
        ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(x), px(y))),
            source,
            touch_phase,
            ..Default::default()
        }
    }

    #[test]
    fn trackpad_swipe_keeps_seeking_when_vertical_noise_overtakes_horizontal_motion() {
        let mut scroll = PlaybackScroll::default();
        let now = Instant::now();
        let actions: Vec<_> = [(1., 2.), (12., 1.), (3., 14.), (0., -15.)]
            .into_iter()
            .filter_map(|(x, y)| {
                let event = precise_scroll(ScrollSource::Trackpad, TouchPhase::Moved, x, y);
                match scroll.update(&event, now, [400., 200.]) {
                    ScrollDispatch::Action(ScrollAction::Seek(seconds)) => Some(seconds),
                    ScrollDispatch::Action(ScrollAction::Volume(_)) => panic!("volume changed"),
                    ScrollDispatch::Consume => None,
                    ScrollDispatch::Pass => panic!("the player passed the scroll to the page"),
                }
            })
            .collect();
        assert_eq!(actions, [f64::from(13_f32 / 400.) * 90., f64::from(3_f32 / 400.) * 90.]);
    }

    #[test]
    fn vertical_trackpad_swipe_ignores_initial_horizontal_noise_and_allows_reversal() {
        let now = Instant::now();
        let mut scroll = PlaybackScroll::default();
        let mut dispatch = |x, y| {
            let event = precise_scroll(ScrollSource::Trackpad, TouchPhase::Moved, x, y);
            scroll.update(&event, now, [400., 200.])
        };
        assert!(matches!(dispatch(7., 0.), ScrollDispatch::Consume));
        assert!(matches!(dispatch(3., -9.), ScrollDispatch::Consume));
        assert!(matches!(
            dispatch(-4., -1.),
            ScrollDispatch::Action(ScrollAction::Volume(-10.))
        ));
        assert!(matches!(dispatch(20., 5.), ScrollDispatch::Action(ScrollAction::Volume(5.))));
    }

    #[test]
    fn horizontal_trackpad_scroll_seeks_in_the_direction_of_the_delta() {
        for x in [-40., 40.] {
            let event = ScrollEvent {
                delta: ScrollDelta::Pixels(point(px(x), px(5.))),
                source: ScrollSource::Trackpad,
                ..Default::default()
            };
            assert!(matches!(
                ScrollAction::from_event(&event, [400., 200.]),
                Some(ScrollAction::Seek(seconds)) if seconds.signum() == f64::from(x).signum()
            ));
        }
    }

    #[test]
    fn vertical_trackpad_scroll_changes_volume() {
        let event = ScrollEvent {
            delta: ScrollDelta::Pixels(point(px(3.), px(-10.))),
            source: ScrollSource::Trackpad,
            ..Default::default()
        };
        assert!(matches!(
            ScrollAction::from_event(&event, [400., 200.]),
            Some(ScrollAction::Volume(-10.))
        ));
    }

    #[test]
    fn trackpad_seek_hint_measures_the_whole_gesture_including_momentum() {
        let now = Instant::now();
        let mut scroll = PlaybackScroll::default();
        let started = precise_scroll(ScrollSource::Trackpad, TouchPhase::Started, 20., 0.);
        let ended = precise_scroll(ScrollSource::Trackpad, TouchPhase::Ended, 0., 0.);
        let momentum = precise_scroll(ScrollSource::TrackpadMomentum, TouchPhase::Started, -5., 40.);
        assert!(matches!(scroll.update(&momentum, now, [400., 200.]), ScrollDispatch::Consume));
        assert!(matches!(
            scroll.update(&started, now, [400., 200.]),
            ScrollDispatch::Action(ScrollAction::Seek(_))
        ));
        scroll.seek_origin = Some(80.);
        scroll.update(&ended, now, [400., 200.]);
        assert!(matches!(
            scroll.update(&momentum, now, [400., 200.]),
            ScrollDispatch::Action(ScrollAction::Seek(seconds)) if seconds < 0.
        ));
        let origin = scroll.seek_origin.take().unwrap();
        assert_eq!(scroll.seek_hint(origin, 90.), "快进 10 秒至 01:30");
        assert_eq!(scroll.seek_hint(origin, 75.), "快退 5 秒至 01:15");
    }

    #[test]
    fn new_trackpad_gesture_and_pointer_idle_start_with_a_fresh_origin() {
        let now = Instant::now();
        for (source, phase, next) in [
            (ScrollSource::Trackpad, TouchPhase::Started, now),
            (ScrollSource::Pointer, TouchPhase::Started, now + POINTER_SCROLL_IDLE),
        ] {
            let mut scroll = PlaybackScroll::default();
            let horizontal = precise_scroll(source, phase, 20., 0.);
            let vertical = precise_scroll(source, phase, 0., 20.);
            assert!(matches!(
                scroll.update(&horizontal, now, [400., 200.]),
                ScrollDispatch::Action(ScrollAction::Seek(_))
            ));
            scroll.seek_origin = Some(80.);
            if source == ScrollSource::Pointer {
                assert!(matches!(scroll.update(&vertical, now, [400., 200.]), ScrollDispatch::Consume));
                assert_eq!(scroll.seek_origin, Some(80.));
            }
            assert!(matches!(
                scroll.update(&vertical, next, [400., 200.]),
                ScrollDispatch::Action(ScrollAction::Volume(_))
            ));
            assert_eq!(scroll.seek_origin, None);
        }
    }

    #[test]
    fn scroll_seek_hint_uses_actual_movement_at_the_playback_boundaries() {
        let mut scroll = PlaybackScroll::default();
        assert_eq!(scroll.seek_hint(0.25, 0.), "快退 <1 秒至 00:00");
        assert_eq!(scroll.seek_hint(118., 120.), "快进 2 秒至 02:00");
        assert_eq!(scroll.seek_hint(120., 120.), "定位至 02:00");
    }
}
