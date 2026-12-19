use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use app_core::{
    accounts::{Account, Identity},
    links::LinkTarget,
    messages::{InboxEntry, MessageTarget, MessageBody, ServiceNotice, SessionGroup},
};
use gpui_kit::{
    Context, Div, FontWeight, ObjectFit, Window,
    assets::IconName,
    base::input::InputEvent,
    component::{
        Disableable, Icon, Selectable, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        input::{Input, Textarea},
        menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, rgb,
};

use crate::{MessageEvent, Screen};
use ui_kit::ui::{
    self,
    split::{HandleEdge, horizontal_split_handle},
};

use super::{Chat, ChatAction, ChatPane, Conversation, Load, Message, MessagesView, Peer, ReportReason};

const SESSION_ROW: &str = "session-row";
const CHAT_WIDTH: f32 = 800.;
const BUBBLE_WIDTH: f32 = 612.;

fn chat_column() -> Div {
    div().w_full().max_w(ui::rem(CHAT_WIDTH)).mx_auto().px_3()
}

impl MessagesView {
    pub(crate) fn inbox_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let (filter, _) = self.inbox.filter.get_or_insert_with(|| {
            let input = super::input("筛选会话…", window, cx);
            let events = cx.subscribe(&input, |view, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    view.inbox.matches = None;
                    view.inbox.entries.rows.reset(1);
                    cx.notify();
                }
            });
            (input, events)
        });
        let filter = filter.clone();
        let query = filter.read(cx).value().trim().to_lowercase();
        let matches = self.inbox.matches.get_or_insert_with(|| {
            self.inbox
                .entries
                .items
                .iter()
                .enumerate()
                .filter(|(_, entry)| matches_session(entry, &query))
                .map(|(index, _)| index)
                .collect()
        });
        let count = matches.len();
        if self.inbox.entries.rows.item_count() != count + 1 {
            let top = self.inbox.entries.rows.logical_scroll_top();
            self.inbox.entries.rows.reset(count + 1);
            self.inbox.entries.rows.scroll_to(top);
        }
        let assistant = self.assistant_view(cx);
        let chat = self.inbox.chat.as_ref().filter(|_| assistant.is_none());
        let has_detail = assistant.is_some() || chat.is_some();
        let narrow = self.layout.narrow();
        let list_width = self.layout.inbox_width();
        let touch = window.last_input_was_touch();
        let compact_rows = list_width < 300.;
        let width = px(list_width * self.layout.scale);
        div()
            .flex_1()
            .flex()
            .min_h_0()
            .min_w_0()
            .when(!narrow || !has_detail, |row| {
                let no_matches = count == 0 && !query.is_empty() && !self.inbox.entries.items.is_empty();
                let sessions = ui::virtual_list(
                    "session-list",
                    &self.inbox.entries.rows,
                    cx,
                    move |view, row, cx| {
                        let body = if row == count {
                            div()
                                .children(no_matches.then(|| view.caption("没有匹配的会话").px_2()))
                                .child(view.list_status(
                                    &view.inbox.entries,
                                    "暂无会话",
                                    "加载更多会话",
                                    "more-sessions",
                                    Self::load_inbox,
                                    cx,
                                ))
                        } else {
                            let index = *view.inbox.matches.as_ref()?.get(row)?;
                            view.inbox_row(
                                index,
                                view.inbox.entries.items.get(index)?,
                                compact_rows,
                                touch,
                                cx,
                            )
                        };
                        Some(
                            div()
                                .px_3()
                                .pb_1()
                                .when(row == 0, |row| row.pt_3())
                                .child(body)
                                .into_any_element(),
                        )
                    },
                );
                row.child(
                    div()
                        .flex()
                        .flex_col()
                        .min_h_0()
                        .min_w_0()
                        .relative()
                        .when(narrow, |column| column.flex_1())
                        .when(!narrow, |column| column.w(width).flex_none())
                        .child(div().px_3().pt_3().child(ui::page::search_input(&filter, cx).w_full()))
                        .child(sessions.when(!narrow, |list| list.mr(px(5.))))
                        .when(!narrow, |column| {
                            column.child(horizontal_split_handle(
                                "inbox-divider",
                                width,
                                HandleEdge::Trailing,
                                self.palette,
                                window,
                                cx,
                                |view, width, _, cx| {
                                    if view.layout.resize_inbox(*width) {
                                        cx.notify();
                                    }
                                },
                            ))
                        }),
                )
            })
            .children(assistant)
            .children(chat.map(|chat| self.chat_view(chat, cx)))
            .when(!narrow && !has_detail, |row| {
                row.child(
                    div()
                        .flex_1()
                        .flex()
                        .justify_center()
                        .items_center()
                        .child(self.caption("选择会话或在通讯录中发起私信")),
                )
            })
    }

    pub(crate) fn inbox_group_controls(&self, cx: &Context<Self>) -> Option<Div> {
        let in_group = self.inbox.group != SessionGroup::MAIN;
        let menu = self.inbox.menu.as_ref();
        (in_group || menu.is_some_and(|menu| menu.clear)).then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .when(in_group, |controls| {
                    controls
                        .child(
                            Button::new("return-to-main-inbox")
                                .icon(IconName::ArrowLeft)
                                .ghost()
                                .tooltip("返回会话")
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.open_group(SessionGroup::MAIN, "会话".into(), cx)
                                })),
                        )
                        .child(self.title(self.inbox.title.clone()))
                })
                .children(menu.filter(|menu| menu.clear).map(|_| {
                    self.write_button("clear-group", "清空会话")
                        .on_click(cx.listener(|view, _, window, cx| view.act_on_group(true, window, cx)))
                }))
        })
    }

    pub(crate) fn mark_group_read_button(&self, cx: &Context<Self>) -> Option<Button> {
        self.inbox.menu.as_ref().filter(|menu| menu.read_all).map(|_| {
            self.write_button("mark-group-read", "一键已读")
                .ghost()
                .icon(IconName::CheckCheck)
                .on_click(cx.listener(|view, _, window, cx| view.act_on_group(false, window, cx)))
        })
    }

    fn inbox_row(
        &self,
        index: usize,
        entry: &InboxEntry,
        compact: bool,
        touch: bool,
        cx: &Context<Self>,
    ) -> Div {
        let (name, avatar, preview, count, selected) = match entry {
            InboxEntry::Conversation(conversation) => (
                &conversation.name,
                conversation.avatar.as_ref(),
                &conversation.preview,
                conversation.unread,
                matches!(self.screen, Screen::Inbox)
                    && self
                        .inbox
                        .chat
                        .as_ref()
                        .is_some_and(|chat| chat.peer.id == conversation.id),
            ),
            InboxEntry::Group { title, preview, avatar, unread, .. } => {
                (title, avatar.as_ref(), preview, *unread, false)
            }
            InboxEntry::Link { title, preview, avatar, unread, target } => {
                let unread = match target {
                    MessageTarget::Notices(kind) => {
                        self.unread_counts().map_or(*unread, |counts| counts.for_notice(*kind))
                    }
                    _ => *unread,
                };
                (title, avatar.as_ref(), preview, unread, false)
            }
        };
        let time = match entry {
            InboxEntry::Conversation(conversation) if conversation.timestamp > 0 => {
                local_time(conversation.timestamp).map(|time| {
                    if time.date_naive() == chrono::Local::now().date_naive() {
                        time.format("%H:%M").to_string()
                    } else {
                        time.format("%m-%d").to_string()
                    }
                })
            }
            _ => None,
        };
        let menu = match entry {
            InboxEntry::Conversation(conversation) => Some(self.conversation_menu(conversation, cx)),
            _ => None,
        };
        let metadata = div()
            .flex()
            .flex_none()
            .flex_col()
            .items_end()
            .gap_1()
            .children((time.is_some() || menu.is_some()).then(|| {
                div()
                    .relative()
                    .w(px(44.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_end()
                    .children(time.filter(|_| !touch || menu.is_none()).map(|time| {
                        div()
                            .when(menu.is_some(), |time| {
                                time.group_hover(SESSION_ROW, |time| time.opacity(0.))
                            })
                            .child(self.caption(time).whitespace_nowrap())
                    }))
                    .children(menu.clone().map(|menu| {
                        div()
                            .absolute()
                            .right_0()
                            .top_0()
                            .opacity(if touch { 1. } else { 0. })
                            .group_hover(SESSION_ROW, |actions| actions.opacity(1.))
                            .child(
                                ui::page::icon_button(
                                    ("session-actions", index),
                                    IconName::Ellipsis,
                                    "会话操作",
                                )
                                .disabled(self.work.is_some())
                                .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, menu),
                            )
                    }))
            }))
            .children((count > 0).then(|| {
                ui::badge(
                    self.palette,
                    if count > 99 {
                        "99+".into()
                    } else {
                        count.to_string()
                    },
                    Some(self.palette.info),
                    false,
                )
                .whitespace_nowrap()
            }));
        let scale = self.layout.scale;
        let avatar_size = px(if compact { 32. } else { 36. } * scale);
        let entry = entry.clone();
        let row = div()
            .id((SESSION_ROW, index))
            .group(SESSION_ROW)
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .min_w_0()
            .flex_1()
            .flex()
            .gap_2()
            .items_center()
            .p_2()
            .when(compact, |row| row.px_1().gap_1())
            .rounded_md()
            .min_h(px(64. * scale))
            .when(selected, |row| row.bg(self.palette.selection_fill()))
            .when(!selected, |row| row.hover(|style| style.bg(self.palette.hover_fill())))
            .child(self.avatar(avatar, name).size(avatar_size))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(compact, |details| details.gap(px(2. * scale)))
                    .child(self.title(name.clone()).truncate())
                    .child(self.caption(preview.clone()).truncate()),
            )
            .child(metadata)
            .on_click(cx.listener(move |view, _, window, cx| match &entry {
                InboxEntry::Conversation(conversation) => {
                    view.open_chat(Peer::from(conversation), window, cx);
                }
                InboxEntry::Group { group, title, .. } => view.open_group(*group, title.clone(), cx),
                InboxEntry::Link { target, .. } => view.open_target(target, window, cx),
            }));
        if let Some(menu) = menu.filter(|_| self.work.is_none()) {
            div().child(row.context_menu(menu))
        } else {
            div().child(row)
        }
    }

    fn conversation_menu(
        &self,
        conversation: &Conversation,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + Clone + use<> {
        let id = conversation.id;
        let view = cx.weak_entity();
        let actions = [
            ("标记已读", ChatAction::Read),
            (
                if conversation.pinned {
                    "取消置顶"
                } else {
                    "置顶"
                },
                ChatAction::Pin(!conversation.pinned),
            ),
            (
                if conversation.muted {
                    "取消免打扰"
                } else {
                    "设为免打扰"
                },
                ChatAction::Mute(!conversation.muted),
            ),
            ("删除会话", ChatAction::Remove),
        ];
        move |mut menu, _, _| {
            for (label, action) in actions {
                if !id.is_direct() && matches!(action, ChatAction::Mute(_)) {
                    continue;
                }
                let view = view.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = view.update(cx, |view, cx| view.act_on_chat(id, action, window, cx));
                }));
            }
            menu
        }
    }

    fn chat_view(&self, chat: &Chat, cx: &Context<Self>) -> Div {
        let profile = app_core::links::LinkTarget::user_home(chat.peer.id.uid()).to_string();
        let header = chat_column()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .py_2()
            .flex_none()
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(self.layout.narrow().then(|| {
                        Button::new("close-chat")
                            .ghost()
                            .icon(IconName::ArrowLeft)
                            .tooltip("返回会话")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.inbox.chat = None;
                                cx.notify();
                            }))
                    }))
                    .child(
                        self.avatar(chat.peer.avatar.as_ref(), &chat.peer.name)
                            .size(ui::rem(30.)),
                    )
                    .when(chat.peer.id.is_direct(), |info| {
                        info.child(
                            Button::new("chat-peer")
                                .ghost()
                                .min_w_0()
                                .flex_shrink(1.)
                                .label(chat.peer.name.clone())
                                .on_click(cx.listener(move |_, _, _, cx| {
                                    cx.emit(MessageEvent::Open(profile.clone()))
                                })),
                        )
                    })
                    .when(!chat.peer.id.is_direct(), |info| {
                        info.child(self.title(chat.peer.name.clone()).truncate())
                    }),
            )
            .child(match chat.pane {
                ChatPane::Messages => {
                    ui::page::icon_button("chat-settings", IconName::Settings, "聊天设置")
                        .on_click(cx.listener(|view, _, _, cx| view.load_chat_settings(cx)))
                }
                _ => ui::page::icon_button("return-to-chat", IconName::ArrowLeft, "返回聊天")
                    .on_click(cx.listener(|view, _, _, cx| view.close_chat_pane(cx))),
            });
        div()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .flex()
            .flex_col()
            .bg(self.palette.surface_fill())
            .child(header)
            .child(self.divider())
            .child(match &chat.pane {
                ChatPane::Messages => self.chat_history(chat, cx),
                ChatPane::Settings(settings) => self.chat_settings_view(chat, settings, cx),
                ChatPane::Report { message, reason, details } => {
                    let kind = if message.is_some() {
                        "举报消息"
                    } else {
                        "举报聊天对象"
                    };
                    div()
                        .flex_1()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .child(self.title(kind))
                        .child(div().flex().flex_wrap().gap_1().children(
                            ReportReason::ALL.into_iter().enumerate().map(|(index, option)| {
                                Button::new(("chat-report-reason", index))
                                    .label(option.label())
                                    .selected(*reason == option)
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        if let Some(Chat {
                                            pane: ChatPane::Report { reason, .. }, ..
                                        }) = &mut view.inbox.chat
                                        {
                                            *reason = option;
                                            cx.notify();
                                        }
                                    }))
                            }),
                        ))
                        .child(Input::new(details))
                        .child(
                            self.write_button("submit-chat-report", "提交举报").primary().on_click(
                                cx.listener(|view, _, window, cx| view.submit_report(window, cx)),
                            ),
                        )
                }
            })
    }

    fn chat_history(&self, chat: &Chat, cx: &Context<Self>) -> Div {
        let Some(client) = self.client.as_ref().ok().and_then(Option::as_ref) else {
            return ui::notice(self.palette, "无法读取聊天记录", Some("请先登录主账号。"));
        };
        let account = client.account();
        let own_avatar = self
            .accounts
            .read(cx)
            .summary(Identity::Saved(account.mid))
            .and_then(|profile| profile.avatar.as_ref());
        let own_avatar = own_avatar.cloned();
        let account = account.clone();
        let can_send = chat.picture.is_some() || !chat.composer.read(cx).value().trim().is_empty();
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(ui::virtual_list(
                "conversation-history",
                &chat.messages.rows,
                cx,
                move |view, row, cx| {
                    let chat = view.inbox.chat.as_ref()?;
                    let wrap = chat_column().pb_3();
                    if row == 0 {
                        return Some(
                            wrap.pt_3()
                                .flex()
                                .justify_center()
                                .child(view.list_status(
                                    &chat.messages,
                                    "暂无私信",
                                    "更早的消息",
                                    "older-messages",
                                    Self::load_history,
                                    cx,
                                ))
                                .into_any_element(),
                        );
                    }
                    let index = row - 1;
                    let message = chat.messages.items.get(index)?;
                    let previous = index.checked_sub(1).map(|i| chat.messages.items[i].timestamp);
                    let separate_time =
                        !matches!(message.body, MessageBody::Service(_) | MessageBody::System(_));
                    Some(
                        wrap.flex()
                            .flex_col()
                            .gap_2()
                            .when(separate_time, |row| {
                                row.children(
                                    time_separator(previous, message.timestamp)
                                        .map(|time| view.caption(time).text_xs().self_center()),
                                )
                            })
                            .child(view.message_row(
                                index,
                                (&account, own_avatar.as_ref()),
                                chat.peer.avatar.as_ref(),
                                chat,
                                message,
                                cx,
                            ))
                            .into_any_element(),
                    )
                },
            ))
            .child(
                chat_column()
                    .flex_none()
                    .pt_1()
                    .pb_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(chat.emoji_open.then(|| self.emote_picker(chat, cx)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .rounded_lg()
                            .bg(self.palette.subtle_fill().opacity(0.32))
                            .border_1()
                            .border_color(self.palette.panel_border())
                            .child(
                                Textarea::new(&chat.composer)
                                    .appearance(false)
                                    .accessibility_id("message-editor"),
                            )
                            .children(chat.picture.as_ref().map(|path| {
                                let name = path
                                    .file_name()
                                    .unwrap_or(path.as_os_str())
                                    .to_string_lossy()
                                    .into_owned();
                                div()
                                    .flex()
                                    .gap_2()
                                    .items_center()
                                    .px_2()
                                    .child(self.caption(name).truncate())
                                    .child(
                                        ui::page::icon_button(
                                            "remove-message-picture",
                                            IconName::X,
                                            "移除图片",
                                        )
                                        .on_click(cx.listener(
                                            |view, _, _, cx| {
                                                if let Some(chat) = &mut view.inbox.chat {
                                                    chat.picture = None;
                                                    cx.notify();
                                                }
                                            },
                                        )),
                                    )
                            }))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .p_1()
                                    .child(
                                        ui::page::icon_button(
                                            "message-picture",
                                            IconName::Image,
                                            "添加图片",
                                        )
                                        .disabled(self.work.is_some() || chat.picture_prompt.is_some())
                                        .on_click(cx.listener(|view, _, _, cx| view.choose_picture(cx))),
                                    )
                                    .child(
                                        Button::new("message-emoji")
                                            .ghost()
                                            .small()
                                            .icon(
                                                Icon::empty()
                                                    .path("iconoir/emoji-satisfied.svg")
                                                    .size(px(16.)),
                                            )
                                            .tooltip("表情")
                                            .accessibility_label("表情")
                                            .selected(chat.emoji_open)
                                            .on_click(
                                                cx.listener(|view, _, _, cx| view.toggle_emotes(cx)),
                                            ),
                                    )
                                    .child(div().flex_1().min_w_0())
                                    .when(self.layout.chat_width() >= 400., |row| {
                                        row.child(self.caption("Shift + Enter 换行").text_xs().mr_1())
                                    })
                                    .child(
                                        Button::new("send-message")
                                            .small()
                                            .when(can_send && self.work.is_none(), |button| {
                                                button.primary()
                                            })
                                            .label(if chat.picture.is_some() {
                                                "发送图片"
                                            } else {
                                                "发送"
                                            })
                                            .disabled(!can_send || self.work.is_some())
                                            .on_click(cx.listener(|view, _, window, cx| {
                                                view.send_chat(window, cx)
                                            })),
                                    ),
                            ),
                    ),
            )
    }

    fn emote_picker(&self, chat: &Chat, cx: &Context<Self>) -> Div {
        match chat.emotes.as_ref() {
            Some(Load::Ready(emotes)) if emotes.is_empty() => self.caption("暂无表情"),
            Some(Load::Ready(emotes)) => {
                div().child(div().id("message-emotes").max_h(px(152.)).overflow_y_scroll().child(
                    div().flex().flex_wrap().gap_2().children(emotes.iter().enumerate().map(
                        |(index, emote)| {
                            let token = emote.token.clone();
                            div()
                                .id(("chat-emote", index))
                                .focusable()
                                .tab_stop(true)
                                .cursor_pointer()
                                .size(px(40.))
                                .rounded_md()
                                .p_1()
                                .hover(|style| style.bg(self.palette.hover_fill()))
                                .child(ui::cover(Some(&emote.url), ObjectFit::Contain))
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    if let Some(chat) = &view.inbox.chat {
                                        chat.composer.update(cx, |input, cx| {
                                            input.insert(token.clone(), window, cx);
                                            input.focus(window, cx);
                                        });
                                        cx.notify();
                                    }
                                }))
                        },
                    )),
                ))
            }
            Some(Load::Failed(error)) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(self.caption(error.to_string()))
                .child(
                    self.refresh_button("retry-message-emotes", "重试")
                        .on_click(cx.listener(|view, _, _, cx| view.load_emotes(cx))),
                ),
            _ => self.caption("正在加载表情…"),
        }
    }

    fn message_row(
        &self,
        index: usize,
        (account, own_avatar): (&Account, Option<&String>),
        peer_avatar: Option<&String>,
        chat: &Chat,
        message: &Message,
        cx: &Context<Self>,
    ) -> Div {
        let owner = account.mid;
        let own = message.sender == Some(owner);
        let id = chat.peer.id;
        let recall = message.can_recall(owner);
        let report = message.can_report(owner);
        let key = message.key.filter(|_| message.owner == owner);
        let target = message.clone();
        let view = cx.weak_entity();
        let menu =
            move |mut menu: gpui_kit::component::menu::PopupMenu,
                  _: &mut gpui_kit::Window,
                  _: &mut gpui_kit::Context<gpui_kit::component::menu::PopupMenu>| {
                if let Some(key) = key {
                    let view = view.clone();
                    menu = menu.item(PopupMenuItem::new("删除").on_click(move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| {
                            view.delete_local_message(owner, id, key, window, cx)
                        });
                    }));
                }
                if recall {
                    let view = view.clone();
                    let message = target.clone();
                    menu = menu.item(PopupMenuItem::new("撤回").on_click(move |_, window, cx| {
                        let _ = view
                            .update(cx, |view, cx| view.recall_message(id, message.clone(), window, cx));
                    }));
                }
                if report {
                    let view = view.clone();
                    let message = target.clone();
                    menu = menu.item(PopupMenuItem::new("举报消息").on_click(move |_, window, cx| {
                        let _ = view
                            .update(cx, |view, cx| view.open_report(Some(message.clone()), window, cx));
                    }));
                }
                menu
            };
        let system = matches!(message.body, MessageBody::System(_));
        let service = matches!(message.body, MessageBody::Service(_));
        let bubble = div()
            .id(("chat-message", index))
            .min_w_0()
            .max_w_full()
            .flex()
            .when(system, |row| {
                row.flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap_x_2()
                    .gap_y_1()
                    .py_1()
                    .text_color(rgb(self.palette.muted))
                    .text_xs()
                    .children(
                        time_separator(None, message.timestamp).map(|time| self.caption(time).text_xs()),
                    )
            })
            .when(!system, |row| {
                row.flex_col()
                    .px_3()
                    .py_2()
                    .rounded_lg()
                    .when(service, |row| {
                        row.w_full().py_3().border_1().border_color(self.palette.panel_border())
                    })
                    .when(own, |row| row.bg(self.palette.selection_fill()))
                    .when(!own, |row| {
                        row.bg(self.palette.subtle_fill().opacity(if service { 0.38 } else { 0.78 }))
                    })
            })
            .when_some(local_time(message.timestamp), |bubble, time| {
                let time = time.format("%Y-%m-%d %H:%M:%S").to_string();
                bubble.managed_tooltip(move |window, cx| Tooltip::new(time.clone()).build(window, cx))
            })
            .child(self.message_body(Some((chat, message)), &message.body, cx));
        let bubble = if (key.is_some() || recall || report) && self.work.is_none() {
            bubble.context_menu(menu).into_any_element()
        } else {
            bubble.into_any_element()
        };
        if system {
            return div().flex().justify_center().child(bubble);
        }
        let avatar = if own {
            self.avatar(own_avatar, &account.name)
        } else if id.is_direct() && message.sender == Some(id.uid()) {
            self.avatar(peer_avatar, &chat.peer.name)
        } else {
            ui_account::avatar(None, px(36.), self.palette)
        };
        let avatar = avatar.size(ui::rem(30.));
        let content = div()
            .min_w_0()
            .max_w(ui::rem(BUBBLE_WIDTH))
            .when(service, |column| column.flex_1())
            .flex()
            .flex_col()
            .child(bubble);
        let row = div().flex_none().flex().items_start().gap_2();
        if own {
            row.justify_end().child(content).child(avatar)
        } else {
            row.child(avatar).child(content)
        }
    }

    pub(super) fn message_body(
        &self,
        chat: Option<(&Chat, &Message)>,
        body: &MessageBody,
        cx: &Context<Self>,
    ) -> Div {
        match body {
            MessageBody::Service(notice) => self.service_notice(notice, chat, cx),
            MessageBody::System(parts) => {
                div().min_w_0().text_center().child(self.system_body(parts, cx))
            }
            MessageBody::Text(text) => self.message_text(chat.map(|(chat, _)| chat), text, cx),
            MessageBody::Image { url, width, height } => {
                let ratio = (*width as f32 / (*height).max(1) as f32).clamp(0.45, 2.5);
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .w(px((200. * ratio).min(320.)))
                            .h(px((200. / ratio).min(224.)))
                            .max_w_full()
                            .rounded_md()
                            .overflow_hidden()
                            .child(ui::fitted_image(url, ObjectFit::Contain)),
                    )
                    .child(self.content_button(url.clone(), "查看原图", cx))
            }
            MessageBody::Card { title, description, cover, target, expired } => {
                let video = matches!(
                    target,
                    Some(MessageTarget::Content(LinkTarget::Video(_) | LinkTarget::VideoComment(..)))
                );
                let card = div()
                    .id("message-card")
                    .when_some(target.clone(), |card, target| {
                        card.focusable()
                            .tab_stop(true)
                            .cursor_pointer()
                            .hover(|style| style.bg(self.palette.selection_fill()))
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.open_target(&target, window, cx)
                            }))
                    })
                    .flex()
                    .gap_3()
                    .items_center()
                    .min_w_0()
                    .children(cover.as_ref().map(|cover| {
                        ui::page::attachment_cover(
                            cover,
                            video.then_some(ui::page::AttachmentBadge::Play),
                        )
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(self.title(title.clone()).text_sm().line_clamp(2))
                            .children(
                                (!description.is_empty())
                                    .then(|| self.caption(description.clone()).text_xs().truncate()),
                            )
                            .children((*expired).then(|| self.caption("该内容已失效")))
                            .children(
                                (!*expired && target.is_none()).then(|| self.caption("链接不可用")),
                            )
                            .children(
                                matches!(target, Some(MessageTarget::Web(_)))
                                    .then(|| self.caption("在浏览器打开 ↗")),
                            ),
                    );
                div().child(card)
            }
            MessageBody::Recalled => self.caption("消息已撤回"),
            MessageBody::Unsupported => self.caption("暂不支持显示此消息"),
        }
    }

    fn target_button(
        &self,
        index: usize,
        label: &str,
        target: &MessageTarget,
        cx: &Context<Self>,
    ) -> Button {
        let target = target.clone();
        Button::new(("message-action", index))
            .custom(ui::page::soft_accent_colors(self.palette, cx))
            .small()
            .label(label.to_owned())
            .max_w_full()
            .when(matches!(target, MessageTarget::Web(_)), |button| {
                button.icon(IconName::ExternalLink)
            })
            .on_click(cx.listener(move |view, _, window, cx| view.open_target(&target, window, cx)))
    }

    fn service_notice(
        &self,
        notice: &ServiceNotice,
        chat: Option<(&Chat, &Message)>,
        cx: &Context<Self>,
    ) -> Div {
        let key = chat.and_then(|(_, msg)| msg.key);
        let expanded =
            chat.is_none_or(|(chat, msg)| msg.key.is_none_or(|key| chat.expanded.contains(&key)));
        let time = chat.and_then(|(_, message)| time_separator(None, message.timestamp));
        let mut card = div()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_2()
            .text_sm()
            .when(!notice.title.is_empty() || time.is_some(), |card| {
                card.child(
                    div()
                        .min_w_0()
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap_2()
                        .when(!notice.title.is_empty(), |row| {
                            row.child(
                                self.title(notice.title.clone())
                                    .min_w_0()
                                    .text_size(ui::rem(14.))
                                    .line_height(ui::rem(20.)),
                            )
                        })
                        .children(time.map(|time| {
                            self.caption(time)
                                .text_xs()
                                .flex_none()
                                .line_height(ui::rem(20.))
                                .font_features(ui::tabular_numbers())
                        })),
                )
            })
            .when(!notice.text.is_empty(), |card| {
                card.child(
                    div()
                        .text_color(rgb(self.palette.ink).opacity(0.86))
                        .line_height(ui::rem(20.))
                        .child(notice.text.clone()),
                )
            });
        if !notice.details.is_empty() {
            if let Some(key) = key {
                card = card.child(
                    div().flex().child(
                        Button::new("service-details")
                            .small()
                            .custom(
                                ButtonCustomVariant::new(cx)
                                    .foreground(rgb(self.palette.muted).into())
                                    .hover_foreground(rgb(self.palette.ink).into())
                                    .hover(self.palette.hover_fill().into()),
                            )
                            .icon(if expanded {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .label(if expanded { "收起明细" } else { "展开明细" })
                            .on_click(cx.listener(move |view, _, _, cx| {
                                if let Some(chat) = &mut view.inbox.chat {
                                    if !chat.expanded.remove(&key) {
                                        chat.expanded.insert(key);
                                    }
                                    cx.notify();
                                }
                            })),
                    ),
                );
            }
            if expanded {
                card = card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(self.palette.subtle_fill().opacity(0.55))
                        .children(notice.details.iter().map(|(label, text)| {
                            div()
                                .flex()
                                .items_start()
                                .gap_2()
                                .min_w_0()
                                .when(!label.is_empty(), |row| {
                                    row.child(self.caption(label.clone()).w(ui::rem(78.)).flex_none())
                                })
                                .child(div().flex_1().min_w_0().child(text.clone()))
                        })),
                );
            }
        }
        card.when(!notice.actions.is_empty(), |card| {
            card.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .children(notice.actions.iter().enumerate().map(|(index, action)| {
                        self.target_button(index, &action.label, &action.target, cx)
                    })),
            )
        })
        .when(notice.unavailable, |card| card.child(self.caption("链接不可用")))
    }

    fn chat_settings_view(
        &self,
        chat: &Chat,
        settings: &Load<app_core::messages::ChatSettings>,
        cx: &Context<Self>,
    ) -> Div {
        let id = chat.peer.id;
        let list = match settings {
            Load::Loading => self.caption("正在加载聊天设置…"),
            Load::Failed(error) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(self.caption(error.to_string()))
                .child(
                    self.refresh_button("retry-chat-settings", "重试")
                        .on_click(cx.listener(|view, _, _, cx| view.load_chat_settings(cx))),
                ),
            Load::Ready(settings) => {
                let options = [
                    ("内容推送", settings.push.map(|push| (push, ChatAction::Push(!push)))),
                    (
                        "免打扰",
                        id.is_direct()
                            .then_some((settings.muted, ChatAction::Mute(!settings.muted))),
                    ),
                    ("置顶会话", Some((settings.pinned, ChatAction::Pin(!settings.pinned)))),
                    (
                        "拉黑聊天对象",
                        id.is_direct()
                            .then_some((settings.blocked, ChatAction::Block(!settings.blocked))),
                    ),
                ];
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(options.into_iter().enumerate().filter_map(|(index, (label, state))| {
                        let (enabled, action) = state?;
                        Some(
                            div()
                                .flex()
                                .gap_4()
                                .items_center()
                                .justify_between()
                                .p_2()
                                .child(label)
                                .child(
                                    self.write_button(
                                        ("chat-setting", index),
                                        if enabled { "已开启" } else { "已关闭" },
                                    )
                                    .selected(enabled)
                                    .on_click(cx.listener(
                                        move |view, _, window, cx| {
                                            view.act_on_chat(id, action, window, cx)
                                        },
                                    )),
                                ),
                        )
                    }))
            }
        };
        div().flex_1().min_h_0().flex().flex_col().child(
            self.scroll_panel(
                "conversation-settings",
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(self.title("聊天设置").text_lg().font_weight(FontWeight::BOLD))
                    .child(list)
                    .child(self.divider())
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap_2()
                            .when(id.is_direct(), |row| {
                                row.child(
                                    self.write_button("report-chat-peer", "举报聊天对象").on_click(
                                        cx.listener(|view, _, window, cx| {
                                            view.open_report(None, window, cx)
                                        }),
                                    ),
                                )
                            })
                            .child(self.write_button("delete-open-chat", "删除会话").on_click(
                                cx.listener(move |view, _, window, cx| {
                                    view.act_on_chat(id, ChatAction::Remove, window, cx)
                                }),
                            )),
                    ),
            ),
        )
    }
}

fn matches_session(entry: &InboxEntry, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    let (name, preview) = match entry {
        InboxEntry::Conversation(conversation) => (&conversation.name, &conversation.preview),
        InboxEntry::Group { title, preview, .. } | InboxEntry::Link { title, preview, .. } => {
            (title, preview)
        }
    };
    name.to_lowercase().contains(query) || preview.to_lowercase().contains(query)
}

fn local_time(seconds: u64) -> Option<chrono::DateTime<chrono::Local>> {
    chrono::DateTime::from_timestamp_secs(i64::try_from(seconds).ok()?)
        .map(|time| time.with_timezone(&chrono::Local))
}

pub(super) fn time_separator(previous: Option<u64>, timestamp: u64) -> Option<String> {
    const GROUP_INTERVAL_SECONDS: u64 = 5 * 60;
    let time = local_time(timestamp).filter(|_| timestamp > 0)?;
    if let Some(previous) = previous
        && timestamp.saturating_sub(previous) <= GROUP_INTERVAL_SECONDS
        && local_time(previous).is_some_and(|previous| previous.date_naive() == time.date_naive())
    {
        return None;
    }
    use chrono::Datelike;
    let today = chrono::Local::now().date_naive();
    let format = if time.date_naive() == today {
        "今天 %H:%M"
    } else if time.year() == today.year() {
        "%-m月%-d日 %H:%M"
    } else {
        "%Y年%-m月%-d日 %H:%M"
    };
    Some(time.format(format).to_string())
}
