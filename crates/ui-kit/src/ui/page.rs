mod batch;
mod video_row;
mod media_rail;
pub use media_rail::{MediaRail, media_card};

pub use batch::{BatchBar, batch_action, batch_done, batch_remove};
pub use video_row::{RowSelection, VideoRow};

use std::{rc::Rc, time::Duration};

use app_core::list::Progress;
use ui_core::preferences::Settings;
use ui_core::playback::ListAction;
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, ElementId, Entity, FontWeight, Pixels, RenderOnce, Rgba,
    Rems, ScrollHandle, SharedString, Stateful, Window,
    assets::IconName,
    base::{LogicalStyledExt, Tab, Tabs, input::InputState},
    black,
    component::{
        ActiveTheme, Disableable, Icon, Selectable, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        checkbox::Checkbox,
        input::Input,
        menu::{DropdownMenu, PopupMenuItem},
        tab::TabBar,
    },
    div,
    prelude::*,
    px, relative, rems, rgb, transparent_black, white,
};

use super::{
    Palette,
    browse::{CONTROL_HEIGHT, ghost_colors},
    grid::CardGrid,
    scroll_area,
};

pub fn titlebar_search_input(state: &Entity<InputState>, scale: f32, palette: Palette) -> Input {
    Styled::h(Input::new(state).small(), px(28. * scale))
        .when(palette.has_wallpaper(), |input| input.bg(palette.control_fill()))
        .border_color(if palette.has_wallpaper() {
            palette.panel_border()
        } else {
            rgb(palette.input).opacity(0.55)
        })
        .text_size(px(14. * scale))
        .line_height(px(20. * scale))
        .cleanable(true)
}

pub fn ranked_columns<T, Row: IntoElement>(
    items: &[T],
    columns: u16,
    row: impl Fn(usize, &T) -> Row,
) -> Div {
    let rows_per_column = items.len().div_ceil(usize::from(columns)).max(1);
    div().grid().grid_cols(columns).items_start().gap_x_4().children(
        items.chunks(rows_per_column).enumerate().map(|(column, items)| {
            div().flex().flex_col().min_w_0().gap_1().children(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| row(column * rows_per_column + index, item)),
            )
        }),
    )
}

pub fn ranked_row(id: impl Into<ElementId>, rank: usize, label: String, palette: Palette) -> Button {
    let color = if rank <= 3 { palette.accent } else { palette.muted };
    Button::new(id)
        .ghost()
        .w_full()
        .min_w_0()
        .px_2()
        .accessibility_label(format!("第 {rank} 名，{label}"))
        .tooltip(label.clone())
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .w_full()
                .min_w_0()
                .child(
                    div()
                        .flex_none()
                        .w_6()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .font_features(super::tabular_numbers())
                        .text_color(rgb(color))
                        .child(rank.to_string()),
                )
                .child(div().min_w_0().truncate().child(label)),
        )
}

#[derive(IntoElement)]
pub struct PageHeader {
    title: AnyElement,
    palette: Palette,
    tools: Vec<AnyElement>,
    filters: Vec<AnyElement>,
    actions: Vec<AnyElement>,
    batch: Option<BatchBar>,
    show_divider: bool,
}

#[derive(Default)]
pub struct LibraryToolbar {
    pub filters: Option<AnyElement>,
    pub view: Option<AnyElement>,
    pub search: Option<Input>,
    pub primary: Vec<AnyElement>,
    pub batch: Option<Button>,
    pub more: Option<AnyElement>,
}

impl LibraryToolbar {
    fn controls(self) -> impl Iterator<Item = AnyElement> {
        self.search
            .into_iter()
            .map(|input| Styled::h(input, CONTROL_HEIGHT).into_any_element())
            .chain(self.primary)
            .chain(self.view)
            .chain(self.batch.map(IntoElement::into_any_element))
            .chain(self.more)
    }

    pub fn without_title(mut self, palette: Palette, batch: Option<BatchBar>) -> Div {
        let filters = self.filters.take();
        let controls = toolbar().min_w_0().ml_auto().justify_end().children(self.controls());
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                toolbar()
                    .min_h_11()
                    .pb_2()
                    .when(batch.is_none(), |row| row.border_b_1().border_color(palette.panel_border()))
                    .children(filters)
                    .child(controls),
            )
            .children(batch)
    }
}

impl PageHeader {
    pub fn new(title: impl IntoElement, palette: Palette) -> Self {
        Self {
            title: title.into_any_element(),
            palette,
            tools: Vec::new(),
            filters: Vec::new(),
            actions: Vec::new(),
            batch: None,
            show_divider: false,
        }
    }

    pub fn tool(mut self, tool: impl IntoElement) -> Self {
        self.tools.push(tool.into_any_element());
        self
    }

    pub fn library_toolbar(mut self, mut toolbar: LibraryToolbar) -> Self {
        self.show_divider = true;
        self.tools.extend(toolbar.filters.take());
        self.tools.extend(toolbar.controls());
        self
    }

    pub fn filter(mut self, filter: impl IntoElement) -> Self {
        self.filters.push(filter.into_any_element());
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.actions.push(action.into_any_element());
        self
    }

    pub fn batch(mut self, batch: BatchBar) -> Self {
        self.batch = Some(batch);
        self
    }
}

pub struct PageLayout {
    scroll: ScrollHandle,
    header: AnyElement,
    body: Stateful<Div>,
    footer: Option<AnyElement>,
    content_width: Option<Pixels>,
    library: bool,
}

const PAGE_PADDING: Rems = rems(1.);
const LIBRARY_SCROLL_GUTTER: Rems = rems(0.75);

pub enum PaginationTrigger {
    AtBottom,
    HalfViewportBeforeBottom,
    OneViewportBeforeBottom,
}

pub fn on_list_near_bottom(
    list: Div,
    trigger: PaginationTrigger,
    bottom_threshold: Pixels,
    append: impl FnOnce(&mut App) + Clone + 'static,
) -> Div {
    list.on_children_prepainted(move |children, window, cx| {
        let viewport = window.content_mask().bounds;
        let bottom = children.last().map_or(viewport.bottom(), |bounds| bounds.bottom());
        if trigger.reached(viewport, bottom, bottom_threshold) {
            let append = append.clone();
            window.defer(cx, move |_, cx| append(cx));
        }
    })
}

pub fn on_virtual_list_near_bottom(
    list: Div,
    state: &gpui_kit::ListState,
    trigger: PaginationTrigger,
    append: impl FnOnce(&mut App) + Clone + 'static,
) -> Div {
    let state = state.clone();
    list.on_children_prepainted(move |_, window, cx| {
        if let Some(last) = state.item_count().checked_sub(1).and_then(|i| state.bounds_for_item(i))
            && trigger.reached(state.viewport_bounds(), last.bottom(), px(0.))
        {
            let append = append.clone();
            window.defer(cx, move |_, cx| append(cx));
        }
    })
}

impl PaginationTrigger {
    fn reached(&self, viewport: gpui_kit::Bounds<Pixels>, bottom: Pixels, minimum: Pixels) -> bool {
        let height = viewport.size.height;
        let threshold = match self {
            Self::AtBottom => minimum,
            Self::HalfViewportBeforeBottom => (height / 2.).max(minimum),
            Self::OneViewportBeforeBottom => height,
        };
        height > px(0.) && bottom <= viewport.bottom() + threshold
    }
}

pub fn library_body_width(width: f32, window: &Window) -> f32 {
    let inset = (PAGE_PADDING * 2. + LIBRARY_SCROLL_GUTTER).to_pixels(window.rem_size());
    (width - f32::from(inset)).max(1.)
}

impl PageLayout {
    pub fn new(scroll: &ScrollHandle, header: impl IntoElement, body: Stateful<Div>) -> Self {
        Self {
            scroll: scroll.clone(),
            header: header.into_any_element(),
            body,
            footer: None,
            content_width: None,
            library: false,
        }
    }

    pub fn library(scroll: &ScrollHandle, header: impl IntoElement, body: Stateful<Div>) -> Self {
        Self { library: true, ..Self::new(scroll, header, body) }
    }

    pub fn library_list(header: impl IntoElement, list: Div) -> Div {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .px(PAGE_PADDING)
            .pt_4()
            .gap_3()
            .child(header)
            .child(list)
    }

    pub fn library_row() -> Div {
        div().w_full().pr(LIBRARY_SCROLL_GUTTER)
    }

    pub fn footer(mut self, footer: Option<impl IntoElement>) -> Self {
        self.footer = footer.map(IntoElement::into_any_element);
        self
    }

    pub fn content_width(mut self, width: Option<Pixels>) -> Self {
        self.content_width = width;
        self
    }

    pub fn render(self) -> Div {
        let (header, body) = match self.content_width {
            Some(width) => {
                let column = |content: AnyElement| div().w_full().max_w(width).mx_auto().child(content);
                (
                    column(self.header).flex_none().into_any_element(),
                    div().id("page-grid-scroll").child(column(self.body.into_any_element())),
                )
            }
            None => (self.header, self.body),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .when(self.content_width.is_none(), |page| page.px(PAGE_PADDING))
            .pt_4()
            .gap_3()
            .child(header)
            .child(scroll_area(
                &self.scroll,
                body.pb_4().when(self.library, |body| body.pr(LIBRARY_SCROLL_GUTTER)),
            ))
            .children(self.footer)
    }
}

impl RenderOnce for PageHeader {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let secondary = !self.filters.is_empty() || !self.actions.is_empty();
        let has_batch = self.batch.is_some();
        let border = self.palette.panel_border();
        let first = toolbar()
            .min_h_9()
            .justify_between()
            .child(
                div()
                    .min_w_0()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.title),
            )
            .when(!self.tools.is_empty(), |line| {
                line.child(toolbar().min_w_0().ml_auto().justify_end().children(self.tools))
            });
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(first)
            .when(self.show_divider && !secondary && !has_batch, |header| {
                header
                    .pb_3()
                    .border_b_1()
                    .border_color(rgb(self.palette.ink).opacity(0.18))
            })
            .when(secondary, |header| {
                header.child(
                    toolbar()
                        .min_h_9()
                        .when(!has_batch, |line| line.border_b_1().border_color(border))
                        .when(!self.filters.is_empty(), |line| {
                            line.child(toolbar().min_w_0().children(self.filters))
                        })
                        .when(!self.actions.is_empty(), |line| {
                            line.child(
                                toolbar().min_w_0().ml_auto().justify_end().children(self.actions),
                            )
                        }),
                )
            })
            .children(self.batch)
    }
}

fn toolbar() -> Div {
    div().flex().flex_wrap().items_center().gap_x_2().gap_y_1()
}

pub fn library_search(input: &Entity<InputState>, cx: &App) -> Input {
    search_input(input, cx)
        .bg(super::settings::input_surface(cx))
        .w(rems(12.))
}

pub fn search_input(input: &Entity<InputState>, cx: &App) -> Input {
    Input::new(input)
        .small()
        .w(rems(16.))
        .max_w_full()
        .bg(super::settings::control_surface(cx))
        .border_color(super::settings::control_border(cx))
        .rounded(rems(0.45))
        .prefix(
            Icon::new(IconName::Search)
                .size(px(14.))
                .text_color(cx.theme().muted_foreground),
        )
        .cleanable(true)
}

pub fn icon_button(id: impl Into<ElementId>, icon: IconName, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(icon)
        .tooltip(label)
        .accessibility_label(label)
}

pub fn batch_button(id: &'static str, selecting: bool, palette: Palette, cx: &App) -> Button {
    icon_button(id, IconName::SquareCheckBig, "批量管理")
        .selected(selecting)
        .when(selecting, |button| button.custom(soft_accent_colors(palette, cx)))
        .h(CONTROL_HEIGHT)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum MediaLayout {
    List,
    #[default]
    Grid,
}

const GRID_TITLE_LINE: f32 = 22.;

impl MediaLayout {
    pub fn switch<V: 'static>(
        self,
        id: &'static str,
        palette: Palette,
        cx: &Context<V>,
        set: impl Fn(&mut V, Self, &mut Context<V>) + Copy + 'static,
    ) -> Stateful<Div> {
        div()
            .id(id)
            .flex()
            .flex_none()
            .items_center()
            .h(CONTROL_HEIGHT)
            .rounded_md()
            .border_1()
            .border_color(palette.panel_border())
            .children(
                [
                    (Self::Grid, "grid", IconName::LayoutDashboard, "网格视图"),
                    (Self::List, "list", IconName::Menu, "列表视图"),
                ]
                .map(|(layout, id, icon, label)| {
                    icon_button(id, icon, label)
                        .h_full()
                        .selected(self == layout)
                        .on_click(cx.listener(move |view, _, _, cx| set(view, layout, cx)))
                }),
            )
    }

    pub fn row_grid(self, width: f32, settings: &Settings) -> (CardGrid, Pixels) {
        self.row_grid_with_metadata(width, settings, true)
    }

    pub fn row_grid_with_metadata(
        self,
        width: f32,
        settings: &Settings,
        separate_metadata: bool,
    ) -> (CardGrid, Pixels) {
        let scale = settings.scale();
        match self {
            Self::List => {
                let grid = if width > 1100. * scale {
                    CardGrid::fit(width, 12. * scale, 2)
                } else {
                    CardGrid::fit(width, 0., 1)
                };
                (grid, super::MediaRow::new(grid.width / scale, scale).height)
            }
            Self::Grid => {
                let grid = CardGrid::library(width, settings);
                let padding = 16. * scale + 2.;
                let cover = (grid.width - padding).max(0.) * 9. / 16.;
                let title = 2. * GRID_TITLE_LINE * scale;
                let metadata = if separate_metadata { 36. } else { 18. } * scale;
                let gaps = if separate_metadata { 16. } else { 12. } * scale;
                (grid, px((cover + padding + title + metadata + gaps).ceil()))
            }
        }
    }
}

const SOFT_ACCENT_RESTING_OPACITY: f32 = 0.14;

pub fn soft_accent_colors(palette: Palette, cx: &App) -> ButtonCustomVariant {
    let accent = rgb(palette.selection_ink());
    soft_accent_variant(accent, 0., cx).color(palette.soft_fill(SOFT_ACCENT_RESTING_OPACITY).into())
}

fn soft_accent_variant(accent: Rgba, surface_opacity: f32, cx: &App) -> ButtonCustomVariant {
    let overlay = |opacity| accent.opacity((opacity - surface_opacity) / (1. - surface_opacity));
    ButtonCustomVariant::new(cx)
        .foreground(accent.into())
        .hover(overlay(0.22).into())
        .active(overlay(0.26).into())
}

pub fn section_more_link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    palette: Palette,
    cx: &App,
) -> Button {
    Button::new(id)
        .small()
        .custom(ghost_colors(palette.muted, palette, cx))
        .h(super::rem(26.))
        .cursor_pointer()
        .label(label)
        .child(Icon::new(IconName::ChevronRight).size(px(12.)))
}

pub fn content_width(width: f32, scale: f32) -> f32 {
    (width / scale - 2. * PAGE_INSET).max(1.)
}

pub const PAGE_INSET: f32 = 24.;

type ListPlaybackHandler = dyn Fn(ListAction, &mut Window, &mut App);

#[derive(IntoElement)]
pub struct ListPlaybackButton {
    id: ElementId,
    enabled: bool,
    tooltip: &'static str,
    palette: Palette,
    play: Rc<ListPlaybackHandler>,
}

impl RenderOnce for ListPlaybackButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        const OPTIONS_LABEL: &str = "更多播放方式";
        const PLAY_WIDTH: Rems = rems(5.75);
        const GROUP: &str = "list-playback";
        const FILL: f32 = 0.12;

        let palette = self.palette;
        let colors =
            soft_accent_variant(rgb(palette.selection_ink()), FILL * palette.interface_alpha(), cx);
        let button =
            |id: &'static str| Button::new(id).small().h(CONTROL_HEIGHT).rounded_md().custom(colors);
        let play_all = self.play.clone();
        let primary = button("play-all")
            .min_w(PLAY_WIDTH)
            .rounded_tr(px(0.))
            .rounded_br(px(0.))
            .icon(Icon::empty().path("iconoir/play-outline.svg"))
            .label("播放全部")
            .tooltip(self.tooltip)
            .disabled(!self.enabled)
            .on_click(move |_, window, cx| play_all(ListAction::All, window, cx));
        let focus =
            window.use_keyed_state((self.id.clone(), "options-focus"), cx, |_, cx| cx.focus_handle());
        let options = button("popup")
            .w(CONTROL_HEIGHT)
            .rounded_tl(px(0.))
            .rounded_bl(px(0.))
            .dropdown_caret(true)
            .tooltip(OPTIONS_LABEL)
            .track_focus(focus.read(cx))
            .disabled(!self.enabled);
        let open = window.use_keyed_state(self.id.clone(), cx, |_, _| false);
        let expanded = self.enabled && *open.read(cx);
        let options = if self.enabled {
            let play = self.play;
            options
                .aria_expanded(expanded)
                .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, window, _| {
                    let width = PLAY_WIDTH.to_pixels(window.rem_size())
                        + CONTROL_HEIGHT.to_pixels(window.rem_size());
                    [
                        (ListAction::Audio, "仅听音频", "iconoir/sound-high.svg"),
                        (ListAction::Continue, "继续播放", "iconoir/list-video.svg"),
                        (ListAction::Reverse, "倒序播放", "iconoir/sort-descending.svg"),
                    ]
                    .into_iter()
                    .fold(menu.min_w(width), |menu, (action, label, icon)| {
                        let play = play.clone();
                        menu.item(
                            PopupMenuItem::element(move |_, _| {
                                div().text_size(super::rem(12.)).child(label)
                            })
                            .accessibility_label(label)
                            .icon(Icon::empty().path(icon).size(rems(1.)).text_color(rgb(palette.muted)))
                            .on_click(move |_, window, cx| play(action, window, cx)),
                        )
                    })
                })
                .on_open_change(move |&expanded, _, cx| {
                    open.update(cx, |open, cx| {
                        *open = expanded;
                        cx.notify();
                    });
                })
                .into_any_element()
        } else {
            options.aria_expanded(false).into_any_element()
        };

        let divider = div()
            .flex_none()
            .w(px(1.))
            .h(rems(1.))
            .bg(palette.accent_fill(0.25))
            .when(!expanded, |line| {
                line.opacity(0.)
                    .when(self.enabled, |line| line.group_hover(GROUP, |line| line.opacity(1.)))
            });

        div()
            .id(self.id)
            .group(GROUP)
            .flex()
            .flex_none()
            .items_center()
            .h(CONTROL_HEIGHT)
            .rounded_md()
            .overflow_hidden()
            .bg(palette.soft_fill(FILL))
            .flex_row_dir(cx)
            .when(!self.enabled, |group| group.opacity(0.55))
            .child(primary)
            .child(divider)
            .child(options)
    }
}

pub fn list_playback_button<V: 'static>(
    id: &'static str,
    enabled: bool,
    tooltip: &'static str,
    palette: Palette,
    cx: &Context<V>,
    play: impl Fn(&mut V, ListAction, &mut Window, &mut Context<V>) + 'static,
) -> ListPlaybackButton {
    let view = cx.weak_entity();
    ListPlaybackButton {
        id: id.into(),
        enabled,
        tooltip,
        palette,
        play: Rc::new(move |action, window, cx| {
            let _ = view.update(cx, |view, cx| play(view, action, window, cx));
        }),
    }
}

pub fn more_button(id: impl Into<ElementId>) -> Button {
    icon_button(id, IconName::Ellipsis, "更多操作")
}

pub fn profile_metric(
    id: &'static str,
    label: &'static str,
    count: Option<u64>,
    palette: Palette,
) -> Button {
    metric_button(id, label, count)
        .ghost()
        .small()
        .compact()
        .when_some(count, |button, count| {
            button.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(super::abbreviated_count(count)),
            )
        })
        .child(div().text_color(rgb(palette.muted)).child(label))
}

pub fn banner_button_colors(cx: &App) -> ButtonCustomVariant {
    ButtonCustomVariant::new(cx)
        .foreground(white())
        .hover(white().opacity(0.12))
        .active(white().opacity(0.2))
}

pub fn banner_metric(id: &'static str, label: &'static str, count: Option<u64>, cx: &App) -> Button {
    metric_button(id, label, count)
        .custom(banner_button_colors(cx))
        .small()
        .compact()
        .when_some(count, |button, count| {
            button.child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(super::abbreviated_count(count)),
            )
        })
        .child(div().text_xs().child(label))
}

fn metric_button(id: &'static str, label: &'static str, count: Option<u64>) -> Button {
    Button::new(id)
        .px_1()
        .accessibility_label(count.map_or_else(
            || label.to_owned(),
            |count| format!("{label} {}", super::grouped_count(count)),
        ))
        .when_some(count, |button, count| {
            button.tooltip(format!("{label} {}", super::grouped_count(count)))
        })
}

pub fn underline_tabs(id: impl Into<ElementId>) -> Tabs {
    Tabs::new(id).flex().flex_wrap().items_center().gap_x_1()
}

pub fn underline_tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    palette: Palette,
) -> Tab {
    let label = label.into();
    let accent = rgb(palette.accent);
    let hover = palette.hover_fill();
    Tab::new(id)
        .accessibility_label(label.clone())
        .selected(selected)
        .h_9()
        .px_3()
        .flex_none()
        .cursor_pointer()
        .whitespace_nowrap()
        .border_b_2()
        .border_color(transparent_black())
        .text_sm()
        .text_color(rgb(palette.muted))
        .styles(|styles| {
            styles.selected(|tab| {
                tab.border_color(accent)
                    .text_color(accent)
                    .when(palette.has_wallpaper(), |tab| tab.font_weight(FontWeight::SEMIBOLD))
            })
        })
        .hover(move |tab| tab.text_color(accent))
        .focus_visible(move |tab| tab.bg(hover).text_color(accent))
        .child(label)
}

pub fn segmented_filter(id: impl Into<ElementId>) -> TabBar {
    TabBar::new(id).segmented().small().max_w_full()
}

pub fn empty_state(icon: IconName, title: &str, message: Option<&str>, palette: Palette) -> Div {
    super::status_panel(palette, icon, rgb(palette.muted).opacity(0.7).into(), title, message)
}

pub enum SelectionMark {
    None,
    Partial,
    All,
}

impl SelectionMark {
    pub fn from_selection(all: bool, any: bool) -> Self {
        match (all, any) {
            (true, _) => Self::All,
            (false, true) => Self::Partial,
            (false, false) => Self::None,
        }
    }

    pub fn checkbox(self, id: impl Into<ElementId>, label: &'static str) -> Checkbox {
        Checkbox::new(id)
            .label(label)
            .checked(matches!(self, Self::All))
            .indeterminate(matches!(self, Self::Partial))
    }
}

pub fn selection_count(count: usize) -> Div {
    div().text_sm().child(format!("已选 {count} 项"))
}

const ROW: &str = "page-row";

pub fn long_press_menu(open: impl Fn(&mut Window, &mut App) + 'static) -> impl IntoElement {
    gpui_kit::canvas(
        |bounds, window, _| window.insert_hitbox(bounds, gpui_kit::HitboxBehavior::Normal),
        move |_, hitbox, window, _| {
            window.on_mouse_event(move |event: &gpui_kit::LongPressEvent, phase, window, cx| {
                if phase.bubble()
                    && event.phase == gpui_kit::TouchPhase::Started
                    && !window.default_prevented()
                    && hitbox.is_hovered(window)
                {
                    window.prevent_default();
                    cx.stop_propagation();
                    open(window, cx);
                }
            });
        },
    )
    .absolute()
    .inset_0()
}

pub fn interactive_row(id: impl Into<ElementId>, palette: Palette) -> Stateful<Div> {
    interactive_row_with_hover(id, palette.hover_fill().into())
}

fn interactive_row_with_hover(id: impl Into<ElementId>, hover: gpui_kit::Background) -> Stateful<Div> {
    div().id(id).group(ROW).rounded_md().hover(move |row| row.bg(hover))
}

#[derive(IntoElement)]
pub struct RowActions {
    group: &'static str,
    children: Vec<AnyElement>,
    surface: Option<Rgba>,
    hovered: Option<bool>,
}

impl RowActions {
    pub fn icon_button(id: impl Into<ElementId>, icon: IconName, label: &'static str) -> Button {
        icon_button(id, icon, label).size(CONTROL_HEIGHT)
    }

    pub(crate) fn on_card(mut self, palette: Palette) -> Self {
        self.surface = Some(palette.card_action_fill());
        self
    }

    pub fn attach(self, card: Stateful<Div>, palette: Palette) -> Stateful<Div> {
        card.group(self.group).relative().child(self.on_card(palette).overlay())
    }

    fn overlay(self) -> Div {
        div()
            .absolute()
            .block_mouse_except_scroll()
            .top_2()
            .right_2()
            .child(self)
    }

    pub fn fade_on_hover(mut self, hovered: bool) -> Self {
        self.hovered = Some(hovered);
        self
    }

    pub fn in_group(group: &'static str) -> Self {
        Self {
            group,
            children: Vec::new(),
            surface: None,
            hovered: None,
        }
    }
}

impl Default for RowActions {
    fn default() -> Self {
        Self::in_group(ROW)
    }
}

impl ParentElement for RowActions {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

impl RenderOnce for RowActions {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = window.use_keyed_state("row-actions-focus", cx, |_, cx| cx.focus_handle());
        let focus = focus.read(cx);
        let focused = window.last_input_was_touch() || focus.contains_focused(window, cx);
        div()
            .id("row-actions")
            .track_focus(focus)
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .when_some(self.surface, |actions, surface| {
                actions
                    .rounded_md()
                    .bg(surface)
                    .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
            })
            .map(|actions| {
                if let Some(hovered) = self.hovered {
                    use gpui_kit::base::motion::{Presence, Transition};
                    let duration = if focused {
                        Duration::ZERO
                    } else {
                        super::motion::HOVER
                    };
                    let opacity = Presence::new("row-actions-fade", hovered || focused)
                        .transition(Transition::new(duration))
                        .sample(window, cx)
                        .progress;
                    actions.opacity(opacity)
                } else {
                    actions
                        .opacity(if focused { 1. } else { 0. })
                        .group_hover(self.group, |actions| actions.opacity(1.))
                        .hover(|actions| actions.opacity(1.))
                }
            })
            .children(self.children)
    }
}

pub fn progress_label(progress: Option<Progress>) -> Option<String> {
    match progress {
        Some(Progress::Completed) => Some("已看完".to_owned()),
        Some(Progress::Elapsed(elapsed)) if !elapsed.is_zero() => {
            Some(format!("已观看 {}", duration_label(elapsed)))
        }
        _ => None,
    }
}

pub fn thumbnail(
    image: impl IntoElement,
    duration: Option<Duration>,
    progress: Option<Progress>,
    palette: Palette,
) -> Div {
    let badge = duration
        .filter(|time| !time.is_zero())
        .map(|time| cover_badge(duration_label(time)));
    thumbnail_surface(image, duration, progress, palette).children(badge)
}

pub fn history_thumbnail(
    image: impl IntoElement,
    duration: Option<Duration>,
    progress: Option<Progress>,
    palette: Palette,
    viewed: Option<String>,
) -> Div {
    let badge = |label: String| {
        div()
            .min_w_0()
            .truncate()
            .px_1()
            .rounded_sm()
            .text_xs()
            .font_features(super::tabular_numbers())
            .bg(black().opacity(0.72))
            .text_color(white())
            .child(label)
    };
    thumbnail_surface(image, duration, progress, palette)
        .when(progress == Some(Progress::Completed), |cover| {
            cover.child(div().absolute().top_1().left_1().child(badge("已看完".into())))
        })
        .child(
            div()
                .absolute()
                .left_1()
                .right_1()
                .bottom(px(5.))
                .flex()
                .items_center()
                .gap_1()
                .children(viewed.map(badge))
                .children(
                    history_duration(duration, progress).map(|text| badge(text).flex_none().ml_auto()),
                ),
        )
}

fn history_duration(duration: Option<Duration>, progress: Option<Progress>) -> Option<String> {
    let total = duration.filter(|time| !time.is_zero())?;
    let elapsed = match progress {
        Some(Progress::Completed) => total,
        Some(Progress::Elapsed(elapsed)) => elapsed.min(total),
        None => return Some(duration_label(total)),
    };
    Some(format!("{}/{}", duration_label(elapsed), duration_label(total)))
}

fn thumbnail_surface(
    image: impl IntoElement,
    duration: Option<Duration>,
    progress: Option<Progress>,
    palette: Palette,
) -> Div {
    let played = match progress {
        Some(Progress::Completed) => Some(1.),
        Some(Progress::Elapsed(elapsed)) => duration
            .filter(|time| !time.is_zero())
            .map(|time| (elapsed.as_secs_f32() / time.as_secs_f32()).min(1.)),
        None => None,
    };
    div()
        .relative()
        .size_full()
        .rounded_md()
        .overflow_hidden()
        .child(image)
        .child(super::CoverOutline(super::COVER_RADIUS))
        .children(played.filter(|&played| played > 0.).map(|played| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom_0()
                .h(px(2.))
                .bg(black().opacity(0.45))
                .child(
                    div()
                        .h_full()
                        .w(relative(played))
                        .min_w(px(3.))
                        .max_w_full()
                        .bg(rgb(palette.primary_fill())),
                )
        }))
}

#[derive(IntoElement)]
pub struct CoverBadge(String);

pub fn cover_badge(label: String) -> CoverBadge {
    CoverBadge(label)
}

impl RenderOnce for CoverBadge {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        div()
            .absolute()
            .right(px(4.))
            .bottom(px(5.))
            .px_1()
            .rounded_sm()
            .text_xs()
            .font_family(cx.theme().mono_font_family.clone())
            .bg(black().opacity(0.72))
            .text_color(white())
            .child(self.0)
    }
}

pub fn duration_label(duration: Duration) -> String {
    let seconds = duration.as_secs();
    let hours = seconds / 3600;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

pub enum AttachmentBadge {
    Play,
    Duration(Duration),
}

pub fn attachment_cover(url: &String, badge: Option<AttachmentBadge>) -> Div {
    const WIDTH: f32 = 120.;
    const HEIGHT: f32 = 68.;
    div()
        .relative()
        .w(super::rem(WIDTH))
        .max_w_full()
        .aspect_ratio(WIDTH / HEIGHT)
        .flex_none()
        .rounded_md()
        .overflow_hidden()
        .child(super::video_cover(Some(url)))
        .children(badge.map(|badge| {
            div()
                .absolute()
                .right_1()
                .bottom_1()
                .rounded_sm()
                .px_1()
                .py_0p5()
                .bg(rgb(0x141820).opacity(0.70))
                .text_color(white())
                .text_xs()
                .font_features(super::tabular_numbers())
                .child(match badge {
                    AttachmentBadge::Play => {
                        Icon::new(IconName::Play).size(super::rem(13.)).into_any_element()
                    }
                    AttachmentBadge::Duration(duration) => duration_label(duration).into_any_element(),
                })
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{ListAlignment, ListState, TestAppContext, TestDispatcher, list, point, size};
    use std::cell::Cell;

    #[test]
    fn scrolling_a_virtual_library_grid_triggers_append_only_near_the_end() {
        struct Feed {
            scroll: ScrollHandle,
            count: usize,
            appends: Rc<Cell<usize>>,
        }
        impl Render for Feed {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let grid = CardGrid::fit(400., 0., 4);
                let cards = grid.items_with_row_gap(self.count, px(200.), px(30.), cx, |_, _, _| {
                    Some(div().into_any_element())
                });
                let appends = self.appends.clone();
                let body = on_list_near_bottom(
                    div().child(div().child(cards)),
                    PaginationTrigger::HalfViewportBeforeBottom,
                    px(0.),
                    move |_| appends.set(appends.get() + 1),
                );
                div()
                    .id("library-test")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .child(body)
            }
        }
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let cx = app.add_empty_window();
        let appends = Rc::new(Cell::new(0));
        let scroll = ScrollHandle::new();
        let feed = cx.update(|_, cx| {
            cx.new(|_| Feed {
                scroll: scroll.clone(),
                count: 20,
                appends: appends.clone(),
            })
        });
        for (count, offset, calls) in [
            (20, 0., 0),
            (20, 500., 0),
            (20, 550., 1),
            (40, 550., 1),
            (40, 1650., 1),
            (40, 1700., 2),
        ] {
            cx.update(|_, cx| {
                feed.update(cx, |view, cx| {
                    view.count = count;
                    scroll.set_offset(point(px(0.), px(-offset)));
                    cx.notify();
                })
            });
            cx.draw(point(px(0.), px(0.)), size(px(400.), px(400.)), |_, _| {
                feed.clone().into_any_element()
            });
            assert_eq!(appends.get(), calls, "count={count} offset={offset}");
        }
    }

    #[test]
    fn media_grids_and_compact_lists_follow_available_width_and_scale() {
        let mut settings = Settings::default();
        assert!(MediaLayout::default() == MediaLayout::Grid);
        for scale in [100, 125, 150] {
            settings.scale = scale;
            let layout =
                |layout: MediaLayout, width| layout.row_grid(width * settings.scale(), &settings).0;
            assert_eq!(layout(MediaLayout::Grid, 500.).columns, 2);
            assert_eq!(layout(MediaLayout::Grid, 1050.).columns, 4);
            assert_eq!(layout(MediaLayout::Grid, 1600.).columns, 5);
            assert_eq!(layout(MediaLayout::List, 1100.).columns, 1);
            let wide = layout(MediaLayout::List, 1150.);
            assert_eq!(wide.columns, 2);
            assert_eq!(wide.width * 2. + wide.gap, 1150. * settings.scale());
        }
    }

    #[test]
    fn progress_labels_match_across_library_lists() {
        assert_eq!(progress_label(None), None);
        assert_eq!(progress_label(Some(Progress::Elapsed(Duration::ZERO))), None);
        assert_eq!(
            progress_label(Some(Progress::Elapsed(Duration::from_secs(70)))).as_deref(),
            Some("已观看 01:10")
        );
        assert_eq!(progress_label(Some(Progress::Completed)).as_deref(), Some("已看完"));
    }

    #[test]
    fn history_duration_handles_completed_unknown_and_partial_playback() {
        let total = Some(Duration::from_secs(775));
        assert_eq!(
            history_duration(total, Some(Progress::Elapsed(Duration::from_secs(61)))).as_deref(),
            Some("01:01/12:55")
        );
        assert_eq!(
            history_duration(total, Some(Progress::Completed)).as_deref(),
            Some("12:55/12:55")
        );
        assert_eq!(history_duration(Some(Duration::ZERO), Some(Progress::Completed)), None);
        assert_eq!(history_duration(None, None), None);
    }

    #[test]
    fn virtual_list_prefetches_at_half_a_viewport() {
        struct Feed(f32, Rc<Cell<bool>>);

        impl Render for Feed {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let state = ListState::new(3, ListAlignment::Top, px(400.));
                let last_height = self.0;
                let signal = self.1.clone();
                let rows = list(state.clone(), move |index, _, _| {
                    div()
                        .h(px(if index == 2 { last_height } else { 200. }))
                        .into_any_element()
                });
                on_virtual_list_near_bottom(
                    div().size_full().child(rows.size_full()),
                    &state,
                    PaginationTrigger::HalfViewportBeforeBottom,
                    move |_| signal.set(true),
                )
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let cx = app.add_empty_window();
        for (last_height, expected) in [(201., false), (200., true), (80., true)] {
            let called = Rc::new(Cell::new(false));
            let feed = cx.update(|_, cx| cx.new(|_| Feed(last_height, called.clone())));
            cx.draw(point(px(0.), px(0.)), size(px(360.), px(400.)), |_, _| {
                feed.clone().into_any_element()
            });
            assert_eq!(called.get(), expected, "last_height={last_height}");
        }
    }
}
