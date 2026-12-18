use std::num::NonZeroU64;

use app_core::{
    danmaku::Part,
    links::SpaceLink,
    live_events::{DanmakuSender, LiveDanmaku},
    live_interaction::{
        EmoteAction, MedalDisplayOption, RankPeriod, ReportReason, ShieldEdit, ShieldUser,
    },
};
use gpui_kit::{
    Animation, AnimationExt, Context, Div, FollowMode, FontWeight, Hsla, ObjectFit, Stateful, Window,
    assets::IconName,
    component::{
        Disableable, Icon, Selectable, Sizable,
        button::{Button, ButtonVariants},
        input::Input,
        scroll::Scrollbar,
    },
    div, list,
    prelude::*,
    px, rgb,
};

use ui_core::actions::OpenSpace;
use ui_core::shortcuts::Shortcut;
use ui_kit::ui::player::compose;
use ui_core::preferences::media::ChatMedals;
use ui_kit::ui::{self, Palette, feedback::copy_button, player::input::focus_after_pointer};

use super::{ChatPost, LIKE_CONFIRMATION_DURATION, LiveView, Load, Pane, Selection};

impl LiveView {
    pub(crate) fn chat_panel(&mut self, cx: &Context<Self>) -> Div {
        let palette = self.palette;
        let ids = self.messages.chat(self.chat.shields()).map(|(id, _)| id).collect();
        self.chat.timeline.sync(ids);
        let state = &self.chat.session;
        let rank = state.pane == Some(Pane::Rank);
        let root = div()
            .size_full()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_hidden()
            .child(
                ui::player::sidebar_tabs(palette)
                    .px_2()
                    .pt_1()
                    .bg(palette.chrome_fill())
                    .child(ui::chip("live-chat-tab", "聊天", !rank, palette).on_click(cx.listener(
                        |view, event, window, cx| {
                            focus_after_pointer(event, &view.focus, window, cx);
                            if view.chat.session.pane == Some(Pane::Rank) {
                                view.toggle_chat_pane(Pane::Rank, window, cx);
                            }
                        },
                    )))
                    .child(ui::chip("live-rank", "贡献榜", rank, palette).on_click(cx.listener(
                        |view, event, window, cx| {
                            focus_after_pointer(event, &view.focus, window, cx);
                            if view.chat.session.pane != Some(Pane::Rank) {
                                view.toggle_chat_pane(Pane::Rank, window, cx);
                            }
                        },
                    )))
                    .when(!rank, |tabs| {
                        tabs.child(
                            div()
                                .flex()
                                .items_center()
                                .ml_auto()
                                .child(
                                    ui::page::icon_button("live-shields", IconName::Shield, "屏蔽")
                                        .selected(state.pane == Some(Pane::Shields))
                                        .aria_expanded(state.pane == Some(Pane::Shields))
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.toggle_chat_pane(Pane::Shields, window, cx)
                                        })),
                                )
                                .child(
                                    ui::page::icon_button("live-chat-clear", IconName::Trash, "清屏")
                                        .on_click(cx.listener(|view, event, window, cx| {
                                            focus_after_pointer(event, &view.focus, window, cx);
                                            view.clear_chat(cx);
                                            view.chat.session.selected = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    ui::page::icon_button(
                                        "live-chat-bottom",
                                        IconName::ArrowDown,
                                        "回到底部",
                                    )
                                    .on_click(cx.listener(
                                        |view, event, window, cx| {
                                            focus_after_pointer(event, &view.focus, window, cx);
                                            view.chat.timeline.state.set_follow_mode(FollowMode::Tail);
                                            cx.notify();
                                        },
                                    )),
                                ),
                        )
                    }),
            );
        if rank {
            return root.child(self.chat_pane(Pane::Rank, cx));
        }
        root.children(self.super_chat_strip(cx))
            .child(self.chat_messages(cx))
            .children(state.pane.map(|pane| self.chat_pane(pane, cx)))
            .children(
                state
                    .selected
                    .as_ref()
                    .map(|selection| self.chat_selection(selection, cx)),
            )
            .child(self.chat_composer(cx))
    }

    fn chat_messages(&self, cx: &Context<Self>) -> Div {
        let timeline = &self.chat.timeline;
        let viewport = div().relative().flex_1().min_h_0().min_w_0().px_1().py_1();
        if timeline.ids.is_empty() {
            return viewport
                .flex()
                .flex_col()
                .justify_end()
                .child(self.chat_caption("等待直播间弹幕…").text_xs().text_center().p_2());
        }
        let owner = cx.weak_entity();
        let messages = list(timeline.state.clone(), move |index, _, cx| {
            owner
                .update(cx, |view, cx| {
                    let id = *view.chat.timeline.ids.get(index)?;
                    let message = view.messages.chat_message(id)?;
                    Some(view.chat_row(id, message, cx).into_any_element())
                })
                .ok()
                .flatten()
                .unwrap_or_else(|| div().into_any_element())
        });
        viewport
            .child(messages.size_full())
            .child(Scrollbar::vertical(&timeline.state).id("live-chat-scrollbar"))
    }

    pub(crate) fn player_chat_editor(
        &self,
        width: f32,
        window: &Window,
        cx: &Context<Self>,
    ) -> compose::ToolbarEditor {
        let palette = self.palette.player();
        let editor = || {
            let unavailable = self.chat.session.main_client(true).err();
            compose::Editor {
                shortcut_hint: self.shortcut_hints.get(Shortcut::ComposeDanmaku),
                input: &self.chat.player_input,
                input_id: "live-player-chat-input",
                focus: &self.chat.player_focus.scope,
                unavailable: unavailable.as_deref(),
                busy: self.chat.session.send.is_some(),
                prefix: None,
                preview: None,
                palette,
            }
            .render(Self::send_player_chat, window, cx)
        };
        if width >= 600. {
            return compose::ToolbarEditor::Inline(editor().into_any_element());
        }
        let trigger = self
            .live_icon("live-edit-danmaku", "pencil", "编辑弹幕", Some(Shortcut::ComposeDanmaku), cx)
            .track_focus(&self.chat.player_focus.trigger)
            .on_click(cx.listener(|view, _, window, cx| view.focus_player_chat(window, cx)));
        let popup = compose::popup(
            trigger,
            self.editing_player_chat(window, cx).then(editor),
            (width - 24.).max(1.),
            px(0.),
            palette,
        );
        compose::ToolbarEditor::Trigger(popup.into_any_element())
    }

    fn chat_composer(&self, cx: &Context<Self>) -> Div {
        let palette = self.palette;
        let state = &self.chat.session;
        let status = state
            .feedback
            .as_deref()
            .or(state.trace_feedback.as_deref())
            .or(self.message_error());
        let medals_open = state.pane == Some(Pane::Medals);
        let worn = state
            .medals
            .list
            .ready()
            .and_then(|list| list.medals.iter().find(|medal| medal.wearing));
        div()
            .flex_none()
            .border_t_1()
            .border_color(palette.panel_border())
            .bg(palette.chrome_fill())
            .px_2()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .children(state.reply.as_ref().map(|(sender, _)| {
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        self.chat_caption(format!("回复 @{}", sender_label(sender)))
                            .flex_1()
                            .min_w_0()
                            .line_clamp(1),
                    )
                    .child(ui::page::icon_button("live-reply-cancel", IconName::X, "取消回复").on_click(
                        cx.listener(|view, event, window, cx| {
                            focus_after_pointer(event, &view.focus, window, cx);
                            if view.chat.session.send.is_none() {
                                view.chat.session.reply = None;
                                cx.notify();
                            }
                        }),
                    ))
            }))
            .child(
                Input::new(&self.chat.composer)
                    .small()
                    .accessibility_id("live-chat-input")
                    .suffix(
                        Button::new("live-emotes")
                            .small()
                            .ghost()
                            .icon(Icon::empty().path("iconoir/emoji-satisfied.svg").size(px(16.)))
                            .tooltip("表情")
                            .accessibility_label("表情")
                            .selected(state.pane == Some(Pane::Emotes))
                            .aria_expanded(state.pane == Some(Pane::Emotes))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.toggle_chat_pane(Pane::Emotes, window, cx)
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        ui::chip(
                            "live-medals",
                            if worn.is_some() { "" } else { "勋章" },
                            medals_open,
                            palette,
                        )
                        .rounded(px(6.))
                        .icon(IconName::Medal)
                        .tooltip("粉丝勋章")
                        .accessibility_label(worn.map_or_else(
                            || "粉丝勋章".into(),
                            |medal| format!("佩戴中：{} {}", medal.name, medal.level),
                        ))
                        .aria_expanded(medals_open)
                        .track_focus(&self.chat.medals_focus)
                        .children(
                            worn.map(|medal| {
                                self.medal_badge(&medal.name, u64::from(medal.level), true)
                            }),
                        )
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.toggle_chat_pane(Pane::Medals, window, cx)
                        })),
                    )
                    .child(
                        Button::new("live-send")
                            .small()
                            .primary()
                            .rounded(px(6.))
                            .min_w(px(60.))
                            .h(px(26.))
                            .label(if state.send.is_some() {
                                "发送中"
                            } else if state.send_confirmation.is_some() {
                                "已发送"
                            } else {
                                "发送"
                            })
                            .on_click(
                                cx.listener(|view, _, window, cx| view.send_sidebar_chat(window, cx)),
                            ),
                    ),
            )
            .children(status.map(|status| self.chat_caption(status.to_owned()).line_clamp(2)))
    }

    pub(crate) fn room_like_button(&self, cx: &Context<Self>) -> Div {
        let palette = self.palette;
        let state = &self.chat.session;
        let count = state.likes.pending.saturating_add(state.likes.sending);
        let like_label = if count > 0 {
            format!("点赞 ×{count}")
        } else {
            "点赞".into()
        };
        let confirmed_likes = state.likes.confirmed.as_ref().map(|(count, _)| {
            let count = self.chat_caption(format!("+{count}")).text_color(rgb(palette.accent));
            if cx.reduce_motion() {
                count.into_any_element()
            } else {
                count
                    .with_animation(
                        ("live-like-confirmation", state.likes.confirmation_id),
                        Animation::new(LIKE_CONFIRMATION_DURATION),
                        |count, progress| count.opacity(1. - progress * progress),
                    )
                    .into_any_element()
            }
        });
        div()
            .relative()
            .flex_none()
            .child(
                super::super::info::action_button("live-like")
                    .label(like_label)
                    .selected(count > 0)
                    .when(count > 0, |button| {
                        button
                            .bg(palette.soft_fill(0.15))
                            .text_color(rgb(palette.selection_ink()))
                    })
                    .icon(IconName::Heart)
                    .on_click(cx.listener(|view, event, window, cx| {
                        focus_after_pointer(event, &view.focus, window, cx);
                        view.like_room(window, cx);
                    })),
            )
            .children(confirmed_likes.map(|count| div().absolute().top_0().right_0().child(count)))
    }

    fn chat_row(&self, id: usize, message: &LiveDanmaku, cx: &Context<Self>) -> Stateful<Div> {
        let captured = message.clone();
        let anchor = self.info.as_ref().and_then(|info| info.anchor);
        let medal = message
            .medal
            .as_ref()
            .filter(|medal| match self.prefs.live_display.chat_medals {
                ChatMedals::All => true,
                ChatMedals::Lit => medal.lit,
                ChatMedals::Hidden => false,
            });
        let sender = message.sender.as_ref();
        let palette = self.palette;
        ui::page::interactive_row(("live-chat-row", id), palette)
            .flex()
            .flex_none()
            .gap_2()
            .items_start()
            .px_2()
            .py(px(2.))
            .on_mouse_down(
                gpui_kit::MouseButton::Right,
                cx.listener({
                    let message = captured.clone();
                    move |view, _, window, cx| view.select_chat_message(id, message.clone(), window, cx)
                }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_sm()
                    .line_height(px(18.))
                    .children(sender.map(|sender| {
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_1()
                            .text_xs()
                            .line_height(px(16.))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .min_w_0()
                                    .max_w_full()
                                    .truncate()
                                    .text_color(sender_color(sender.uid, palette))
                                    .child(sender_label(sender)),
                            )
                            .children(
                                (Some(sender.uid) == anchor)
                                    .then(|| ui::badge(palette, "主播", Some(palette.info), false)),
                            )
                            .children(
                                medal.map(|medal| self.medal_badge(&medal.name, medal.level, medal.lit)),
                            )
                            .children(message.reply_to.as_ref().map(|sender| {
                                div()
                                    .text_color(rgb(palette.muted))
                                    .child(format!("回复 @{}", sender_label(sender)))
                            }))
                    }))
                    .child(message_content(message)),
            )
            .child(ui::page::long_press_menu({
                let view = cx.weak_entity();
                let message = captured.clone();
                move |window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.select_chat_message(id, message.clone(), window, cx)
                    });
                }
            }))
            .child(ui::page::RowActions::default().child(
                ui::page::icon_button(("live-chat-menu", id), IconName::Ellipsis, "弹幕操作").on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.select_chat_message(id, captured.clone(), window, cx)
                    }),
                ),
            ))
    }

    fn select_chat_message(
        &mut self,
        row: usize,
        message: LiveDanmaku,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.chat.session.report.is_none() {
            self.chat.session.selected = Some(Selection::Menu { row, message });
            self.chat.session.pane = None;
            window.focus(&self.chat.selection_focus, cx);
            cx.notify();
        }
    }

    fn chat_selection(&self, selection: &Selection, cx: &Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let body = match selection {
            Selection::Menu { row, message } => {
                let captured = message.clone();
                let text = message.text.clone();
                let report = message.clone();
                div()
                    .flex()
                    .gap_1()
                    .flex_wrap()
                    .child(self.chat_button("live-message-info", "查看信息", false).on_click(
                        cx.listener(move |view, _, _, cx| {
                            view.chat.session.selected = Some(Selection::Info(captured.clone()));
                            cx.notify();
                        }),
                    ))
                    .child(copy_button(("live-copy-message", *row), "复制弹幕", text, |button| {
                        button.ghost().min_h_7().min_w(px(70.)).px_2()
                    }))
                    .children(message.sender.as_ref().map(|sender| {
                        let uid = sender.uid;
                        self.chat_button("live-sender-space", "发送者主页", false).on_click(
                            move |_, window, cx| {
                                window.dispatch_action(Box::new(OpenSpace(SpaceLink::home(uid))), cx)
                            },
                        )
                    }))
                    .children(message.sender.as_ref().map(|_| {
                        let message = message.clone();
                        self.chat_button("live-mention", "@ 发送者", false).on_click(
                            cx.listener(move |view, _, window, cx| view.mention(&message, window, cx)),
                        )
                    }))
                    .children(message.sender.as_ref().map(|sender| {
                        let user = ShieldUser { uid: sender.uid, name: sender.name.clone() };
                        self.chat_button("live-shield-sender", "屏蔽发送者", false).on_click(
                            cx.listener(move |view, _, window, cx| {
                                view.edit_live_shield(
                                    ShieldEdit::AddUser(user.clone()),
                                    None,
                                    window,
                                    cx,
                                )
                            }),
                        )
                    }))
                    .children(message.report.is_some().then(|| {
                        self.chat_button("live-report-message", "举报弹幕", false)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.chat.session.selected =
                                    Some(Selection::Report { message: report.clone(), reason: None });
                                cx.notify();
                            }))
                    }))
            }
            Selection::Info(message) => {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(message.sender.as_ref().map(|sender| {
                        self.chat_caption(format!("{} · UID {}", sender_label(sender), sender.uid))
                    }))
                    .children(message.medal.as_ref().map(|medal| {
                        self.chat_caption(format!("粉丝牌 {} {}", medal.name, medal.level))
                    }))
                    .children(
                        message
                            .id
                            .as_ref()
                            .map(|id| self.chat_caption(format!("弹幕编号 {id}"))),
                    )
                    .children(
                        message
                            .report
                            .as_ref()
                            .map(|report| self.chat_caption(format!("时间戳 {}", report.timestamp))),
                    )
                    .child(message_content(message))
            }
            Selection::Report { message, reason } => {
                let busy = self.chat.session.report.is_some();
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("选择举报原因"))
                    .child(self.chat_caption(message.text.clone()).line_clamp(2))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_1()
                            .children(ReportReason::ALL.into_iter().map(|choice| {
                                self.chat_button(
                                    ("live-report-reason", choice as usize),
                                    choice.label(),
                                    *reason == Some(choice),
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        if view.chat.session.report.is_none()
                                            && let Some(Selection::Report { reason, .. }) =
                                                &mut view.chat.session.selected
                                        {
                                            *reason = Some(choice);
                                            cx.notify();
                                        }
                                    },
                                ))
                            })),
                    )
                    .children(reason.filter(|_| !busy).map(|_| {
                        self.chat_button("live-confirm-report", "确认举报", true)
                            .on_click(cx.listener(|view, _, window, cx| view.report_chat(window, cx)))
                    }))
                    .children(busy.then(|| self.chat_caption("正在提交举报…")))
            }
        };
        div()
            .id("live-chat-selection")
            .track_focus(&self.chat.selection_focus)
            .flex_none()
            .border_t_1()
            .border_color(palette.panel_border())
            .px_3()
            .py_2()
            .flex()
            .items_start()
            .gap_2()
            .child(body.flex_1().min_w_0())
            .child(
                ui::page::icon_button("live-message-close", IconName::X, "关闭弹幕操作").on_click(
                    cx.listener(|view, event, window, cx| {
                        focus_after_pointer(event, &view.focus, window, cx);
                        view.dismiss_chat_message(window, cx);
                    }),
                ),
            )
    }

    fn chat_pane(&self, pane: Pane, cx: &Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let state = &self.chat.session;
        let retry = match pane {
            Pane::Emotes => matches!(state.emotes, Load::Failed(_)),
            Pane::Shields => matches!(state.shields, Load::Failed(_)),
            Pane::Medals => {
                matches!(state.medals.list, Load::Failed(_))
                    || matches!(state.medals.display, Load::Failed(_))
            }
            Pane::Rank => matches!(state.rank, Load::Failed(_)),
        };
        let title = match pane {
            Pane::Emotes => "直播表情",
            Pane::Shields => "直播屏蔽规则",
            Pane::Medals => "粉丝勋章",
            Pane::Rank => "贡献榜",
        };
        let body = match pane {
            Pane::Emotes => self.show_load(&state.emotes, "加载表情", |emotes| {
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .children(emotes.is_empty().then(|| self.chat_caption("这个直播间没有可用表情")))
                    .children(emotes.iter().enumerate().map(|(index, emote)| {
                        let label = emote.label.clone();
                        let action = emote.action.clone();
                        let button = self
                            .chat_button(("live-emote", index), &emote.label, false)
                            .gap_1()
                            .children(emote.image.as_ref().map(|url| {
                                div()
                                    .size(px(22.))
                                    .child(ui::fitted_image(url.as_str(), ObjectFit::Contain))
                            }));
                        match action {
                            EmoteAction::Locked(reason) => button.disabled(true).tooltip(reason),
                            EmoteAction::Send(unique) => {
                                button.on_click(cx.listener(move |view, _, window, cx| {
                                    view.send_chat(ChatPost::Emote(unique.clone()), window, cx)
                                }))
                            }
                            EmoteAction::Insert => {
                                button.on_click(cx.listener(move |view, _, window, cx| {
                                    let draft = view.chat.composer.read(cx).value();
                                    let updated = format!("{draft}{label}");
                                    view.chat.composer.update(cx, |input, cx| {
                                        input.set_value(updated, window, cx);
                                        input.focus(window, cx);
                                    });
                                }))
                            }
                        }
                    }))
            }),
            Pane::Shields => self.shields_panel(cx),
            Pane::Medals => self.medals_panel(cx),
            Pane::Rank => self.rank_panel(cx),
        };
        let retry = retry.then(|| {
            self.chat_button("live-pane-retry", "重试", false).on_click(cx.listener(
                move |view, _, window, cx| {
                    view.load_pane(pane, window, cx);
                    cx.notify();
                },
            ))
        });
        let panel = div()
            .id(("live-chat-pane", pane as usize))
            .min_h_0()
            .overflow_y_scroll();
        if pane == Pane::Rank {
            return panel.flex_1().py_2().child(body).children(retry);
        }
        panel
            .track_focus(&self.chat.pane_focus)
            .max_h(px(238.))
            .flex_initial()
            .border_t_1()
            .border_color(palette.panel_border())
            .px_3()
            .py_2()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .items_center()
                    .mb_2()
                    .child(div().flex_1().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                    .children(retry)
                    .child(ui::page::icon_button("live-pane-close", IconName::X, "关闭面板").on_click(
                        cx.listener(move |view, _, window, cx| view.toggle_chat_pane(pane, window, cx)),
                    )),
            )
            .child(body)
    }

    fn shields_panel(&self, cx: &Context<Self>) -> Div {
        self.show_load(&self.chat.session.shields, "加载屏蔽规则", |rules| {
            let keywords = rules.keywords.iter();
            let users = rules.users.iter();
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(Input::new(&self.chat.shield_input).accessibility_id("live-shield-input"))
                .children(
                    self.chat
                        .session
                        .shield_input_error
                        .map(|error| self.chat_caption(error)),
                )
                .child(
                    div()
                        .flex()
                        .gap_1()
                        .child(self.chat_button("live-add-keyword", "添加关键词", false).on_click(
                            cx.listener(|view, _, window, cx| view.add_shield(false, window, cx)),
                        ))
                        .child(self.chat_button("live-add-user", "添加用户", false).on_click(
                            cx.listener(|view, _, window, cx| view.add_shield(true, window, cx)),
                        ))
                        .children(
                            self.chat
                                .session
                                .shield_write
                                .is_some()
                                .then(|| self.chat_caption("正在更新…")),
                        ),
                )
                .children(
                    (keywords.clone().next().is_none() && users.clone().next().is_none())
                        .then(|| self.chat_caption("没有屏蔽规则")),
                )
                .children(keywords.enumerate().map(|(index, keyword)| {
                    let edit = ShieldEdit::RemoveKeyword(keyword.clone());
                    self.shield_row(
                        ("live-delete-keyword", index),
                        format!("关键词 · {keyword}"),
                        edit,
                        cx,
                    )
                }))
                .children(users.enumerate().map(|(index, user)| {
                    let label = if user.name.is_empty() {
                        format!("UID {}", user.uid)
                    } else {
                        format!("{} · UID {}", user.name, user.uid)
                    };
                    self.shield_row(
                        ("live-delete-user", index),
                        label,
                        ShieldEdit::RemoveUser(user.clone()),
                        cx,
                    )
                }))
        })
    }

    fn shield_row(
        &self,
        id: (&'static str, usize),
        label: String,
        edit: ShieldEdit,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .flex()
            .gap_1()
            .items_center()
            .child(self.chat_caption(label).flex_1().min_w_0())
            .child(self.chat_button(id, "移除", false).on_click(cx.listener(
                move |view, _, window, cx| view.edit_live_shield(edit.clone(), None, window, cx),
            )))
    }

    fn medals_panel(&self, cx: &Context<Self>) -> Div {
        let panel = &self.chat.session.medals;
        let automatic = self.prefs.live_display.auto_wear_medal;
        let busy = panel.write.is_some() || panel.read_more.is_some();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_1()
                    .child(
                        self.chat_button(
                            "live-auto-wear",
                            if automatic {
                                "自动佩戴 · 开"
                            } else {
                                "自动佩戴 · 关"
                            },
                            automatic,
                        )
                        .on_click(cx.listener(|view, _, window, cx| view.toggle_auto_wear(window, cx))),
                    )
                    .children(
                        [
                            (ChatMedals::All, "显示全部粉丝牌"),
                            (ChatMedals::Lit, "只显示已点亮"),
                            (ChatMedals::Hidden, "隐藏粉丝牌"),
                        ]
                        .into_iter()
                        .enumerate()
                        .map(|(index, (setting, label))| {
                            self.chat_button(
                                ("live-chat-medals", index),
                                label,
                                self.prefs.live_display.chat_medals == setting,
                            )
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.edit_display(|display| display.chat_medals = setting, cx)
                            }))
                        }),
                    ),
            )
            .child(self.show_load(&panel.display, "加载勋章展示设置", |display| {
                div().flex().flex_wrap().gap_1().children(
                    [
                        (
                            MedalDisplayOption::HideProfile,
                            display.hide_profile,
                            "在个人空间隐藏直播勋章",
                        ),
                        (
                            MedalDisplayOption::OnlyWearing,
                            display.only_wearing,
                            "勋章墙仅展示佩戴中的勋章",
                        ),
                    ]
                    .into_iter()
                    .filter_map(|(option, value, label)| {
                        let value = value?;
                        Some(
                            self.chat_button(
                                ("medal-display", option as usize),
                                &format!("{label} · {}", if value { "开" } else { "关" }),
                                value,
                            )
                            .on_click(cx.listener(
                                move |view, _, window, cx| {
                                    view.change_medal_display(option, !value, window, cx)
                                },
                            )),
                        )
                    }),
                )
            }))
            .children(busy.then(|| self.chat_caption("正在更新勋章…")))
            .child(self.show_load(&panel.list, "加载粉丝勋章", |list| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(list.medals.is_empty().then(|| self.chat_caption("没有粉丝勋章")))
                    .children(list.medals.iter().enumerate().map(|(index, medal)| {
                        let target = (!medal.wearing).then_some(medal.id);
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(self.medal_badge(&medal.name, u64::from(medal.level), medal.wearing))
                            .child(self.chat_caption(medal.anchor_name.clone()).flex_1().min_w_0())
                            .child(
                                self.chat_button(
                                    ("live-wear-medal", index),
                                    if medal.wearing { "取下" } else { "佩戴" },
                                    false,
                                )
                                .on_click(cx.listener(
                                    move |view, _, window, cx| view.wear_medal(target, window, cx),
                                )),
                            )
                    }))
                    .children(list.next_page.map(|_| {
                        self.chat_button("live-medal-more", "加载更多", false).on_click(
                            cx.listener(|view, _, window, cx| view.load_more_medals(window, cx)),
                        )
                    }))
                    .children(panel.more_error.as_ref().map(|error| self.chat_caption(error.clone())))
            }))
    }

    fn rank_panel(&self, cx: &Context<Self>) -> Div {
        let state = &self.chat.session;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().flex().gap_1().flex_wrap().children(
                RankPeriod::ALL.into_iter().enumerate().map(|(index, period)| {
                    self.chat_button(("live-rank-period", index), period.label(), state.period == period)
                        .on_click(
                            cx.listener(move |view, _, window, cx| view.load_rank(period, window, cx)),
                        )
                }),
            ))
            .child(self.show_load(&state.rank, "加载贡献榜", |entries| {
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(entries.is_empty().then(|| self.chat_caption("当前榜单暂无数据")))
                    .children(entries.iter().enumerate().map(|(index, entry)| {
                        let name = entry
                            .name
                            .clone()
                            .or_else(|| entry.uid.map(|uid| format!("UID {uid}")))
                            .unwrap_or_else(|| "用户".into());
                        let score = entry.score.map(|score| score.to_string()).unwrap_or_default();
                        div()
                            .flex()
                            .gap_2()
                            .text_sm()
                            .items_center()
                            .child(self.chat_caption(format!("{}", index + 1)).w(px(24.)))
                            .child(div().flex_1().min_w_0().child(name))
                            .child(self.chat_caption(score))
                    }))
            }))
    }

    fn show_load<T>(&self, load: &Load<T>, action: &str, render: impl FnOnce(&T) -> Div) -> Div {
        match load {
            Load::Ready(data) => render(data),
            Load::Loading { .. } => self.chat_caption(format!("正在{action}…")),
            Load::Failed(error) => self.chat_caption(error.clone()),
            Load::Idle => div(),
        }
    }

    fn chat_button(&self, id: impl Into<gpui_kit::ElementId>, label: &str, primary: bool) -> Button {
        ui::button(id, label, primary)
            .when(!primary, |button| button.ghost())
            .min_h_7()
            .px_2()
    }

    fn chat_caption(&self, label: impl Into<gpui_kit::SharedString>) -> Div {
        ui::caption(self.palette).text_sm().child(label.into())
    }

    fn medal_badge(&self, name: &str, level: u64, lit: bool) -> Div {
        let palette = self.palette;
        let (fill, ink, divider): (Hsla, Hsla, Hsla) = if lit {
            let accent = Hsla::from(rgb(palette.selection_ink()));
            (
                palette.selection_fill().into(),
                accent,
                Hsla::from(palette.panel_border()).blend(
                    accent.opacity(palette.interface_alpha() * if level >= 20 { 0.35 } else { 0.16 }),
                ),
            )
        } else {
            (
                palette.subtle_fill().into(),
                rgb(palette.muted).into(),
                palette.panel_border().into(),
            )
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .overflow_hidden()
            .rounded(px(5.))
            .border_1()
            .border_color(divider)
            .bg(fill)
            .text_color(ink)
            .text_xs()
            .line_height(px(14.))
            .child(div().max_w(px(88.)).truncate().px_1().child(name.to_owned()))
            .child(
                div()
                    .border_l_1()
                    .border_color(divider)
                    .bg(fill.blend(ink.opacity(
                        palette.interface_alpha() * if lit && level >= 20 { 0.13 } else { 0.06 },
                    )))
                    .px_1()
                    .font_features(ui::tabular_numbers())
                    .child(level.to_string()),
            )
    }
}

fn sender_color(uid: NonZeroU64, palette: Palette) -> Hsla {
    let tones = [
        palette.accent,
        palette.success.ink,
        palette.warning.ink,
        palette.danger.ink,
        palette.meta,
    ];
    let tone = tones[(uid.get() % tones.len() as u64) as usize];
    Hsla::from(rgb(palette.muted)).blend(Hsla::from(rgb(tone)).opacity(0.64))
}

fn sender_label(sender: &DanmakuSender) -> String {
    if sender.name.is_empty() {
        format!("UID {}", sender.uid)
    } else {
        sender.name.clone()
    }
}

fn message_content(message: &LiveDanmaku) -> Div {
    if let Some(image) = &message.image {
        return div().size(px(46.)).child(ui::emote::image(image.as_str()));
    }
    if message.emotes.is_empty() {
        return div().child(message.text.clone());
    }
    let mut body = div().flex().flex_wrap().items_center();
    for part in message.parts() {
        body = match part {
            Part::Text(text) => body.child(text),
            Part::Emote { url, .. } => body.child(div().size(px(24.)).child(ui::emote::image(&url))),
        };
    }
    body
}
