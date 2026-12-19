use gpui_kit::{
    App, Context, Div, ElementId, Entity, Focusable, IntoElement, SharedString, Subscription, Window,
    assets::IconName,
    base::input::{InputEvent, InputState},
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        input::Input,
        switch::Switch,
    },
    div,
    prelude::*,
    rems, rgb, transparent_black,
};

use crate::{
    SettingsView,
    preferences::Settings,
    ui::{
        self, Palette,
        settings::{
            CONTROL_HEIGHT, CONTROL_RADIUS, SettingRow, RowLayout, action_flow, control_border, hint,
            inset_input, settings_switch,
        },
    },
};

pub(super) use ui_kit::ui::settings::{SELECT_WIDTH, choice, segmented_control};

impl SettingsView {
    pub(super) fn toolbar_height_control(&self, palette: Palette, cx: &Context<Self>) -> Div {
        use gpui_kit::component::slider::Slider;
        use platform::desktop::WindowPrefs;
        let height = self.toolbar_height.read(cx).value().end().round() as u8;
        div()
            .flex()
            .items_center()
            .gap_2()
            .w(rems(21.))
            .max_w_full()
            .child(
                div().flex_1().min_w_0().px_1().child(
                    Slider::new(&self.toolbar_height)
                        .accessibility_label("顶部栏高度")
                        .bg(rgb(palette.primary_fill())),
                ),
            )
            .child(div().w(rems(3.)).text_sm().text_right().child(format!("{height} px")))
            .child(
                Button::new("reset-toolbar-height")
                    .small()
                    .ghost()
                    .icon(IconName::RefreshCw)
                    .tooltip("恢复默认高度")
                    .accessibility_label("恢复默认高度")
                    .disabled(height == WindowPrefs::DEFAULT_TOOLBAR_HEIGHT)
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.set_toolbar_height(WindowPrefs::DEFAULT_TOOLBAR_HEIGHT, window, cx)
                    })),
            )
    }
}

pub(super) fn divided_rows(rows: impl IntoIterator<Item = impl IntoElement>, cx: &App) -> Div {
    div()
        .min_w_0()
        .children(rows.into_iter().enumerate().map(|(index, row)| {
            div()
                .min_w_0()
                .when(index > 0, |item| item.border_t_1().border_color(control_border(cx)))
                .child(row)
        }))
}

pub(super) fn nested_rows(rows: impl IntoIterator<Item = SettingRow>, cx: &App) -> Div {
    divided_rows(rows.into_iter().map(|row| row.render(cx)), cx)
        .ml(rems(ui::settings::SECTION_PADDING / 14.))
        .border_l_1()
        .border_color(control_border(cx))
}

pub(super) fn disclosure_button(
    id: &'static str,
    label: impl Into<SharedString>,
    expanded: bool,
) -> Button {
    Button::new(id)
        .small()
        .ghost()
        .label(label)
        .aria_expanded(expanded)
        .icon(ui::settings::disclosure_icon(expanded))
}

pub(super) fn toggle_group() -> Div {
    action_flow().min_w_0().max_w_full().justify_end().gap_1()
}

pub(super) fn toggle_chip(
    id: impl Into<ElementId>,
    label: &'static str,
    accessible_label: impl Into<SharedString>,
    selected: bool,
    palette: Palette,
) -> Button {
    ui::chip(id, label, selected, palette)
        .secondary()
        .outline()
        .rounded(gpui_kit::px(ui::settings::CONTROL_RADIUS_PX))
        .h(CONTROL_HEIGHT)
        .flex_none()
        .accessibility_label(accessible_label)
        .toggled(selected)
        .when(selected, |button| {
            button
                .icon(IconName::Check)
                .bg(palette.soft_fill(0.14))
                .text_color(rgb(palette.panel_selection()))
                .border_color(transparent_black())
        })
}

pub(super) fn removable_chip(id: impl Into<ElementId>, label: &str, accessible_label: String) -> Button {
    Button::new(id)
        .secondary()
        .outline()
        .rounded_full()
        .small()
        .max_w_full()
        .child(div().min_w_0().truncate().child(label.to_owned()))
        .child(gpui_kit::component::Icon::new(IconName::X).size(rems(12. / 14.)))
        .accessibility_label(accessible_label)
}

pub(super) fn numeric_input(state: &Entity<InputState>, unit: &'static str, cx: &App) -> Input {
    inset_input(state, cx).suffix(hint(unit, cx).pr_2())
}

fn stepper_frame(
    id: &'static str,
    width: gpui_kit::Rems,
    minus: Button,
    value: impl IntoElement,
    plus: Button,
    cx: &App,
) -> Div {
    div().flex().child(
        div()
            .id(id)
            .w(width)
            .flex()
            .items_center()
            .border_1()
            .border_color(control_border(cx))
            .rounded(CONTROL_RADIUS)
            .bg(ui::settings::input_surface(cx))
            .child(minus)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .border_x_1()
                    .border_color(control_border(cx))
                    .child(value),
            )
            .child(plus),
    )
}

fn step_button(label: &'static str, name: &'static str, icon: IconName) -> Button {
    Button::new(name)
        .ghost()
        .size(rems(2.))
        .flex_none()
        .icon(icon)
        .tooltip(format!("{name}{label}"))
        .accessibility_label(format!("{name}{label}"))
}

fn stepper_input(
    state: &Entity<InputState>,
    unit: &'static str,
    id: &'static str,
    busy: bool,
    cx: &App,
) -> Div {
    let value = state.read(cx).value();
    let focus = state.read(cx).focus_handle(cx);
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap_1()
        .cursor_text()
        .when(!busy, |row| {
            row.on_mouse_down(gpui_kit::MouseButton::Left, move |_, window, cx| focus.focus(window, cx))
        })
        .child(
            div()
                .relative()
                .min_w_0()
                .h(CONTROL_HEIGHT)
                .child(
                    div()
                        .invisible()
                        .text_sm()
                        .whitespace_nowrap()
                        .px(gpui_kit::px(1.))
                        .child(if value.is_empty() { "0".into() } else { value }),
                )
                .child(
                    div().absolute().inset_0().child(
                        inset_input(state, cx)
                            .accessibility_id(id)
                            .px_0()
                            .text_sm()
                            .text_center()
                            .appearance(false)
                            .disabled(busy),
                    ),
                ),
        )
        .child(hint(unit, cx).flex_none().debug_selector(move || format!("{id}-unit")))
}

pub(super) fn editable_stepper(
    label: &'static str,
    state: &Entity<InputState>,
    unit: &'static str,
    id: &'static str,
    bounds: (bool, bool),
    change: impl Fn(&mut SettingsView, bool, &mut Window, &mut Context<SettingsView>) + Copy + 'static,
    cx: &Context<SettingsView>,
) -> Div {
    let busy = ui_core::services::DataWork::busy(cx);
    let adjust = |increase, name, icon, at_limit| {
        step_button(label, name, icon)
            .disabled(busy || at_limit)
            .on_click(cx.listener(move |view, _, window, cx| change(view, increase, window, cx)))
    };
    stepper_frame(
        label,
        rems(10.5),
        adjust(false, "减小", IconName::Minus, bounds.0),
        stepper_input(state, unit, id, busy, cx),
        adjust(true, "增大", IconName::Plus, bounds.1),
        cx,
    )
}

pub(super) fn editor_row(
    label: &'static str,
    help: &'static str,
    control: impl IntoElement,
    error: Option<&str>,
    cx: &App,
) -> Div {
    SettingRow::new(label, control)
        .help(help)
        .layout(RowLayout::Editor)
        .status(error.map(|error| {
            hint(error.to_owned(), cx)
                .text_color(cx.theme().danger)
                .into_any_element()
        }))
        .render(cx)
}

pub(super) fn commit_input(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
    change: impl Fn(&mut SettingsView) + 'static,
    commit: impl Fn(&mut SettingsView, &mut Window, &mut Context<SettingsView>) + 'static,
) -> Subscription {
    cx.subscribe_in(input, window, move |view, _, event, window, cx| match event {
        InputEvent::Change => {
            change(view);
            cx.notify();
        }
        InputEvent::PressEnter { .. } | InputEvent::Blur => commit(view, window, cx),
        _ => {}
    })
}

pub(super) fn segmented<T: Copy + Eq + 'static>(
    id: &'static str,
    options: impl AsRef<[(T, &'static str)]> + 'static,
    current: T,
    change: impl Fn(&mut SettingsView, T, &mut Window, &mut Context<SettingsView>) + 'static,
    cx: &Context<SettingsView>,
) -> Div {
    segmented_control(
        id,
        options.as_ref().iter().map(|(_, label)| *label).collect::<Vec<_>>(),
        options.as_ref().iter().position(|(value, _)| *value == current),
        false,
        cx.listener(move |view, index: &usize, window, cx| {
            let value = options.as_ref()[*index].0;
            if value != current {
                change(view, value, window, cx);
            }
        }),
        cx,
    )
}

impl SettingsView {
    pub(super) fn settings_toggle(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        value: fn(&mut Settings) -> &mut bool,
        cx: &Context<Self>,
    ) -> Switch {
        settings_switch(id, label, enabled, cx).on_change(cx.listener(
            move |view, &checked, window, cx| {
                view.edit_settings(window, cx, |settings| *value(settings) = checked);
            },
        ))
    }

    pub(super) fn stepper(
        id: &'static str,
        label: &'static str,
        value_mut: fn(&mut Settings) -> &mut u16,
        value: u16,
        range: (u16, u16, u16),
        unit: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        step_control(
            id,
            label,
            value,
            range,
            format!("{value}{unit}"),
            move |view, next, window, cx| {
                view.edit_settings(window, cx, |settings| *value_mut(settings) = next);
            },
            cx,
        )
    }
}

pub(super) fn step_control(
    id: &'static str,
    label: &'static str,
    value: u16,
    range: (u16, u16, u16),
    display: String,
    change: impl Fn(&mut SettingsView, u16, &mut Window, &mut Context<SettingsView>) + 'static,
    cx: &Context<SettingsView>,
) -> Div {
    let change = std::rc::Rc::new(change);
    let (minimum, maximum, step) = range;
    let adjust = |increase, name, icon| {
        let next = if increase {
            value.saturating_add(step).min(maximum)
        } else {
            value.saturating_sub(step).max(minimum)
        };
        let change = change.clone();
        step_button(label, name, icon)
            .disabled(next == value)
            .on_click(cx.listener(move |view, _, window, cx| change(view, next, window, cx)))
    };
    stepper_frame(
        id,
        rems(124. / 14.),
        adjust(false, "减小", IconName::Minus),
        div()
            .text_sm()
            .text_center()
            .whitespace_nowrap()
            .line_height(rems(2.))
            .font_family(cx.theme().mono_font_family.clone())
            .child(display),
        adjust(true, "增大", IconName::Plus),
        cx,
    )
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use ui_kit::ui::settings::{Entry, child_rows, detail_entry};
    use gpui_kit::{Modifiers, TestAppContext, TestDispatcher, component::Root, px};

    const ENTRY_WIDTH: f32 = 600.;

    const CASES: [(&str, &str, &str, &str); 3] = [
        ("retry", "retry-unit", "550", "ms"),
        ("zero", "zero-unit", "0", "秒"),
        ("decimal", "decimal-unit", "0.25", "秒"),
    ];

    struct Durations([Entity<InputState>; CASES.len()]);

    impl Render for Durations {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(86.))
                .children(self.0.iter().zip(CASES).map(|(input, (id, _, _, unit))| {
                    stepper_input(input, unit, id, false, cx).debug_selector(move || id.into())
                }))
        }
    }

    #[test]
    fn stepper_centers_value_and_unit_together() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let mut fields = None;
        let (_, cx) = app.add_window_view(|window, cx| {
            let inputs = CASES.map(|(_, _, value, _)| {
                cx.new(|cx| {
                    let mut input = InputState::new(window, cx);
                    input.set_value(value, window, cx);
                    input
                })
            });
            fields = Some(inputs.clone());
            let view = cx.new(|_| Durations(inputs));
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        for (input, (id, unit_id, _, _)) in fields.unwrap().into_iter().zip(CASES) {
            let row = cx.debug_bounds(id).unwrap();
            let unit = cx.debug_bounds(unit_id).unwrap();
            let (number, text) = cx.update(|_, cx| {
                let state = input.read(cx);
                (state.input_bounds(), state.row_bounds(0).unwrap())
            });
            assert!(
                text.top() >= row.top() && text.bottom() <= row.bottom(),
                "{id}: {text:?} {row:?}"
            );
            assert!((text.center().y - unit.center().y).abs() <= px(1.));
            let gap = unit.left() - number.right();
            assert!(gap >= px(0.) && gap <= px(5.), "{gap:?}");
            assert!(((number.left() + unit.right()) / 2. - row.center().x).abs() <= px(1.));
        }
    }

    struct Entries(bool);

    impl Render for Entries {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(ENTRY_WIDTH))
                .child(detail_entry("编码、解码与缓冲", hint("AV1 优先 · 自动硬解", cx), Entry::Page))
                .child(
                    detail_entry("分场景指定账号", hint("展开", cx), Entry::Disclosure(self.0))
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.0 = !view.0;
                            cx.notify();
                        })),
                )
                .when(self.0, |entries| {
                    entries.child(
                        child_rows(cx).child(SettingRow::new("观看记录", hint("主账号", cx)).render(cx)),
                    )
                })
        }
    }

    #[test]
    fn full_row_entries_and_revealed_controls_share_the_same_inset() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let entries = app.update(|cx| cx.new(|_| Entries(false)));
        let (_, cx) = app.add_window_view(|window, cx| Root::new(entries, window, cx));
        cx.run_until_parked();
        let engine = cx.debug_bounds("编码、解码与缓冲").unwrap();
        let details = cx.debug_bounds("分场景指定账号").unwrap();
        assert_eq!(engine.origin.x, details.origin.x);
        assert!(engine.origin.x < px(32.));
        assert!(details.size.width > px(400.));
        assert!(cx.debug_bounds("观看记录").is_none());
        cx.simulate_click(details.center(), Modifiers::default());
        cx.run_until_parked();
        let child = cx.debug_bounds("观看记录").unwrap();
        assert_eq!(child.origin.x, details.origin.x);
        let mut right_edge = details.center();
        right_edge.x = px(ENTRY_WIDTH - 1.);
        cx.simulate_click(right_edge, Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("观看记录").is_none());
    }
}
