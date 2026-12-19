use gpui_kit::{
    AnyElement, Context, Div, Window,
    component::{
        Disableable, Icon, Selectable, Sizable, Size,
        button::ButtonVariants,
        menu::{ContextMenuExt, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb,
};
use media_core::{
    playback::{SEEK_SECONDS, Status},
    playlist::EndBehavior,
};

use ui_core::{actions::OpenSettings, navigation::SettingsSection as Section};

use ui_core::services::CurrentSettings;
use ui_core::shortcuts::Shortcut;
use ui_kit::ui::{
    self,
    player::{self, statistics},
};

use super::super::{FullscreenMode, Load, Playback, seek};
use super::{ControlLayout, ControlPanel, DetailView};

impl DetailView {
    pub(crate) fn stage_menu(
        &self,
        content: AnyElement,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let stage = div().id("player-stage-context").child(content);
        if self.controls_locked(window) {
            return stage.into_any_element();
        }
        let active = matches!(self.playback, Playback::Active { .. });
        let video = !self.media.audio_only;
        let can_capture = video && self.frame.read(cx).current.is_some();
        let can_copy = self.share_position().is_some();
        let repeat = self.end_behavior() == Some(EndBehavior::RepeatCurrent);
        let can_in_app = video && !self.is_player_fullscreen(window);
        let view = cx.weak_entity();
        stage.context_menu(move |menu, window, cx| {
            let _ = view.update(cx, |view, cx| {
                view.close_control_panel();
                view.show_controls(window, cx);
                cx.notify();
            });
            let row = |label, icon, enabled: bool, action: fn(&mut DetailView, &mut Window, &mut Context<DetailView>)| {
                let view = view.clone();
                PopupMenuItem::new(label)
                    .disabled(!enabled)
                    .icon(Icon::empty().path(format!("iconoir/{icon}.svg")))
                    .on_click(move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| action(view, window, cx));
                    })
            };
            let menu = menu.item(ui_kit::ui::feedback::copy_menu_item(row(
                "复制当前时间点链接", "copy", can_copy, |view, _, cx| {
                    if let Some(link) = view.time_link() {
                        cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(link.to_url().to_string()));
                    }
                },
            )))
            .item(row("截图当前帧", "camera", can_capture, DetailView::take_screenshot))
            .separator()
            .item(row("顺时针旋转 90°", "rotate-cw", video, |view, _, cx| view.rotate_clockwise(cx)))
            .item(row("单集循环", "repeat", active, |view, _, cx| view.toggle_repeat(cx)).checked(repeat))
            .item(row("视频统计信息", "chart-pie", active, |view, window, cx| {
                view.open_control_panel(ControlPanel::Info, window, cx);
            }));
            if can_in_app {
                menu.separator().item(row(
                    "应用内全屏", "expand", true, |view, window, cx| {
                        view.change_fullscreen(FullscreenMode::InApp, window, cx)
                    },
                ))
            } else { menu }
        }).into_any_element()
    }

    pub(super) fn tools_menu(
        &self,
        status: Option<&Status>,
        fullscreen: bool,
        width: f32,
        layout: ControlLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theater_available = self.theater_available(window);
        let compact = layout == ControlLayout::Compact;
        let tools_width = 252. * cx.global::<CurrentSettings>().0.scale().max(1.);
        let active = self.control_menu.active();
        let tools = |width, content| (ControlPanel::Tools, width, content);
        let (trigger, panel_width, content) = match active {
            Some(ControlPanel::Tools) => tools(
                tools_width,
                Some(self.session_tools(status, fullscreen, theater_available, layout, window, cx)),
            ),
            Some(ControlPanel::OtherTools) => {
                tools(260., Some(self.other_tools(status, fullscreen, theater_available, cx)))
            }
            Some(ControlPanel::Timer) => tools(300., Some(div().child(self.timer.clone()))),
            Some(ControlPanel::Queue) => tools(295., Some(self.queue_options(cx))),
            Some(ControlPanel::Translation) => tools(295., Some(self.translation_options(cx))),
            Some(ControlPanel::Info) => tools(statistics::WIDTH, Some(self.info_panel(cx))),
            Some(ControlPanel::Seek) => tools(280., Some(self.seek_editor(cx))),
            Some(ControlPanel::Segments) => tools(540., self.segment_panel(cx)),
            Some(ControlPanel::DanmakuOptions) => {
                tools(316., Some(self.render_danmaku_settings(fullscreen, window, cx)))
            }
            Some(ControlPanel::DanmakuList) => tools(420., self.danmaku_list(None, cx)),
            Some(ControlPanel::Quality | ControlPanel::Cdn) if compact => {
                (ControlPanel::Quality, tools_width, self.stream_options(cx))
            }
            Some(ControlPanel::Speed) if compact => {
                (ControlPanel::Speed, tools_width, Some(self.speed_options(cx)))
            }
            Some(ControlPanel::Subtitles) if layout.compact() => {
                (ControlPanel::Subtitles, 298., Some(self.subtitle_options(cx)))
            }
            _ => tools(tools_width, None),
        };
        let content = content.map(|body| {
            if self.keyboard_picker.is_some()
                || matches!(active, Some(ControlPanel::Tools | ControlPanel::Info | ControlPanel::Cdn))
            {
                return body;
            }
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(self.menu_row(
                    ui_kit::ui::button("tools-back", "返回本场播放工具", false).on_click(cx.listener(
                        |view, _, window, cx| {
                            view.open_control_panel(ControlPanel::Tools, window, cx);
                        },
                    )),
                    "chevron-left",
                    None,
                    cx,
                ))
                .child(body)
        });
        let gear = self
            .control_icon("playback-settings", "settings", "本场播放工具", None, cx)
            .when_some(self.danmaku_compose_trigger().filter(|_| compact), |gear, focus| {
                gear.track_focus(focus)
            });
        self.control_popover("player-controls-menu", trigger, gear, width.min(panel_width), content, cx)
    }

    fn info_panel(&self, cx: &Context<Self>) -> Div {
        let palette = self.palette.player();
        let status = self.statistics_status();
        let rates = self.frame.read(cx).rates(self.danmaku.fps(cx));
        let copy =
            status.and_then(|status| statistics::copy_text(status, self.statistics_media_id(), rates));
        let action = |id, label, icon, tooltip| {
            player::text_button(id, label, cx)
                .small()
                .h(px(26.))
                .px_1()
                .icon(Icon::empty().path(format!("iconoir/{icon}.svg")))
                .tooltip(tooltip)
        };
        div()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_1()
                    .pb_1()
                    .child(
                        action("tools-back", "统计信息", "arrow-left", "返回本场播放工具")
                            .with_size(Size::Size(px(26.)))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_control_panel(ControlPanel::Tools, window, cx)
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(ui_kit::ui::feedback::copy_button(
                                "copy-playback-info",
                                "复制",
                                copy.clone().unwrap_or_default(),
                                move |button| {
                                    button
                                        .ghost()
                                        .small()
                                        .h(px(26.))
                                        .px_1()
                                        .icon(Icon::empty().path("iconoir/copy.svg"))
                                        .tooltip("复制完整播放统计")
                                        .disabled(copy.is_none())
                                },
                            ))
                            .child(action("reload-video", "重载", "refresh", "重新加载视频").on_click(
                                cx.listener(|view, _, window, cx| view.reload_video(window, cx)),
                            )),
                    ),
            )
            .child(statistics::body(status, self.statistics_media_id(), rates, palette))
    }

    pub fn audio_statistics(&self) -> Div {
        statistics::body(
            self.statistics_status(),
            self.statistics_media_id(),
            Default::default(),
            self.palette.player(),
        )
    }

    fn statistics_status(&self) -> Option<&Status> {
        match &self.playback {
            Playback::Active { status, .. } => Some(status),
            _ => None,
        }
    }

    fn statistics_media_id(&self) -> Option<String> {
        if self.playback_kind().is_local_file() {
            return None;
        }
        let Load::Ready(video) = &self.detail else {
            return None;
        };
        let cid = self
            .interaction
            .active_cid()
            .or_else(|| video.start.as_ref().ok().map(|start| start.cid))?;
        Some(format!("{} · CID {cid}", video.detail.bvid))
    }

    fn session_tools(
        &self,
        status: Option<&Status>,
        fullscreen: bool,
        theater_available: bool,
        layout: ControlLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let row = |button, icon, shortcut| self.menu_row(button, icon, shortcut, cx);
        let button = |id, label| ui::button(id, label, false);
        let video = !self.media.audio_only;
        let timer = self.timer.read(cx).label();
        let repeat = self.end_behavior() == Some(EndBehavior::RepeatCurrent);
        let footer = row(
            button("open-player-preferences", "打开全部播放器设置").on_click(cx.listener(
                |view, _, window, cx| {
                    view.close_control_panel();
                    window.dispatch_action(Box::new(OpenSettings::Section(Section::Playback)), cx);
                    cx.notify();
                },
            )),
            "settings",
            None,
        );
        div()
            .flex()
            .flex_col()
            .gap_1()
            .when(video, |panel| {
                panel.children(
                    self.audio_mode_button(cx)
                        .map(|button| row(button, "sound-high", Some(Shortcut::AudioOnly))),
                )
            })
            .when(layout.compact(), |panel| {
                panel.child(self.overflow_tools(
                    status.is_some(),
                    fullscreen,
                    theater_available,
                    layout == ControlLayout::CompactQueue,
                    cx,
                ))
            })
            .children(self.segment_notice(cx).and_then(|notice| {
                self.segments_button(cx)
                    .map(|button| row(button.tooltip(notice.message()), "list-video", None))
            }))
            .when(video, |panel| {
                panel
                    .child(self.picture_options(cx))
                    .child(row(
                        button("mirror-picture", "镜像翻转")
                            .selected(self.video_options().mirrored)
                            .toggled(self.video_options().mirrored)
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_mirror(cx))),
                        "frame",
                        None,
                    ))
                    .child(div().h(px(1.)).bg(rgb(self.palette.player().border)))
            })
            .child(
                row(
                    button("sleep-timer", &timer).on_click(cx.listener(|view, _, window, cx| {
                        view.open_control_panel(ControlPanel::Timer, window, cx)
                    })),
                    "clock",
                    None,
                )
                .child(Icon::empty().path("iconoir/chevron-right.svg").size(px(14.))),
            )
            .child(row(
                button("repeat-current", "单集循环")
                    .selected(repeat)
                    .toggled(repeat)
                    .on_click(cx.listener(|view, _, _, cx| view.toggle_repeat(cx))),
                "repeat",
                Some(Shortcut::Repeat),
            ))
            .when(self.episode_step_available() || self.media.audio_only, |panel| {
                panel.child(row(
                    button("queue-options", "播放顺序与循环").on_click(cx.listener(
                        |view, _, window, cx| view.open_control_panel(ControlPanel::Queue, window, cx),
                    )),
                    "list-video",
                    None,
                ))
            })
            .when(video && (!fullscreen || self.options.show_screenshot), |panel| {
                panel.child(row(
                    self.screenshot_button(cx)
                        .label("截图当前帧")
                        .disabled(status.is_none()),
                    "camera",
                    Some(Shortcut::Screenshot),
                ))
            })
            .child(row(
                button("playback-information", "视频统计信息")
                    .disabled(status.is_none())
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.open_control_panel(ControlPanel::Info, window, cx)
                    })),
                "chart-pie",
                Some(Shortcut::Stats),
            ))
            .when(fullscreen && video, |panel| {
                panel.children(self.external_video_link().map(|link| {
                    let link = self.share_link(self.selected_part(), None).unwrap_or_else(|| {
                        let mut link = link.clone();
                        link.start = None;
                        link
                    });
                    let url = link.to_url().to_string();
                    let id = "fullscreen-copy-link";
                    let feedback = ui::feedback::Feedback::for_control(id, window, cx);
                    self.menu_row(
                        button(id, feedback.read(cx).copied_label("复制视频链接")).on_click(
                            move |_, _, cx| {
                                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(url.clone()));
                                feedback.update(cx, |feedback, cx| feedback.show(cx));
                            },
                        ),
                        "copy",
                        None,
                        cx,
                    )
                }))
            })
            .child(
                self.menu_row(
                    button("other-player-actions", "其他播放操作").on_click(cx.listener(
                        |view, _, window, cx| {
                            view.open_control_panel(ControlPanel::OtherTools, window, cx)
                        },
                    )),
                    "more-horiz",
                    None,
                    cx,
                )
                .child(Icon::empty().path("iconoir/chevron-right.svg").size(px(14.))),
            )
            .child(
                div()
                    .pt_1()
                    .border_t_1()
                    .border_color(rgb(self.palette.player().border))
                    .child(footer),
            )
    }

    fn overflow_tools(
        &self,
        playing: bool,
        fullscreen: bool,
        theater_available: bool,
        compact_navigation: bool,
        cx: &Context<Self>,
    ) -> Div {
        let submenu = |id, label, icon, shortcut, panel| {
            self.menu_row(
                ui::button(id, label, false).on_click(cx.listener(move |view, _, window, cx| {
                    view.open_control_panel(panel, window, cx);
                })),
                icon,
                shortcut,
                cx,
            )
            .child(Icon::empty().path("iconoir/chevron-right.svg").size(px(14.)))
        };
        let video = !self.media.audio_only;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .pb_1()
            .border_b_1()
            .border_color(rgb(self.palette.player().border))
            .when(!compact_navigation, |menu| {
                menu.children(self.stream_kind().map(|label| {
                    submenu(
                        "overflow-quality",
                        label,
                        "image",
                        Some(Shortcut::Quality),
                        ControlPanel::Quality,
                    )
                }))
                .child(submenu(
                    "overflow-speed",
                    "播放倍速",
                    "flash",
                    None,
                    ControlPanel::Speed,
                ))
            })
            .when(video, |menu| {
                menu.child(submenu(
                    "overflow-subtitles",
                    "字幕 (CC)",
                    "closed-captions-tag",
                    self.captions_available().then_some(Shortcut::Captions),
                    ControlPanel::Subtitles,
                ))
            })
            .when(compact_navigation && self.danmaku_compose_trigger().is_some(), |menu| {
                menu.child(
                    self.menu_row(
                        ui::button("overflow-danmaku-toggle", self.danmaku_toggle_label(), false)
                            .on_click(cx.listener(|view, _, _, cx| view.toggle_danmaku(cx))),
                        "chat-lines",
                        Some(Shortcut::Danmaku),
                        cx,
                    ),
                )
                .child(submenu(
                    "overflow-danmaku-settings",
                    "弹幕设置",
                    "sliders-horizontal",
                    None,
                    ControlPanel::DanmakuOptions,
                ))
            })
            .when(!compact_navigation && self.has_danmaku_toolbar(), |menu| {
                menu.child(
                    self.menu_row(
                        ui::button("overflow-compose-danmaku", "输入弹幕", false)
                            .disabled(self.danmaku_compose_trigger().is_none())
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.focus_danmaku_input(window, cx);
                            })),
                        "pencil",
                        Some(Shortcut::ComposeDanmaku),
                        cx,
                    ),
                )
            })
            .when(video && !fullscreen, |menu| {
                menu.child(
                    self.menu_row(
                        ui::button("overflow-pip", "小窗", false).disabled(!playing).on_click(
                            cx.listener(|view, _, window, cx| {
                                view.close_control_panel();
                                view.enter_pip(window, cx);
                                cx.notify();
                            }),
                        ),
                        "window-restore",
                        Some(Shortcut::Pip),
                        cx,
                    ),
                )
            })
            .when(theater_available, |menu| {
                let label = if self.layout.is_theater() {
                    "退出影院模式"
                } else {
                    "影院模式"
                };
                menu.child(
                    self.menu_row(
                        ui::button("overflow-theater", label, false)
                            .selected(self.layout.is_theater())
                            .toggled(self.layout.is_theater())
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.toggle_theater(window, cx);
                            })),
                        "media-video",
                        Some(Shortcut::Theater),
                        cx,
                    ),
                )
            })
    }

    fn other_tools(
        &self,
        status: Option<&Status>,
        fullscreen: bool,
        theater_available: bool,
        cx: &Context<Self>,
    ) -> Div {
        let row = |button, icon, shortcut| self.menu_row(button, icon, shortcut, cx);
        let button = |id, label| ui_kit::ui::button(id, label, false);
        let group = || div().flex().flex_col().gap(px(1.));
        let has_video = !self.media.audio_only;
        let can_list = has_video && self.playback_kind().supports_online_danmaku();
        div()
            .flex()
            .flex_col()
            .child(
                group()
                    .when(status.is_some(), |group| {
                        let buttons = [
                            ("rewind", "快退", "skip-prev", Shortcut::SeekBackward, -SEEK_SECONDS),
                            ("forward", "快进", "skip-next", Shortcut::SeekForward, SEEK_SECONDS),
                        ]
                        .map(|(id, direction, icon, shortcut, delta)| {
                            let label = format!("{direction} {} 秒", delta.abs());
                            let button = ui::button(id, &label, false).on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.close_control_panel();
                                    view.seek(delta, cx);
                                    view.show_controls(window, cx);
                                    cx.notify();
                                },
                            ));
                            row(button, icon, Some(shortcut))
                        });
                        group.children(buttons)
                    })
                    .when(status.is_some_and(seek::can_seek), |group| {
                        group.child(row(self.seek_button(cx), "clock", None))
                    })
                    .children(status.and_then(|status| self.chapter_button(status, cx)))
                    .children(
                        self.segment_notice(cx)
                            .is_none()
                            .then(|| self.segments_button(cx))
                            .flatten()
                            .map(|button| row(button, "list-video", None)),
                    )
                    .children(self.manual_segment_button(cx).map(|button| {
                        row(
                            button,
                            "skip-next",
                            self.manual_skip_available().then_some(Shortcut::SkipSegment),
                        )
                    }))
                    .when(
                        can_list && (fullscreen || (theater_available && self.layout.is_theater())),
                        |group| group.child(row(self.danmaku_list_button(cx), "chat-lines", None)),
                    )
                    .children(
                        self.translation_button(cx)
                            .map(|button| row(button, "sound-high", Some(Shortcut::AudioOnly))),
                    ),
            )
            .child(
                group()
                    .mt_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(rgb(self.palette.player().border))
                    .when(fullscreen, |group| {
                        group.child(row(
                            button("lock-controls", "锁定控件").on_click(
                                cx.listener(|view, _, window, cx| view.toggle_control_lock(window, cx)),
                            ),
                            "shield",
                            Some(Shortcut::Lock),
                        ))
                    })
                    .when(!fullscreen && has_video, |group| {
                        group.children(self.player_pin_button(cx)).child(row(
                            button("in-app-fullscreen", "应用内全屏").on_click(cx.listener(
                                |view, _, window, cx| {
                                    view.change_fullscreen(FullscreenMode::InApp, window, cx)
                                },
                            )),
                            "expand",
                            None,
                        ))
                    }),
            )
            .when(fullscreen && has_video && self.options.show_interactions, |menu| {
                let dislike = self.fullscreen_dislike_button(cx);
                let subscription = self.collection_subscription(cx);
                menu.children((dislike.is_some() || subscription.is_some()).then(|| {
                    group()
                        .mt_1()
                        .pt_1()
                        .border_t_1()
                        .border_color(rgb(self.palette.player().border))
                        .children(dislike.map(|button| row(button, "thumbs-down", None)))
                        .children(subscription.map(|button| row(button, "bookmark", None)))
                }))
            })
            .when(has_video && self.playback_kind().supports_cast(), |menu| {
                menu.child(
                    group()
                        .mt_1()
                        .pt_1()
                        .border_t_1()
                        .border_color(rgb(self.palette.player().border))
                        .children(self.cast_buttons(cx).map(|button| row(button, "media-video", None))),
                )
            })
    }
}
