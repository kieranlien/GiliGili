use std::time::Duration;

use gpui_kit::{
    App, Context, Entity, EventEmitter, FontWeight, Window,
    base::input::{InputEvent, InputState},
    component::{
        Icon, Sizable,
        button::{Button, ButtonVariants},
        input::Input,
    },
    div,
    prelude::*,
    px, rgb,
};

use crate::ui::{self, Palette};
pub use ui_core::shutdown::{Action, Expired};
use ui_core::shutdown::{State, custom_duration, remaining};

pub struct Timer {
    state: State,
    action: Action,
    wait: bool,
    live: bool,
    palette: Palette,
    custom: Entity<InputState>,
    error: Option<&'static str>,
}

impl EventEmitter<Expired> for Timer {}

pub fn init(window: &mut Window, cx: &mut App) -> Entity<Timer> {
    cx.new(|cx| {
        let custom = cx.new(|cx| InputState::new(window, cx).placeholder("分钟数或 00:20:00"));
        cx.subscribe(&custom, |timer: &mut Timer, _, event, cx| match event {
            InputEvent::PressEnter { .. } => timer.start_custom(cx),
            InputEvent::Change if timer.error.is_some() => {
                timer.error = None;
                cx.notify();
            }
            _ => {}
        })
        .detach();
        Timer {
            state: State::Idle,
            action: Action::Pause,
            wait: false,
            live: false,
            palette: Palette::LIGHT,
            custom,
            error: None,
        }
    })
}

impl Timer {
    pub fn set_layout(&mut self, palette: Palette, live: bool, cx: &mut Context<Self>) {
        if self.palette == palette && self.live == live {
            return;
        }
        self.palette = palette;
        self.live = live;
        cx.notify();
    }

    pub fn waiting_for_end(&self) -> bool {
        matches!(self.state, State::Waiting(_))
    }

    pub fn finish_waiting(&mut self, cx: &mut Context<Self>) -> bool {
        let State::Waiting(action) = self.state else {
            return false;
        };
        self.cancel(cx);
        if action == Action::Quit {
            cx.defer(|cx| cx.quit());
        }
        true
    }

    pub fn cancel_waiting(&mut self, cx: &mut Context<Self>) -> bool {
        if !matches!(self.state, State::Waiting(_)) {
            return false;
        }
        self.cancel(cx);
        true
    }

    pub fn wait_for_end(&mut self, action: Action, cx: &mut Context<Self>) {
        self.state = State::Waiting(action);
        self.error = None;
        cx.notify();
    }

    pub fn label(&self) -> String {
        match self.state {
            State::Idle => "定时关闭".into(),
            State::Counting { deadline, .. } => format!("定时 {}", remaining(deadline)),
            State::Waiting(_) => "等待本集结束".into(),
        }
    }

    pub fn remaining_label(&self) -> Option<String> {
        match self.state {
            State::Idle => None,
            State::Counting { deadline, .. } => Some(remaining(deadline)),
            State::Waiting(_) => Some("本集后停".into()),
        }
    }

    pub fn badge(timer: &Entity<Self>, cx: &App) -> Option<Button> {
        let (label, description) = match timer.read(cx).state {
            State::Idle => return None,
            State::Counting { deadline, .. } => {
                let time = remaining(deadline);
                let description = format!("定时剩余 {time}，点击取消定时");
                (time, description)
            }
            State::Waiting(_) => ("播完本集".into(), "等待本集结束，点击取消定时".into()),
        };
        let timer = timer.downgrade();
        Some(
            ui::player::text_button("sleep-badge", label, cx)
                .small()
                .icon(Icon::empty().path("iconoir/clock.svg").size(px(14.)))
                .font_features(ui::tabular_numbers())
                .accessibility_label(description.clone())
                .tooltip(description)
                .on_click(move |_, _, cx| {
                    let _ = timer.update(cx, |timer, cx| timer.cancel(cx));
                }),
        )
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        self.state = State::Idle;
        self.error = None;
        cx.notify();
    }

    fn start(&mut self, duration: Duration, cx: &mut Context<Self>) {
        self.state = State::countdown(duration, !self.live, cx, |timer, cx| {
            let State::Counting { .. } = timer.state else {
                return false;
            };
            let expired = timer.state.expire(timer.action, timer.wait);
            let counting = expired.is_none();
            if let Some(event) = expired {
                cx.emit(event);
            }
            cx.notify();
            counting
        });
        self.error = None;
        cx.notify();
    }

    fn start_custom(&mut self, cx: &mut Context<Self>) {
        let value = self.custom.read(cx).value();
        if let Some(duration) = custom_duration(value.trim()) {
            self.start(duration, cx);
        } else {
            self.error = Some("请输入有效时长，最长 24 小时。");
            cx.notify();
        }
    }
}

impl Render for Timer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let row = || div().flex().items_center().justify_between().gap_2();
        let preset = |label: &'static str, selected: bool| {
            Button::new(label)
                .label(label)
                .small()
                .ghost()
                .flex_1()
                .px_0()
                .toggled(selected)
                .when(selected, |b| b.custom(ui::page::soft_accent_colors(palette, cx)))
                .when(!selected, |b| b.bg(rgb(palette.ink).opacity(0.05)))
        };
        let cancel = cx.listener(|timer, _, _, cx| timer.cancel(cx));
        div()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .text_color(rgb(palette.ink))
            .child(
                row()
                    .h(px(26.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("定时关闭"))
                    .when_some(self.remaining_label(), |r, label| {
                        r.child(
                            row()
                                .font_features(ui::tabular_numbers())
                                .text_color(rgb(palette.accent))
                                .child(label)
                                .child(
                                    Button::new("sleep-cancel")
                                        .ghost()
                                        .small()
                                        .label("取消")
                                        .on_click(cancel),
                                ),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(
                                preset("关闭", matches!(self.state, State::Idle))
                                    .on_click(cx.listener(|timer, _, _, cx| timer.cancel(cx))),
                            )
                            .when(!self.live, |r| {
                                r.child(preset("播完本集", self.waiting_for_end()).on_click(
                                    cx.listener(|timer, _, _, cx| timer.wait_for_end(timer.action, cx)),
                                ))
                            }),
                    )
                    .child(div().flex().gap_1().children(
                        [(15, "15 分钟"), (30, "30 分钟"), (60, "60 分钟")].map(|(minutes, label)| {
                            preset(label, false).on_click(cx.listener(move |timer, _, _, cx| {
                                timer.start(Duration::from_mins(minutes), cx)
                            }))
                        }),
                    )),
            )
            .child(
                row()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.panel_border())
                    .child("到时操作")
                    .child(ui::settings::segmented_control(
                        "sleep-action",
                        ["暂停播放", "关闭应用"],
                        Some(usize::from(self.action == Action::Quit)),
                        false,
                        cx.listener(|timer, &index, _, cx| {
                            timer.action = if index == 0 { Action::Pause } else { Action::Quit };
                            if let State::Waiting(current) = &mut timer.state {
                                *current = timer.action;
                            }
                            cx.notify();
                        }),
                        cx,
                    )),
            )
            .when(!self.live, |panel| {
                panel.child(
                    row().child("到时等本集播完").child(
                        ui::settings::settings_switch("sleep-finish", "到时等本集播完", self.wait, cx)
                            .on_change(cx.listener(|timer, &checked, _, cx| {
                                timer.wait = checked;
                                cx.notify();
                            })),
                    ),
                )
            })
            .child(
                row()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Input::new(&self.custom).small().accessibility_id("sleep-duration")),
                    )
                    .child(
                        Button::new("sleep-start-custom")
                            .small()
                            .custom(ui::page::soft_accent_colors(palette, cx))
                            .label("开始")
                            .on_click(cx.listener(|timer, _, _, cx| timer.start_custom(cx))),
                    ),
            )
            .children(
                self.error
                    .map(|message| div().text_xs().text_color(rgb(palette.accent)).child(message)),
            )
    }
}
