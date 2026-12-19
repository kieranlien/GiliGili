use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use super::*;
use crate::{
    detail::DetailView,
    live_view::{LiveView, RoomStatus},
};
use gpui_kit::{
    ClipboardItem, Entity, RenderOnce, SharedString, Stateful,
    base::motion::{Presence, Transition},
    component::{menu::ContextMenuExt, tooltip::Tooltip},
};

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum TheaterView {
    Detail(Entity<DetailView>),
    Live(Entity<LiveView>),
}

impl TheaterView {
    fn is_theater(&self, window: &Window, cx: &App) -> bool {
        match self {
            Self::Detail(view) => view.read(cx).is_theater(window),
            Self::Live(view) => view.read(cx).is_theater(window),
        }
    }

    fn pinned(&self, cx: &App) -> bool {
        match self {
            Self::Detail(view) => view.read(cx).player_pinned(),
            Self::Live(view) => view.read(cx).player_pinned(),
        }
    }

    fn toggle_pin(&self, window: &Window, cx: &mut App) {
        match self {
            Self::Detail(view) => view.update(cx, |view, cx| view.toggle_player_pin(window, cx)),
            Self::Live(view) => view.update(cx, |view, cx| view.toggle_player_pin(window, cx)),
        }
    }
}

impl MainView {
    pub(crate) fn set_theater_view(
        &mut self,
        next: Option<TheaterView>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(view) = departing_view(&mut self.theater_view, next)
            && view.pinned(cx)
        {
            view.toggle_pin(window, cx);
        }
    }
}

fn departing_view<T: PartialEq>(current: &mut Option<T>, next: Option<T>) -> Option<T> {
    if *current == next {
        None
    } else {
        std::mem::replace(current, next)
    }
}

pub(super) fn pin_button(
    view: &TheaterView,
    hint: Option<SharedString>,
    palette: Palette,
    cx: &Context<MainView>,
) -> ToolbarButton {
    let pinned = view.pinned(cx);
    ToolbarButton::icon(
        ui::toolbar::hinted_icon_button(
            "theater-pin",
            IconName::Pin,
            if pinned { "取消置顶" } else { "置顶窗口" },
            hint,
            cx,
        )
        .custom(ui::browse::ghost_colors(
            if pinned { palette.accent } else { palette.muted },
            palette,
            cx,
        ))
        .when(pinned, |button| button.bg(rgb(palette.accent).opacity(0.14)))
        .toggled(pinned)
        .disabled(ui_core::window::is_wayland(cx))
        .on_click(cx.listener(|view, _, window, cx| {
            if let Some(theater) = &view.theater_view
                && theater.is_theater(window, cx)
            {
                theater.toggle_pin(window, cx);
                cx.notify();
            }
        })),
    )
}

pub(super) fn live_chat_button(
    live: &Entity<LiveView>,
    hint: Option<SharedString>,
    palette: Palette,
    window: &Window,
    cx: &Context<MainView>,
) -> ToolbarButton {
    let state = live.read(cx).expanded_chat_state(window);
    let open = state.unwrap_or(false);
    let label = if open {
        "收起直播聊天"
    } else {
        "显示直播聊天"
    };
    let entity = live.downgrade();
    ToolbarButton::icon(
        ui::toolbar::hinted_icon_button(
            "theater-live-chat",
            IconName::MessagesSquare,
            label,
            hint.filter(|_| state.is_some()),
            cx,
        )
        .custom(ui::browse::ghost_colors(
            if open { palette.accent } else { palette.muted },
            palette,
            cx,
        ))
        .when(open, |button| button.bg(rgb(palette.accent).opacity(0.14)))
        .aria_expanded(open)
        .disabled(state.is_none())
        .on_click(move |_, window, cx| {
            let _ = entity.update(cx, |view, cx| view.toggle_expanded_chat(window, cx));
        }),
    )
}

const LIVE_TITLE_MIN_WIDTH: f32 = 96.;
const STATUS_GAP: f32 = 6.;

pub(super) fn live_title_fits(width: f32, scale: f32) -> bool {
    width >= LIVE_TITLE_MIN_WIDTH * scale + status_reserve(scale)
}

fn status_reserve(scale: f32) -> f32 {
    RoomStatus::badge_width(scale) + STATUS_GAP * scale
}

pub(super) fn title_span(center: f32, left: f32, right: f32) -> Option<(f32, f32)> {
    let half = (center - left).min(right - center);
    (half > 0.).then_some((center - half, 2. * half))
}

fn title_is_truncated(shaped_width: Pixels, available_width: Pixels) -> bool {
    shaped_width > available_width
}

fn single_line(title: &SharedString) -> SharedString {
    if title.contains(['\n', '\r', '\u{2028}', '\u{2029}']) {
        title.split_whitespace().collect::<Vec<_>>().join(" ").into()
    } else {
        title.clone()
    }
}

const COPY_SIZE: f32 = 24.;
const COPY_TITLE: &str = "复制标题";

fn copy_size(available: f32, scale: f32) -> f32 {
    let size = COPY_SIZE * scale;
    if available >= 4. * size { size } else { 0. }
}

#[derive(IntoElement)]
struct TitleText {
    label: Stateful<Div>,
    full: SharedString,
    size: f32,
    palette: Palette,
}

impl RenderOnce for TitleText {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { label, full, size, palette } = self;
        let row = div()
            .id("playback-title-row")
            .flex()
            .items_center()
            .min_w_0()
            .child(label);
        if full.trim().is_empty() {
            return row.into_any_element();
        }
        row.when(size > 0., |row| {
            let hovered = window.use_keyed_state("title-hover", cx, |_, _| false);
            let focus = window.use_keyed_state("title-copy-focus", cx, |_, cx| cx.focus_handle());
            let feedback = ui::feedback::Feedback::for_control(full.clone(), window, cx);
            let copied = feedback.read(cx).active();
            let visible = *hovered.read(cx)
                || copied
                || (window.last_input_was_keyboard() && focus.read(cx).is_focused(window));
            let opacity = Presence::new("title-copy-fade", visible)
                .transition(Transition::new(ui::motion::HOVER))
                .sample(window, cx)
                .progress;
            let text = full.clone();
            let icon = if copied { IconName::Check } else { IconName::Copy };
            let colors = ui::browse::ghost_colors(palette.muted, palette, cx);
            let button = ui::toolbar::icon_button("copy-playback-title", icon, COPY_TITLE, size)
                .track_focus(focus.read(cx))
                .custom(if copied {
                    let green = rgb(palette.success.ink).into();
                    colors.foreground(green).hover_foreground(green)
                } else {
                    colors
                })
                .on_click(move |_, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
                    feedback.update(cx, |state, cx| state.show(cx));
                });
            row.on_hover(move |inside, _, cx| {
                hovered.update(cx, |value, cx| {
                    *value = *inside;
                    cx.notify();
                });
            })
            .child(div().flex_none().opacity(opacity).child(button))
        })
        .context_menu(move |menu, _, _| {
            menu.item(ui::feedback::copy_text_item(COPY_TITLE, full.to_string()))
        })
        .into_any_element()
    }
}

pub(super) fn title(
    title: (String, Option<RoomStatus>),
    (start, width): (f32, f32),
    scale: f32,
    palette: Palette,
    windows_controls: bool,
    font_family: SharedString,
    window: &Window,
) -> Div {
    let (title, status) = title;
    let full: SharedString = title.into();
    let label = single_line(&full);
    let available = width - status.map_or(0., |_| status_reserve(scale));
    let size = copy_size(available, scale);
    let title_width = px(available - 2. * size);
    let width = px(width);
    let font_size = px(14. * scale);
    let font_weight = FontWeight::MEDIUM;
    let mut style = window.text_style();
    style.font_family = font_family.clone();
    style.font_weight = font_weight;
    let truncated = window
        .text_system()
        .shape_text(label.clone(), font_size, &[style.to_run(label.len())], None, None)
        .is_ok_and(|lines| {
            lines
                .iter()
                .any(|line| title_is_truncated(line.size(font_size).width, title_width))
        });
    div()
        .absolute()
        .top_0()
        .left(px(start))
        .w(width)
        .pl(px(size))
        .h_full()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(STATUS_GAP * scale))
        .children(status.map(|status| status.badge(palette, scale)))
        .child(TitleText {
            full: full.clone(),
            size,
            palette,
            label: div()
                .id("playback-title")
                .role(gpui_kit::Role::Label)
                .aria_value(full.clone())
                .min_w_0()
                .max_w(title_width)
                .truncate()
                .text_size(font_size)
                .font_family(font_family)
                .font_weight(font_weight)
                .text_color(rgb(palette.ink))
                .when(windows_controls, |label| label.occlude())
                .child(label)
                .when(truncated, |label| {
                    label.managed_tooltip(move |window, cx| {
                        Tooltip::new(full.clone())
                            .max_w((window.viewport_size().width - px(32.)).min(px(520.)))
                            .build(window, cx)
                    })
                }),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_title_preserves_tooltip_text_and_flattens_only_the_label() {
        let long = "很长的电影名称".repeat(50);
        let full: SharedString = format!("{long}\r\n第二章\u{2028}片尾").into();
        assert_eq!(single_line(&full).as_ref(), format!("{long} 第二章 片尾"));
        assert!(full.ends_with("\r\n第二章\u{2028}片尾"));
        assert_eq!(single_line(&long.clone().into()).as_ref(), long);
    }

    #[test]
    fn leaving_theater_or_switching_videos_releases_only_the_previous_owner() {
        let mut owner = None;
        assert_eq!(departing_view(&mut owner, Some(1)), None);
        assert_eq!(departing_view(&mut owner, Some(1)), None);
        assert_eq!(departing_view(&mut owner, Some(2)), Some(1));
        assert_eq!(owner, Some(2));
        assert_eq!(departing_view(&mut owner, None), Some(2));
        assert_eq!(departing_view(&mut owner, None), None);
        assert_eq!(owner, None);
    }

    #[test]
    fn toolbar_title_is_centered_with_or_without_window_controls() {
        for (viewport, start, end) in
            [(800., 0., 0.), (800., 80., 0.), (800., 12., 102.), (365., 80., 0.)]
        {
            let center = viewport / 2. - start;
            let (x, w) = title_span(center, 80., viewport - start - end - 80.).unwrap();
            assert_eq!(start + x + w / 2., viewport / 2.);
            assert!(w > 0. && x >= 80. && start + x + w <= viewport - end - 80.);
        }
    }

    #[test]
    fn title_stays_in_the_page_without_room_to_draw() {
        assert_eq!(title_span(100., 50., 100.), None);
        assert_eq!(title_span(30., 35., 45.), None);
        assert!(title_span(100., 50., 150.).is_some());
    }

    #[test]
    fn live_title_reserves_room_for_both_status_and_title_at_each_scale() {
        for scale in [0.8, 1., 1.5] {
            let minimum = LIVE_TITLE_MIN_WIDTH * scale + status_reserve(scale);
            assert!(!live_title_fits(minimum - 1., scale));
            assert!(live_title_fits(minimum, scale));
        }
    }

    #[test]
    fn narrow_titles_keep_room_for_text_before_showing_copy() {
        for scale in [0.8, 1., 1.5] {
            let button = COPY_SIZE * scale;
            let width = 4. * button;
            assert_eq!(copy_size(width - 1., scale), 0.);
            assert_eq!(width - 2. * copy_size(width, scale), 2. * button);
        }
    }

    #[test]
    fn title_tooltip_is_only_needed_when_the_shaped_label_exceeds_the_span() {
        assert!(!title_is_truncated(px(99.), px(100.)));
        assert!(!title_is_truncated(px(100.), px(100.)));
        assert!(title_is_truncated(px(100.5), px(100.)));
    }
}
