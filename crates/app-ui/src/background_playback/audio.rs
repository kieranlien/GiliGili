use gpui_kit::{
    Context, Div, Window, FontWeight,
    component::{
        Disableable, Icon, Selectable, Sizable,
        button::{Button, ButtonVariants},
        WindowExt,
    },
    div,
    prelude::*,
    px, rgb,
};
use ui_core::{services::CurrentSettings, shortcuts::Shortcut};
use ui_kit::ui::{
    self, Palette, page,
    player::{
        self, BackgroundAudio, MiniPlayerToggle,
        menu::{self, HoverScope, HoverTarget, MenuActivation, MenuEvent, MenuPanel},
        volume::VolumeMenu,
    },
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

impl MenuPanel for AudioPanel {
    fn trigger(self) -> Self {
        match self {
            Self::Volume | Self::Badge | Self::Speed | Self::Episodes => self,
            _ => Self::Tools,
        }
    }
}

struct BarLayout {
    compact: bool,
    show_time: bool,
    center: f32,
}

impl BarLayout {
    fn new(width: f32, scale: f32, badge: bool, speed: bool, episodes: bool, long: bool) -> Self {
        let controls = 142.
            + if episodes { 46. } else { 0. }
            + if speed { 52. } else { 0. }
            + if badge { 94. * scale } else { 0. };
        let available = width - 2. * controls;
        let full_time = if long { 150. } else { 116. } * scale;
        let compact = available < 2. * full_time + 180.;
        let time = if compact { 68. * scale } else { full_time };
        let show_time = available >= 2. * time + 112.;
        let center = available - if show_time { 2. * time } else { 0. };
        Self { compact, show_time, center }
    }

    fn title_width(&self, cover: bool) -> f32 {
        (self.center - if cover { 80. } else { 0. }).clamp(32., 400.)
    }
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
    fn hover_audio_volume(&mut self, event: &MenuEvent, window: &mut Window, cx: &mut Context<Self>) {
        let target = HoverTarget {
            panel: AudioPanel::Volume,
            scope: HoverScope::Panel,
            locked: window.has_active_dialog(cx) || self.audio_menu.active().is_some(),
        };
        if self
            .audio_menu
            .hover(target, *event, window, cx, |view, _, cx| {
                view.audio_menu.close();
                cx.notify();
            })
            .is_some()
        {
            cx.notify();
        }
    }

    fn audio_panel_content(
        &self,
        route: &Route,
        panel: AudioPanel,
        volume: Option<Div>,
        window: &mut Window,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Stateful<Div> {
        use AudioPanel::*;
        let live = matches!(route, Route::Live { .. });
        let width = match panel {
            Volume => player::volume::MENU_WIDTH,
            Stats => player::statistics::WIDTH,
            Tools => 204.,
            Speed => 236.,
            Episodes => 340.,
            _ => 300.,
        };
        let open = |kind| {
            cx.listener(move |main, _, _, cx| {
                main.audio_menu.open(kind);
                cx.notify();
            })
        };
        let item = |id, label: &'static str, name: &'static str, kind| {
            player::menu_row(Button::new(id).label(label), name).on_click(open(kind))
        };
        let back = matches!(panel, Timer | Quality)
            .then(|| item("audio-back", "返回播放设置", "arrow-left", Tools));
        let body = match panel {
            Volume => volume.unwrap_or_else(div),
            Tools => {
                let mut menu = div().flex().flex_col().gap_1();
                if let Route::Detail { view, .. } = route {
                    let repeat = view.read(cx).repeating();
                    let view = view.clone();
                    menu = menu
                        .child(item("audio-quality", "音质", "sound-high", Quality))
                        .child(item("audio-shutdown", "定时关闭", "clock", Timer))
                        .child(
                            player::menu_row(
                                Button::new("audio-repeat")
                                    .label("单集循环")
                                    .selected(repeat)
                                    .toggled(repeat),
                                "repeat",
                            )
                            .children(player::menu_shortcut(Shortcut::Repeat, cx))
                            .on_click(move |_, _, cx| {
                                view.update(cx, |view, cx| view.toggle_repeat(cx))
                            }),
                        );
                } else {
                    menu = menu
                        .child(item("audio-lines", "音频线路", "sound-high", Quality))
                        .child(item("audio-shutdown", "定时关闭", "clock", Timer));
                }
                menu.child(
                    item("audio-stats", player::statistics::AUDIO_TITLE, "chart-pie", Stats)
                        .children(player::menu_shortcut(Shortcut::Stats, cx)),
                )
            }
            Timer | Badge => {
                self.timer.update(cx, |timer, cx| timer.set_layout(palette, live, cx));
                div().child(self.timer.clone())
            }
            Stats => {
                let back = open(Tools);
                match route {
                    Route::Detail { view, .. } => view.update(cx, |view, cx| view.statistics(back, cx)),
                    Route::Live { view, .. } => {
                        view.update(cx, |view, cx| view.audio_statistics(back, cx))
                    }
                    _ => div(),
                }
            }
            _ => match route {
                Route::Detail { view, .. } => view.update(cx, |view, cx| match panel {
                    Quality => view
                        .audio_quality_panel(cx)
                        .unwrap_or_else(|| div().child("音质随原始音轨")),
                    Speed => view.speed_options(cx),
                    Episodes => view.audio_episode_picker(window, cx).unwrap_or_else(div),
                    _ => div(),
                }),
                Route::Live { view, .. } => view.update(cx, |view, cx| match panel {
                    Quality => view.audio_lines(cx).unwrap_or_else(|| div().child("暂无可选线路")),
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
            .children(back)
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
        let menu = VolumeMenu {
            open: self.audio_menu.is_open_for(Volume),
            palette: palette.player(),
        };
        let trigger = |_, name, label| icon("volume-trigger", name, label);
        let (meter, cover, (volume_trigger, volume)) = match route {
            Route::Detail { view, .. } => view.update(cx, |view, cx| {
                (
                    view.audio_meter(),
                    view.audio_cover(),
                    view.volume_controls(menu, trigger, cx),
                )
            }),
            Route::Live { view, .. } => view.update(cx, |view, cx| {
                (
                    view.audio_meter(),
                    view.audio_cover(),
                    view.volume_controls(menu, trigger, cx),
                )
            }),
            _ => return None,
        };
        let mut content = self
            .audio_menu
            .active()
            .map(|panel| self.audio_panel_content(route, panel, volume, window, palette.player(), cx));
        let badge = self.timer.read(cx).remaining_label();
        let scale = cx.global::<CurrentSettings>().0.scale();
        let layout = BarLayout::new(
            width,
            scale,
            badge.is_some(),
            audio.rate.is_some(),
            audio.episode_label.is_some(),
            audio.timeline.is_some_and(|time| time.total >= 3600),
        );
        let cover = cover.filter(|_| layout.center >= 200.);
        let title_width = layout.title_width(cover.is_some());
        let spectrum = player::spectrum(meter, palette.accent, window, cx);
        let mut popup = |id, button, kind| {
            let body = if self.audio_menu.is_open_for(kind) {
                content.take().map(|body| ui::theme::PlayerTheme::scope(body, cx))
            } else {
                None
            };
            let popover = self
                .audio_menu
                .popover(id, kind, button)
                .offset(px(8.))
                .bg(rgb(palette.player().popover))
                .border_color(palette.player().panel_border())
                .on_open_change(cx.listener(move |view, opening: &bool, _, cx| {
                    if *opening {
                        view.audio_menu.open(kind);
                    } else if view.audio_menu.is_open_for(kind) {
                        view.audio_menu.close();
                    }
                    cx.notify();
                }));
            let activation = if kind == Volume {
                MenuActivation::Hover(Self::hover_audio_volume)
            } else {
                MenuActivation::Click
            };
            menu::render_popover(id, popover, body, activation, cx)
        };
        let (toggle, label) = match audio.toggle {
            Some(MiniPlayerToggle::Pause) => ("pause", "暂停音频"),
            Some(MiniPlayerToggle::Resume) => ("play", "继续播放音频"),
            None => ("play", audio.status),
        };
        let control = |id, name, label: &str, action| {
            let binding = cx
                .global::<CurrentSettings>()
                .0
                .shortcuts
                .label(action, cx.platform_info().os);
            icon(id, name, label)
                .when_some(binding, |button, key| button.tooltip(format!("{label}  [{key}]")))
        };
        let left = div()
            .flex_1()
            .min_w_0()
            .flex()
            .items_center()
            .gap_1()
            .when_some(audio.episodes, |group, episodes| {
                group.child(
                    control("audio-previous", "skip-prev", "上一集", Shortcut::PreviousEpisode)
                        .disabled(!episodes.previous)
                        .on_click(cx.listener(|main, _, window, cx| {
                            if let Some(Route::Detail { view, .. }) = main.playback_route() {
                                view.update(cx, |view, cx| view.previous_audio(window, cx));
                            }
                        })),
                )
            })
            .when_some(
                audio.timeline.filter(|t| audio.episodes.is_none() && t.seekable),
                |group, time| {
                    let step = time.step;
                    group.child(
                        control(
                            "audio-rewind",
                            "undo",
                            &format!("回退 {step} 秒"),
                            Shortcut::SeekBackward,
                        )
                        .on_click(cx.listener(|main, _, _, cx| {
                            if let Some(Route::Detail { view, .. }) = main.playback_route() {
                                view.update(cx, |view, cx| view.rewind_audio(cx));
                            }
                        })),
                    )
                },
            )
            .child(
                control("audio-toggle", toggle, label, Shortcut::PlayPause)
                    .disabled(audio.toggle.is_none())
                    .on_click(
                        cx.listener(|main, _, window, cx| main.toggle_background_player(window, cx)),
                    ),
            )
            .when_some(audio.episodes, |group, episodes| {
                group.child(
                    control("audio-next", "skip-next", "下一集", Shortcut::NextEpisode)
                        .disabled(!episodes.next)
                        .on_click(cx.listener(|main, _, window, cx| {
                            if let Some(Route::Detail { view, .. }) = main.playback_route() {
                                view.update(cx, |view, cx| view.next_audio(window, cx));
                            }
                        })),
                )
            });
        let time = audio.timeline.map_or_else(
            || audio.status.to_owned(),
            |time| {
                let format = |s| page::duration_label(std::time::Duration::from_secs(s));
                if layout.compact {
                    format(time.elapsed)
                } else {
                    format!("{} / {}", format(time.elapsed), format(time.total))
                }
            },
        );
        let title = audio.title;
        let tooltip = audio
            .subtitle
            .as_ref()
            .map_or_else(|| title.clone(), |line| format!("{title} · {line}"));
        let center = div()
            .flex_none()
            .relative()
            .when_some(cover, |row, cover| {
                row.px(px(40.)).child(
                    div()
                        .absolute()
                        .left_0()
                        .top(px(5.))
                        .size(px(30.))
                        .rounded_md()
                        .overflow_hidden()
                        .child(cover),
                )
            })
            .child(
                Button::new("audio-title")
                    .ghost()
                    .small()
                    .h(px(40.))
                    .min_w_0()
                    .max_w(px(title_width))
                    .px_0()
                    .tooltip(tooltip.clone())
                    .accessibility_label(tooltip)
                    .child(
                        div()
                            .max_w(px(title_width))
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .max_w(px(title_width))
                                    .truncate()
                                    .text_center()
                                    .text_sm()
                                    .line_height(px(19.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(rgb(palette.ink))
                                    .child(title),
                            )
                            .children(audio.subtitle.map(|line| {
                                div()
                                    .max_w(px(title_width))
                                    .truncate()
                                    .text_center()
                                    .text_xs()
                                    .line_height(px(16.))
                                    .text_color(rgb(palette.muted))
                                    .child(line)
                            })),
                    )
                    .on_click(
                        cx.listener(|main, _, window, cx| main.restore_background_player(window, cx)),
                    ),
            );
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
                .min_w_0()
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
                .when_some(audio.episode_label, |row, label| {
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
                .child(popup("audio-volume", volume_trigger, Volume))
                .child(popup("audio-settings", icon("tools-trigger", "settings", "播放设置"), Tools))
                .when(audio.restore, |row| {
                    row.child(icon("audio-restore", "media-video", restore).on_click(
                        cx.listener(|main, _, window, cx| main.restore_audio_video(window, cx)),
                    ))
                })
                .child(icon("audio-close", "x", "停止播放并关闭").on_click(cx.listener(
                    |main, _, window, cx| {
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
                    },
                )));
        let rail = audio.timeline.map(|time| self.audio_rail(time, palette, window, cx));
        Some(
            div()
                .id("global-audio-bar")
                .track_focus(&self.audio_focus)
                .focus_visible(move |bar| bar.border_1().border_color(rgb(palette.accent)))
                .on_action(cx.listener(|main, _: &crate::Dismiss, window, cx| {
                    if main.audio_menu.active().is_none() {
                        main.restore_page_focus(window, cx);
                    } else {
                        cx.propagate();
                    }
                }))
                .key_context(player::input::CONTROL_POPOVER)
                .relative()
                .w_full()
                .flex_none()
                .h(px(AUDIO_HEIGHT))
                .flex()
                .items_center()
                .px(px(12.))
                .pt(px(2.))
                .bg(palette.audio_material())
                .children(ui::wallpaper::navigation_grain(palette))
                .border_t_1()
                .border_color(palette.navigation_divider())
                .text_color(rgb(palette.ink))
                .children(spectrum)
                .child(left)
                .child(center)
                .child(right)
                .children(rail),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::BarLayout;

    #[test]
    fn title_has_equal_space_on_both_sides_with_or_without_artwork() {
        let wide = BarLayout::new(1160., 1., false, true, true, false);
        assert!(wide.show_time && !wide.compact);
        assert!(wide.title_width(true) + 80. + 2. * (240. + 116.) <= 1160.);
        let narrow = BarLayout::new(610., 1., false, true, true, false);
        assert!(!narrow.show_time && narrow.center < 200.);
        assert_eq!(narrow.title_width(false), 130.);
        let timed = BarLayout::new(860., 1., true, true, true, true);
        assert!(!timed.show_time && timed.center < 200.);
        assert!(timed.title_width(false) + 2. * (240. + 94.) <= 860.);
    }
}
