use std::{cell::RefCell, num::NonZeroU64, ops::Range, rc::Rc};

use gpui_kit::{
    App, AvailableSpace, Bounds, CursorStyle, DispatchPhase, Hitbox, HitboxBehavior, IntoElement,
    MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Styled,
    Window, black, canvas, div, fill, point, prelude::*, px, size,
};

use super::{HOVER_HEIGHT, HoverActions, JumpAction, State};

const CLICK_SLOP: f64 = 4.;
const HOVER_GAP: Pixels = px(6.);

#[derive(Clone, Copy)]
pub(super) struct Hover {
    pub(super) id: NonZeroU64,
    target: Option<u64>,
    text: Bounds<Pixels>,
    anchor: Point<Pixels>,
}

impl Hover {
    fn highlight(self) -> Bounds<Pixels> {
        self.text.dilate(px(2.))
    }

    fn moving_to_menu(self, position: Point<Pixels>, menu: Option<Bounds<Pixels>>) -> bool {
        let Some(menu) = menu else {
            return false;
        };
        let start = self.anchor.y;
        let end = if menu.center().y > start {
            menu.top()
        } else {
            menu.bottom()
        };
        let fraction = (position.y - start) / (end - start);
        let left = self.anchor.x - px(2.);
        let right = self.anchor.x + px(2.);
        (0.0..=1.0).contains(&fraction)
            && position.x >= left + (menu.left() - left) * fraction
            && position.x <= right + (menu.right() - right) * fraction
    }

    fn menu_top(self, clip: Bounds<Pixels>) -> Option<(Pixels, bool)> {
        let text = self.highlight();
        let height = HOVER_GAP + HOVER_HEIGHT;
        if text.bottom() + height <= clip.bottom() {
            Some((text.bottom(), false))
        } else if text.top() - height >= clip.top() {
            Some((text.top() - height, true))
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    id: NonZeroU64,
    seconds: u64,
}

#[derive(Clone, Copy)]
struct Press {
    target: Target,
    start: Point<Pixels>,
}

impl Press {
    fn contains(self, position: Point<Pixels>) -> bool {
        (position - self.start).magnitude() <= CLICK_SLOP
    }

    fn released_on(self, event: &MouseUpEvent, target: Option<Target>) -> bool {
        event.click_count == 1 && self.contains(event.position) && target == Some(self.target)
    }
}

struct Drawn {
    target: Option<u64>,
    id: Option<NonZeroU64>,
    bounds: Bounds<Pixels>,
    sprites: Range<usize>,
}

impl Drawn {
    fn contains(&self, position: Point<Pixels>, sprites: &[Bounds<Pixels>], margin: Pixels) -> bool {
        self.bounds.dilate(margin).contains(&position)
            && (self.target.is_some()
                || sprites[self.sprites.clone()]
                    .iter()
                    .any(|bounds| bounds.dilate(margin).contains(&position)))
    }
}

#[derive(Default)]
pub(super) struct Interaction {
    pub(super) hover: Option<Hover>,
    hitbox: Option<Hitbox>,
    menu: Option<Hitbox>,
    drawn: Vec<Drawn>,
    sprites: Vec<Bounds<Pixels>>,
    pointer_down: bool,
    pressed: Option<Press>,
}

impl Interaction {
    pub(super) fn clear(&mut self) {
        self.begin_frame();
        self.hitbox = None;
        self.menu = None;
        self.hover = None;
        self.pointer_down = false;
        self.pressed = None;
    }

    pub(super) fn prepaint(&mut self, bounds: Bounds<Pixels>, window: &mut Window) -> Hitbox {
        let clip = bounds.intersect(&window.content_mask().bounds);
        if self.hitbox.as_ref().is_some_and(|hitbox| hitbox.bounds != clip) {
            self.clear();
        }
        window.insert_hitbox(clip, HitboxBehavior::Normal)
    }

    pub(super) fn begin_frame(&mut self) {
        self.sprites.clear();
        self.drawn.clear();
    }

    pub(super) fn record(
        &mut self,
        id: Option<NonZeroU64>,
        target: Option<u64>,
        window: &mut Window,
        paint: impl FnOnce(&mut Window),
    ) {
        if let Some(hover) = self.hover.filter(|hover| Some(hover.id) == id) {
            let highlight = hover.highlight();
            window.paint_quad(
                fill(highlight, black().opacity(0.35)).corner_radii(highlight.size.height / 2.),
            );
        }
        let first = self.sprites.len();
        window.with_sprite_bounds(&mut self.sprites, paint);
        let sprites = first..self.sprites.len();
        if let Some(bounds) = self.sprites[sprites.clone()].iter().copied().reduce(|a, b| a.union(&b)) {
            self.drawn.push(Drawn { id, target, bounds, sprites });
        }
    }

    fn hit(&self, position: Point<Pixels>) -> Option<Hover> {
        let item = self
            .drawn
            .iter()
            .rev()
            .find(|item| item.contains(position, &self.sprites, px(0.)))?;
        Some(Hover {
            id: item.id?,
            target: item.target,
            text: item.bounds,
            anchor: position,
        })
    }

    fn jump_at(&self, position: Point<Pixels>, window: &Window) -> Option<Target> {
        let hover = self.hover?;
        if !hover.highlight().contains(&position)
            || !self.hitbox.as_ref()?.is_hovered(window)
            || self.menu.as_ref().is_some_and(|menu| menu.bounds.contains(&position))
        {
            return None;
        }
        Some(Target { id: hover.id, seconds: hover.target? })
    }

    pub(super) fn finish_frame(
        &mut self,
        previous: Option<Hover>,
        held: bool,
        hitbox: Hitbox,
        window: &Window,
    ) -> bool {
        let position = window.mouse_position();
        if let Some(previous) = previous {
            let on_menu = self
                .menu
                .as_ref()
                .is_some_and(|menu| menu.is_hovered_ignoring_last_input(window));
            let menu = self.menu.as_ref().map(|menu| menu.bounds);
            self.hover = self
                .drawn
                .last()
                .filter(|item| held && item.id == Some(previous.id))
                .map(|item| Hover { text: item.bounds, target: item.target, ..previous })
                .filter(|hover| {
                    let stays = on_menu
                        || (hitbox.is_hovered_ignoring_last_input(window)
                            && (hover.highlight().contains(&position)
                                || hover.moving_to_menu(position, menu)));
                    stays && window.is_window_hovered()
                });
        } else if !self.pointer_down
            && window.captured_hitbox().is_none()
            && window.is_window_hovered()
            && hitbox.bounds.contains(&position)
        {
            self.hover = self
                .hit(position)
                .filter(|_| hitbox.is_hovered_ignoring_last_input(window));
        }
        self.hitbox = Some(hitbox);
        previous.map(|hover| hover.id) != self.hover.map(|hover| hover.id)
    }

    fn move_to(&mut self, event: &MouseMoveEvent, window: &Window) -> bool {
        self.pointer_down = event.pressed_button.is_some();
        let position = event.position;
        if self.pressed.is_some_and(|press| !press.contains(position)) {
            self.pressed = None;
        }
        let previous = self.hover;
        let on_menu = self.menu.as_ref().is_some_and(|menu| menu.is_hovered(window));
        let on_overlay = self.hitbox.as_ref().is_some_and(|hitbox| hitbox.is_hovered(window));
        let menu = self.menu.as_ref().map(|menu| menu.bounds);
        if on_menu {
            return false;
        }
        if on_overlay && let Some(hover) = self.hover.as_mut() {
            if hover.highlight().contains(&position) {
                hover.anchor = position;
                return false;
            }
            if hover.moving_to_menu(position, menu) {
                return false;
            }
        }
        self.hover = if on_overlay && !self.pointer_down && window.captured_hitbox().is_none() {
            self.hit(position)
        } else {
            None
        };
        previous.map(|hover| hover.id) != self.hover.map(|hover| hover.id)
    }
}

pub(super) fn listen(state: Rc<RefCell<State>>, jump: JumpAction, window: &mut Window) {
    {
        let state = state.borrow();
        let interaction = &state.interaction;
        if interaction.jump_at(window.mouse_position(), window).is_some()
            && let Some(hitbox) = &interaction.hitbox
        {
            window.set_cursor_style(CursorStyle::PointingHand, hitbox);
        }
    }
    let view = window.current_view();
    let moving = state.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture && moving.borrow_mut().interaction.move_to(event, window) {
            cx.notify(view);
        }
    });
    let exiting = state.clone();
    window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            let mut state = exiting.borrow_mut();
            state.interaction.pressed = None;
            if state.interaction.hover.take().is_some() {
                cx.notify(view);
            }
        }
    });
    let pressing = state.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
        if phase == DispatchPhase::Capture {
            let interaction = &mut pressing.borrow_mut().interaction;
            interaction.pointer_down = true;
            if event.button == MouseButton::Left {
                interaction.pressed = interaction
                    .jump_at(event.position, window)
                    .map(|target| Press { start: event.position, target });
                if interaction.pressed.is_some() {
                    cx.stop_propagation();
                }
            }
        }
    });
    window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        let mut frame = state.borrow_mut();
        let interaction = &mut frame.interaction;
        interaction.pointer_down = false;
        if event.button == MouseButton::Left
            && let Some(press) = interaction.pressed.take()
            && press.released_on(event, interaction.jump_at(event.position, window))
        {
            drop(frame);
            cx.stop_propagation();
            jump(press.target.id, press.target.seconds, window, cx);
        }
    });
}

pub(super) fn controls(state: Rc<RefCell<State>>, actions: HoverActions) -> impl IntoElement {
    let painting = state.clone();
    canvas(
        move |bounds, window, cx| {
            let mut state = state.borrow_mut();
            state.interaction.menu = None;
            let hover = state.interaction.hover?;
            let clip = bounds.intersect(&window.content_mask().bounds);
            let (top, above) = hover.menu_top(clip)?;
            let actions = actions(hover.id, cx)?;
            let mut element = div()
                .when_else(above, |bridge| bridge.pb(HOVER_GAP), |bridge| bridge.pt(HOVER_GAP))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(actions)
                .into_any_element();
            let menu_size = element.layout_as_root(
                size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                window,
                cx,
            );
            if menu_size.width > clip.size.width {
                return None;
            }
            let left = (hover.text.center().x - menu_size.width / 2.)
                .clamp(clip.left(), clip.right() - menu_size.width);
            let menu = Bounds::new(point(left, top), menu_size);
            state.interaction.menu = Some(window.insert_hitbox(menu, HitboxBehavior::Normal));
            element.prepaint_at(menu.origin, window, cx);
            Some((hover.id, element))
        },
        move |_, controls, window, cx: &mut App| {
            let mut state = painting.borrow_mut();
            if let Some((id, mut element)) = controls
                && state.interaction.hover.is_some_and(|hover| hover.id == id)
            {
                drop(state);
                element.paint(window, cx);
            } else {
                state.interaction.menu = None;
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn scaled_hover_freezes_motion_keeps_the_menu_reachable_and_jumps_once() {
        use super::super::*;
        use gpui::{AppContext, Render, ViewElement, Modifiers};
        use std::cell::Cell;

        struct Player {
            overlay: Entity<Overlay>,
            cues: Arc<Vec<Cue>>,
            jumps: Rc<Cell<usize>>,
            interactive: bool,
        }
        impl Render for Player {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let jumps = self.jumps.clone();
                div()
                    .size_full()
                    .font_family("PingFang SC")
                    .child(ViewElement::new(VideoOverlay {
                        overlay: self.overlay.clone(),
                        cues: self.cues.clone(),
                        style: Style {
                            outline: 1.5,
                            font_size: 21.,
                            font_weight: 600,
                            ..tests::layout().style
                        },
                        timeline: Timeline::Video {
                            duration: 120.,
                            picture: size(px(500.), px(200.)),
                            seek_revision: 0,
                            mask: None,
                            interaction: self.interactive.then(|| VideoInteraction {
                                actions: Rc::new(|_, _| {
                                    Some(div().w(px(200.)).h(px(30.)).into_any_element())
                                }),
                                jump: Rc::new(move |id, seconds, _, _| {
                                    assert_eq!((id, seconds), (NonZeroU64::MIN, 12));
                                    jumps.set(jumps.get() + 1);
                                }),
                            }),
                        },
                    }))
            }
        }
        for scale in [1., 2.] {
            let mut app = tests::apple_app();
            let jumps = Rc::new(Cell::new(0));
            let (player, cx) = app.add_window_view(|_, cx| Player {
                jumps: jumps.clone(),
                interactive: true,
                overlay: cx.new(|_| {
                    let overlay = Overlay::default();
                    overlay.state.borrow_mut().clock.observe(3., false, 1., Instant::now());
                    overlay
                }),
                cues: Arc::new(vec![Cue {
                    occurrences: smallvec::smallvec![Occurrence {
                        id: NonZeroU64::MIN,
                        delay: Duration::ZERO
                    }],
                    position: 0.,
                    mode: Mode::Scroll,
                    font_size: None,
                    color: 0xffffff,
                    colorful: true,
                    parts: smallvec::smallvec![Part::Text("跳转 00:12".into())],
                    advanced: None,
                    own: false,
                }]),
            });
            cx.update(|w, _| w.activate_window());
            cx.simulate_scale_factor_change(scale);
            cx.simulate_resize(size(px(480.), px(200.)));
            cx.run_until_parked();
            let state = cx.update(|_, cx| player.read(cx).overlay.read(cx).state.clone());
            let bounds = state.borrow().interaction.drawn[0].bounds;
            let center = bounds.center();
            cx.simulate_mouse_move(center, None, Modifiers::default());
            cx.run_until_parked();
            let hover = state.borrow().interaction.hover.unwrap();
            assert_eq!(hover.target, Some(12));
            assert_eq!(hover.id, NonZeroU64::MIN);
            state.borrow_mut().clock.observe(4., false, 1., Instant::now());
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            assert_eq!(state.borrow().interaction.drawn[0].bounds, bounds);
            assert_eq!(state.borrow().layout.as_ref().unwrap().position, 4.);
            cx.simulate_click(center, Modifiers::default());
            cx.run_until_parked();
            assert_eq!(jumps.get(), 1);
            let anchor = state.borrow().interaction.menu.as_ref().unwrap().bounds.center();
            cx.simulate_mouse_move(anchor, None, Modifiers::default());
            cx.run_until_parked();
            assert_eq!(state.borrow().interaction.hover.unwrap().id, NonZeroU64::MIN);
            cx.simulate_click(anchor, Modifiers::default());
            cx.simulate_mouse_move(point(px(3.), px(170.)), None, Modifiers::default());
            cx.run_until_parked();
            assert!(state.borrow().interaction.hover.is_none());
            assert_eq!(jumps.get(), 1);

            cx.simulate_mouse_move(center, None, Modifiers::default());
            cx.run_until_parked();
            assert!(state.borrow().interaction.hover.is_some());
            state.borrow_mut().clock.observe(10., false, 1., Instant::now());
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
            cx.update(|_, cx| {
                player.update(cx, |player, cx| {
                    player.interactive = false;
                    player.overlay.read(cx).clear_hover();
                    cx.notify();
                });
            });
            cx.run_until_parked();
            assert!(state.borrow().interaction.hover.is_none());
            assert_eq!(state.borrow().layout.as_ref().unwrap().active.len(), 1);
            cx.simulate_click(center, Modifiers::default());
            assert_eq!(jumps.get(), 1);
            state.borrow_mut().clock.observe(10.5, false, 1., Instant::now());
            cx.update(|_, cx| {
                player.update(cx, |player, cx| {
                    player.interactive = true;
                    cx.notify();
                });
            });
            cx.run_until_parked();
            let resumed = state.borrow().interaction.drawn[0].bounds;
            assert!(resumed.left() < bounds.left());
            cx.simulate_mouse_move(resumed.center(), None, Modifiers::default());
            cx.run_until_parked();
            assert_eq!(state.borrow().interaction.hover.unwrap().target, Some(12));
        }
    }

    #[test]
    fn only_a_single_click_on_the_same_danmaku_jumps() {
        let target = Target { id: NonZeroU64::MIN, seconds: 155 };
        let start = point(px(90.), px(30.));
        let press = Press { target, start };
        let mut up = MouseUpEvent {
            position: start,
            click_count: 1,
            ..Default::default()
        };
        assert!(press.released_on(&up, Some(target)));
        assert!(!press.released_on(&up, None));
        assert!(!press.released_on(&up, Some(Target { id: NonZeroU64::MAX, ..target })));
        assert!(!press.released_on(&up, Some(Target { seconds: 156, ..target })));
        up.position.x += px(8.);
        assert!(!press.released_on(&up, Some(target)));
        up.position = start;
        up.click_count = 2;
        assert!(!press.released_on(&up, Some(target)));
    }
}
