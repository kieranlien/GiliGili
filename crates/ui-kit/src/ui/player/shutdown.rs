use std::time::{Duration, Instant};

use gpui_kit::{
    App, Context, Div, Entity, EventEmitter, FontWeight, Window,
    base::input::{InputEvent, InputState},
    component::{
        Icon, Sizable,
        button::{Button, ButtonVariants},
        input::Input,
        progress::ProgressCircle,
    },
    div,
    prelude::*,
    px, rgb,
};

use crate::ui::{
    self, Palette,
    tick_slider::{TickSlider, TickSliderEvent},
};
pub use ui_core::shutdown::{Action, Expired};
use ui_core::shutdown::{State, custom_duration, remaining};

const DEFAULT_MINUTES: u16 = 30;
const MINUTE_STOPS: &[u16] = &[5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 75, 90, 105, 120];

pub struct Timer {
    state: State,
    action: Action,
    wait: bool,
    live: bool,
    palette: Palette,
    duration: Duration,
    custom: Entity<InputState>,
    editing: bool,
    error: Option<&'static str>,
}

impl EventEmitter<Expired> for Timer {}

pub fn init(window: &mut Window, cx: &mut App) -> Entity<Timer> {
    cx.new(|cx| {
        let custom = cx.new(|cx| InputState::new(window, cx).placeholder("分钟数或 00:20:00"));
        cx.subscribe(&custom, |timer: &mut Timer, _, event, cx| match event {
            InputEvent::PressEnter { .. } if timer.editing => timer.start(cx),
            InputEvent::Blur if timer.editing => {
                timer.commit_edit(cx);
            }
            InputEvent::Change => {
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
            duration: Duration::from_mins(DEFAULT_MINUTES.into()),
            custom,
            editing: false,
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
        self.action = action;
        self.state = State::Waiting(action);
        self.editing = false;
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
            State::Waiting(Action::Pause) => Some("本集后停".into()),
            State::Waiting(Action::Quit) => Some("本集后退出".into()),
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

    fn start(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Idle) || !self.commit_edit(cx) {
            return;
        }
        self.state = State::countdown(self.duration, !self.live, cx, |timer, cx| {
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

    fn edit_duration(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Idle) {
            return;
        }
        self.editing = true;
        let seconds = self.duration.as_secs();
        let value = if seconds.is_multiple_of(60) {
            (seconds / 60).to_string()
        } else {
            format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60)
        };
        self.custom.update(cx, |input, cx| {
            input.set_value(value, window, cx);
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn commit_edit(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.editing {
            return true;
        }
        let value = self.custom.read(cx).value();
        let Some(duration) = custom_duration(value.trim()) else {
            self.error = Some("请输入分钟数或时:分:秒，最长 24 小时。");
            cx.notify();
            return false;
        };
        self.duration = duration;
        self.editing = false;
        self.error = None;
        cx.notify();
        true
    }

    fn duration_slider(&self, cx: &Context<Self>) -> TickSlider {
        let duration = if self.editing {
            custom_duration(self.custom.read(cx).value().trim()).unwrap_or(self.duration)
        } else {
            self.duration
        };
        let selected = duration.as_secs().div_ceil(60) as u16;
        TickSlider {
            id: "sleep-minutes".into(),
            stops: MINUTE_STOPS.to_vec(),
            selected,
            normal: DEFAULT_MINUTES,
            palette: self.palette,
            accessibility_label: format!("倒计时 · {}", duration_label(duration)).into(),
            tick_caption: Some(|minutes, endpoint| {
                (matches!(minutes, 5 | 15 | 30 | 45 | 60 | 90) || endpoint && minutes >= 120)
                    .then(|| minutes.to_string())
            }),
            on_event: Box::new(cx.processor(|timer, event, _, cx| {
                if let TickSliderEvent::Change(minutes) = event
                    && matches!(timer.state, State::Idle)
                {
                    timer.duration = Duration::from_mins(minutes.into());
                    timer.editing = false;
                    timer.error = None;
                    cx.notify();
                }
            })),
        }
    }

    fn setup(&self, cx: &Context<Self>) -> Div {
        let palette = self.palette;
        let field = if self.editing {
            div().w(px(142.)).min_w_0().child(
                Input::new(&self.custom)
                    .small()
                    .accessibility_id("sleep-duration")
                    .aria_label("倒计时时长，输入分钟数或时分秒")
                    .when(self.custom.read(cx).value().parse::<u64>().is_ok(), |input| {
                        input.suffix(div().text_xs().text_color(rgb(palette.muted)).child("分钟"))
                    }),
            )
        } else {
            div().child(
                Button::new("sleep-edit")
                    .ghost()
                    .small()
                    .px_1()
                    .font_features(ui::tabular_numbers())
                    .label(duration_label(self.duration))
                    .child(
                        Icon::empty()
                            .path("iconoir/pencil.svg")
                            .size(px(13.))
                            .text_color(rgb(palette.muted)),
                    )
                    .tooltip("自定义时长，可输入分钟数或时:分:秒")
                    .on_click(cx.listener(|timer, _, window, cx| timer.edit_duration(window, cx))),
            )
        };
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                row()
                    .child(Icon::empty().path("iconoir/clock.svg").size(px(16.)))
                    .child(field)
                    .child(div().flex_1())
                    .child(
                        Button::new("sleep-start")
                            .small()
                            .custom(ui::page::soft_accent_colors(palette, cx))
                            .label("开始计时")
                            .on_click(cx.listener(|timer, _, _, cx| timer.start(cx))),
                    ),
            )
            .children(
                self.error
                    .map(|message| div().text_xs().text_color(rgb(palette.danger.ink)).child(message)),
            )
            .child(self.duration_slider(cx))
    }

    fn end_switch(&self, cx: &Context<Self>) -> Div {
        let label = match self.action {
            Action::Pause => "播完本集后暂停",
            Action::Quit => "播完本集后退出应用",
        };
        let caption = div()
            .child(label)
            .when(matches!(self.state, State::Counting { .. }), |text| {
                text.child(
                    div()
                        .text_xs()
                        .text_color(rgb(self.palette.muted))
                        .child("开启后取消倒计时"),
                )
            });
        let toggle = ui::settings::settings_switch("sleep-end", label, self.waiting_for_end(), cx)
            .on_change(cx.listener(|timer, &checked, _, cx| {
                if checked {
                    timer.wait_for_end(timer.action, cx);
                } else {
                    timer.cancel_waiting(cx);
                }
            }));
        row().child(caption).child(toggle)
    }

    fn countdown(&self, deadline: Instant, cx: &Context<Self>) -> Div {
        let left = deadline.saturating_duration_since(Instant::now());
        row()
            .py_1()
            .child(
                ProgressCircle::new("sleep-progress")
                    .size(px(34.))
                    .color(rgb(self.palette.accent))
                    .value(100. * left.as_secs_f32() / self.duration.as_secs_f32())
                    .accessibility_label("倒计时剩余比例"),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(FontWeight::MEDIUM)
                            .font_features(ui::tabular_numbers())
                            .child(remaining(deadline)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(self.palette.muted))
                            .child(format!("共 {}", duration_label(self.duration))),
                    ),
            )
            .child(
                Button::new("sleep-cancel")
                    .small()
                    .ghost()
                    .label("取消计时")
                    .on_click(cx.listener(|timer, _, _, cx| timer.cancel(cx))),
            )
    }
}

fn duration_label(duration: Duration) -> String {
    let minutes = duration.as_secs() / 60;
    match (minutes, duration.as_secs() % 60) {
        (0, seconds) => format!("{seconds} 秒"),
        (_, 0) if minutes >= 60 && minutes.is_multiple_of(60) => format!("{} 小时", minutes / 60),
        (_, 0) if minutes > 60 => format!("{} 小时 {} 分钟", minutes / 60, minutes % 60),
        (_, 0) => format!("{minutes} 分钟"),
        (_, seconds) => format!("{minutes} 分 {seconds} 秒"),
    }
}

fn row() -> Div {
    div().flex().items_center().justify_between().gap_2()
}

impl Render for Timer {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let panel = div().flex().flex_col().gap_2().text_sm().text_color(rgb(palette.ink));
        let panel = match self.state {
            State::Idle => panel.child(self.setup(cx)),
            State::Counting { deadline, .. } => panel.child(self.countdown(deadline, cx)),
            State::Waiting(_) => panel,
        };
        panel
            .when(!self.live && !self.waiting_for_end(), |panel| {
                let label = "到时等当前集播完";
                panel.child(row().child(label).child(
                    ui::settings::settings_switch("sleep-finish", label, self.wait, cx).on_change(
                        cx.listener(|timer, &checked, _, cx| {
                            timer.wait = checked;
                            cx.notify();
                        }),
                    ),
                ))
            })
            .child(
                row()
                    .when(!self.waiting_for_end(), |row| {
                        row.pt_2().border_t_1().border_color(palette.panel_border())
                    })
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
            .when(!self.live, |panel| panel.child(self.end_switch(cx)))
    }
}

#[test]
fn countdown_locks_duration_until_cancelled_or_replaced_by_episode_end() {
    use gpui_kit::{TestAppContext, TestDispatcher, component::Root};

    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    app.update(gpui_kit::init);
    let (root, cx) = app.add_window_view(|window, cx| Root::new(init(window, cx), window, cx));
    cx.update(|window, cx| {
        let timer = root.read(cx).view().clone().downcast::<Timer>().unwrap();
        let slider = timer.update(cx, |timer, cx| timer.duration_slider(cx));
        let choose = |minutes, window: &mut Window, cx: &mut App| {
            (slider.on_event)(TickSliderEvent::Change(minutes), window, cx);
            (slider.on_event)(TickSliderEvent::Release, window, cx);
        };
        choose(15, window, cx);
        let deadline = timer.update(cx, |timer, cx| {
            assert!(matches!(timer.state, State::Idle));
            assert_eq!(timer.duration, Duration::from_mins(15));
            timer.start(cx);
            let State::Counting { deadline, .. } = timer.state else {
                panic!()
            };
            deadline
        });
        choose(60, window, cx);
        timer.update(cx, |timer, cx| {
            timer.start(cx);
            assert_eq!(timer.duration, Duration::from_mins(15));
            assert!(
                matches!(timer.state, State::Counting { deadline: current, .. } if current == deadline)
            );
            timer.wait_for_end(Action::Pause, cx);
            assert!(timer.waiting_for_end());
            assert!(timer.cancel_waiting(cx));
            assert!(timer.remaining_label().is_none());
            timer.edit_duration(window, cx);
            assert_eq!(timer.custom.read(cx).selected_value(), "15");
            timer
                .custom
                .update(cx, |input, cx| input.set_value("24:00:01", window, cx));
            timer.start(cx);
            assert!(timer.editing && timer.error.is_some());
            assert!(matches!(timer.state, State::Idle));
            timer.custom.update(cx, |input, cx| input.set_value("302", window, cx));
            assert_eq!(timer.duration_slider(cx).selected, 302);
            timer
                .custom
                .update(cx, |input, cx| input.set_value("00:01:02", window, cx));
            timer.start(cx);
            assert_eq!(timer.duration, Duration::from_secs(62));
            timer.cancel(cx);
            assert!(matches!(timer.state, State::Idle));
        });
    });
}
