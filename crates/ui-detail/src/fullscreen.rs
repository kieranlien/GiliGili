use ui_kit::ui::player::overlay::PlayerControls;
use std::time::Duration;

use gpui_kit::{Context, FocusHandle, Task, Window, WindowVisibility, prelude::*};

use media_core::playback::HoldRate;

use ui_kit::ui::player as chrome;
use media_core::playback::{Command, Phase};

use super::{DetailView, FullscreenMode, Playback, StartPosition, player_sidebar::Sidebar};

pub struct PlayerContinuation {
    mode: Option<FullscreenMode>,
    layout: super::LayoutChoice,
    sidebar: Sidebar,
}

impl PlayerContinuation {
    pub fn keeps_fullscreen(&self) -> bool {
        self.mode.is_some()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HoldTrigger {
    Pointer,
    Touch,
    Keyboard,
}

#[derive(Default)]
pub(super) enum SpeedHold {
    #[default]
    Released,
    Waiting {
        trigger: HoldTrigger,
        _timer: Task<()>,
    },
    Applied(HoldTrigger),
}

impl SpeedHold {
    pub(super) fn applied(&self) -> bool {
        matches!(self, Self::Applied(_))
    }
}

#[derive(Default)]
pub(super) struct Fullscreen {
    pub(super) on_start: ui_core::playback::AutoFullscreen,
    mode: Option<FullscreenMode>,
    locked: bool,
    origin: Option<FocusHandle>,
}

impl DetailView {
    pub fn is_player_fullscreen(&self, window: &Window) -> bool {
        FullscreenMode::active(self.fullscreen.mode, window)
    }

    pub fn owns_native_fullscreen(&self) -> bool {
        self.fullscreen.mode == Some(FullscreenMode::Native)
    }

    pub(super) fn sync_fullscreen(&mut self, window: &Window) {
        FullscreenMode::sync(&mut self.fullscreen.mode, window);
    }

    pub fn player_continuation(&self, window: &Window) -> PlayerContinuation {
        let fullscreen = self.fullscreen.mode.filter(|mode| {
            *mode == FullscreenMode::InApp
                || (window.is_fullscreen() && !window.is_fullscreen_transitioning())
        });
        PlayerContinuation {
            mode: fullscreen,
            layout: self.layout,
            sidebar: self.player_sidebar.continuation(),
        }
    }

    pub fn continue_player(
        &mut self,
        continuation: PlayerContinuation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.fullscreen = Fullscreen { mode: continuation.mode, ..Fullscreen::default() };
        self.layout = continuation.layout;
        self.player_sidebar = continuation.sidebar;
        if self.player_sidebar_open() {
            self.focus_player_sidebar(window, cx);
        } else {
            window.focus(&self.focus, cx);
        }
        self.show_controls(window, cx);
        self.sync_menu_controls(window, cx);
        cx.notify();
    }

    pub(super) fn stop_for_episode_switch(
        &mut self,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sidebar = self
            .expanded_player_mode(window)
            .map(|_| self.player_sidebar.continuation());
        let fullscreen = std::mem::take(&mut self.fullscreen);
        let player_window = std::mem::take(&mut self.player_window);
        let next = self.next_episode.take();
        if restart {
            self.stop_for_restart(Some(window), cx);
        } else {
            self.stop(Some(window), cx);
        }
        self.fullscreen = fullscreen;
        self.player_window = player_window;
        self.next_episode = next;
        if let Some(sidebar) = sidebar {
            self.player_sidebar = sidebar;
        }
    }

    pub(super) fn controls_locked(&self, window: &Window) -> bool {
        self.is_player_fullscreen(window) && self.fullscreen.locked
    }

    pub fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change_fullscreen(FullscreenMode::Native, window, cx);
    }

    pub(super) fn change_fullscreen(
        &mut self,
        mode: FullscreenMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.player_window.in_pip() {
            return;
        }
        self.cancel_player_input(cx);
        self.close_control_panel();
        if self.tools.panel_open() {
            self.dismiss_video_panel(window, cx);
        }
        let active = self.is_player_fullscreen(window);
        let origin = if active {
            self.fullscreen.origin.take()
        } else {
            window.focused(cx)
        };
        let mut current = self.fullscreen.mode;
        FullscreenMode::toggle(&mut current, mode, window);
        self.fullscreen = Fullscreen {
            mode: current,
            origin: current.and(origin.clone()),
            ..Fullscreen::default()
        };
        self.overlay.suspend(cx);
        chrome::overlay::restore_after_shortcut(window, cx);
        self.hint.clear();
        if current.is_some() {
            window.focus(&self.focus, cx);
        } else {
            window.focus(origin.as_ref().unwrap_or(&self.focus), cx);
        }
        self.sync_menu_controls(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_control_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.fullscreen.locked = !self.fullscreen.locked;
        if self.fullscreen.locked {
            self.player_sidebar.close();
            self.overlay.suspend(cx);
            self.close_control_panel();
            self.tools.close_panel();
            self.cancel_player_input(cx);
        } else {
            self.show_controls(window, cx);
        }
        window.focus(&self.focus, cx);
        self.sync_menu_controls(window, cx);
        cx.notify();
    }

    pub(super) fn exit_fullscreen_on_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.options.exit_fullscreen && self.is_player_fullscreen(window) {
            self.toggle_fullscreen(window, cx);
        }
    }

    pub fn player_hint(&mut self, text: impl Into<String>, window: &Window, cx: &mut Context<Self>) {
        self.show_hint(text, window, cx);
    }

    pub(super) fn begin_speed_hold(
        &mut self,
        trigger: HoldTrigger,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.controls_locked(window)
            || !matches!(&self.playback, Playback::Active { status, .. } if status.phase == Phase::Playing)
        {
            return;
        }
        self.release_speed_hold(cx);
        if trigger == HoldTrigger::Touch {
            self.apply_speed_hold(trigger, cx);
            return;
        }
        self.speed_hold = SpeedHold::Waiting {
            trigger,
            _timer: cx.spawn_in(window, async move |view, cx| {
                cx.background_executor().timer(Duration::from_millis(400)).await;
                let _ = view.update_in(cx, |view, window, cx| {
                    if !view.controls_locked(window) {
                        view.apply_speed_hold(trigger, cx);
                    }
                });
            }),
        };
    }

    fn apply_speed_hold(&mut self, trigger: HoldTrigger, cx: &mut Context<Self>) {
        if let Playback::Active { player, status, .. } = &self.playback
            && status.phase == Phase::Playing
        {
            player.send(Command::SetSpeed(f64::from(self.hold_rate()) / 100.));
            self.speed_hold = SpeedHold::Applied(trigger);
            cx.notify();
        }
    }

    pub(super) fn hold_rate(&self) -> u16 {
        match self.options.hold_rate {
            HoldRate::Fixed(rate) => rate,
            HoldRate::Double => self.video_options().rate * 2,
        }
    }

    pub(super) fn release_speed_hold_from(
        &mut self,
        source: HoldTrigger,
        cx: &mut Context<Self>,
    ) -> bool {
        match self.speed_hold {
            SpeedHold::Waiting { trigger, .. } | SpeedHold::Applied(trigger) if trigger == source => {
                let applied = self.speed_hold.applied();
                self.release_speed_hold(cx);
                applied
            }
            _ => false,
        }
    }

    pub(super) fn release_speed_hold(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.speed_hold).applied() {
            if let Playback::Active { player, .. } = &self.playback {
                player.send(Command::SetSpeed(f64::from(self.video_options().rate) / 100.));
            }
            cx.notify();
        }
    }

    pub fn visibility_changed(&mut self, visibility: WindowVisibility, cx: &mut Context<Self>) {
        if self.surface == super::PlaybackSurface::Hidden {
            return;
        }
        if !visibility.is_visible() && self.surface == super::PlaybackSurface::Page {
            self.sync_online_viewers(false, cx);
        } else {
            cx.notify();
        }
        if self.player_window.in_pip() {
            return;
        }
        if !visibility.is_visible() {
            self.cancel_player_input(cx);
            self.overlay.suspend(cx);
            self.hint.clear();
        }
        let Playback::Active { player, status, .. } = &self.playback else {
            self.paused_while_hidden = false;
            return;
        };
        if visibility.is_visible() {
            if std::mem::take(&mut self.paused_while_hidden) {
                player.send(Command::SetPaused(false));
            }
        } else if self.options.pause_hidden
            && !self.media.audio_only
            && !self.paused_while_hidden
            && matches!(status.phase, Phase::Playing | Phase::Buffering)
        {
            self.paused_while_hidden = true;
            player.send(Command::SetPaused(true));
        }
    }

    pub(super) fn fullscreen_button(&self, fullscreen: bool, cx: &Context<Self>) -> impl IntoElement {
        let label = if fullscreen { "退出全屏" } else { "全屏" };
        self.control_icon(
            "toggle-fullscreen",
            if fullscreen { "collapse" } else { "expand" },
            label,
            Some(ui_core::shortcuts::Shortcut::Fullscreen),
            cx,
        )
        .when(fullscreen && self.control_menu.active().is_none(), |button| {
            button.tooltip(chrome::EXIT_FULLSCREEN_TOOLTIP)
        })
        .track_focus(&self.fullscreen_focus)
        .on_click(cx.listener(|view, event, window, cx| {
            ui_kit::ui::player::input::focus_after_pointer(event, &view.focus, window, cx);
            view.toggle_fullscreen(window, cx);
        }))
    }

    pub(super) fn reload_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let current = match (&self.playback, &self.detail) {
            (Playback::Active { checkpoint, .. }, super::Load::Ready(video)) => {
                video.start.as_ref().ok().copied().map(|mut start| {
                    let position = checkpoint.position().or_else(|| start.position.time());
                    start.position = StartPosition::Resume(position.unwrap_or_default());
                    start
                })
            }
            _ => None,
        };
        let private = self.private_playback;
        let super_resolution = self.media.super_resolution;
        self.stop_for_restart(Some(window), cx);
        self.media.super_resolution = super_resolution;
        if let Some(start) = current
            && let super::Load::Ready(video) = &mut self.detail
        {
            video.start = Ok(start);
            if self.playback_kind() == super::PlaybackKind::Vod {
                self.update_lists(cx);
            }
        }
        self.play(window, cx);
        self.private_playback |= private;
    }
}
