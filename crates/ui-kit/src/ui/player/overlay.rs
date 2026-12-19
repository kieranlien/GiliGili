use std::time::{Duration, Instant};

use gpui_kit::{
    App, Context, Task, CursorVisibility, Div, Pixels, Window, black, div, linear_color_stop,
    linear_gradient, prelude::*, px,
};

pub use super::shell::ExpandedSidebar;

impl ExpandedSidebar {
    pub fn right(self) -> Pixels {
        px(self.right_offset())
    }
}

#[derive(Clone, Copy, Default)]
pub enum Visibility {
    #[default]
    Held,
    Grace(Instant),
    Hidden,
}

impl Visibility {
    pub fn update(self, held: bool, reveal: bool, now: Instant) -> Self {
        if held {
            Self::Held
        } else if reveal || matches!(self, Self::Held) {
            Self::Grace(now + Duration::from_secs(2))
        } else if matches!(self, Self::Grace(deadline) if deadline <= now) {
            Self::Hidden
        } else {
            self
        }
    }

    pub fn shown(self) -> bool {
        !matches!(self, Self::Hidden)
    }
}

#[derive(Default)]
pub struct ControlsOverlay {
    visibility: Visibility,
    wake: Option<Task<()>>,
    pan: super::input::TouchPan,
    pub brightness: super::frame::Brightness,
    pub cursor: PlayerCursor,
    pub strip_hovered: bool,
    pub header_hovered: bool,
}

impl ControlsOverlay {
    pub fn shown(&self) -> bool {
        self.visibility.shown()
    }

    pub fn reset(&mut self, cx: &App) {
        self.cursor.restore(cx);
        *self = Self::default();
    }

    pub fn cancel_pan(&mut self) {
        self.pan = Default::default();
    }

    pub fn suspend(&mut self, cx: &App) {
        self.cursor.restore(cx);
        self.wake.take();
        self.cancel_pan();
        self.visibility = Visibility::Held;
    }

    fn hovered(&self, window: &Window) -> bool {
        !window.last_input_was_touch()
            && window.is_window_active()
            && (self.strip_hovered || self.header_hovered)
    }

    fn sync<T: PlayerControls>(
        &mut self,
        held: bool,
        reveal: bool,
        hide_cursor: bool,
        window: &Window,
        cx: &mut Context<T>,
    ) -> bool {
        let now = cx.background_executor().now();
        let previous = self.visibility;
        self.visibility = previous.update(held, reveal, now);
        self.cursor.sync(previous, self.visibility, hide_cursor, window, cx);
        if let Visibility::Grace(deadline) = self.visibility {
            if self.wake.is_none() {
                let remaining = deadline.saturating_duration_since(now);
                self.wake = Some(cx.spawn_in(window, async move |view, cx| {
                    cx.background_executor().timer(remaining).await;
                    let _ = view.update_in(cx, |view, window, cx| {
                        view.controls_overlay().wake.take();
                        view.update_controls(false, window, cx);
                    });
                }));
            }
        } else {
            self.wake.take();
        }
        previous.shown() != self.shown()
    }
}

pub struct ControlPolicy {
    pub held: bool,
    pub hide_cursor: bool,
}

pub trait PlayerControls: Sized + 'static {
    fn controls_overlay(&mut self) -> &mut ControlsOverlay;
    fn control_policy(&self, window: &Window, cx: &App) -> Option<ControlPolicy>;
    fn toggle_playback(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn step_volume(&mut self, delta: f32, window: &mut Window, cx: &mut Context<Self>) -> u16;
    fn hint(&mut self) -> &mut super::Hint;

    fn show_hint(&mut self, text: impl Into<String>, window: &Window, cx: &mut Context<Self>) {
        *self.hint() = super::Hint::show(Self::hint, text, window, cx);
        cx.notify();
    }

    fn sync_control_visibility(
        &mut self,
        reveal: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(policy) = self
            .control_policy(window, cx)
            .filter(|_| window.visibility().is_visible() && !window.is_fullscreen_transitioning())
        else {
            self.controls_overlay().suspend(cx);
            return false;
        };
        let controls = self.controls_overlay();
        controls.sync(
            policy.held || controls.hovered(window),
            reveal,
            policy.hide_cursor,
            window,
            cx,
        )
    }

    fn update_controls(&mut self, reveal: bool, window: &Window, cx: &mut Context<Self>) {
        if self.sync_control_visibility(reveal, window, cx) {
            cx.notify();
        }
    }

    fn touch_tap(&mut self, double: bool, window: &mut Window, cx: &mut Context<Self>) {
        if double {
            self.toggle_playback(window, cx);
        } else if self.controls_overlay().shown() {
            let controls = self.controls_overlay();
            controls.visibility = Visibility::Hidden;
            controls.wake.take();
            cx.notify();
        } else {
            self.update_controls(true, window, cx);
        }
    }

    fn touch_scroll(
        &mut self,
        event: &gpui_kit::ScrollEvent,
        size: [f32; 2],
        position: Option<f64>,
        audio_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<super::input::TouchSeek> {
        use super::input::TouchAction;
        window.prevent_default();
        let hint = match self.controls_overlay().pan.update(event, size, position)? {
            TouchAction::Seek(seek) => return Some(seek),
            TouchAction::Brightness(_) if audio_only => return None,
            TouchAction::Brightness(delta) => self.controls_overlay().brightness.adjust(delta),
            TouchAction::Volume(delta) => format!("音量 {}%", self.step_volume(delta, window, cx)),
        };
        self.show_hint(hint, window, cx);
        None
    }
}

#[derive(Default)]
pub struct PlayerCursor {
    pub hovered: bool,
    hidden: bool,
}

impl PlayerCursor {
    pub fn sync(
        &mut self,
        previous: Visibility,
        current: Visibility,
        hide_cursor: bool,
        window: &Window,
        cx: &App,
    ) {
        if current.shown()
            || !hide_cursor
            || !self.hovered
            || !window.is_window_active()
            || !window.is_window_hovered()
            || window.last_input_was_touch()
        {
            self.restore(cx);
        } else if matches!(previous, Visibility::Grace(_)) && cx.is_cursor_visible() {
            cx.set_cursor_visibility(CursorVisibility::HiddenUntilMouseMoves);
            self.hidden = !cx.is_cursor_visible();
        }
    }

    pub fn restore(&mut self, cx: &App) {
        if std::mem::take(&mut self.hidden) && !cx.is_cursor_visible() {
            cx.set_cursor_visibility(CursorVisibility::Visible);
        }
    }
}

pub fn restore_after_shortcut(window: &Window, cx: &mut App) {
    if window.is_window_active()
        && window.last_input_was_keyboard()
        && !super::input::editing_input(window)
    {
        cx.defer(|cx| cx.set_cursor_visibility(CursorVisibility::Visible));
    }
}

pub fn bottom_scrim(height: f32) -> Div {
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .h(px(height))
        .bg(linear_gradient(
            180.,
            linear_color_stop(black().opacity(0.), 0.),
            linear_color_stop(black().opacity(0.78), 1.),
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, TestDispatcher, TouchEvent, TouchPhase};

    #[test]
    fn controls_hide_only_after_the_latest_grace_period() {
        let now = Instant::now();
        let delay = Duration::from_secs(2);
        let grace = Visibility::Held.update(false, false, now);
        let moved = grace.update(false, true, now + Duration::from_secs(1));
        assert!(moved.update(false, false, now + delay).shown());
        assert!(!moved.update(false, false, now + delay + Duration::from_secs(1)).shown());
    }

    #[test]
    fn releasing_a_hold_starts_a_fresh_grace_period() {
        let now = Instant::now();
        let delay = Duration::from_secs(2);
        let held = Visibility::Hidden.update(true, false, now);
        let release = now + delay;
        let grace = held.update(false, false, release);
        assert!(grace.update(false, false, release + Duration::from_secs(1)).shown());
        assert!(!grace.update(false, false, release + delay).shown());
    }

    #[test]
    fn idle_cursor_follows_the_player_and_restores_on_pause() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let cx = app.add_empty_window();
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let mut cursor = PlayerCursor::default();
        let grace = Visibility::Grace(Instant::now());
        cx.update(|window, cx| {
            assert!(window.is_window_active());
            cursor.sync(grace, Visibility::Hidden, true, window, cx);
            assert!(cx.is_cursor_visible());
            cursor.hovered = true;
            cursor.sync(grace, Visibility::Hidden, false, window, cx);
            assert!(cx.is_cursor_visible());
            cursor.sync(grace, Visibility::Hidden, true, window, cx);
            assert_eq!(cx.is_cursor_visible(), !window.is_window_hovered());
            cursor.sync(Visibility::Hidden, Visibility::Held, true, window, cx);
            assert!(cx.is_cursor_visible());
        });
        cx.simulate_event(TouchEvent { phase: TouchPhase::Started, ..Default::default() });
        cx.update(|window, cx| {
            assert!(window.last_input_was_touch());
            cursor.sync(grace, Visibility::Hidden, true, window, cx);
            assert!(cx.is_cursor_visible());
        });
        cx.simulate_mouse_move(Default::default(), None, Default::default());
        cx.update(|window, cx| cursor.sync(grace, Visibility::Hidden, true, window, cx));
        cx.deactivate_window();
        cx.update(|window, cx| {
            cursor.sync(Visibility::Hidden, Visibility::Hidden, true, window, cx);
            assert!(cx.is_cursor_visible());
        });
    }

    #[test]
    fn leaving_the_player_preserves_a_cursor_hidden_by_typing() {
        let app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(|cx| {
            cx.set_cursor_visibility(CursorVisibility::HiddenUntilMouseMoves);
            PlayerCursor::default().restore(cx);
            assert!(!cx.is_cursor_visible());
        });
    }
}
