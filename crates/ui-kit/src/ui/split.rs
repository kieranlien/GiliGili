use std::{cell::Cell, rc::Rc};

use gpui_kit::{
    App, Axis, Bounds, Context, Div, DragMoveEvent, ElementId, Empty, Entity, IntoElement, MouseButton,
    Pixels, Point, Render, Window,
    base::{InteractiveElementExt, ResizeHandle, ResizeHandleState, resize_handle},
    canvas,
    component::WindowExt,
    div, fill, point,
    prelude::*,
    px, rgb, size,
};

use super::Palette;

pub use gpui_kit::base::HandleEdge;

pub fn resize_rail(
    axis: Axis,
    edge: Option<HandleEdge>,
    palette: Palette,
    state: ResizeHandleState,
) -> Option<Div> {
    let color = rgb(if palette.follows_wallpaper() {
        palette.accent
    } else {
        palette.ink
    });
    let (line, grip) = match state {
        ResizeHandleState::Idle if edge.is_none() => return None,
        ResizeHandleState::Idle => (palette.panel_border(), None),
        ResizeHandleState::Hovered => (color.opacity(0.24), Some(0.50)),
        ResizeHandleState::Pressed => (color.opacity(0.34), Some(0.64)),
        ResizeHandleState::Dragging => (color.opacity(0.42), Some(0.76)),
    };
    let line = div().absolute().bg(line);
    let rail = div().absolute();
    let rail = match axis {
        Axis::Horizontal => {
            rail.top_0()
                .bottom_0()
                .w(px(3.))
                .child(line.top_0().bottom_0().w(px(1.)).map(|line| match edge {
                    Some(HandleEdge::Leading) => line.left_0(),
                    Some(HandleEdge::Trailing) => line.right_0(),
                    None => line.left(px(1.)),
                }))
        }
        Axis::Vertical => {
            rail.left_0()
                .right_0()
                .h(px(3.))
                .child(line.left_0().right_0().h(px(1.)).map(|line| match edge {
                    Some(HandleEdge::Leading) => line.top_0(),
                    Some(HandleEdge::Trailing) => line.bottom_0(),
                    None => line.top(px(1.)),
                }))
        }
    };
    let rail = rail.children(grip.map(|grip| {
        canvas(
            |_, _, _| {},
            move |bounds, (), window, _| {
                let visible = bounds.intersect(&window.content_mask().bounds);
                if visible.is_empty() {
                    return;
                }
                let center = visible.center();
                let grip_size = match axis {
                    Axis::Horizontal => size(visible.size.width, visible.size.height.min(px(24.))),
                    Axis::Vertical => size(visible.size.width.min(px(24.)), visible.size.height),
                };
                let origin = point(center.x - grip_size.width / 2., center.y - grip_size.height / 2.);
                let bounds = Bounds::new(origin, grip_size);
                window.paint_quad(fill(bounds, color.opacity(grip)).corner_radii(px(1.5)));
            },
        )
        .absolute()
        .inset_0()
    }));
    Some(
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(match (axis, edge) {
                (Axis::Horizontal, Some(HandleEdge::Leading)) => rail.left_0(),
                (Axis::Horizontal, Some(HandleEdge::Trailing)) => rail.right_0(),
                (Axis::Vertical, Some(HandleEdge::Leading)) => rail.top_0(),
                (Axis::Vertical, Some(HandleEdge::Trailing)) => rail.bottom_0(),
                (_, None) => rail,
            }),
    )
}

pub fn resize_rail_available(window: &mut Window, cx: &mut App) -> bool {
    window.is_window_active()
        && !window.has_active_prompt()
        && !window.has_active_dialog(cx)
        && !window.has_active_sheet(cx)
}

pub fn rail_handle<T: 'static, E: Render + 'static>(
    id: &'static str,
    axis: Axis,
    edge: HandleEdge,
    palette: Palette,
    show_idle: bool,
) -> ResizeHandle<T, E> {
    resize_handle(id, axis)
        .inside(edge)
        .with_appearance(Rc::new(move |handle, window, cx| {
            let state = if resize_rail_available(window, cx) {
                handle.state()
            } else {
                ResizeHandleState::Idle
            };
            if !show_idle && matches!(state, ResizeHandleState::Idle) {
                return Some(Empty.into_any_element());
            }
            resize_rail(handle.axis(), handle.edge(), palette, state).map(IntoElement::into_any_element)
        }))
}

#[derive(Clone, Copy)]
struct SplitPress {
    position: Point<Pixels>,
    extent: Pixels,
}

impl SplitPress {
    fn extent_at(self, position: Point<Pixels>, axis: Axis, edge: HandleEdge) -> Pixels {
        let delta = match axis {
            Axis::Horizontal => position.x - self.position.x,
            Axis::Vertical => position.y - self.position.y,
        };
        self.extent
            + match edge {
                HandleEdge::Trailing => delta,
                HandleEdge::Leading => -delta,
            }
    }
}

struct SplitDrag(Entity<Cell<Option<SplitPress>>>);

struct DragPreview;

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

pub fn horizontal_split_handle<V: 'static>(
    id: &'static str,
    width: Pixels,
    edge: HandleEdge,
    palette: Palette,
    window: &mut Window,
    cx: &mut Context<V>,
    update: impl Fn(&mut V, &Option<Pixels>, &mut Window, &mut Context<V>) + 'static,
) -> impl IntoElement + 'static {
    split_handle(id, (Axis::Horizontal, edge), width, palette, window, cx, update)
}

pub fn vertical_split_handle<V: 'static>(
    id: &'static str,
    height: Pixels,
    palette: Palette,
    window: &mut Window,
    cx: &mut Context<V>,
    update: impl Fn(&mut V, &Option<Pixels>, &mut Window, &mut Context<V>) + 'static,
) -> impl IntoElement + 'static {
    split_handle(
        id,
        (Axis::Vertical, HandleEdge::Trailing),
        height,
        palette,
        window,
        cx,
        update,
    )
}

fn split_handle<V: 'static>(
    id: &'static str,
    (axis, edge): (Axis, HandleEdge),
    extent: Pixels,
    palette: Palette,
    window: &mut Window,
    cx: &mut Context<V>,
    update: impl Fn(&mut V, &Option<Pixels>, &mut Window, &mut Context<V>) + 'static,
) -> impl IntoElement + 'static {
    let source = ElementId::from((id, cx.entity_id()));
    let press = window.use_keyed_state((source, "press"), cx, |_, _| Cell::new(None));
    let update = Rc::new(cx.listener(update));

    rail_handle(id, axis, edge, palette, true)
        .on_mouse_down(MouseButton::Left, {
            let press = press.clone();
            move |event, _, cx| {
                press
                    .read(cx)
                    .set(Some(SplitPress { position: event.position, extent }));
            }
        })
        .on_drag(SplitDrag(press.clone()), {
            let update = update.clone();
            move |drag, _, window, cx| {
                let state = drag.0.read(cx);
                if let Some(press) = state.get() {
                    let press = SplitPress { extent, ..press };
                    state.set(Some(press));
                    update(&Some(press.extent_at(window.mouse_position(), axis, edge)), window, cx);
                }
                cx.new(|_| DragPreview)
            }
        })
        .on_drag_move({
            let update = update.clone();
            move |event: &DragMoveEvent<SplitDrag>, window, cx| {
                let drag = event.drag(cx);
                if drag.0 == press
                    && let Some(press) = press.read(cx).get()
                {
                    update(&Some(press.extent_at(event.event.position, axis, edge)), window, cx);
                }
            }
        })
        .on_double_click(move |_, window, cx| update(&None, window, cx))
}
