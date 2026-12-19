use std::time::Duration;

use gpui_kit::{
    Axis, Context, CursorStyle, DispatchPhase, Div, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Pixels, Point, ScrollHandle, Task, Window,
    base::{
        ResizeHandleState,
        motion::{Presence, Transition},
    },
    canvas, div,
    prelude::*,
    px,
};

use super::{
    Palette,
    split::{resize_rail, resize_rail_available},
};

pub const HIT_WIDTH: f32 = 12.;
pub const GRID_RAIL_OFFSET: f32 = HIT_WIDTH + 20.;
pub const MIN_READING_WIDTH: f32 = 440.;
const SNAP_DISTANCE: f32 = 16.;
const DRAG_THRESHOLD: f32 = 3.;
const RAIL_HOVER_DELAY: Duration = Duration::from_millis(120);

#[derive(Clone, Copy)]
pub struct WidthRails<'a> {
    pub width: f32,
    pub offset: f32,
    pub scroll: Option<&'a ScrollHandle>,
}

pub trait WidthTarget: Copy + Eq + 'static {
    fn delayed(self) -> bool {
        true
    }
}

#[derive(Clone, Copy)]
pub struct WidthPane<T> {
    pub target: T,
    pub viewport: f32,
    pub minimum: f32,
    pub maximum: f32,
}

impl<T: WidthTarget> WidthPane<T> {
    pub fn fit(self, saved: ui_core::preferences::FeedWidth) -> f32 {
        if saved.is_auto() {
            self.maximum
        } else {
            saved.custom_width().clamp(self.minimum, self.maximum)
        }
    }

    fn can_resize(self) -> bool {
        self.minimum < self.maximum
    }

    pub fn gutter(self, width: f32) -> f32 {
        (self.viewport - width) / 2.
    }

    fn preview(self, press: &Press<T>, x: Pixels) -> (f32, bool) {
        let delta = f32::from(x - press.position.x) * 2.;
        let width = press.width
            + match press.side {
                Side::Left => -delta,
                Side::Right => delta,
            };
        let fill = width >= self.maximum - SNAP_DISTANCE.min((self.maximum - self.minimum) / 2.);
        (
            if fill {
                self.maximum
            } else {
                width.max(self.minimum)
            },
            fill,
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Left,
    Right,
}

impl Side {
    fn position(self, element: Div, offset: f32) -> Div {
        match self {
            Self::Left => element.left(px(offset)),
            Self::Right => element.right(px(offset)),
        }
    }

    fn id(self, delayed: bool) -> &'static str {
        match (delayed, self) {
            (true, Self::Left) => "content-width-left",
            (true, Self::Right) => "content-width-right",
            (false, Self::Left) => "reading-width-left",
            (false, Self::Right) => "reading-width-right",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Rail<T> {
    target: T,
    side: Side,
}

struct Hover<T> {
    rail: Rail<T>,
    reveal: Option<Task<()>>,
}

struct Press<T> {
    target: T,
    side: Side,
    position: Point<Pixels>,
    width: f32,
    pointer: Option<Pixels>,
    scroll_position: Option<(ScrollHandle, Point<Pixels>)>,
}

pub struct WidthResize<T> {
    hover: Option<Hover<T>>,
    press: Option<Press<T>>,
    released: bool,
}

impl WidthTarget for () {}
impl<T> Default for WidthResize<T> {
    fn default() -> Self {
        Self { hover: None, press: None, released: false }
    }
}

impl<T: WidthTarget> WidthResize<T> {
    pub fn pressed(&self) -> bool {
        self.press.is_some()
    }

    fn rail_state(&self, target: T, side: Side) -> ResizeHandleState {
        if let Some(press) = self.press.as_ref().filter(|press| press.target == target) {
            if press.pointer.is_some() {
                return ResizeHandleState::Dragging;
            }
            if press.side == side {
                return ResizeHandleState::Pressed;
            }
        }
        if self
            .hover
            .as_ref()
            .is_some_and(|hover| hover.rail == Rail { target, side } && hover.reveal.is_none())
        {
            ResizeHandleState::Hovered
        } else {
            ResizeHandleState::Idle
        }
    }

    pub fn preview(&self, pane: WidthPane<T>) -> Option<(f32, bool)> {
        let press = self.press.as_ref().filter(|press| press.target == pane.target)?;
        Some(pane.preview(press, press.pointer?))
    }

    pub fn cancel(&mut self) -> bool {
        let active = self.hover.is_some() || self.press.is_some() || self.released;
        if let Some(press) = self.press.take()
            && press.pointer.is_some()
            && let Some((scroll, offset)) = press.scroll_position
        {
            scroll.set_offset(offset);
        }
        *self = WidthResize::default();
        active
    }

    pub fn hud(
        &mut self,
        dragging: bool,
        fill: bool,
        label: impl FnOnce() -> String,
        window: &mut Window,
        cx: &mut gpui_kit::App,
    ) -> Option<Div> {
        let fade = if self.released {
            super::motion::MENU
        } else {
            Duration::ZERO
        };
        let presence = Presence::new("content-width-hud", dragging)
            .transition(Transition::new(fade))
            .sample(window, cx);
        if !presence.should_render() {
            self.released = false;
        }
        presence.should_render().then(|| {
            let label = if fill {
                "自适应填满".to_owned()
            } else {
                label()
            };
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(12.))
                .flex()
                .justify_center()
                .child(
                    super::feedback::hud_capsule()
                        .px_3()
                        .py_1()
                        .text_sm()
                        .opacity(presence.progress)
                        .child(label),
                )
        })
    }
}

pub trait WidthHost: Sized + 'static {
    type Target: WidthTarget;
    fn resize_state(&mut self) -> &mut WidthResize<Self::Target>;
    fn resize_allowed(&self) -> bool {
        true
    }

    fn resize_started(&mut self, _target: Self::Target, _window: &mut Window, _cx: &mut Context<Self>) {}
    fn commit_width(
        &mut self,
        pane: WidthPane<Self::Target>,
        value: Option<(f32, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );
    fn resize_available(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.resize_allowed() && resize_rail_available(window, cx)
    }

    fn prepare_resize(
        &mut self,
        pane: WidthPane<Self::Target>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let available = pane.can_resize() && self.resize_available(window, cx);
        let state = self.resize_state();
        if !available
            || state.press.as_ref().is_some_and(|p| p.target != pane.target)
            || state.hover.as_ref().is_some_and(|h| h.rail.target != pane.target)
        {
            state.cancel();
        }
        available
    }

    fn width_overlay(
        &mut self,
        pane: WidthPane<Self::Target>,
        rails: WidthRails<'_>,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let dragging = self.resize_state().preview(pane).is_some();
        let mut overlay = div()
            .absolute()
            .inset_0()
            .child(Self::resize_events(pane, dragging, cx));
        for side in [Side::Left, Side::Right] {
            overlay = overlay.child(self.width_rail(
                Rail { target: pane.target, side },
                rails,
                palette,
                window,
                cx,
            ));
        }
        overlay
    }

    fn resize_events(
        pane: WidthPane<Self::Target>,
        dragging: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<Self> {
        canvas(|_, _, _| {}, {
            let view = cx.weak_entity();
            move |_, (), window, _| {
                if dragging {
                    window.set_window_cursor_style(CursorStyle::ResizeLeftRight);
                }
                let move_view = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = move_view.update(cx, |view, cx| {
                            view.move_width_resize(event, window, cx);
                        });
                    }
                });
                let view = view.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        let _ = view.update(cx, |view, cx| {
                            view.finish_width_resize(pane, event, window, cx);
                        });
                    }
                });
            }
        })
        .absolute()
        .inset_0()
    }

    fn width_rail(
        &mut self,
        key: Rail<Self::Target>,
        WidthRails { width, offset, scroll }: WidthRails<'_>,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        let Rail { target, side } = key;
        let state = self.resize_state().rail_state(target, side);
        let id = side.id(target.delayed());
        let mut rail = side
            .position(div().absolute().top_0().bottom_0().w(px(HIT_WIDTH)), offset)
            .id(id);
        let opacity = if target.delayed() {
            let duration = if state == ResizeHandleState::Hovered {
                super::motion::HOVER
            } else {
                Duration::ZERO
            };
            Presence::new(id, state != ResizeHandleState::Idle)
                .transition(Transition::new(duration))
                .sample(window, cx)
                .progress
        } else {
            1.
        };
        rail = rail.children(
            resize_rail(Axis::Horizontal, None, palette, state).map(|line| line.opacity(opacity)),
        );
        let scroll = scroll.cloned();
        rail.cursor(CursorStyle::ResizeLeftRight)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    if cx.has_active_drag() || !view.resize_available(window, cx) {
                        return;
                    }
                    cx.stop_propagation();
                    view.resize_state().press = Some(Press {
                        target,
                        side,
                        position: event.position,
                        width,
                        pointer: None,
                        scroll_position: scroll.as_ref().map(|scroll| (scroll.clone(), scroll.offset())),
                    });
                    cx.notify();
                }),
            )
            .on_hover(cx.listener(move |view, &hovered, window, cx| {
                view.hover_width_rail(key, hovered, window, cx);
            }))
    }

    fn hover_width_rail(
        &mut self,
        rail: Rail<Self::Target>,
        hovered: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.resize_state().hover.as_ref().map(|hover| hover.rail);
        if hovered && self.resize_available(window, cx) {
            if current == Some(rail) {
                return;
            }
            let reveal = rail.target.delayed().then(|| {
                cx.spawn(async move |view, cx| {
                    cx.background_executor().timer(RAIL_HOVER_DELAY).await;
                    let _ = view.update(cx, |view, cx| {
                        if let Some(hover) = view.resize_state().hover.as_mut()
                            && hover.rail == rail
                        {
                            hover.reveal = None;
                            cx.notify();
                        }
                    });
                })
            });
            self.resize_state().hover = Some(Hover { rail, reveal });
        } else if current == Some(rail) {
            self.resize_state().hover = None;
        } else {
            return;
        }
        cx.notify();
    }

    fn move_width_resize(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = self.resize_state().press.as_mut() else {
            return;
        };
        if !event.dragging() {
            self.resize_state().cancel();
            cx.notify();
            return;
        }
        let starting = press.pointer.is_none();
        if starting && (event.position.x - press.position.x).abs() < px(DRAG_THRESHOLD) {
            return;
        }
        press.pointer = Some(event.position.x);
        let target = press.target;
        if !self.resize_available(window, cx) {
            self.resize_state().cancel();
            cx.notify();
            return;
        }
        if starting {
            self.resize_started(target, window, cx);
            self.resize_state().hover = None;
            self.resize_state().released = false;
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn finish_width_resize(
        &mut self,
        pane: WidthPane<Self::Target>,
        event: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(press) = self.resize_state().press.take() else {
            return;
        };
        if press.target != pane.target || !self.resize_available(window, cx) {
            if press.pointer.is_some()
                && let Some((scroll, offset)) = press.scroll_position
            {
                scroll.set_offset(offset);
            }
            self.resize_state().hover = None;
            cx.notify();
            return;
        }
        cx.stop_propagation();
        if press.pointer.is_none() {
            if event.click_count == 2
                && (event.position - press.position).magnitude() < f64::from(DRAG_THRESHOLD)
            {
                self.resize_state().released = false;
                self.commit_width(pane, None, window, cx);
            } else {
                cx.notify();
            }
            return;
        }
        self.resize_state().released = pane.target.delayed();
        self.commit_width(pane, Some(pane.preview(&press, event.position.x)), window, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::point;

    #[test]
    fn either_edge_resizes_about_the_center_and_snaps_to_fill() {
        let pane = WidthPane {
            target: (),
            viewport: 1024.,
            minimum: 440.,
            maximum: 1000.,
        };
        for (side, outward) in [(Side::Left, -1.), (Side::Right, 1.)] {
            let press = Press {
                target: (),
                side,
                position: point(px(500.), px(10.)),
                width: 800.,
                pointer: None,
                scroll_position: None,
            };
            let drag = |distance: f32| pane.preview(&press, px(500. + outward * distance));
            assert_eq!(drag(70.), (940., false));
            assert_eq!(drag(92.), (1000., true));
            assert_eq!(drag(-250.), (440., false));
        }
    }
}
