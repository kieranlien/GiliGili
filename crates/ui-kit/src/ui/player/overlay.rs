use std::time::{Duration, Instant};

use gpui_kit::{
    App, CursorVisibility, Div, Pixels, Window, black, div, linear_color_stop, linear_gradient,
    prelude::*, px,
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
