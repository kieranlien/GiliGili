use gpui_kit::{
    Anchor, Context, Div, Entity, Subscription, Window,
    assets::IconName,
    base::{
        Slider, SliderTrack, SliderIndicator,
        slider::{SliderState, SliderEvent, SliderValue},
    },
    component::{
        Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        popover::Popover,
    },
    div,
    prelude::*,
    px, relative, rgb,
};
use ui_core::{services::CurrentSettings, shortcuts::Shortcut};
use ui_kit::ui::{
    self, Palette, page,
    player::{self, BackgroundAudio, MiniPlayerToggle},
};
use crate::{MainView, navigation::Route};

pub(crate) const AUDIO_HEIGHT: f32 = 48.;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum AudioPanel {
    Volume,
    Tools,
    Speed,
    Quality,
    Timer,
    Badge,
    Episodes,
    Stats,
}

impl AudioPanel {
    fn trigger(self) -> Self {
        match self {
            Self::Volume | Self::Badge | Self::Speed | Self::Episodes => self,
            _ => Self::Tools,
        }
    }
}

fn episode_trigger(label: Option<&'static str>, sidebar: bool) -> Option<&'static str> {
    label.filter(|_| !sidebar)
}

struct BarLayout {
    compact: bool,
    show_time: bool,
    cover: bool,
    title_width: f32,
    controls: f32,
}

impl BarLayout {
    fn new(width: f32, scale: f32, badge: bool, artwork: bool, speed: bool, episodes: bool) -> Self {
        let controls = 142.
            + if episodes { 46. } else { 0. }
            + if speed { 52. } else { 0. }
            + if badge { 94. * scale } else { 0. };
        let available = width - 2. * controls;
        let compact = available < 410. * scale;
        let show_time = available >= 192. * scale;
        let time = if !show_time {
            0.
        } else if compact {
            60.
        } else {
            124.
        };
        let center = available - 2. * time * scale;
        let cover = artwork && center >= 180.;
        let title_width = (center - 40. - if cover { 38. } else { 0. }).clamp(32., 400.);
        Self { compact, show_time, cover, title_width, controls }
    }
}

struct Rail {
    slider: Entity<SliderState>,
    adjusting: bool,
    hover: bool,
    _events: Subscription,
}

fn icon(id: &'static str, name: &'static str, label: impl Into<String>) -> Button {
    let label = label.into();
    Button::new(id)
        .ghost()
        .small()
        .size(px(28.))
        .flex_none()
        .icon(Icon::empty().path(format!("iconoir/{name}.svg")).size(px(16.)))
        .accessibility_label(label.clone())
        .tooltip(label)
}

impl MainView {
    fn audio_rail(
        &self,
        elapsed: u64,
        total: u64,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let pos = elapsed as f32 / total.max(1) as f32;
        let owner = cx.weak_entity();
        let state = window.use_keyed_state("audio-rail", cx, |_, cx| {
            let slider = cx.new(|_| SliderState::new().max(1.).step(0.).default_value(pos));
            let events = cx.subscribe(&slider, move |rail: &mut Rail, _, event, cx| {
                rail.adjusting = matches!(event, SliderEvent::Change(_));
                if let SliderEvent::Release(value) = event {
                    let _ = owner.update(cx, |main, cx| {
                        if let Some(Route::Detail { view, .. }) = main.playback_route() {
                            view.update(cx, |view, cx| view.seek_audio(value.end(), cx));
                        }
                    });
                }
                cx.notify();
            });
            Rail {
                slider,
                adjusting: false,
                hover: false,
                _events: events,
            }
        });
        let rail = state.read(cx);
        let slider = rail.slider.clone();
        let expanded = rail.hover || rail.adjusting;
        if !rail.adjusting && slider.read(cx).value() != SliderValue::Single(pos) {
            slider.update(cx, |slider, cx| slider.set_value(pos, window, cx));
        }
        let height = 2.
            + 2. * player::presence("audio-rail-hover", expanded, cx.reduce_motion(), window, cx)
                .progress;
        let fill = relative(slider.read(cx).percentage().end);
        div().absolute().top_0().left_0().w_full().child(
            div()
                .id("rail-hotspot")
                .w_full()
                .on_hover(move |hover, _, cx| {
                    state.update(cx, |rail, cx| {
                        rail.hover = *hover;
                        cx.notify();
                    })
                })
                .child(
                    Slider::new(&slider)
                        .horizontal()
                        .w_full()
                        .accessibility_label("播放进度")
                        .child(
                            SliderTrack::new(&slider).w_full().h(px(8.)).cursor_pointer().child(
                                SliderIndicator::new(&slider)
                                    .h(px(height))
                                    .w_full()
                                    .bg(palette.chrome_divider())
                                    .child(div().h_full().w(fill).bg(rgb(palette.accent))),
                            ),
                        ),
                ),
        )
    }

    fn audio_popup(
        &self,
        id: &'static str,
        trigger: Button,
        kind: AudioPanel,
        content: Option<gpui_kit::AnyElement>,
        cx: &Context<Self>,
    ) -> Popover {
        let open = self.audio_panel.map(AudioPanel::trigger) == Some(kind);
        Popover::new(id)
            .anchor(Anchor::BottomCenter)
            .offset(px(8.))
            .open(open)
            .trigger(trigger.aria_expanded(open))
            .on_open_change(cx.listener(move |view, opening: &bool, _, cx| {
                if *opening {
                    view.audio_panel = Some(kind);
                } else if view.audio_panel.map(AudioPanel::trigger) == Some(kind) {
                    view.audio_panel = None;
                }
                cx.notify();
            }))
            .children(content)
    }

    fn audio_panel_content(
        &self,
        route: &Route,
        panel: AudioPanel,
        window: &mut Window,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        use AudioPanel::*;
        let live = matches!(route, Route::Live { .. });
        let width = match panel {
            Volume => 180.,
            Stats => player::statistics::WIDTH,
            Tools => 204.,
            Speed => 236.,
            Episodes => 340.,
            _ => 300.,
        };
        let item = |cx: &Context<Self>, id, label: &'static str, name: &'static str, kind| {
            player::menu_row(Button::new(id).label(label), name).on_click(cx.listener(
                move |main, _, _, cx| {
                    main.audio_panel = Some(kind);
                    cx.notify();
                },
            ))
        };
        let body = match panel {
            Tools => {
                let mut menu = div().flex().flex_col().gap_1();
                if let Route::Detail { view, .. } = route {
                    let repeat = view.read(cx).repeating();
                    let view = view.clone();
                    menu = menu
                        .child(item(cx, "audio-quality", "音质", "sound-high", Quality))
                        .child(item(cx, "audio-shutdown", "定时关闭", "clock", Timer))
                        .child(
                            player::menu_row(
                                Button::new("audio-repeat").label("单集循环").toggled(repeat),
                                "repeat",
                            )
                            .on_click(move |_, _, cx| {
                                view.update(cx, |view, cx| view.toggle_repeat(cx))
                            }),
                        );
                } else {
                    menu = menu
                        .child(item(cx, "audio-lines", "音频线路", "sound-high", Quality))
                        .child(item(cx, "audio-shutdown", "定时关闭", "clock", Timer));
                }
                menu.child(item(cx, "audio-stats", "视频统计信息", "chart-pie", Stats))
            }
            Timer | Badge => {
                self.timer.update(cx, |timer, cx| timer.set_layout(palette, live, cx));
                div().child(self.timer.clone())
            }
            _ => match route {
                Route::Detail { view, .. } => view.update(cx, |view, cx| match panel {
                    Volume => view.audio_volume(cx),
                    Quality => view
                        .audio_quality_panel(cx)
                        .unwrap_or_else(|| div().child("音质随原始音轨")),
                    Speed => view.speed_options(cx),
                    Episodes => view.audio_episode_picker(window, cx).unwrap_or_else(div),
                    Stats => view.audio_statistics(),
                    _ => div(),
                }),
                Route::Live { view, .. } => view.update(cx, |view, cx| match panel {
                    Volume => view.audio_volume(cx),
                    Quality => view.audio_lines(cx).unwrap_or_else(|| div().child("暂无可选线路")),
                    Stats => view.audio_statistics(cx),
                    _ => div(),
                }),
                _ => div(),
            },
        };
        div()
            .id("audio-panel-content")
            .w(px(width))
            .max_h(px(380.))
            .overflow_y_scroll()
            .text_sm()
            .text_color(rgb(palette.ink))
            .when(panel.trigger() == Tools && panel != Tools, |row| {
                row.child(item(cx, "audio-back", "返回播放设置", "arrow-left", Tools))
            })
            .child(body)
    }

    pub(crate) fn audio_bar(
        &self,
        audio: BackgroundAudio,
        width: f32,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::Stateful<Div>> {
        use AudioPanel::*;
        let route = self.playback_route()?;
        let episodes = episode_trigger(
            audio.episode_label,
            matches!(route, Route::Detail { view, .. } if view.read(cx).episode_sidebar_visible(cx)),
        );
        let (meter, cover) = match route {
            Route::Detail { view, .. } => (view.read(cx).audio_meter(), view.read(cx).audio_cover()),
            Route::Live { view, .. } => (view.read(cx).audio_meter(), view.read(cx).audio_cover()),
            _ => return None,
        };
        let mut content = self
            .audio_panel
            .map(|panel| self.audio_panel_content(route, panel, window, palette.player(), cx));
        let spectrum = player::spectrum(meter, palette.accent, window, cx);
        let mut popup = |id, button, kind| {
            let body = if self.audio_panel.map(AudioPanel::trigger) == Some(kind) {
                content.take()
            } else {
                None
            };
            self.audio_popup(
                id,
                button,
                kind,
                body.map(|body| ui::theme::PlayerTheme::scope(body, cx)),
                cx,
            )
            .bg(rgb(palette.player().popover))
            .border_color(palette.player().panel_border())
        };
        let (toggle, label) = match audio.toggle {
            Some(MiniPlayerToggle::Pause) => (IconName::Pause, "暂停音频"),
            Some(MiniPlayerToggle::Resume) => (IconName::Play, "继续播放音频"),
            None => (IconName::Play, audio.status),
        };
        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .when_some(audio.timeline, |group, (_, _, step)| {
                group.child(icon("audio-rewind", "undo", format!("回退 {step} 秒")).on_click(
                    cx.listener(|main, _, _, cx| {
                        if let Some(Route::Detail { view, .. }) = main.playback_route() {
                            view.update(cx, |view, cx| view.rewind_audio(cx));
                        }
                    }),
                ))
            })
            .child(
                page::icon_button("audio-toggle", toggle, label)
                    .custom(page::soft_accent_colors(palette, cx))
                    .size(px(30.))
                    .disabled(audio.toggle.is_none())
                    .on_click(
                        cx.listener(|main, _, window, cx| main.toggle_background_player(window, cx)),
                    ),
            )
            .when(audio.next, |group| {
                group.child(icon("audio-next", "skip-next", "下一集").on_click(cx.listener(
                    |main, _, window, cx| {
                        if let Some(Route::Detail { view, .. }) = main.playback_route() {
                            view.update(cx, |view, cx| view.next_audio(window, cx));
                        }
                    },
                )))
            });
        let badge = self.timer.read(cx).remaining_label();
        let scale = cx.global::<CurrentSettings>().0.scale();
        let layout = BarLayout::new(
            width,
            scale,
            badge.is_some(),
            cover.is_some(),
            audio.rate.is_some(),
            episodes.is_some(),
        );
        let time = audio.timeline.map_or_else(
            || audio.status.to_owned(),
            |(elapsed, total, _)| {
                let format = |s| page::duration_label(std::time::Duration::from_secs(s));
                if layout.compact {
                    format(elapsed)
                } else {
                    format!("{} / {}", format(elapsed), format(total))
                }
            },
        );
        let center = div()
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .min_w_0()
            .gap(px(10.))
            .when(layout.cover, |row| {
                row.children(cover.map(|cover| {
                    div()
                        .size(px(28.))
                        .rounded_md()
                        .flex_none()
                        .overflow_hidden()
                        .child(cover)
                }))
            })
            .child(
                Button::new("audio-title")
                    .ghost()
                    .small()
                    .min_w_0()
                    .max_w(px(layout.title_width))
                    .px_0()
                    .tooltip(audio.title.clone())
                    .accessibility_label(audio.title.clone())
                    .child(div().min_w_0().truncate().text_sm().child(audio.title))
                    .on_click(
                        cx.listener(|main, _, window, cx| main.restore_background_player(window, cx)),
                    ),
            )
            .child(spectrum);
        let restore = cx
            .global::<CurrentSettings>()
            .0
            .shortcuts
            .label(Shortcut::AudioOnly, cx.platform_info().os)
            .map_or_else(|| "恢复画面".to_owned(), |key| format!("恢复画面  [{key}]"));
        let right =
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_end()
                .min_w(px(layout.controls))
                .gap_1()
                .when(layout.show_time, |row| {
                    row.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .font_features(ui::tabular_numbers())
                            .text_color(rgb(palette.muted))
                            .child(time),
                    )
                })
                .when_some(badge, |row, label| {
                    row.child(popup(
                        "audio-timer",
                        Button::new("timer-trigger")
                            .small()
                            .ghost()
                            .label(label)
                            .icon(Icon::empty().path("iconoir/clock.svg").size(px(14.)))
                            .tooltip("定时关闭"),
                        Badge,
                    ))
                })
                .when_some(episodes, |row, label| {
                    row.child(popup(
                        "audio-episodes",
                        player::vod::text_button("episode-trigger", "选集", cx)
                            .ghost()
                            .text_color(rgb(palette.ink))
                            .w(px(42.))
                            .px_0()
                            .accessibility_label("选集")
                            .tooltip(label),
                        Episodes,
                    ))
                })
                .when_some(audio.rate, |row, rate| {
                    let label = player::current_rate_label(rate);
                    let mut tip = String::from("播放倍速");
                    for (key, action) in [(Shortcut::RateDown, "减速"), (Shortcut::RateUp, "加速")] {
                        if let Some(binding) = cx
                            .global::<CurrentSettings>()
                            .0
                            .shortcuts
                            .label(key, cx.platform_info().os)
                        {
                            tip.push_str(&format!("  {action} [{binding}]"));
                        }
                    }
                    row.child(popup(
                        "audio-speed",
                        player::vod::text_button("speed-trigger", label.clone(), cx)
                            .ghost()
                            .text_color(rgb(palette.ink))
                            .w(px(48.))
                            .px_0()
                            .accessibility_label(format!("倍速 · {label}"))
                            .tooltip(tip),
                        Speed,
                    ))
                })
                .child(popup(
                    "audio-volume",
                    icon(
                        "volume-trigger",
                        if audio.volume == 0 {
                            "sound-off"
                        } else {
                            "sound-high"
                        },
                        format!("音量 {}%", audio.volume),
                    ),
                    Volume,
                ))
                .child(popup("audio-settings", icon("tools-trigger", "settings", "播放设置"), Tools))
                .when(audio.restore, |row| {
                    row.child(icon("audio-restore", "media-video", restore).on_click(
                        cx.listener(|main, _, window, cx| main.restore_audio_video(window, cx)),
                    ))
                })
                .child(page::icon_button("audio-close", IconName::X, "停止播放并关闭").on_click(
                    cx.listener(|main, _, window, cx| {
                        match main.history.current() {
                            Route::Detail { view, .. } => {
                                view.update(cx, |view, cx| view.close_audio(window, cx))
                            }
                            Route::Live { view, .. } => {
                                view.update(cx, |view, cx| view.close_audio(window, cx))
                            }
                            _ => main.stop_background_playback(Some(window), cx),
                        }
                        main.restore_page_focus(window, cx);
                        cx.notify();
                    }),
                ));
        let rail = match audio.timeline {
            Some((elapsed, total, _)) => self.audio_rail(elapsed, total, palette, window, cx),
            None => div().absolute().top_0().w_full().h(px(2.)).bg(palette.chrome_divider()),
        };
        Some(
            div()
                .id("global-audio-bar")
                .key_context(player::input::CONTROL_POPOVER)
                .relative()
                .w_full()
                .flex_none()
                .h(px(AUDIO_HEIGHT))
                .flex()
                .items_center()
                .px(px(12.))
                .pt(px(2.))
                .bg(palette.chrome_fill())
                .text_color(rgb(palette.ink))
                .child(left)
                .child(center)
                .child(right)
                .child(rail),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{BarLayout, episode_trigger};

    #[test]
    fn picker_requires_queue_without_visible_sidebar() {
        assert_eq!(episode_trigger(None, false), None);
        assert_eq!(episode_trigger(None, true), None);
        assert_eq!(episode_trigger(Some("选集"), true), None);
        assert_eq!(episode_trigger(Some("合集"), false), Some("合集"));
    }

    #[test]
    fn title_reserves_space_for_meter_and_controls() {
        let wide = BarLayout::new(1160., 1., false, true, true, false);
        assert!(wide.cover && wide.show_time && !wide.compact);
        assert_eq!(wide.title_width, 400.);
        let narrow = BarLayout::new(664., 1., true, true, true, false);
        assert!(!narrow.show_time && narrow.compact && !narrow.cover);
        assert!(narrow.title_width + 40. <= 664. - 2. * (142. + 94. + 52.));
        let plain = BarLayout::new(664., 1., false, false, true, false);
        let queued = BarLayout::new(664., 1., false, true, true, true);
        assert!(!queued.show_time && queued.compact);
        assert!(queued.title_width + 40. + 38. <= 664. - 2. * (142. + 52. + 46.));
        let timed = BarLayout::new(664., 1., true, true, true, true);
        assert!(!timed.show_time && !timed.cover);
        assert_eq!(timed.controls, queued.controls + 94.);
        assert!(timed.title_width + 40. + timed.controls + 120. <= 664.);
        assert!(plain.show_time && !plain.cover);
        assert!(plain.title_width + 40. <= 664. - 2. * (142. + 52. + 60.));
    }
}
