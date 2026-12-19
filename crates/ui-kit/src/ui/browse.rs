use std::cell::Cell;

use gpui_kit::{
    AnimationExt, AnyElement, App, AvailableSpace, Axis, ClickEvent, Div, ElementId, Pixels, Rems,
    RenderOnce, Rgba, ScrollHandle, ScrollSource, SharedString, Stateful, Window,
    assets::IconName,
    base::{Tab, Tabs},
    component::{
        Icon, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        scroll::ScrollableMask,
    },
    canvas, div, point, size,
    prelude::*,
    px, rems, rgb, transparent_black,
};

use super::{Palette, rem};

const ROW_HEIGHT: Rems = rems(32. / 14.);
pub const CONTROL_HEIGHT: Rems = rems(2.);
const SCROLL_ARROW_WIDTH: Rems = rems(1.25);

pub fn scroll_reselected_tab(selected: bool, click_count: usize, scroll: impl FnOnce()) -> bool {
    if selected && click_count == 2 {
        scroll();
        true
    } else {
        false
    }
}

pub fn near_scroll_end(scroll: &ScrollHandle) -> bool {
    let height = scroll.bounds().size.height;
    height > px(0.) && scroll.max_offset().y + scroll.offset().y <= height
}

pub fn scroll_actions_visible(scroll: &ScrollHandle) -> bool {
    let height = scroll.bounds().size.height;
    height > px(0.) && -scroll.offset().y > height * 1.5
}

pub fn pagination_footer(palette: Palette) -> Div {
    div()
        .flex()
        .flex_wrap()
        .justify_center()
        .items_center()
        .gap_2()
        .py_2()
        .text_sm()
        .text_color(rgb(palette.muted))
}

pub fn scroll_button(id: &'static str, icon: IconName, label: &'static str) -> Button {
    scroll_control(id, icon)
        .px(rem(11.))
        .accessibility_label(label)
        .child(label)
}

pub fn scroll_top_button(id: &'static str) -> Button {
    scroll_control(id, IconName::ArrowUp)
        .w(rem(32.))
        .px_0()
        .accessibility_label("回到顶部")
        .tooltip("回到顶部")
}

fn scroll_control(id: &'static str, icon: IconName) -> Button {
    Button::new(id)
        .ghost()
        .large()
        .rounded_full()
        .h(rem(32.))
        .child(Icon::new(icon).size(rem(18.)))
}

pub fn scroll_actions(
    palette: Palette,
    content_width: Pixels,
    leading: Option<Button>,
    action: Button,
    cx: &App,
) -> Div {
    let capsule = div()
        .debug_selector(|| "scroll-actions".into())
        .flex()
        .flex_none()
        .items_center()
        .p(rem(3.))
        .rounded_full()
        .border_1()
        .border_color(palette.panel_border())
        .bg(rgb(palette.popover))
        .shadow_md()
        .block_mouse_except_scroll()
        .when_some(leading, |capsule, button| {
            capsule
                .child(button)
                .child(div().w(px(1.)).h(rem(18.)).mx(rem(2.)).bg(palette.panel_border()))
        })
        .child(action);
    let mut capsule = if cx.reduce_motion() {
        capsule.into_any_element()
    } else {
        capsule
            .with_animation(
                "browse-scroll-actions",
                super::motion::animation(super::motion::HOVER),
                |capsule, progress| capsule.opacity(progress),
            )
            .into_any_element()
    };
    div().absolute().inset_0().child(
        canvas(
            move |bounds, window, cx| {
                let measured = capsule.layout_as_root(
                    size(AvailableSpace::MaxContent, AvailableSpace::MaxContent),
                    window,
                    cx,
                );
                let inset = rem(super::page::PAGE_INSET).to_pixels(window.rem_size());
                let gutter = (bounds.size.width - content_width).max(px(0.)) / 2.;
                let edge = bounds.right() - gutter;
                let outside =
                    edge + px(super::width::GRID_RAIL_OFFSET) + rem(8.).to_pixels(window.rem_size());
                let x = if outside + measured.width + inset <= bounds.right() {
                    outside
                } else {
                    (edge - inset - measured.width).max(bounds.left())
                };
                let y = (bounds.bottom() - inset - measured.height).max(bounds.top());
                capsule.prepaint_at(point(x, y), window, cx);
                capsule
            },
            |_, mut capsule, window, cx| capsule.paint(window, cx),
        )
        .size_full(),
    )
}

pub fn section_divider(section: Div, palette: Palette) -> Div {
    section.border_b_1().border_color(palette.panel_border().opacity(0.65))
}

pub struct BrowseSections {
    column: Div,
    header: Option<Div>,
}

impl BrowseSections {
    pub fn new() -> Self {
        Self {
            column: div().flex().flex_col().pt_2().gap_4(),
            header: None,
        }
    }

    pub fn tabbed(header: impl IntoElement, palette: Palette) -> Self {
        let header = section_divider(div().flex().flex_col().pb_2(), palette).child(header);
        Self { header: Some(header), ..Self::new() }
    }

    pub fn leading(mut self, element: Option<impl IntoElement>) -> Self {
        self.column = self.column.children(element);
        self
    }

    pub fn render(self) -> Div {
        self.column.children(self.header)
    }
}

impl Default for BrowseSections {
    fn default() -> Self {
        Self::new()
    }
}

pub fn sub_tab_row() -> Div {
    div().flex().items_center().min_w_0().gap_2()
}

#[derive(Clone, Copy)]
pub enum StripPlacement {
    InPage,
    Standalone,
}

pub fn sub_tab_bar(
    id: &'static str,
    tabs: impl IntoIterator<Item = SubTab>,
    palette: Palette,
    placement: StripPlacement,
) -> Tabs {
    let mut selected_item = None;
    let tabs = tabs.into_iter().enumerate().map(|(index, tab)| {
        if tab.selected {
            selected_item = Some(index);
        }
        tab.into_tab().into_any_element()
    });
    let mut strip = ScrollStrip::new(id, tabs, palette, placement);
    strip.selected_item = selected_item;
    Tabs::new(id).flex().w_full().min_w_0().child(strip)
}

pub struct SubTab {
    element: Tab,
    selected: bool,
}

impl SubTab {
    pub fn into_tab(self) -> Tab {
        self.element.selected(self.selected)
    }

    pub fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.element = self.element.on_click(handler);
        self
    }
}

pub fn sub_tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    icon: Option<IconName>,
    selected: bool,
    palette: Palette,
) -> SubTab {
    let label = label.into();
    let accent = rgb(palette.selection_ink());
    let foreground = rgb(if selected {
        palette.selection_ink()
    } else {
        palette.ink
    });
    let element = Tab::new(id)
        .accessibility_label(label.clone())
        .h(CONTROL_HEIGHT)
        .px_2()
        .gap_1()
        .rounded_md()
        .border_1()
        .border_color(transparent_black())
        .cursor_pointer()
        .whitespace_nowrap()
        .text_sm()
        .text_color(rgb(palette.muted))
        .styles(|styles| {
            styles.selected(|tab| {
                tab.bg(palette.soft_fill(0.15))
                    .text_color(accent)
                    .when(palette.has_wallpaper(), |tab| tab.font_weight(gpui_kit::FontWeight::SEMIBOLD))
            })
        })
        .hover(move |tab| tab.text_color(foreground))
        .focus_visible(move |tab| tab.border_color(foreground))
        .children(icon.map(|icon| Icon::new(icon).size(rems(1.))))
        .child(label);
    SubTab { element, selected }
}

enum FilterLayout {
    Wrap,
    Scroll { id: &'static str, palette: Palette },
}

#[derive(IntoElement)]
pub struct FilterBar {
    layout: FilterLayout,
    filters: Vec<AnyElement>,
    actions: Vec<AnyElement>,
}

impl FilterBar {
    pub fn wrapping() -> Self {
        Self::new(FilterLayout::Wrap)
    }

    pub fn scrolling(id: &'static str, palette: Palette) -> Self {
        Self::new(FilterLayout::Scroll { id, palette })
    }

    fn new(layout: FilterLayout) -> Self {
        Self { layout, filters: Vec::new(), actions: Vec::new() }
    }

    pub fn filter(mut self, filter: impl IntoElement) -> Self {
        self.filters.push(filter.into_any_element());
        self
    }

    pub fn leading_filter(mut self, filter: impl IntoElement) -> Self {
        self.filters.insert(0, filter.into_any_element());
        self
    }

    pub fn filters(mut self, filters: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.filters
            .extend(filters.into_iter().map(IntoElement::into_any_element));
        self
    }

    pub fn actions(mut self, actions: impl IntoIterator<Item = impl IntoElement>) -> Self {
        self.actions
            .extend(actions.into_iter().map(IntoElement::into_any_element));
        self
    }
}

impl RenderOnce for FilterBar {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let bar = div().flex().items_center().gap_2();
        match self.layout {
            FilterLayout::Wrap => bar.flex_wrap().children(self.filters).children(self.actions),
            FilterLayout::Scroll { id, palette } => bar
                .w_full()
                .min_w_0()
                .child(ScrollStrip::new(id, self.filters, palette, StripPlacement::InPage))
                .when(!self.actions.is_empty(), |bar| {
                    bar.child(div().flex().flex_none().items_center().gap_1().children(self.actions))
                }),
        }
    }
}

#[derive(Clone, Copy)]
pub enum FilterSelection<'a> {
    Value { name: &'a str, selected: Option<&'a str> },
    ValueOnly { placeholder: &'a str, selected: Option<&'a str> },
    More(usize),
}

impl FilterSelection<'_> {
    pub fn label(self) -> String {
        match self {
            Self::Value { name, selected: Some(value) } => format!("{name} · {value}"),
            Self::Value { name, selected: None } => name.to_owned(),
            Self::ValueOnly { placeholder, selected } => selected.unwrap_or(placeholder).to_owned(),
            Self::More(0) => "更多筛选".to_owned(),
            Self::More(count) => format!("更多筛选 ({count})"),
        }
    }

    pub fn active(self) -> bool {
        match self {
            Self::Value { selected, .. } | Self::ValueOnly { selected, .. } => selected.is_some(),
            Self::More(count) => count > 0,
        }
    }
}

pub fn filter_select(
    id: impl Into<ElementId>,
    selection: FilterSelection<'_>,
    palette: Palette,
    cx: &App,
) -> Button {
    filter_button(id, selection.active(), palette, cx)
        .label(selection.label())
        .dropdown_caret(true)
}

pub fn filter_button(id: impl Into<ElementId>, active: bool, palette: Palette, cx: &App) -> Button {
    let button = toolbar_button(id);
    if active {
        let accent = rgb(palette.selection_ink());
        button
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(accent.into())
                    .hover(accent.opacity(0.22).into())
                    .active(accent.opacity(0.26).into()),
            )
            .bg(palette.soft_fill(0.15))
    } else {
        button.custom(ghost_colors(palette.muted, palette, cx))
    }
}

pub fn sort_select(id: impl Into<ElementId>, label: &str, palette: Palette, cx: &App) -> Button {
    toolbar_button(id)
        .custom(ghost_colors(palette.ink, palette, cx))
        .icon(IconName::ArrowUpDown)
        .accessibility_label(format!("排序 · {label}"))
        .label(label.to_owned())
        .dropdown_caret(true)
}

pub fn reset_filters(id: impl Into<ElementId>, palette: Palette, cx: &App) -> Button {
    toolbar_button(id)
        .custom(ghost_colors(palette.muted, palette, cx))
        .label("重置")
        .tooltip("重置筛选")
}

fn toolbar_button(id: impl Into<ElementId>) -> Button {
    Button::new(id).small().h(CONTROL_HEIGHT).cursor_pointer()
}

pub fn filter_fill(palette: Palette) -> Rgba {
    palette.subtle_fill().opacity(0.6)
}

pub fn ghost_colors(foreground: u32, palette: Palette, cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .foreground(rgb(foreground).into())
        .hover_foreground(rgb(palette.ink).into())
        .hover(palette.hover_fill().into())
        .active(palette.pressed_fill().into())
}

#[derive(IntoElement)]
struct ScrollStrip {
    id: &'static str,
    items: Vec<AnyElement>,
    palette: Palette,
    placement: StripPlacement,
    selected_item: Option<usize>,
}

#[derive(Default)]
struct StripScroll {
    handle: ScrollHandle,
    keyboard_item: Cell<Option<usize>>,
    selected_item: Cell<Option<usize>>,
    viewport_width: Cell<Pixels>,
}

impl ScrollStrip {
    fn new(
        id: &'static str,
        items: impl IntoIterator<Item = impl IntoElement>,
        palette: Palette,
        placement: StripPlacement,
    ) -> Self {
        Self {
            id,
            items: items.into_iter().map(IntoElement::into_any_element).collect(),
            palette,
            placement,
            selected_item: None,
        }
    }
}

impl RenderOnce for ScrollStrip {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (state, items, reveal) = window.with_id(self.id, |window| {
            let state = window.use_keyed_state("scroll-strip", cx, |_, _| StripScroll::default());
            let mut keyboard_item = None;
            let items = self
                .items
                .into_iter()
                .enumerate()
                .map(|(index, item)| {
                    let focus = window.use_keyed_state(index, cx, |_, cx| cx.focus_handle());
                    let focus = focus.read(cx);
                    if window.last_input_was_keyboard() && focus.contains_focused(window, cx) {
                        keyboard_item = Some(index);
                    }
                    div().flex_none().track_focus(focus).child(item)
                })
                .collect::<Vec<_>>();
            let scroll = state.read(cx);
            let keyboard_changed = scroll.keyboard_item.replace(keyboard_item) != keyboard_item;
            let selected_item = self.selected_item;
            let selection_changed = scroll.selected_item.replace(selected_item) != selected_item;
            let reveal = keyboard_item
                .filter(|_| keyboard_changed)
                .or(selected_item.filter(|_| selection_changed));
            (state, items, reveal)
        });
        let scroll = state.read(cx).handle.clone();
        let viewport = div()
            .id("viewport")
            .flex()
            .size_full()
            .min_w_0()
            .items_center()
            .gap_1()
            .justify_start()
            .children(items);
        let strip = div().flex_1().h(ROW_HEIGHT).min_w_0();
        let view = window.current_view();
        let edges = overflow_edges(&scroll);
        let palette = self.palette;
        let strip = strip
            .on_children_prepainted(move |_, window, cx| {
                let strip = state.read(cx);
                let width = strip.handle.bounds().size.width;
                let resized = strip.viewport_width.replace(width) != width;
                let reveal = reveal.or_else(|| {
                    if resized {
                        strip.keyboard_item.get().or(strip.selected_item.get())
                    } else {
                        None
                    }
                });
                let scrolled = reveal.is_some_and(|index| {
                    reveal_item(&strip.handle, index, SCROLL_ARROW_WIDTH.to_pixels(window.rem_size()))
                });
                if scrolled || overflow_edges(&strip.handle) != edges {
                    window.on_next_frame(move |_, cx| cx.notify(view));
                }
            })
            .id(self.id);
        let strip = match self.placement {
            StripPlacement::InPage => horizontal_viewport(strip, viewport, &scroll),
            StripPlacement::Standalone => standalone_strip(strip, viewport, &scroll),
        };
        strip
            .children(edges.left.then(|| scroll_arrow(&scroll, Edge::Left, palette)))
            .children(edges.right.then(|| scroll_arrow(&scroll, Edge::Right, palette)))
    }
}

pub fn horizontal_strip(
    strip: Stateful<Div>,
    viewport: Stateful<Div>,
    scroll: &ScrollHandle,
) -> Stateful<Div> {
    with_horizontal_wheel(horizontal_viewport(strip, viewport, scroll), scroll)
}

fn horizontal_viewport(
    strip: Stateful<Div>,
    viewport: Stateful<Div>,
    scroll: &ScrollHandle,
) -> Stateful<Div> {
    strip
        .relative()
        .child(viewport.overflow_hidden().track_scroll(scroll))
        .child(ScrollableMask::new(Axis::Horizontal, scroll))
}

fn standalone_strip(
    strip: Stateful<Div>,
    viewport: Stateful<Div>,
    scroll: &ScrollHandle,
) -> Stateful<Div> {
    let strip = strip.relative().child(
        viewport
            .overflow_x_scroll()
            .restrict_scroll_to_axis()
            .track_scroll(scroll),
    );
    with_horizontal_wheel(strip, scroll)
}

fn with_horizontal_wheel(strip: Stateful<Div>, scroll: &ScrollHandle) -> Stateful<Div> {
    let scroll = scroll.clone();
    strip
        .child(ScrollableMask::vertical_wheel(&scroll))
        .on_scroll(move |event, window, cx| {
            let delta = event.delta.pixel_delta(window.line_height());
            if event.delta.precise()
                && matches!(event.source, ScrollSource::Wheel | ScrollSource::Pointer)
                && delta.x == px(0.)
                && scroll_by(&scroll, delta.y, window)
            {
                cx.stop_propagation();
            }
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct OverflowEdges {
    left: bool,
    right: bool,
}

fn overflow_edges(scroll: &ScrollHandle) -> OverflowEdges {
    let max = scroll.max_offset().x;
    let position = -scroll.offset().x.clamp(-max, px(0.));
    OverflowEdges {
        left: position > px(0.5),
        right: max - position > px(0.5),
    }
}

fn reveal_item(scroll: &ScrollHandle, index: usize, arrow: Pixels) -> bool {
    let Some(item) = scroll.bounds_for_item(index) else {
        return false;
    };
    let viewport = scroll.bounds();
    let edges = overflow_edges(scroll);
    let mut offset = scroll.offset();
    let left = viewport.left() + if edges.left { arrow } else { px(0.) };
    let right = viewport.right() - if edges.right { arrow } else { px(0.) };
    if item.left() + offset.x >= left && item.right() + offset.x <= right {
        return false;
    }
    let next = (viewport.center().x - item.center().x).clamp(-scroll.max_offset().x, px(0.));
    if next == offset.x {
        return false;
    }
    offset.x = next;
    scroll.set_offset(offset);
    true
}

pub fn scroll_by(scroll: &ScrollHandle, delta: Pixels, window: &mut Window) -> bool {
    if !f32::from(delta).is_finite() {
        return false;
    }
    let mut offset = scroll.offset();
    let next = (offset.x + delta).clamp(-scroll.max_offset().x, px(0.));
    if next == offset.x {
        return false;
    }
    offset.x = next;
    scroll.set_offset(offset);
    window.refresh();
    true
}

#[derive(Clone, Copy)]
enum Edge {
    Left,
    Right,
}

fn scroll_arrow(scroll: &ScrollHandle, edge: Edge, palette: Palette) -> impl IntoElement {
    let (id, icon, label, direction) = match edge {
        Edge::Left => ("previous-controls", IconName::ChevronLeft, "向左滚动", 1.),
        Edge::Right => ("next-controls", IconName::ChevronRight, "向右滚动", -1.),
    };
    let scroll = scroll.clone();
    div()
        .id(id)
        .absolute()
        .top_0()
        .bottom_0()
        .w(SCROLL_ARROW_WIDTH)
        .when(matches!(edge, Edge::Left), |arrow| arrow.left_0())
        .when(matches!(edge, Edge::Right), |arrow| arrow.right_0())
        .flex()
        .items_center()
        .bg(palette.field_fill())
        .block_mouse_except_scroll()
        .child(
            Button::new("scroll")
                .xsmall()
                .ghost()
                .icon(icon)
                .text_color(rgb(palette.muted))
                .accessibility_label(label)
                .tab_stop(false)
                .on_click(move |_, window, _| {
                    scroll_by(&scroll, scroll.bounds().size.width * (0.75 * direction), window);
                }),
        )
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use gpui_kit::{Context, ScrollDelta, ScrollEvent, TestAppContext, TestDispatcher, canvas, point};
    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    fn scroll_actions_follow_the_column_and_stay_inside_a_narrow_viewport() {
        struct Page(Pixels);

        impl Render for Page {
            fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                window.set_rem_size(crate::ui::BASE_REM_SIZE);
                div().relative().w(self.0).h(px(240.)).child(scroll_actions(
                    Palette::DARK,
                    px(400.),
                    Some(scroll_button("refresh", IconName::RefreshCw, "换一批")),
                    scroll_top_button("top"),
                    cx,
                ))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (page, cx) = app.add_window_view(|_, _| Page(px(900.)));
        cx.run_until_parked();
        let wide = cx.debug_bounds("scroll-actions").unwrap();
        assert!(wide.left() > px(650. + crate::ui::width::GRID_RAIL_OFFSET));
        assert!(wide.right() <= px(876.));
        for (width, right) in [(720., 536.), (400., 376.), (240., 216.)] {
            page.update(cx, |page, cx| {
                page.0 = px(width);
                cx.notify();
            });
            cx.run_until_parked();
            let bounds = cx.debug_bounds("scroll-actions").unwrap();
            assert_eq!(bounds.right(), px(right));
            assert_eq!(bounds.bottom(), px(216.));
            assert!(bounds.left() >= px(0.));
        }
    }

    #[test]
    fn scroll_actions_keep_hover_and_clicks_off_the_content_below() {
        #[derive(Default)]
        struct Page {
            hovered: bool,
            opened: bool,
            refreshed: bool,
            scroll: ScrollHandle,
        }

        impl Render for Page {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let content = div()
                    .id("content")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .on_hover(cx.listener(|page, &hovered, _, _| page.hovered = hovered))
                    .on_click(cx.listener(|page, _, _, _| page.opened = true))
                    .child(div().h(px(600.)));
                let action = scroll_button("refresh", IconName::ArrowUp, "有新动态")
                    .on_click(cx.listener(|page, _, _, _| page.refreshed = true));
                div()
                    .relative()
                    .w(px(320.))
                    .h(px(240.))
                    .child(content)
                    .child(scroll_actions(Palette::DARK, px(320.), None, action, cx))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (page, cx) = app.add_window_view(|_, _| Page::default());
        cx.run_until_parked();
        let outside = point(px(20.), px(200.));
        let inside = point(px(260.), px(200.));
        cx.simulate_mouse_move(outside, None, Default::default());
        page.update(cx, |page, _| assert!(page.hovered));
        cx.simulate_mouse_move(inside, None, Default::default());
        page.update(cx, |page, _| assert!(!page.hovered));
        cx.simulate_click(inside, Default::default());
        cx.simulate_event(ScrollEvent {
            position: inside,
            source: ScrollSource::Wheel,
            delta: ScrollDelta::Lines(point(0., -1.)),
            ..Default::default()
        });
        cx.run_until_parked();
        page.update(cx, |page, _| {
            assert!(page.refreshed);
            assert!(!page.opened);
            assert!(page.scroll.offset().y < px(0.));
        });
        cx.simulate_click(outside, Default::default());
        page.update(cx, |page, _| assert!(page.opened));
    }

    #[test]
    fn only_standalone_strips_turn_vertical_wheel_input_into_horizontal_motion() {
        struct Page {
            scroll: ScrollHandle,
            first_item_x: Rc<Cell<Pixels>>,
            placement: StripPlacement,
        }

        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let first_item_x = self.first_item_x.clone();
                let item = canvas(move |bounds, _, _| first_item_x.set(bounds.left()), |_, _, _, _| {})
                    .w(px(800.))
                    .h(px(24.));
                let strip = ScrollStrip::new("strip", [item], Palette::DARK, self.placement);
                let header = div().flex().child(strip);
                let page = div()
                    .id("page")
                    .h(px(240.))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll);
                let content = div().h(px(600.));
                let root = div().w(px(320.));
                match self.placement {
                    StripPlacement::InPage => root.child(page.child(header).child(content)),
                    StripPlacement::Standalone => root.child(header).child(page.child(content)),
                }
            }
        }

        for placement in [StripPlacement::InPage, StripPlacement::Standalone] {
            let mut app = TestAppContext::build(TestDispatcher::new(0), None);
            app.update(gpui_kit::init);
            let page = ScrollHandle::new();
            let x = Rc::new(Cell::new(px(0.)));
            let (_, cx) = app.add_window_view(|_, _| Page {
                scroll: page.clone(),
                first_item_x: x.clone(),
                placement,
            });
            cx.run_until_parked();
            let mut wheel = |dx, dy| {
                cx.simulate_event(ScrollEvent {
                    position: point(px(100.), px(12.)),
                    source: ScrollSource::Wheel,
                    delta: ScrollDelta::Lines(point(dx, dy)),
                    ..Default::default()
                });
                cx.run_until_parked();
            };
            let start = x.get();
            wheel(-1., 0.);
            assert!(x.get() < start);
            assert_eq!(page.offset().y, px(0.));
            let left = x.get();
            wheel(0., -1.);
            match placement {
                StripPlacement::InPage => {
                    assert_eq!(x.get(), left);
                    assert!(page.offset().y < px(0.));
                }
                StripPlacement::Standalone => {
                    assert!(x.get() < left);
                    assert_eq!(page.offset().y, px(0.));
                }
            }
        }
    }
}
