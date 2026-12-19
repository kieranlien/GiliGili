use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use gpui_kit::{
    AccessibleAction, Context, CursorStyle, DispatchPhase, Div, FocusHandle, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, Role, Stateful, Subscription,
    Window, canvas, component::tooltip::Tooltip, div, prelude::*, px,
};

use crate::{MainView, preferences::media::MiniPlayerWidth, ui::player::ASPECT_RATIO};

use super::BackgroundSurface;

pub(super) const INSET: f32 = 12.;
const CURSOR: CursorStyle = CursorStyle::ResizeUpLeftDownRight;
const DRAG_THRESHOLD: f64 = 3.;
const KEY_STEP: f32 = 16.;

#[derive(Clone, Copy)]
pub(super) struct Size {
    scale: f32,
    responsive: f32,
    fit: f32,
}

impl Size {
    pub(super) fn new([width, height]: [f32; 2], scale: f32) -> Self {
        Self {
            scale,
            responsive: (width * 0.48).min(320. * scale),
            fit: (width - 2. * INSET).min((height - 2. * INSET) * ASPECT_RATIO).max(1.),
        }
    }

    fn width(self, preferred: Option<MiniPlayerWidth>) -> f32 {
        preferred
            .map_or(self.responsive, |width| f32::from(u16::from(width)) * self.scale)
            .clamp(1., self.fit)
    }

    fn resized(self, start: f32, growth: f32) -> Option<MiniPlayerWidth> {
        let target = ((start + growth).min(self.fit) / self.scale).round() as u16;
        let preferred = MiniPlayerWidth::from(target);
        let effective = (self.width(Some(preferred)) / self.scale).round();
        let original = (start / self.scale).round();
        ((growth < 0. && effective < original) || (growth > 0. && effective > original))
            .then_some(preferred)
    }
}

struct Press {
    origin: Point<Pixels>,
    width: f32,
    pointer: Option<Point<Pixels>>,
}

impl Press {
    fn update(&mut self, position: Point<Pixels>) {
        if self.pointer.is_some() || (position - self.origin).magnitude() >= DRAG_THRESHOLD {
            self.pointer = Some(position);
        }
    }

    fn preferred(&self, size: Size) -> Option<MiniPlayerWidth> {
        let delta = self.origin - self.pointer?;
        let slope = 1. / ASPECT_RATIO;
        let growth = (f32::from(delta.x) + f32::from(delta.y) * slope) / (1. + slope * slope);
        size.resized(self.width, growth)
    }
}

pub(super) struct Resize {
    focus: FocusHandle,
    press: Option<Press>,
    _blur: Subscription,
}

impl Resize {
    pub(super) fn new(window: &mut Window, cx: &mut Context<MainView>) -> Self {
        let focus = cx.focus_handle();
        let blur = cx.on_blur(&focus, window, |view, _, cx| {
            if view.cancel_mini_player_resize() {
                cx.notify();
            }
        });
        Self { focus, press: None, _blur: blur }
    }

    pub(super) fn width(&self, size: Size, preferred: Option<MiniPlayerWidth>) -> f32 {
        size.width(
            self.press
                .as_ref()
                .and_then(|press| press.preferred(size))
                .or(preferred),
        )
    }

    pub(super) fn events(&self, size: Size, cx: &Context<MainView>) -> Option<impl IntoElement + use<>> {
        let dragging = self.press.as_ref()?.pointer.is_some();
        let view = cx.weak_entity();
        Some(
            canvas(
                |_, _, _| {},
                move |_, (), window, _| {
                    if dragging {
                        window.set_window_cursor_style(CURSOR);
                    }
                    let view = view.clone();
                    let down = view.clone();
                    window.on_mouse_event(move |_: &MouseDownEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture {
                            let _ = down.update(cx, |view, cx| {
                                if view.cancel_mini_player_resize() {
                                    cx.notify();
                                }
                            });
                        }
                    });
                    let moving = view.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                        if phase == DispatchPhase::Capture {
                            let _ = moving.update(cx, |view, cx| {
                                if let Some(press) =
                                    view.mini_player_resize().and_then(|resize| resize.press.as_mut())
                                {
                                    if event.dragging() {
                                        press.update(event.position);
                                        cx.stop_propagation();
                                    } else {
                                        view.cancel_mini_player_resize();
                                    }
                                    cx.notify();
                                }
                            });
                        }
                    });
                    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                            let _ = view.update(cx, |view, cx| {
                                view.release_mini_player_resize(size, event.position, window, cx);
                            });
                        }
                    });
                },
            )
            .absolute()
            .inset_0(),
        )
    }

    pub(super) fn grip(
        &self,
        size: Size,
        width: f32,
        accent: Rgba,
        cx: &Context<MainView>,
    ) -> Stateful<Div> {
        let logical = f64::from(width / size.scale).round();
        let max = f64::from(size.width(Some(MiniPlayerWidth::MAX.into())) / size.scale).round();
        let increment = cx.weak_entity();
        let decrement = increment.clone();
        div()
            .id("mini-player-resize")
            .absolute()
            .top_0()
            .left_0()
            .size(px(24. * size.scale))
            .rounded_sm()
            .focus_visible(move |grip| grip.border_1().border_color(accent))
            .cursor(CURSOR)
            .occlude()
            .track_focus(&self.focus.clone().tab_stop(true))
            .role(Role::Slider)
            .aria_label("调整小窗大小")
            .aria_numeric_value(logical)
            .aria_min_numeric_value(f64::from(MiniPlayerWidth::MIN).min(logical))
            .aria_max_numeric_value(max)
            .aria_numeric_value_step(f64::from(KEY_STEP))
            .managed_tooltip(|window, cx| Tooltip::new("拖动或按方向键调整小窗大小").build(window, cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if cx.has_active_drag() || !window.is_window_active() {
                        return;
                    }
                    if let Some(resize) = view.mini_player_resize() {
                        window.focus(&resize.focus, cx);
                        resize.press = Some(Press { origin: event.position, width, pointer: None });
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseUpEvent, window, cx| {
                    view.release_mini_player_resize(size, event.position, window, cx);
                }),
            )
            .on_key_down(cx.listener(move |view, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                let step = match event.keystroke.key.as_str() {
                    "left" | "down" => -KEY_STEP,
                    "right" | "up" => KEY_STEP,
                    _ => return,
                };
                window.prevent_default();
                cx.stop_propagation();
                view.step_mini_player_width(size, width, step, window, cx);
            }))
            .on_a11y_action(AccessibleAction::Increment, move |_, window, cx| {
                let _ = increment.update(cx, |view, cx| {
                    view.step_mini_player_width(size, width, KEY_STEP, window, cx);
                });
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, window, cx| {
                let _ = decrement.update(cx, |view, cx| {
                    view.step_mini_player_width(size, width, -KEY_STEP, window, cx);
                });
            })
    }
}

impl MainView {
    fn mini_player_resize(&mut self) -> Option<&mut Resize> {
        match &mut self.background_playback.as_mut()?.surface {
            BackgroundSurface::Embedded { resize, .. } => Some(resize),
            BackgroundSurface::External { .. } => None,
        }
    }

    pub(crate) fn cancel_mini_player_resize(&mut self) -> bool {
        self.mini_player_resize()
            .and_then(|resize| resize.press.take())
            .is_some()
    }

    fn release_mini_player_resize(
        &mut self,
        size: Size,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut press) = self.mini_player_resize().and_then(|resize| resize.press.take()) else {
            return;
        };
        window.prevent_default();
        cx.stop_propagation();
        press.update(position);
        self.save_mini_player_width(press.preferred(size), window, cx);
    }

    fn step_mini_player_width(
        &mut self,
        size: Size,
        width: f32,
        step: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.cancel_mini_player_resize() {
            cx.notify();
        } else if self.mini_player_resize().is_some() {
            self.save_mini_player_width(size.resized(width, step * size.scale), window, cx);
        }
    }

    fn save_mini_player_width(
        &mut self,
        width: Option<MiniPlayerWidth>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if width.is_some() && width != self.settings.media.mini_player_width {
            self.edit_settings(window, cx, |settings| settings.media.mini_player_width = width);
        } else {
            cx.notify();
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::point;

    use super::*;

    #[test]
    fn width_defaults_to_responsive_and_recovers_when_the_viewport_grows() {
        let normal = Size::new([1000., 800.], 1.);
        let narrow = Size::new([180., 800.], 1.);
        let short = Size::new([1000., 114.], 1.);
        let scaled = Size::new([1000., 800.], 1.5);
        let preferred = Some(500.into());
        assert_eq!(normal.width(None), 320.);
        assert_eq!(narrow.width(None), 180. * 0.48);
        assert_eq!(narrow.width(preferred), 156.);
        assert_eq!(short.width(preferred), 160.);
        assert_eq!(normal.width(preferred), 500.);
        assert_eq!(scaled.width(preferred), 750.);
    }

    #[test]
    fn dragging_the_corner_starts_after_the_threshold_and_respects_scale() {
        let size = Size::new([1000., 800.], 2.);
        let mut press = Press {
            origin: point(px(300.), px(300.)),
            width: 500.,
            pointer: None,
        };
        press.update(point(px(299.), px(299.)));
        assert_eq!(press.preferred(size), None);
        press.update(point(px(236.), px(264.)));
        assert_eq!(press.preferred(size).map(u16::from), Some(282));
        press.update(point(px(300.), px(300.)));
        assert_eq!(press.preferred(size), None);
    }

    #[test]
    fn only_a_visible_change_replaces_the_preferred_width() {
        let fitted = Size::new([420., 800.], 1.);
        let narrow = Size::new([180., 800.], 1.);
        let normal = Size::new([1000., 800.], 1.);
        assert_eq!(fitted.resized(396., 100.), None);
        assert_eq!(fitted.resized(396., -36.).map(u16::from), Some(360));
        assert_eq!(narrow.resized(156., -60.), None);
        assert_eq!(normal.resized(320., -400.).map(u16::from), Some(200));
        assert_eq!(normal.resized(320., 400.).map(u16::from), Some(640));
    }
}
