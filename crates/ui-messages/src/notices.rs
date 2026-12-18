use app_core::{
    links::LinkTarget,
    messages::{LikeActor, LikeCursor, NoticeCursor, NoticeKind, NoticeSubject, Notification},
};
use chrono::{Datelike, Local};
use gpui_kit::{
    AnyElement, App, Context, Div, FontWeight, IntoElement, ObjectFit, RenderOnce, Window,
    assets::IconName,
    component::{
        Disableable, Icon, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
    },
    div,
    prelude::*,
    px, rgb,
};

use ui_kit::ui;

use super::{MessageEvent, MessagesView, Paged, Screen};

mod system;

const NOTICE_WIDTH: f32 = 840.;

struct Likes {
    notice: Notification,
    people: Paged<LikeActor, LikeCursor>,
}

#[derive(IntoElement)]
struct NoticeTools {
    buttons: Vec<Button>,
}

impl RenderOnce for NoticeTools {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let focus = window
            .use_keyed_state("notice-tools-focus", cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        div()
            .id("notice-tools")
            .track_focus(&focus)
            .flex()
            .flex_none()
            .items_center()
            .opacity(if window.last_input_was_touch() || focus.contains_focused(window, cx) {
                1.
            } else {
                0.
            })
            .group_hover("notice-row", |tools| tools.opacity(1.))
            .children(self.buttons)
    }
}

fn short_notice_time(value: &str) -> &str {
    const MINUTE_END: usize = "0000-00-00 00:00".len();
    let value = if value.as_bytes().get(MINUTE_END) == Some(&b':') {
        value.get(..MINUTE_END).unwrap_or(value)
    } else {
        value
    };
    value.split_once('-').map_or(value, |(year, date)| {
        if year.parse::<i32>().ok() == Some(Local::now().year()) {
            date
        } else {
            value
        }
    })
}

fn reply_message<'a>(text: &'a str, owner: Option<&str>) -> &'a str {
    owner
        .filter(|name| !name.is_empty())
        .and_then(|name| {
            text.trim_start()
                .strip_prefix("回复")?
                .trim_start()
                .strip_prefix('@')?
                .strip_prefix(name)?
                .trim_start()
                .strip_prefix([':', '：'])
        })
        .map_or(text, str::trim_start)
}

pub(super) struct Notices {
    pub(super) kind: NoticeKind,
    entries: Paged<Notification, NoticeCursor>,
    likes: Option<Likes>,
}

impl MessagesView {
    pub(super) fn open_notices(&mut self, kind: NoticeKind, cx: &mut Context<Self>) {
        self.change_screen(
            Screen::Notices(Notices { kind, entries: Paged::default(), likes: None }),
            cx,
        );
        self.load_notices(true, cx);
    }

    pub(super) fn refresh_notices(&mut self, cx: &mut Context<Self>) {
        if matches!(&self.screen, Screen::Notices(page) if page.likes.is_some()) {
            self.load_likes(true, cx);
        } else {
            self.load_notices(true, cx);
        }
    }

    fn load_notices(&mut self, reset: bool, cx: &mut Context<Self>) {
        let (Screen::Notices(page), Ok(Some(client))) =
            (&mut self.screen, self.client.as_ref().cloned())
        else {
            return;
        };
        let kind = page.kind;
        if kind != NoticeKind::System
            && self.notice_emotes.is_none()
            && self.notice_emote_request.is_none()
        {
            self.notice_emote_request = Some(Self::fetch(
                cx,
                client.clone(),
                |client| client.emotes(),
                |view, result, cx| {
                    view.notice_emote_request = None;
                    if let Ok(emotes) = result {
                        view.notice_emotes =
                            Some(emotes.into_iter().map(|emote| (emote.token.clone(), emote)).collect());
                        cx.notify();
                    }
                },
            ));
        }
        page.entries.load(reset, |cursor| {
            Self::fetch(
                cx,
                client,
                move |client| {
                    let page = client.notifications(kind, cursor.as_ref())?;
                    let ack = if kind == NoticeKind::System && cursor.is_none() {
                        page.items.first().map(|notice| client.mark_notice_read(notice))
                    } else {
                        None
                    };
                    Ok((page, ack))
                },
                move |view, result, cx| {
                    if let Screen::Notices(page) = &mut view.screen {
                        let updated = page.entries.complete(
                            result.map(|(entries, ack)| {
                                if let Some(Err(error)) = ack {
                                    view.feedback = Some(error.to_string());
                                }
                                (entries.items, entries.next)
                            }),
                            false,
                        );
                        if updated {
                            view.refresh_unread(cx);
                        }
                        cx.notify();
                    }
                },
            )
        });
        cx.notify();
    }

    fn open_likes(&mut self, notice: Notification, cx: &mut Context<Self>) {
        if let Screen::Notices(page) = &mut self.screen {
            page.likes = Some(Likes { notice, people: Paged::default() });
            self.load_likes(true, cx);
        }
    }

    fn load_likes(&mut self, reset: bool, cx: &mut Context<Self>) {
        let (Screen::Notices(Notices { likes: Some(likes), .. }), Ok(Some(client))) =
            (&mut self.screen, self.client.as_ref().cloned())
        else {
            return;
        };
        likes.people.load(reset, |cursor| {
            let notice = likes.notice.clone();
            Self::fetch(
                cx,
                client,
                move |client| client.like_details(&notice, cursor.as_ref()),
                |view, result, cx| {
                    if let Screen::Notices(Notices { likes: Some(likes), .. }) = &mut view.screen {
                        likes.people.complete(result.map(|page| (page.items, page.next)), false);
                        cx.notify();
                    }
                },
            )
        });
        cx.notify();
    }

    fn delete_notice(&mut self, notice: Notification, window: &mut Window, cx: &mut Context<Self>) {
        let kind = notice.kind;
        self.confirm(
            ("删除这条通知？", None),
            ui::ConfirmAction::Danger("删除通知"),
            window,
            cx,
            move |client| client.delete_notification(&notice),
            move |view, _, cx| {
                if matches!(&view.screen, Screen::Notices(page) if page.kind == kind) {
                    view.load_notices(true, cx);
                } else {
                    view.refresh_unread(cx);
                }
            },
        );
    }

    fn mute_notice(&mut self, notice: Notification, window: &mut Window, cx: &mut Context<Self>) {
        self.run(
            window,
            cx,
            move |client| client.set_like_muted(&notice, !notice.muted),
            |view, _, cx| {
                if matches!(&view.screen, Screen::Notices(page) if page.kind == NoticeKind::Like) {
                    view.load_notices(true, cx);
                }
            },
        );
    }

    pub(super) fn content_button(&self, url: String, label: &str, cx: &Context<Self>) -> Button {
        Button::new("message-open-link")
            .label(label.to_owned())
            .icon(IconName::ExternalLink)
            .ghost()
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(MessageEvent::Open(url.clone()))))
    }

    pub(super) fn notices_view(&self, page: &Notices, cx: &Context<Self>) -> Div {
        if let Some(likes) = &page.likes {
            return self.like_view(likes, cx);
        }
        ui::virtual_list("notifications-list", &page.entries.rows, cx, |view, index, cx| {
            let Screen::Notices(page) = &view.screen else {
                return None;
            };
            let row = if let Some(notice) = page.entries.items.get(index) {
                let separated = index + 1 < page.entries.items.len();
                match notice.kind {
                    NoticeKind::System => {
                        view.system_notice(index, separated, notice, cx).into_any_element()
                    }
                    _ => view.compact_notice(index, separated, notice, cx).into_any_element(),
                }
            } else {
                view.list_status(
                    &page.entries,
                    "暂无通知",
                    "加载更多通知",
                    "more-notifications",
                    Self::load_notices,
                    cx,
                )
                .into_any_element()
            };
            Some(
                div()
                    .w_full()
                    .max_w(px(NOTICE_WIDTH))
                    .mx_auto()
                    .px_3()
                    .when(index == 0, |row| row.pt_3())
                    .when(index == page.entries.items.len(), |row| row.pb_3())
                    .child(row)
                    .into_any_element(),
            )
        })
    }

    fn notice_message(&self, text: &str, mention: Option<&str>) -> AnyElement {
        let empty = Default::default();
        let emotes = self.notice_emotes.as_ref().unwrap_or(&empty);
        let tokens = mention.into_iter().map(|name| format!("@{name}")).collect();
        ui_comments::inline::Message::new(text, emotes, ui::BASE_REM_SIZE).into_text(
            tokens,
            false,
            self.palette,
        )
    }

    fn notice_quote(&self, quote: &str, yours: bool) -> Div {
        let text = if yours {
            format!("我的原评：{quote}")
        } else {
            quote.to_owned()
        };
        div()
            .pl_2()
            .min_w_0()
            .border_l_2()
            .border_color(self.palette.panel_border())
            .text_sm()
            .text_color(rgb(self.palette.muted))
            .line_clamp(1)
            .text_ellipsis()
            .overflow_hidden()
            .child(self.notice_message(&text, None))
    }

    fn compact_notice(
        &self,
        index: usize,
        divider: bool,
        notice: &Notification,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let liked = notice.kind == NoticeKind::Like;
        let mentioned = notice.kind == NoticeKind::Mention;
        let grouped = liked && (notice.likes > 1 || notice.actors.len() > 1);
        let names = notice
            .actors
            .iter()
            .filter(|actor| !actor.name.is_empty())
            .take(2)
            .map(|actor| actor.name.as_str())
            .collect::<Vec<_>>()
            .join("、");
        let avatar = |index: usize| {
            let actor = notice.actors.get(index);
            self.avatar(
                actor.and_then(|actor| actor.avatar.as_ref()),
                actor.map_or("", |actor| actor.name.as_str()),
            )
        };
        let avatar = if grouped {
            div()
                .relative()
                .flex_none()
                .size(px(36.))
                .child(avatar(1).absolute().top_0().left_0().size(px(24.)))
                .child(
                    avatar(0)
                        .absolute()
                        .bottom_0()
                        .right_0()
                        .size(px(24.))
                        .border_2()
                        .border_color(rgb(self.palette.background)),
                )
        } else {
            avatar(0)
        };
        let owner = self
            .client
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(|client| client.account().name.as_str());
        let message = if notice.kind == NoticeKind::Reply {
            reply_message(&notice.content, owner)
        } else {
            &notice.content
        };
        let quote = if liked {
            let quote = if notice.content.trim().is_empty() {
                &notice.title
            } else {
                &notice.content
            };
            (!quote.is_empty()).then_some(quote.as_str())
        } else {
            notice.quoted_reply.as_deref()
        };
        let action = match notice.kind {
            NoticeKind::Like => {
                let object = match notice.subject {
                    NoticeSubject::Dynamic => "动态",
                    NoticeSubject::Video => "视频",
                    NoticeSubject::Comment | NoticeSubject::Unknown => "评论",
                };
                format!("{}赞了你的{object}", if grouped { "等人" } else { "" })
            }
            NoticeKind::Mention => match notice.subject {
                NoticeSubject::Comment => "在评论中 @了你",
                NoticeSubject::Dynamic => "在动态中 @了你",
                NoticeSubject::Video => "在视频中 @了你",
                NoticeSubject::Unknown => "@了你",
            }
            .into(),
            _ => "回复了你的评论".into(),
        };
        let href = notice.target.clone();
        let mut quick = Vec::new();
        if liked {
            let state = notice.clone();
            let (icon, label) = if notice.muted {
                (IconName::Bell, "恢复此内容的通知")
            } else {
                (IconName::BellOff, "不再通知此内容")
            };
            quick.push(
                ui::page::icon_button("mute-like", icon, label)
                    .disabled(self.work.is_some())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.mute_notice(state.clone(), window, cx);
                    })),
            );
        } else if let Some(url) = &href {
            let url = url.clone();
            quick.push(
                ui::page::icon_button("open-reply", IconName::ExternalLink, "打开原文").on_click(
                    cx.listener(move |view, _, window, cx| {
                        cx.stop_propagation();
                        view.open_target(&url, window, cx);
                    }),
                ),
            );
        }
        let palette = self.palette;
        quick.push(self.notice_delete_button(notice, cx));
        let detail = notice.clone();
        div()
            .id(("notification", index))
            .group("notice-row")
            .flex()
            .items_start()
            .gap_3()
            .px_2()
            .py_2()
            .when(divider, |row| row.border_b_1().border_color(palette.panel_border()))
            .hover(move |row| row.bg(palette.hover_fill().opacity(0.42)))
            .when_some(href, |row, url| {
                row.cursor_pointer().on_click(cx.listener(move |view, _, window, cx| {
                    view.open_target(&url, window, cx);
                }))
            })
            .child(avatar)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .min_h(px(24.))
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap_x_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if names.is_empty() { "用户".into() } else { names }),
                            )
                            .child(ui::caption(palette).text_xs().child(action))
                            .when(!notice.timestamp.is_empty(), |header| {
                                header.child(
                                    ui::caption(palette)
                                        .text_xs()
                                        .font_features(ui::tabular_numbers())
                                        .child(format!("· {}", short_notice_time(&notice.timestamp))),
                                )
                            }),
                    )
                    .when(!liked && !message.is_empty(), |body| {
                        body.child(
                            div()
                                .id("notice-reply")
                                .text_size(px(14.))
                                .text_color(rgb(palette.ink))
                                .child(self.notice_message(message, owner.filter(|_| mentioned))),
                        )
                    })
                    .children(quote.map(|quote| {
                        div()
                            .id("notice-quote")
                            .child(self.notice_quote(quote, notice.kind == NoticeKind::Reply))
                    }))
                    .when(
                        mentioned && message.is_empty() && quote.is_none() && notice.target.is_some(),
                        |body| {
                            let text = match notice.subject {
                                NoticeSubject::Dynamic => "查看关联动态 ↗",
                                NoticeSubject::Video => "查看关联视频 ↗",
                                _ => "查看关联内容 ↗",
                            };
                            body.child(self.notice_quote(text, false))
                        },
                    ),
            )
            .children(notice.cover.as_ref().filter(|_| !liked).map(|cover| {
                div()
                    .flex_none()
                    .w(px(72.))
                    .h(px(45.))
                    .border_1()
                    .border_color(palette.panel_border())
                    .rounded_md()
                    .overflow_hidden()
                    .child(ui::cover(Some(cover), ObjectFit::Cover))
            }))
            .child(NoticeTools { buttons: quick })
            .when(liked, |row| {
                row.child(
                    Button::new("like-detail")
                        .ghost()
                        .small()
                        .flex_none()
                        .min_w(px(62.))
                        .justify_end()
                        .rounded_full()
                        .border_1()
                        .border_color(palette.panel_border())
                        .text_color(rgb(palette.muted))
                        .font_features(ui::tabular_numbers())
                        .icon(Icon::new(IconName::Heart).size(px(14.)))
                        .label(ui::grouped_count(notice.likes))
                        .accessibility_label(format!("点赞详情 {}", notice.likes))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            view.open_likes(detail.clone(), cx);
                        })),
                )
            })
    }

    fn notice_delete_button(&self, notice: &Notification, cx: &Context<Self>) -> Button {
        let notice = notice.clone();
        let palette = self.palette;
        ui::page::icon_button("delete-notice", IconName::Trash, "删除")
            .custom(
                ButtonCustomVariant::new(cx)
                    .foreground(rgb(palette.muted).into())
                    .hover_foreground(rgb(palette.danger.ink).into())
                    .hover(rgb(palette.danger.tint).opacity(0.18).into()),
            )
            .disabled(self.work.is_some())
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.delete_notice(notice.clone(), window, cx);
            }))
    }

    fn like_view(&self, likes: &Likes, cx: &Context<Self>) -> Div {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_3()
                    .py_2()
                    .child(self.header_button("close-likes", "返回", IconName::ArrowLeft).on_click(
                        cx.listener(|view, _, _, cx| {
                            if let Screen::Notices(page) = &mut view.screen {
                                page.likes = None;
                                cx.notify();
                            }
                        }),
                    ))
                    .child(self.title("点赞详情")),
            )
            .child(self.divider())
            .child(ui::virtual_list("like-details", &likes.people.rows, cx, |view, index, cx| {
                let Screen::Notices(page) = &view.screen else {
                    return None;
                };
                let likes = page.likes.as_ref()?;
                let row = if let Some(person) = likes.people.items.get(index) {
                    div()
                        .id(("like-person", index))
                        .flex()
                        .gap_2()
                        .items_center()
                        .p_2()
                        .rounded_md()
                        .bg(view.palette.surface_fill())
                        .child(view.avatar(person.avatar.as_ref(), &person.name))
                        .child(view.title(person.name.clone()).flex_1())
                        .children(person.uid.map(|id| {
                            view.content_button(LinkTarget::user_home(id).to_string(), "查看空间", cx)
                        }))
                        .into_any_element()
                } else {
                    view.list_status(
                        &likes.people,
                        "暂无点赞详情",
                        "加载更多",
                        "more-like-details",
                        Self::load_likes,
                        cx,
                    )
                    .into_any_element()
                };
                Some(
                    div()
                        .px_3()
                        .pb_2()
                        .when(index == 0, |row| row.pt_3())
                        .child(row)
                        .into_any_element(),
                )
            }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::Task;
    use std::num::NonZeroU64;

    #[test]
    fn closing_like_details_keeps_the_pending_notification_page() {
        let kind = NoticeKind::Like;
        let owner = NonZeroU64::MIN;
        let notice = Notification {
            kind,
            owner,
            id: Some(1),
            likes: 2,
            muted: false,
            actors: Vec::new(),
            title: String::new(),
            content: String::new(),
            subject: NoticeSubject::Video,
            quoted_reply: None,
            cover: None,
            system_segments: Vec::new(),
            target: None,
            timestamp: String::new(),
            system_cursor: None,
        };
        let mut page = Notices { kind, entries: Paged::default(), likes: None };
        let cursor = NoticeCursor { kind, owner, id: 1, time: None };
        page.entries.complete(Ok((vec![notice.clone()], Some(cursor))), false);
        page.entries.load(false, |_| Task::ready(()));
        page.likes = Some(Likes { notice, people: Paged::default() });
        if let Some(likes) = &mut page.likes {
            likes.people.load(true, |_| Task::ready(()));
        }
        page.likes = None;
        assert!(page.entries.loading());
        page.entries.load(false, |_| unreachable!());
        assert_eq!(page.entries.next.as_ref().map(|cursor| cursor.id), Some(1));
        page.entries.complete(Ok((Vec::new(), None)), false);
        assert!(!page.entries.loading());
        assert_eq!(page.entries.items.len(), 1);
    }
}
