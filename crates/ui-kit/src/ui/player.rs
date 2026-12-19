pub mod compose;
pub mod danmaku;
pub mod frame;
mod fullscreen;
mod spectrum;
pub use spectrum::spectrum;
pub mod input;
pub mod menu;
pub mod overlay;
mod panel;
pub mod pip;
pub mod shell;
pub mod subtitles;
pub mod shutdown;
pub mod statistics;
pub mod volume;

use std::{
    f32::consts::TAU,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, Context, Div, ElementId, PathBuilder, Pixels, SharedString, Stateful, Task, Window,
    assets::IconName,
    base::motion::{Presence, PresenceSample, Transition},
    black, canvas,
    component::{
        ActiveTheme, Icon, Selectable, Sizable, Size,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        kbd::Kbd,
    },
    div, point,
    prelude::*,
    px, rgb, rgba, white,
};
use media_core::playback::Phase;
use ui_core::{services::CurrentSettings, shortcuts::Shortcut};

use super::{Palette, theme::player as color};

pub use panel::CachedPanel;
pub use fullscreen::{FULLSCREEN_HEADER_HEIGHT, FullscreenHeader};

pub struct MiniPlayerContent {
    pub stage: Div,
    pub notice: Option<&'static str>,
    pub playback: Option<MiniPlayerToggle>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AudioTimeline {
    pub elapsed: u64,
    pub total: u64,
    pub buffered: Option<u64>,
    pub step: i32,
    pub seekable: bool,
}

#[derive(PartialEq, Eq)]
pub struct BackgroundAudio {
    pub episode_label: Option<&'static str>,
    pub rate: Option<u16>,
    pub volume: u16,
    pub timeline: Option<AudioTimeline>,
    pub episodes: Option<app_core::system_media::EpisodeNeighbors>,
    pub restore: bool,
    pub title: String,
    pub subtitle: Option<String>,
    pub status: &'static str,
    pub toggle: Option<MiniPlayerToggle>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MiniPlayerToggle {
    Pause,
    Resume,
}

pub const ASPECT_RATIO: f32 = 16. / 9.;

pub const CONTROL_SIZE: f32 = 32.;
pub const VOD_STRIP: f32 = vod::TIMELINE_HEIGHT + vod::CONTROL_SIZE + 6.;
pub const EXIT_FULLSCREEN_TOOLTIP: &str = "退出全屏  [Esc]";
const FRAME_RADIUS: f32 = 6.;

pub mod vod {
    use gpui_kit::{
        AnyElement, App, Context, ElementId, SharedString, StyleRefinement, Window,
        component::button::Button, div, prelude::*, px,
    };

    use super::{control, control_glyph};

    pub const CONTROL_SIZE: f32 = 28.;
    pub const WAVE_TOP: f32 = 2.;
    pub const WAVE_HEIGHT: f32 = 18.;
    pub const WAVE_BOTTOM: f32 = WAVE_TOP + WAVE_HEIGHT;
    pub const WATCHED_HEIGHT: f32 = 3.;
    pub const WATCHED_TOP: f32 = WAVE_BOTTOM - WATCHED_HEIGHT;
    pub const RAIL_TOP: f32 = WAVE_BOTTOM + 2.;
    pub const RAIL_HEIGHT: f32 = 4.;
    pub const BUFFER_OPACITY: f32 = 0.25;
    pub const TIMELINE_HEIGHT: f32 = RAIL_TOP + RAIL_HEIGHT + 8.;

    pub fn cached_control<T: 'static, E: IntoElement>(
        id: &'static str,
        window: &mut Window,
        cx: &mut Context<T>,
        build: impl FnOnce(&T, &Context<T>) -> E + 'static,
    ) -> AnyElement {
        let owner = cx.weak_entity();
        window.cached_element(
            id,
            StyleRefinement::default().size(px(CONTROL_SIZE)).flex_none(),
            cx,
            move |_, cx| {
                owner
                    .update(cx, |view, cx| build(view, cx).into_any_element())
                    .unwrap_or_else(|_| div().into_any_element())
            },
        )
    }

    pub fn text_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
        control(id, CONTROL_SIZE, cx).label(label)
    }

    pub fn icon_control(
        id: impl Into<ElementId>,
        icon: &'static str,
        label: impl Into<SharedString>,
        cx: &App,
    ) -> Button {
        hinted_icon_control(id, icon, label, None, cx)
    }

    pub fn hinted_icon_control(
        id: impl Into<ElementId>,
        icon: &'static str,
        label: impl Into<SharedString>,
        hint: Option<SharedString>,
        cx: &App,
    ) -> Button {
        control(id, CONTROL_SIZE, cx)
            .w(px(CONTROL_SIZE))
            .px_0()
            .map(|button| match hint {
                Some(key) => button.child(crate::ui::keycaps::hint_cap(key, 1., cx)),
                None => button.child(control_glyph(icon)),
            })
            .accessibility_label(label)
    }
}

const DANMAKU_RADIUS: Pixels = px(6.);

pub fn danmaku_toolbar(
    toggle: impl IntoElement,
    settings: impl IntoElement,
    editor: Option<compose::ToolbarEditor>,
) -> Div {
    div()
        .flex()
        .items_center()
        .h(px(vod::CONTROL_SIZE))
        .flex_none()
        .min_w_0()
        .rounded(DANMAKU_RADIUS)
        .bg(white().opacity(0.05))
        .child(toggle)
        .child(settings)
        .when_some(editor, |toolbar, editor| {
            let toolbar =
                toolbar.child(div().w(px(1.)).h(px(14.)).flex_none().bg(white().opacity(0.08)));
            match editor {
                compose::ToolbarEditor::Inline(input) => toolbar.flex_1().max_w(px(440.)).child(input),
                compose::ToolbarEditor::Trigger(trigger) => toolbar.child(trigger),
            }
        })
}

pub fn danmaku_toggle(button: Button, enabled: bool, palette: Palette, cx: &App) -> Div {
    const TOGGLE_FILL_INSET: Pixels = px(2.);
    let ink = rgb(color::INK);
    let accent = rgb(palette.accent);
    let toggle_style = if enabled {
        ButtonCustomVariant::new(cx).foreground(accent.into())
    } else {
        ButtonCustomVariant::new(cx)
            .foreground(ink.opacity(0.52).into())
            .hover(ink.opacity(0.08).into())
            .active(ink.opacity(0.12).into())
    };
    div()
        .relative()
        .flex_none()
        .when(enabled, |slot| {
            slot.child(
                div()
                    .absolute()
                    .inset(TOGGLE_FILL_INSET)
                    .rounded(DANMAKU_RADIUS - TOGGLE_FILL_INSET)
                    .bg(accent.opacity(0.14)),
            )
        })
        .child(
            button
                .rounded(DANMAKU_RADIUS)
                .custom(toggle_style)
                .selected(enabled)
                .toggled(enabled),
        )
}

pub fn danmaku_setting(label: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().w(px(74.)).flex_none().child(label))
}

pub fn danmaku_presets(palette: Palette) -> Div {
    div()
        .flex()
        .flex_1()
        .min_w_0()
        .gap(px(2.))
        .p(px(2.))
        .rounded_md()
        .bg(palette.surface_fill())
}

pub fn danmaku_preset(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    palette: Palette,
) -> Button {
    super::chip(id, label, selected, palette)
        .flex_1()
        .min_w_0()
        .px_0()
        .h(px(24.))
        .toggled(selected)
}

pub fn title(text: impl Into<SharedString>, palette: Palette) -> Div {
    div()
        .min_w_0()
        .text_size(px(20.))
        .line_height(px(30.))
        .font_weight(palette.title_weight())
        .child(text.into())
}

pub fn frame(palette: Palette) -> Div {
    div()
        .relative()
        .w_full()
        .rounded(px(FRAME_RADIUS))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(palette.ink).opacity(0.08))
        .bg(rgb(palette.background))
}

pub fn stage(height: f32, embedded: bool) -> Div {
    div()
        .relative()
        .w_full()
        .h(px(height))
        .flex_none()
        .overflow_hidden()
        .bg(rgb(color::CANVAS))
        .when(embedded, |stage| stage.rounded_t(px(FRAME_RADIUS - 1.)))
}

pub fn poster(cover: impl IntoElement) -> Div {
    div()
        .absolute()
        .inset_0()
        .child(cover)
        .child(div().absolute().inset_0().bg(rgb(color::CANVAS).opacity(0.36)))
}

pub fn sidebar_tabs(palette: Palette) -> Div {
    div()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .min_h_8()
        .gap_1()
        .pb_1()
        .border_b_1()
        .border_color(palette.panel_border())
}

pub const SIDEBAR_ROW_HEIGHT: f32 = 32.;
pub const SIDEBAR_COLUMN_GAP: Pixels = px(10.);
const SIDEBAR_TOOL_SIZE: Pixels = px(28.);

pub fn sidebar_toolbar(summary: impl IntoElement, actions: Div, palette: Palette) -> Div {
    div()
        .h(SIDEBAR_TOOL_SIZE)
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .pl_2()
        .text_xs()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(rgb(palette.muted))
                .child(summary),
        )
        .child(actions.flex_none().flex().items_center().gap(px(2.)))
}

pub fn sidebar_tool_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
) -> Button {
    sidebar_tool_control(id, control_glyph(icon).size(px(14.)), label)
}

pub fn sidebar_tool_control(
    id: impl Into<ElementId>,
    icon: impl IntoElement,
    label: impl Into<SharedString>,
) -> Button {
    let label = label.into();
    Button::new(id)
        .ghost()
        .size(SIDEBAR_TOOL_SIZE)
        .px_0()
        .rounded(px(4.))
        .flex_none()
        .child(icon)
        .accessibility_label(label.clone())
        .tooltip(label)
}

pub fn control_row() -> Div {
    div().flex_1().min_h_0().flex().items_center().justify_between().gap_2()
}

pub fn control_group() -> Div {
    div().flex_none().flex().items_center().gap_1()
}

pub fn menu_row(button: Button, icon: &'static str) -> Button {
    button
        .ghost()
        .small()
        .w_full()
        .justify_start()
        .icon(Icon::empty().path(format!("iconoir/{icon}.svg")).size(px(16.)))
        .child(div().flex_1())
}

pub fn menu_shortcut(shortcut: Shortcut, cx: &App) -> Option<Kbd> {
    cx.global::<CurrentSettings>()
        .0
        .shortcuts
        .label(shortcut, cx.platform_info().os)
        .map(Kbd::label)
}

pub fn menu_choice(id: impl Into<ElementId>, selected: bool, palette: Palette, content: Div) -> Button {
    let accent = rgb(palette.accent);
    Button::new(id)
        .ghost()
        .small()
        .w_full()
        .px_1()
        .justify_start()
        .toggled(selected)
        .selected(selected)
        .when(selected, |row| row.bg(accent.opacity(0.09)).text_color(rgb(palette.ink)))
        .child(content.flex_1().min_w_0())
        .child(
            div()
                .flex_none()
                .w(px(14.))
                .children(selected.then(|| Icon::new(IconName::Check).size(px(14.)).text_color(accent))),
        )
}

pub fn popover_scroll(id: &'static str, width: f32, height: f32) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(width))
        .max_w_full()
        .max_h(px(height))
        .overflow_y_scroll()
        .on_scroll(|_, _, cx| cx.stop_propagation())
}

pub fn text_button(id: impl Into<ElementId>, label: impl Into<SharedString>, cx: &App) -> Button {
    control(id, CONTROL_SIZE, cx).label(label)
}

pub fn icon_button(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
    cx: &App,
) -> Button {
    let label = label.into();
    icon_control(id, icon, label.clone(), cx).tooltip(label)
}

pub fn icon_control(
    id: impl Into<ElementId>,
    icon: &'static str,
    label: impl Into<SharedString>,
    cx: &App,
) -> Button {
    control(id, CONTROL_SIZE, cx)
        .w(px(CONTROL_SIZE))
        .px_0()
        .icon(control_glyph(icon))
        .accessibility_label(label)
}

fn control_glyph(icon: &'static str) -> Icon {
    Icon::empty().path(format!("iconoir/{icon}.svg")).size(px(16.))
}

fn control(id: impl Into<ElementId>, size: f32, cx: &App) -> Button {
    Button::new(id)
        .custom(
            ButtonCustomVariant::new(cx)
                .foreground(rgb(color::INK).into())
                .hover(rgb(color::HOVER).into())
                .active(rgb(color::PRESSED).into()),
        )
        .with_size(Size::Size(px(size)))
        .h(px(size))
        .flex_none()
        .text_size(px(13.))
        .line_height(px(18.))
}

pub fn strip(height: f32, fullscreen: bool) -> Div {
    div()
        .w_full()
        .h(px(height))
        .flex_none()
        .flex()
        .flex_col()
        .text_color(rgb(color::INK))
        .when(fullscreen, |strip| strip.bg(rgba(color::OVERLAY)))
        .when(!fullscreen, |strip| {
            strip
                .bg(rgb(color::STRIP))
                .rounded_b(px(FRAME_RADIUS - 1.))
                .border_t_1()
                .border_color(rgb(color::BORDER))
        })
}

pub fn presence(
    id: impl Into<ElementId>,
    visible: bool,
    immediate: bool,
    window: &mut Window,
    cx: &mut App,
) -> PresenceSample {
    let tokens = cx.theme().motion_tokens();
    let duration = if immediate {
        tokens.duration_instant
    } else if visible {
        tokens.duration_hover
    } else {
        tokens.duration_fast
    };
    Presence::new(id.into(), visible)
        .transition(Transition::new(duration))
        .sample(window, cx)
}

pub fn danmaku_hint(enabled: bool) -> &'static str {
    if enabled {
        "弹幕已开启"
    } else {
        "弹幕已关闭"
    }
}

#[derive(Default)]
pub struct Hint {
    message: Option<String>,
    visible: bool,
    timer: Option<Task<()>>,
}

impl Hint {
    pub fn clear(&mut self) {
        self.timer.take();
        self.message = None;
        self.visible = false;
    }

    pub fn show<T: 'static>(
        get: fn(&mut T) -> &mut Hint,
        text: impl Into<String>,
        window: &Window,
        cx: &mut Context<T>,
    ) -> Self {
        Self {
            message: Some(text.into()),
            visible: true,
            timer: Some(cx.spawn_in(window, async move |view, cx| {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let _ = view.update_in(cx, |view, _, cx| {
                    let hint = get(view);
                    hint.visible = false;
                    cx.notify();
                });
            })),
        }
    }

    pub fn render(&self, window: &mut Window, cx: &mut App) -> Option<Div> {
        let opacity = presence("player-hint-fade", self.visible, false, window, cx);
        if !opacity.should_render() {
            return None;
        }
        let message = self.message.as_ref()?;
        Some(
            div()
                .absolute()
                .top(px(24.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .opacity(opacity.progress)
                .child(
                    div()
                        .rounded(px(6.))
                        .bg(rgba(color::OVERLAY))
                        .text_color(rgb(color::INK))
                        .text_size(px(14.))
                        .line_height(px(22.))
                        .px(px(12.))
                        .py(px(8.))
                        .child(message.clone()),
                ),
        )
    }
}

const WAIT_DELAY: Duration = Duration::from_millis(200);
const WAIT_SPINNER_PERIOD: Duration = Duration::from_millis(900);

#[derive(IntoElement)]
pub struct Waiting(Option<SharedString>);

impl Waiting {
    pub fn loading() -> Self {
        Self::from_label(Some("加载中"))
    }

    pub fn from_label(label: Option<&'static str>) -> Self {
        Self(label.map(SharedString::from))
    }

    pub fn video(
        phase: &Phase,
        waiting_for_first_paint: bool,
        quality_switch: Option<&SharedString>,
    ) -> Self {
        match phase {
            Phase::Ended | Phase::Failed(_) => Self(None),
            _ if waiting_for_first_paint => match quality_switch {
                Some(quality) => Self(Some(format!("切换 {quality}").into())),
                None => Self::loading(),
            },
            Phase::Buffering => Self::from_label(Some("缓冲中")),
            _ => Self(None),
        }
    }
}

impl gpui_kit::RenderOnce for Waiting {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        struct Wait {
            since: Instant,
            _wakes: Task<()>,
        }

        let now = cx.background_executor().now();
        let visible = self.0.and_then(|label| {
            let state = window.use_keyed_state("player-wait", cx, |_, cx| Wait {
                since: now,
                _wakes: cx.spawn(async move |state, cx| {
                    cx.background_executor().timer(WAIT_DELAY).await;
                    let _ = state.update(cx, |_, cx| cx.notify());
                }),
            });
            let elapsed = now.saturating_duration_since(state.read(cx).since);
            (elapsed >= WAIT_DELAY).then_some((label, elapsed))
        });
        let duration = if visible.is_some() {
            Duration::ZERO
        } else {
            super::motion::MENU
        };
        let scrim = Presence::new("player-wait-scrim", visible.is_some())
            .transition(Transition::new(duration))
            .sample(window, cx);
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .when(scrim.should_render(), |waiting| {
                waiting.bg(black().opacity(0.25 * scrim.progress))
            })
            .children(visible.map(|(label, elapsed)| {
                let angle = if !window.is_window_active() || !window.is_visible() || cx.reduce_motion() {
                    -TAU / 4.
                } else {
                    window.request_animation_frame();
                    TAU * (elapsed.as_secs_f32() / WAIT_SPINNER_PERIOD.as_secs_f32()).fract() - TAU / 4.
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(white().opacity(0.12))
                    .bg(rgba(color::OVERLAY))
                    .text_color(white())
                    .child(
                        canvas(
                            |_, _, _| (),
                            move |bounds, _, window, _| {
                                let center = bounds.center();
                                let radius = px(5.75);
                                let at = |angle: f32| {
                                    center + point(radius * angle.cos(), radius * angle.sin())
                                };
                                let mut arc = PathBuilder::stroke(px(1.5));
                                arc.move_to(at(angle));
                                arc.arc_to(
                                    point(radius, radius),
                                    px(0.),
                                    true,
                                    true,
                                    at(angle + 0.75 * TAU),
                                );
                                if let Ok(arc) = arc.build() {
                                    window.paint_path(arc, white());
                                }
                            },
                        )
                        .size(px(14.))
                        .flex_none(),
                    )
                    .child(label)
            }))
    }
}

pub fn current_rate_label(rate: u16) -> String {
    if rate == media_core::playback::NORMAL_RATE {
        "1.0×".into()
    } else {
        rate_label(rate)
    }
}

pub fn rate_label(rate: u16) -> String {
    let rate = format!("{:.2}", f64::from(rate) / 100.);
    format!("{}×", rate.trim_end_matches('0').trim_end_matches('.'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_speed_preserves_normal_and_fractional_labels() {
        assert_eq!(current_rate_label(100), "1.0×");
        assert_eq!(current_rate_label(125), "1.25×");
        assert_eq!(current_rate_label(150), "1.5×");
    }

    #[test]
    fn start_and_rebuffering_use_distinct_labels() {
        assert_eq!(Waiting::video(&Phase::Buffering, true, None).0.as_deref(), Some("加载中"));
        assert_eq!(Waiting::video(&Phase::Buffering, false, None).0.as_deref(), Some("缓冲中"));
        assert!(Waiting::video(&Phase::Playing, false, None).0.is_none());
    }

    #[test]
    fn a_quality_switch_uses_its_target_until_the_first_frame() {
        let target = SharedString::from("4K");
        assert_eq!(
            Waiting::video(&Phase::Buffering, true, Some(&target)).0.as_deref(),
            Some("切换 4K")
        );
        assert_eq!(
            Waiting::video(&Phase::Buffering, false, Some(&target)).0.as_deref(),
            Some("缓冲中")
        );
        assert!(Waiting::video(&Phase::Ended, true, Some(&target)).0.is_none());
    }
}
