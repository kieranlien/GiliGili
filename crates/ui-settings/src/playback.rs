use ui_core::services::DataWork;

use app_core::{history::PlaybackSettings, system_media::MediaTrackButtons};
use gpui_kit::{
    AnyElement, App, Context, Div, Window,
    assets::IconName,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    rems,
};
use media_core::playback::{DEFAULT_RATES, HoldRate, PlayerOptions, ProgressStyle};

use media_core::playlist::EndBehavior;

use crate::{
    LocalHistory, SettingsView,
    preferences::media::{MediaPrefs, PlaybackLayout, PlaybackLayouts, SystemMedia},
    ui::{self, Palette, player::rate_label},
};

use crate::ui::settings::{
    CONTROL_HEIGHT, CONTROL_RADIUS, SECTION_PADDING, SettingRow, action_flow, control_border, row_inset,
    hint, settings_switch,
};

use super::{
    Card,
    watching::{Detail, Row, WatchRows, render_row},
    controls::{
        choice, divided_rows, numeric_input, removable_chip, segmented, toggle_chip, toggle_group,
    },
};

pub(super) const SPEED: &str = "倍速";
pub(super) const MINI_PLAYER: &str = "迷你小窗";
pub(super) const HOME_MINI: &str = "返回首页续播";
pub(super) const SCROLL_MINI: &str = "滚动时悬浮";
const CUSTOM_RATE_TITLE: &str = "自定义倍速";

const LAYOUT_TITLE: &str = "默认播放布局";
const LAYOUTS: [PlaybackLayout; 2] = [PlaybackLayout::Standard, PlaybackLayout::Theater];

fn layout_choice(layout: PlaybackLayout) -> (PlaybackLayout, &'static str) {
    let label = match layout {
        PlaybackLayout::Standard => "标准",
        PlaybackLayout::Theater => "影院",
    };
    (layout, label)
}

type LayoutField = fn(&mut PlaybackLayouts) -> &mut PlaybackLayout;
const LAYOUT_FIELDS: [(&str, &str, LayoutField); 3] = [
    ("video-layout", "视频", |layouts| &mut layouts.video),
    ("bangumi-layout", "番剧", |layouts| &mut layouts.bangumi),
    ("live-layout", "直播", |layouts| &mut layouts.live),
];

pub(super) fn matches_layout(title: &str, query: &str) -> bool {
    title == LAYOUT_TITLE
        && (LAYOUT_FIELDS.iter().any(|(_, label, _)| label.contains(query))
            || LAYOUTS
                .into_iter()
                .any(|layout| layout_choice(layout).1.contains(query))
            || ["番剧与影视", "默认播放模式", "影院模式", "标准模式"]
                .iter()
                .any(|label| label.contains(query)))
}

type PlayerFlag = fn(&mut PlayerOptions) -> &mut bool;

type MediaFlag = fn(&mut MediaPrefs) -> &mut bool;

fn mini_player_controls<V: 'static>(
    media: &MediaPrefs,
    palette: Palette,
    cx: &Context<V>,
    toggle: fn(&mut V, MediaFlag, &mut Window, &mut Context<V>),
) -> Div {
    let chip = |id: &'static str, label, selected, field: MediaFlag| {
        toggle_chip(id, label, label, selected, palette)
            .w(rems(8.))
            .debug_selector(move || label.to_owned())
            .on_click(cx.listener(move |view, _, window, cx| toggle(view, field, window, cx)))
    };
    toggle_group()
        .child(chip("home-mini-player", HOME_MINI, media.home_mini_player, |m| {
            &mut m.home_mini_player
        }))
        .child(chip("scroll-mini-player", SCROLL_MINI, media.scroll_mini_player, |m| {
            &mut m.scroll_mini_player
        }))
}

fn system_media_children(
    enabled: bool,
    controls: impl FnOnce() -> [SettingRow; 2],
    cx: &App,
) -> Option<Div> {
    enabled.then(|| {
        divided_rows(controls().map(|row| row.render(cx)), cx)
            .ml(rems(SECTION_PADDING / 14.))
            .border_l_1()
            .border_color(control_border(cx))
    })
}

impl SettingsView {
    fn playback_layout_row(&self, cx: &Context<Self>) -> Row {
        let mut layouts = self.settings.media.layouts;
        let controls = LAYOUT_FIELDS.map(|(id, label, field)| {
            div()
                .flex()
                .items_center()
                .justify_end()
                .gap_2()
                .child(div().text_sm().child(label))
                .child(
                    choice(
                        id,
                        label,
                        LAYOUTS.map(layout_choice),
                        layout_choice(*field(&mut layouts)),
                        move |view, layout, window, cx| {
                            view.edit_settings(window, cx, |settings| {
                                *field(&mut settings.media.layouts) = layout
                            })
                        },
                        cx,
                    )
                    .dropdown(rems(5.5)),
                )
        });
        (
            Card::PlaybackBehavior,
            LAYOUT_TITLE,
            "下次打开播放页时生效",
            action_flow()
                .max_w_full()
                .justify_end()
                .children(controls)
                .into_any_element(),
        )
    }

    pub(super) fn playback_rows(&self, rows: &mut WatchRows, palette: Palette, cx: &Context<Self>) {
        let store = cx.global::<LocalHistory>().store();
        let options = store
            .as_ref()
            .map_err(|error| error.clone())
            .and_then(|store| store.player_options().map_err(|error| error.to_string()));
        if rows.shows(crate::Section::Subtitles) {
            match &options {
                Ok(options) => self.subtitle_rows(rows, options.subtitles, palette, cx),
                Err(error) => rows.add(
                    (
                        Card::Subtitles,
                        "播放器偏好",
                        "",
                        ui::notice(palette, "无法读取播放器偏好", Some(error)).into_any_element(),
                    ),
                    cx,
                ),
            }
        }
        if !rows.shows(crate::Section::Playback) {
            return;
        }
        let card = Card::PlaybackBehavior;
        rows.add(self.playback_layout_row(cx), cx);
        let mini_player_row = (
            card,
            MINI_PLAYER,
            "返回首页时可在小窗继续播放视频或直播，关闭续播会停止当前小窗播放。滚动时，视频移出一半后悬浮，滚回视频时收起。",
            mini_player_controls(&self.settings.media, palette, cx, |view, field, window, cx| {
                view.edit_settings(window, cx, |settings| {
                    let enabled = field(&mut settings.media);
                    *enabled = !*enabled;
                });
            })
            .into_any_element(),
        );
        let playback_settings =
            store.and_then(|store| store.playback_settings().map_err(|error| error.to_string()));
        let seek_row = match playback_settings {
            Ok(settings) => self.seek_row(settings, cx),
            Err(error) => (
                Card::PlaybackBehavior,
                "单次快进 / 快退",
                "",
                ui::notice(palette, "无法读取快进 / 快退设置", Some(&error)).into_any_element(),
            ),
        };
        let options = match options {
            Ok(options) => options,
            Err(error) => {
                rows.extend([mini_player_row, seek_row], cx);
                rows.add(
                    (
                        card,
                        "播放器偏好",
                        "",
                        ui::notice(palette, "无法读取播放器偏好", Some(&error)).into_any_element(),
                    ),
                    cx,
                );
                rows.interaction_details(|| [self.volume_limit_row(cx), self.balance_row(cx)], cx);
                return;
            }
        };
        let flag = |label: &'static str, value, field: PlayerFlag| {
            (
                card,
                label,
                "",
                settings_switch(label, label, value, cx)
                    .on_change(cx.listener(move |view, &checked, _, cx| {
                        view.edit_player_options(cx, |options| *field(options) = checked);
                    }))
                    .into_any_element(),
            )
        };
        rows.add(flag("进入详情页自动播放", options.autoplay, |o| &mut o.autoplay), cx);
        let end_behaviors = [
            (None, "跟随来源"),
            (Some(EndBehavior::Stop), "暂停"),
            (Some(EndBehavior::Advance), "顺序播放"),
            (Some(EndBehavior::RepeatCurrent), "单集循环"),
            (Some(EndBehavior::RepeatList), "列表循环"),
            (Some(EndBehavior::Related), "连播推荐"),
        ];
        if let Some(current) = end_behaviors
            .iter()
            .copied()
            .find(|(value, _)| *value == options.end_behavior)
        {
            rows.add(
                (
                    Card::PlaybackBehavior,
                    "播完后",
                    "",
                    choice(
                        "playback-end-behavior",
                        "播完后",
                        end_behaviors,
                        current,
                        |view, value, _, cx| {
                            view.edit_player_options(cx, |options| options.end_behavior = value);
                        },
                        cx,
                    )
                    .into_any_element(),
                ),
                cx,
            );
        }
        rows.add(mini_player_row, cx);
        self.speed_rows(rows, &options, cx);
        rows.add(seek_row, cx);
        rows.interaction_details(
            || self.interaction_rows(&options, palette, cx).into_iter().flatten(),
            cx,
        );
    }

    pub(super) fn interaction_settings(&self, palette: Palette, cx: &Context<Self>) -> Div {
        let options = cx
            .global::<LocalHistory>()
            .store()
            .and_then(|store| store.player_options().map_err(|e| e.to_string()));
        let [fullscreen, controls] = match options {
            Ok(options) => self.interaction_rows(&options, palette, cx),
            Err(error) => [
                vec![(
                    Card::PlaybackBehavior,
                    "播放器偏好",
                    "",
                    ui::notice(palette, "无法读取播放器偏好", Some(&error)).into_any_element(),
                )],
                vec![self.volume_limit_row(cx), self.balance_row(cx)],
            ],
        };
        let group = |title, rows: Vec<Row>| {
            ui::settings::section(title, None, rows.into_iter().map(|row| render_row(row, cx)), cx)
        };
        div()
            .flex()
            .flex_col()
            .gap(ui::settings::SECTION_GAP)
            .child(group("全屏", fullscreen))
            .child(group("控件与窗口", controls))
    }

    fn balance_row(&self, cx: &Context<Self>) -> Row {
        const LABEL: &str = "自动平衡视频音量";
        (
            Card::PlaybackBehavior,
            LABEL,
            "使用视频响度信息，减少切换时的音量落差",
            self.settings_toggle(
                "volume-balance",
                LABEL,
                self.settings.media.volume.balance,
                |settings| &mut settings.media.volume.balance,
                cx,
            )
            .into_any_element(),
        )
    }

    fn interaction_rows(
        &self,
        options: &PlayerOptions,
        palette: Palette,
        cx: &Context<Self>,
    ) -> [Vec<Row>; 2] {
        let card = Card::PlaybackBehavior;
        let flag = |label: &'static str, value, field: PlayerFlag| {
            (
                card,
                label,
                "",
                settings_switch(label, label, value, cx)
                    .on_change(cx.listener(move |view, &checked, _, cx| {
                        view.edit_player_options(cx, |options| *field(options) = checked);
                    }))
                    .into_any_element(),
            )
        };
        let [buttons, progress] = self.control_rows(options, palette, cx);
        let fullscreen = vec![
            flag("开始播放时进入全屏", options.enter_fullscreen, |o| {
                &mut o.enter_fullscreen
            }),
            flag("播放结束时退出全屏", options.exit_fullscreen, |o| {
                &mut o.exit_fullscreen
            }),
            buttons,
        ];
        let controls = vec![
            progress,
            self.volume_limit_row(cx),
            self.balance_row(cx),
            flag(
                "最小化时暂停，恢复窗口后继续播放（仅音频除外）",
                options.pause_hidden,
                |o| &mut o.pause_hidden,
            ),
        ];
        [fullscreen, controls]
    }

    pub(super) fn system_media_rows(
        &self,
        rows: &mut WatchRows,
        options: SystemMedia,
        cx: &Context<Self>,
    ) {
        const ENABLED: &str = "接入系统媒体控制";
        const PRIVATE: &str = "隐藏封面与标题";
        const DISCONNECT: &str = "音频设备断开时自动暂停";
        const BUTTONS: &str = "媒体键「上一曲 / 下一曲」";
        let card = Card::SystemMedia;
        rows.add(
            (
                card,
                DISCONNECT,
                if cfg!(target_os = "linux") {
                    "当前仅在 macOS 和 Windows 上支持断开检测"
                } else {
                    ""
                },
                self.settings_toggle(
                    "audio-disconnect-pause",
                    DISCONNECT,
                    options.pause_on_disconnect,
                    |settings| &mut settings.media.system_media.pause_on_disconnect,
                    cx,
                )
                .disabled(cfg!(target_os = "linux"))
                .into_any_element(),
            ),
            cx,
        );
        if ![ENABLED, PRIVATE, BUTTONS]
            .iter()
            .any(|title| rows.matches(card, title))
        {
            return;
        }
        let header = render_row(
            (
                card,
                ENABLED,
                "在控制中心与锁屏显示播放状态，支持键盘媒体键及耳机按键控制",
                self.settings_toggle(
                    "system-media-enabled",
                    ENABLED,
                    options.enabled,
                    |settings| &mut settings.media.system_media.enabled,
                    cx,
                )
                .into_any_element(),
            ),
            cx,
        );
        rows.push(card, header);
        let controls = || {
            let privacy = self.settings_toggle(
                "system-media-privacy",
                PRIVATE,
                options.hide_metadata,
                |settings| &mut settings.media.system_media.hide_metadata,
                cx,
            );
            let behavior = segmented(
                "system-media-track-buttons",
                [
                    (MediaTrackButtons::Episodes, "切换选集"),
                    (MediaTrackButtons::Seek, "快进快退"),
                ],
                options.track_buttons,
                |view, value, window, cx| {
                    view.edit_settings(window, cx, |settings| {
                        settings.media.system_media.track_buttons = value
                    });
                },
                cx,
            );
            [
                SettingRow::new(PRIVATE, privacy),
                SettingRow::new(BUTTONS, behavior).help("没有播放队列时自动转为快进快退"),
            ]
        };
        if let Some(children) = system_media_children(options.enabled, controls, cx) {
            rows.push(card, children.id("system-media-children"));
        }
    }

    fn seek_row(&self, settings: PlaybackSettings, cx: &Context<Self>) -> Row {
        (
            Card::PlaybackBehavior,
            "单次快进 / 快退",
            "双击画面两侧与快进、快退快捷键共用",
            segmented(
                "seek-seconds",
                [(5, "5 秒"), (10, "10 秒"), (15, "15 秒")],
                settings.seek_seconds,
                |view, seek_seconds, _, cx| view.save_seek_seconds(seek_seconds, cx),
                cx,
            )
            .into_any_element(),
        )
    }

    fn control_rows(&self, options: &PlayerOptions, palette: Palette, cx: &Context<Self>) -> [Row; 2] {
        let buttons: [(_, _, _, _, PlayerFlag); 2] = [
            (
                "fullscreen-interactions",
                "互动",
                "全屏显示互动按钮",
                options.show_interactions,
                |o| &mut o.show_interactions,
            ),
            (
                "fullscreen-screenshot",
                "截图",
                "全屏显示截图按钮",
                options.show_screenshot,
                |o| &mut o.show_screenshot,
            ),
        ];
        [
            (
                Card::PlaybackBehavior,
                "全屏附加按钮",
                "",
                toggle_group()
                    .gap_2()
                    .children(buttons.map(|(id, label, name, selected, field)| {
                        toggle_chip(id, label, name, selected, palette).w(rems(5.)).on_click(
                            cx.listener(move |view, _, _, cx| {
                                view.edit_player_options(cx, |options| {
                                    let enabled = field(options);
                                    *enabled = !*enabled;
                                });
                            }),
                        )
                    }))
                    .into_any_element(),
            ),
            (
                Card::PlaybackBehavior,
                "控件收起时的进度条",
                "",
                segmented(
                    "player-progress-style",
                    [
                        (ProgressStyle::Standard, "标准"),
                        (ProgressStyle::Thin, "细线"),
                        (ProgressStyle::Hidden, "隐藏"),
                    ],
                    options.progress_style,
                    |view, style, _, cx| {
                        view.edit_player_options(cx, |o| o.progress_style = style);
                    },
                    cx,
                )
                .into_any_element(),
            ),
        ]
    }

    fn speed_rows(&self, rows: &mut WatchRows, options: &PlayerOptions, cx: &Context<Self>) {
        let card = Card::PlaybackBehavior;
        let rate_width = rems(9.);
        let hold_label = |hold| match hold {
            HoldRate::Double => "当前倍速翻倍".into(),
            HoldRate::Fixed(rate) => rate_label(rate),
        };
        let default = choice(
            "default-player-rate",
            "默认倍速",
            options.rates.iter().map(|&rate| (rate, rate_label(rate))),
            (options.video.rate, rate_label(options.video.rate)),
            |view, rate, _, cx| {
                view.edit_player_options(cx, |o| o.video.rate = rate);
            },
            cx,
        )
        .dropdown(rate_width);
        let hold = choice(
            "player-hold-rate",
            "长按倍速",
            std::iter::once(HoldRate::Double)
                .chain(options.rates.iter().copied().map(HoldRate::Fixed))
                .map(|value| (value, hold_label(value))),
            (options.hold_rate, hold_label(options.hold_rate)),
            |view, value, _, cx| {
                view.edit_player_options(cx, |o| o.hold_rate = value);
            },
            cx,
        )
        .dropdown(rate_width);
        let direct = !rows.query.is_empty()
            && (CUSTOM_RATE_TITLE.contains(rows.query) || "恢复默认倍速列表".contains(rows.query));
        let controls = action_flow()
            .max_w_full()
            .justify_end()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .child("默认")
                    .child(default),
            )
            .child(div().flex().items_center().gap_2().text_sm().child("长按").child(hold))
            .when(!direct, |controls| controls.child(rows.toggle(Detail::Rates, cx)));
        rows.add((card, SPEED, "", controls.into_any_element()), cx);
        if rows.matches(card, SPEED) && (direct || rows.expanded(Detail::Rates, cx)) {
            let (add, list) = self.custom_rates(options, cx);
            rows.push(
                card,
                div()
                    .id(CUSTOM_RATE_TITLE)
                    .child(
                        SettingRow::new(
                            CUSTOM_RATE_TITLE,
                            action_flow().child(add).child(Self::reset_speed_list(options, cx)),
                        )
                        .render(cx),
                    )
                    .child(row_inset().pt_0().child(list)),
            );
        }
    }

    fn reset_speed_list(options: &PlayerOptions, cx: &Context<Self>) -> AnyElement {
        Button::new("reset-speeds")
            .secondary()
            .outline()
            .small()
            .h(rems(26. / 14.))
            .icon(IconName::RotateCcw)
            .label("恢复默认")
            .disabled(options.rates == DEFAULT_RATES)
            .accessibility_label("恢复默认倍速列表")
            .on_click(cx.listener(|view, _, _, cx| {
                view.edit_player_options(cx, |o| o.rates = DEFAULT_RATES.to_vec());
            }))
            .into_any_element()
    }

    fn custom_rates(&self, options: &PlayerOptions, cx: &Context<Self>) -> (AnyElement, AnyElement) {
        let add = div()
            .flex()
            .items_center()
            .gap_2()
            .child(
                numeric_input(&self.player_rate_input, "倍", cx)
                    .w(rems(7.))
                    .accessibility_id("custom-player-rate"),
            )
            .child(
                Button::new("add-speed")
                    .secondary()
                    .outline()
                    .small()
                    .h(CONTROL_HEIGHT)
                    .label("添加")
                    .on_click(cx.listener(|view, _, window, cx| {
                        let value = view.player_rate_input.read(cx).value();
                        let Some(rate) = value
                            .trim()
                            .parse::<f64>()
                            .ok()
                            .filter(|rate| (0.25..=4.).contains(rate))
                        else {
                            view.settings_error = Some("请输入 0.25 至 4 之间的倍速。".into());
                            cx.notify();
                            return;
                        };
                        if view.edit_player_options(cx, |o| o.rates.push((rate * 100.).round() as u16)) {
                            view.player_rate_input
                                .update(cx, |input, cx| input.set_value("", window, cx));
                        }
                    })),
            )
            .into_any_element();
        let rates = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(hint("当前列表", cx))
            .children(options.rates.iter().copied().map(|rate| {
                let label = rate_label(rate);
                if DEFAULT_RATES.contains(&rate) {
                    div()
                        .flex()
                        .items_center()
                        .h(CONTROL_HEIGHT)
                        .px_2()
                        .rounded(CONTROL_RADIUS)
                        .border_1()
                        .border_color(control_border(cx))
                        .bg(ui::settings::control_surface(cx))
                        .text_sm()
                        .child(label)
                        .into_any_element()
                } else {
                    removable_chip(("remove-speed", usize::from(rate)), &label, format!("移除 {label}"))
                        .h(CONTROL_HEIGHT)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.edit_player_options(cx, |o| o.rates.retain(|&choice| choice != rate));
                        }))
                        .into_any_element()
                }
            }))
            .into_any_element();
        (add, rates)
    }

    pub(super) fn edit_player_options(
        &mut self,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut PlayerOptions),
    ) -> bool {
        if DataWork::busy(cx) {
            self.settings_error = Some("应用数据操作正在进行，请稍候。".into());
            cx.notify();
            return false;
        }
        let result = cx.global::<LocalHistory>().update_player_options(edit);
        self.settings_error = result.err().map(|error| format!("无法保存播放设置。{error}"));
        cx.notify();
        self.settings_error.is_none()
    }

    fn save_seek_seconds(&mut self, seek_seconds: i32, cx: &mut Context<Self>) {
        if DataWork::busy(cx) {
            self.settings_error = Some("应用数据操作正在进行，请稍候。".into());
            cx.notify();
            return;
        }
        let result = cx.global::<LocalHistory>().store().and_then(|store| {
            store
                .set_playback_settings(PlaybackSettings { seek_seconds })
                .map_err(|error| error.to_string())
        });
        self.settings_error = result.err().map(|error| format!("无法保存快进 / 快退设置。{error}"));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_search_matches_content_and_mode_names_only_for_the_layout_row() {
        for query in [
            "番剧与影视",
            "默认播放模式",
            "影院模式",
            "标准",
            "视频",
            "番剧",
            "影视",
            "直播",
        ] {
            assert!(matches_layout(LAYOUT_TITLE, query));
            assert!(!matches_layout("播完后", query));
        }
    }
}

#[cfg(all(test, debug_assertions))]
mod interaction_tests {
    use super::*;
    use gpui_kit::{Modifiers, TestAppContext, TestDispatcher, component::Root, px};

    #[derive(Default)]
    struct Controls(MediaPrefs);

    impl Render for Controls {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let chips = mini_player_controls(
                &self.0,
                Palette::for_theme(&Default::default(), window),
                cx,
                |view, field, _, cx| {
                    let value = field(&mut view.0);
                    *value = !*value;
                    cx.notify();
                },
            );
            div()
                .w(px(600.))
                .child(chips)
                .child(SettingRow::new("父项", div()).render(cx))
                .children(system_media_children(
                    self.0.system_media.enabled,
                    || [SettingRow::new("封面", div()), SettingRow::new("媒体键", div())],
                    cx,
                ))
        }
    }

    #[test]
    fn mini_player_triggers_are_independent_and_media_children_collapse() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let controls = app.update(|cx| cx.new(|_| Controls::default()));
        let (_, cx) = app.add_window_view(|window, cx| Root::new(controls.clone(), window, cx));
        cx.run_until_parked();
        let state = |view: &Controls| (view.0.home_mini_player, view.0.scroll_mini_player);
        let (home, scroll) = cx.read(|cx| state(controls.read(cx)));
        for (title, expected) in [
            (HOME_MINI, (!home, scroll)),
            (SCROLL_MINI, (!home, !scroll)),
            (HOME_MINI, (home, !scroll)),
            (SCROLL_MINI, (home, scroll)),
        ] {
            let point = cx.debug_bounds(title).unwrap().center();
            cx.simulate_click(point, Modifiers::default());
            cx.run_until_parked();
            assert_eq!(cx.read(|cx| state(controls.read(cx))), expected);
        }
        let parent = cx.debug_bounds("父项").unwrap();
        for title in ["封面", "媒体键"] {
            assert!(cx.debug_bounds(title).unwrap().origin.x > parent.origin.x);
        }
        controls.update(cx, |view, cx| {
            view.0.system_media.enabled = false;
            cx.notify();
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("父项").is_some());
        assert!(cx.debug_bounds("封面").is_none());
        assert!(cx.debug_bounds("媒体键").is_none());
    }
}
