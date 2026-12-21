use ui_kit::ui::player::overlay::PlayerControls;
use gpui_kit::{App, Context, ScrollEvent, Window, component::WindowExt};

use ui_core::shortcuts::Shortcut;
use ui_kit::ui::player::{
    danmaku_hint,
    frame::save_png,
    input::{FullscreenMode, ScrollAction},
    volume::{STEP, VolumeAction},
};

use super::LiveView;

impl LiveView {
    pub fn set_shortcut_hints(
        &mut self,
        hints: ui_kit::ui::keycaps::ShortcutHints,
        cx: &mut Context<Self>,
    ) {
        if !self.shortcut_hints.is_empty() || !hints.is_empty() {
            self.shortcut_hints = hints;
            cx.notify();
        }
    }

    pub fn is_player_fullscreen(&self, window: &Window) -> bool {
        FullscreenMode::active(self.fullscreen, window)
    }

    pub fn owns_native_fullscreen(&self) -> bool {
        self.fullscreen == Some(FullscreenMode::Native)
    }

    pub(super) fn sync_fullscreen(&mut self, window: &Window) {
        FullscreenMode::sync(&mut self.fullscreen, window);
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
        self.auto_fullscreen.cancel();
        let origin = if self.is_player_fullscreen(window) {
            self.fullscreen_focus.take()
        } else {
            window.focused(cx)
        };
        self.close_control_panel();
        self.controls_locked = false;
        self.overlay.suspend(cx);
        self.hint.clear();
        self.expanded_chat.clear();
        self.details_open = false;
        FullscreenMode::toggle(&mut self.fullscreen, mode, window);
        ui_kit::ui::player::overlay::restore_after_shortcut(window, cx);
        if self.fullscreen.is_some() {
            self.fullscreen_focus = origin;
            window.focus(&self.focus, cx);
        } else {
            window.focus(origin.as_ref().unwrap_or(&self.focus), cx);
        }
        self.sync_menu_controls(window, cx);
        cx.notify();
    }

    pub fn player_hint(&mut self, text: impl Into<String>, window: &Window, cx: &mut Context<Self>) {
        self.show_hint(text, window, cx);
    }

    pub fn hide_overlay(&mut self, cx: &mut Context<Self>) {
        self.overlay.reset(cx);
        self.hint.clear();
        cx.notify();
    }

    pub(super) fn toggle_control_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.controls_locked = !self.controls_locked;
        if self.controls_locked {
            self.close_control_panel();
            self.expanded_chat.clear();
            self.overlay.suspend(cx);
        } else {
            self.show_controls(window, cx);
        }
        window.focus(&self.focus, cx);
        self.sync_menu_controls(window, cx);
        cx.notify();
    }

    pub fn dismiss_player(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.dismiss_control_menu(window, cx) {
            return true;
        }
        if self.dismiss_player_chat(window, cx) || self.dismiss_chat_pane(window, cx) {
            return true;
        }
        if self.dismiss_chat_message(window, cx) || self.close_expanded_chat(window, cx) {
            return true;
        }
        if self.chat_composer_focused(window, cx) {
            self.return_from_chat(window, cx);
            return true;
        }
        if self.close_room_details(window, cx) {
            return true;
        }
        if self.is_player_fullscreen(window) {
            self.toggle_fullscreen(window, cx);
            return true;
        }
        if self.is_theater(window) {
            self.toggle_theater(window, cx);
            return true;
        }
        false
    }

    pub(super) fn shortcut_region(&self, shortcut: Shortcut, window: &Window, cx: &App) -> bool {
        self.focus.is_focused(window)
            || self.controls_focus.contains_focused(window, cx)
            || matches!(shortcut, Shortcut::Theater | Shortcut::PlayerSidebar)
                && self.expanded(window)
                && self.chat_region().contains_focused(window, cx)
    }

    pub fn handle_playback_key(
        &mut self,
        shortcut: Shortcut,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        !self.pressed_keys.accept(event, shortcut, cx) || self.playback_key(shortcut, window, cx)
    }

    pub fn on_key_up(&mut self, event: &gpui_kit::KeyUpEvent) -> bool {
        self.pressed_keys.release(event)
    }

    pub(super) fn playback_key(
        &mut self,
        shortcut: Shortcut,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.controls_locked
            && !matches!(shortcut, Shortcut::Lock | Shortcut::Fullscreen | Shortcut::Screenshot)
        {
            return true;
        }
        match shortcut {
            Shortcut::PlayPause => {
                ui_kit::ui::player::overlay::restore_after_shortcut(window, cx);
                self.toggle_pause(cx);
            }
            Shortcut::Fullscreen if !self.audio_only => {
                self.change_fullscreen(FullscreenMode::Native, window, cx)
            }
            Shortcut::VolumeUp => self.on_volume_action(VolumeAction::Step(STEP), window, cx),
            Shortcut::VolumeDown => self.on_volume_action(VolumeAction::Step(-STEP), window, cx),
            Shortcut::Danmaku => self.toggle_danmaku(cx),
            Shortcut::Mute => self.on_volume_action(VolumeAction::ToggleMute, window, cx),
            Shortcut::Pip if self.can_open_pip(window) => self.player_window.enter(window, cx),
            Shortcut::Theater if self.theater_shortcut_available(window) => {
                self.toggle_theater(window, cx)
            }
            Shortcut::PlayerSidebar if self.expanded_chat_available(window) => {
                self.toggle_expanded_chat(window, cx);
            }
            Shortcut::Lock if !self.audio_only => self.toggle_control_lock(window, cx),
            Shortcut::AudioOnly => self.set_audio_only(!self.audio_only, window, cx),
            Shortcut::Screenshot if !self.audio_only => self.take_screenshot(window, cx),
            Shortcut::ComposeDanmaku => self.open_keyboard_chat(window, cx),
            _ => return false,
        }
        if self.expanded(window) {
            let message = match shortcut {
                Shortcut::VolumeUp | Shortcut::VolumeDown | Shortcut::Mute => {
                    Some(format!("音量 {}%", self.player_volume().level))
                }
                Shortcut::Danmaku => Some(danmaku_hint(self.prefs.live_display.danmaku).into()),
                _ => None,
            };
            if let Some(message) = message {
                self.player_hint(message, window, cx);
            }
        }
        if shortcut == Shortcut::PlayPause {
            self.show_controls(window, cx);
        }
        true
    }

    fn open_keyboard_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.audio_only {
            self.close_control_panel();
            self.focus_chat_composer(window, cx);
            cx.notify();
        } else {
            self.focus_player_chat(window, cx);
        }
    }

    pub(super) fn return_from_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.show_controls(window, cx);
        cx.notify();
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
        if self.expanded(window) {
            if self.controls_locked {
                return;
            }
            if self.chat_region().contains_focused(window, cx) {
                self.return_from_chat(window, cx);
            } else {
                self.open_expanded_chat(window, cx);
            }
            return;
        }
        let regions = [&self.focus, &self.interaction_focus, self.chat_region()];
        let current = if self.controls_focus.contains_focused(window, cx) {
            Some(0)
        } else {
            regions.iter().position(|focus| focus.contains_focused(window, cx))
        };
        let next = match (current, backwards) {
            (Some(index), true) => (index + regions.len() - 1) % regions.len(),
            (Some(index), false) => (index + 1) % regions.len(),
            (None, true) => regions.len() - 1,
            (None, false) => 0,
        };
        window.focus(regions[next], cx);
        cx.notify();
    }

    pub fn shortcut_available(&self, shortcut: Shortcut, window: &Window, cx: &gpui_kit::App) -> bool {
        if ui_kit::ui::player::input::editing_input(window)
            || (shortcut != Shortcut::PlayPause && !self.shortcut_region(shortcut, window, cx))
            || self.player_window.in_pip()
        {
            return false;
        }
        if self.controls_locked
            && !matches!(shortcut, Shortcut::Lock | Shortcut::Fullscreen | Shortcut::Screenshot)
        {
            return false;
        }
        match shortcut {
            Shortcut::PlayPause => self.active().is_some(),
            Shortcut::Fullscreen => !self.audio_only,
            Shortcut::VolumeUp | Shortcut::VolumeDown | Shortcut::Mute | Shortcut::ComposeDanmaku => {
                true
            }
            Shortcut::Danmaku => !self.audio_only,
            Shortcut::AudioOnly => self.active().is_some(),
            Shortcut::Screenshot => !self.audio_only && self.frame.read(cx).current.is_some(),
            Shortcut::Pip => self.can_open_pip(window) && self.active().is_some(),
            Shortcut::Theater => self.theater_shortcut_available(window),
            Shortcut::PlayerSidebar => self.expanded_chat_available(window),
            Shortcut::Lock => !self.audio_only,
            _ => false,
        }
    }

    pub(super) fn player_scroll(
        &mut self,
        event: &ScrollEvent,
        size: [f32; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.controls_locked || self.active().is_none() {
            return false;
        }
        if event.source == gpui_kit::ScrollSource::Touch {
            if !self.is_player_fullscreen(window) {
                self.overlay.cancel_pan();
                return false;
            }
            self.touch_scroll(event, size, None, self.audio_only, window, cx);
            return true;
        }
        if let Some(ScrollAction::Volume(delta)) = ScrollAction::from_event(event, size) {
            self.on_volume_action(VolumeAction::Step(delta), window, cx);
            return true;
        }
        false
    }

    fn take_screenshot(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.screenshot.is_some() {
            return;
        }
        let Some(frame) = self.frame.read(cx).current.clone() else {
            self.player_hint("截图失败，当前画面尚未就绪。", window, cx);
            return;
        };
        let player = self.active().map(|active| active.player.as_ref());
        let saving = save_png(frame, player, cx.background_executor());
        self.screenshot = Some(cx.spawn_in(window, async move |view, cx| {
            let result = saving.await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.screenshot = None;
                match result {
                    Ok(path) => {
                        window.push_notification(format!("截图已保存到 {}", path.display()), cx);
                    }
                    Err(error) => window.push_notification(format!("截图失败。{error}"), cx),
                }
                cx.notify();
            });
        }));
    }
}
