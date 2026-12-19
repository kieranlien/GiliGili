mod attachments;
mod content;
mod pickers;
mod submit;

use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use std::num::NonZeroU64;

use app_core::{
    Application,
    accounts::Session,
    comments::Subject,
    dynamics::{Access, CommentMode, DynamicId, Person, Post, SCHEDULE_DELAY, TITLE_LIMIT, Topic},
};
use chrono::{DateTime, Local, NaiveDateTime, TimeDelta, TimeZone};
use gpui_kit::{
    Anchor, AnyElement, App, AppContext, Context, Div, DragMoveEvent, ElementId, Entity, EventEmitter,
    ExternalPaths, FontWeight, KeyDownEvent, ObjectFit, PlatformInput, ScrollHandle, Task, Window,
    assets::IconName,
    base::input::{InputState, Paste},
    component::{
        Disableable, Icon, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, Textarea},
        menu::{DropdownMenu, PopupMenuItem},
        tooltip::Tooltip,
    },
    div,
    prelude::*,
    px, rgb,
};
use http::HeaderValue;

use self::{
    attachments::{Card, PictureDraft},
    content::RichText,
    pickers::{Picker, Triggers},
};
use ui_account as account_view;
use ui_kit::ui::{self, Palette};

const ACCESS_OPTIONS: [(Access, &str); 2] =
    [(Access::Public, "所有人可见"), (Access::Private, "仅自己可见")];
const COMMENT_OPTIONS: [(CommentMode, &str); 3] = [
    (CommentMode::Open, "允许评论"),
    (CommentMode::Closed, "关闭评论"),
    (CommentMode::Selected, "精选评论"),
];

const DATE_FORMAT: &str = "%Y-%m-%d %H:%M";

pub struct ComposerChrome<'a> {
    pub title_in_chrome: bool,
    pub avatar: Option<&'a String>,
}

pub type ResolveComposerChrome = for<'a> fn(NonZeroU64, &Window, &'a App) -> ComposerChrome<'a>;

pub enum ComposeMode {
    New(Option<Topic>),
    Edit(Box<Post>),
    Repost(RepostTarget),
}

pub struct RepostTarget {
    pub id: DynamicId,
    pub author: Option<Person>,
    pub title: String,
    pub cover: Option<String>,
    pub comment_subject: Option<Subject>,
}

impl From<&Post> for RepostTarget {
    fn from(post: &Post) -> Self {
        let summary = content::plain_text(&post.body);
        let title = [post.title.as_str(), summary.trim()]
            .into_iter()
            .find(|text| !text.is_empty())
            .or_else(|| post.media.as_ref().map(|media| media.label.as_str()))
            .unwrap_or_default();
        let cover = post
            .pictures
            .first()
            .map(|picture| &picture.url)
            .or_else(|| post.media.as_ref().and_then(|media| media.cover.as_ref()));
        Self {
            id: post.id,
            author: post.author.clone(),
            title: title.to_owned(),
            cover: cover.cloned(),
            comment_subject: post.comment_subject.filter(|_| !post.comments_closed),
        }
    }
}

pub enum ComposerEvent {
    Cancel,
    Published {
        id: Option<DynamicId>,
        check_public: bool,
        warning: Option<String>,
    },
    Edited,
}

pub struct ComposerView {
    mode: ComposeMode,
    api: Application,
    session: Session,
    cookie: HeaderValue,
    title: Entity<InputState>,
    body: RichText,
    topic: Option<Topic>,
    access: Access,
    comments: CommentMode,
    schedule: Option<Entity<InputState>>,
    options_expanded: bool,
    comment_original: bool,
    check_public: Option<bool>,
    pictures: Vec<PictureDraft>,
    preview: Option<PictureDraft>,
    cards: Vec<Card>,
    picker: Option<Picker>,
    picker_triggers: Triggers,
    files: Option<Task<()>>,
    submit: Option<Task<()>>,
    message: Option<String>,
    scroll: ScrollHandle,
    palette: Palette,
    chrome: ResolveComposerChrome,
}

impl EventEmitter<ComposerEvent> for ComposerView {}

impl ComposerView {
    pub fn new(
        mode: ComposeMode,
        api: Application,
        super::Writer { session, cookie }: super::Writer,
        check_public: Option<bool>,
        chrome: ResolveComposerChrome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (title, segments, topic, access, comments, pictures, cards) = match &mode {
            ComposeMode::Edit(post) => (
                post.title.as_str(),
                post.body.as_slice(),
                post.topic.clone(),
                if post.private {
                    Access::Private
                } else {
                    Access::Public
                },
                if post.comments_closed {
                    CommentMode::Closed
                } else if post.comments_selected {
                    CommentMode::Selected
                } else {
                    CommentMode::Open
                },
                post.pictures.iter().cloned().map(PictureDraft::remote).collect(),
                Card::from_post(post),
            ),
            ComposeMode::New(topic) => (
                "",
                &[][..],
                topic.clone(),
                Access::Public,
                CommentMode::default(),
                Vec::new(),
                Vec::new(),
            ),
            ComposeMode::Repost(_) => (
                "",
                &[][..],
                None,
                Access::Public,
                CommentMode::default(),
                Vec::new(),
                Vec::new(),
            ),
        };
        let title = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(title.to_owned())
                .placeholder(format!("添加标题（选填，最多 {TITLE_LIMIT} 字）"))
        });
        let body = RichText::new(segments, matches!(mode, ComposeMode::Repost(_)), window, cx);
        if !matches!(mode, ComposeMode::Repost(_)) {
            body.input().update(cx, |input, cx| input.focus(window, cx));
        }
        Self {
            mode,
            api,
            session,
            cookie,
            title,
            body,
            topic,
            access,
            comments,
            schedule: None,
            options_expanded: false,
            comment_original: false,
            check_public,
            pictures,
            preview: None,
            cards,
            picker: None,
            picker_triggers: Triggers::new(cx),
            files: None,
            submit: None,
            message: None,
            scroll: ScrollHandle::new(),
            palette: Palette::LIGHT,
            chrome,
        }
    }

    pub fn set_palette(&mut self, palette: Palette, cx: &mut Context<Self>) {
        if self.palette != palette {
            self.palette = palette;
            cx.notify();
        }
    }

    pub fn is_submitting(&self) -> bool {
        self.submit.is_some()
    }

    pub fn owner(&self) -> NonZeroU64 {
        self.session.account().mid
    }

    fn repost(&self) -> Option<&RepostTarget> {
        match &self.mode {
            ComposeMode::Repost(post) => Some(post),
            _ => None,
        }
    }

    fn check_available(&self) -> bool {
        self.check_public.is_some()
            && !matches!(self.mode, ComposeMode::Edit(_))
            && self.access == Access::Public
            && self.schedule.is_none()
    }

    fn toggle_schedule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.schedule.take().is_none() {
            self.schedule = Some(new_date(Local::now() + TimeDelta::minutes(10), window, cx));
        }
        cx.notify();
    }

    fn set_message(&mut self, message: impl Into<String>, cx: &mut Context<Self>) {
        self.message = Some(message.into());
        cx.notify();
    }

    pub(super) fn heading(&self) -> &'static str {
        match self.mode {
            ComposeMode::New(_) => "发布动态",
            ComposeMode::Edit(_) => "编辑动态",
            ComposeMode::Repost(_) => "转发动态",
        }
    }

    fn submit_label(&self) -> &'static str {
        if self.is_submitting() {
            return "正在提交…";
        }
        match self.mode {
            ComposeMode::New(_) if self.schedule.is_some() => "定时发布",
            ComposeMode::New(_) => "发布",
            ComposeMode::Edit(_) => "保存",
            ComposeMode::Repost(_) => "转发",
        }
    }

    fn option_menu<T: Copy + PartialEq + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        selected: T,
        options: impl IntoIterator<Item = (T, &'static str, bool)>,
        change: impl Fn(&mut Self, T) + Copy + 'static,
        cx: &Context<Self>,
    ) -> AnyElement {
        let options: Vec<_> = options.into_iter().collect();
        let current = options
            .iter()
            .find_map(|&(value, title, _)| (value == selected).then_some(title))
            .unwrap_or(label);
        let view = cx.weak_entity();
        Button::new(id)
            .ghost()
            .small()
            .label(current)
            .accessibility_label(format!("{label} · {current}"))
            .child(Icon::new(IconName::ChevronDown).size(px(12.)))
            .disabled(self.is_submitting())
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                options.iter().fold(menu, |menu, &(value, title, disabled)| {
                    let view = view.clone();
                    menu.item(
                        PopupMenuItem::new(title)
                            .checked(value == selected)
                            .disabled(disabled)
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |view, cx| {
                                    if !view.is_submitting() {
                                        change(view, value);
                                        cx.notify();
                                    }
                                });
                            }),
                    )
                })
            })
            .into_any_element()
    }

    fn identity(&self, avatar: Option<&String>, cx: &Context<Self>) -> Div {
        let account = self.session.account();
        let uid = format!("UID {}", account.mid);
        let palette = self.palette;
        flow()
            .justify_between()
            .px_3()
            .py_2()
            .border_b_1()
            .border_color(palette.panel_border())
            .child(
                div()
                    .id("dynamic-editor-account")
                    .aria_label(account_view::composer_account(Some(account)))
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap_2()
                    .child(account_view::avatar(avatar, px(28.), palette))
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_weight(FontWeight::MEDIUM)
                            .child(account.name.clone()),
                    )
                    .managed_tooltip(move |window, cx| Tooltip::new(uid.clone()).build(window, cx)),
            )
            .when(self.repost().is_none(), |row| {
                row.child(
                    flow()
                        .gap_1()
                        .child(self.option_menu(
                            "dynamic-access",
                            "可见范围",
                            self.access,
                            ACCESS_OPTIONS.map(|(value, label)| {
                                (value, label, value == Access::Private && self.schedule.is_some())
                            }),
                            |view, value| {
                                if value != Access::Private || view.schedule.is_none() {
                                    view.access = value;
                                }
                            },
                            cx,
                        ))
                        .child(self.option_menu(
                            "dynamic-comment-mode",
                            "评论权限",
                            self.comments,
                            COMMENT_OPTIONS.map(|(value, label)| (value, label, false)),
                            |view, value| view.comments = value,
                            cx,
                        )),
                )
            })
    }

    fn attachment_menu(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let vote = !self.cards.iter().any(Card::is_vote);
        let reservation = !self.cards.iter().any(|card| !card.is_vote());
        if !matches!(self.mode, ComposeMode::New(_)) || !(vote || reservation) {
            return None;
        }
        let view = cx.weak_entity();
        Some(
            icon_button("dynamic-more-attachments", IconName::Plus, "更多附件")
                .child(Icon::new(IconName::ChevronDown).size(px(11.)))
                .disabled(self.is_submitting() || self.files.is_some())
                .dropdown_menu_with_anchor(Anchor::TopCenter, move |mut menu, _, _| {
                    if vote {
                        let view = view.clone();
                        menu =
                            menu.item(PopupMenuItem::new("添加投票").on_click(move |_, window, cx| {
                                let _ = view.update(cx, |view, cx| view.add_vote(window, cx));
                            }));
                    }
                    if reservation {
                        let view = view.clone();
                        menu = menu.item(PopupMenuItem::new("添加直播预约").on_click(
                            move |_, window, cx| {
                                let _ = view.update(cx, |view, cx| view.add_reservation(window, cx));
                            },
                        ));
                    }
                    menu
                }),
        )
    }

    fn toolbar(&self, cx: &Context<Self>) -> Div {
        let busy = self.is_submitting() || self.files.is_some();
        let mac = cx.platform_info().is_mac();
        let submit = format!(
            "{}（{}）",
            self.submit_label(),
            if mac { "⌘↵ / Ctrl+Enter" } else { "Ctrl+Enter" },
        );
        flow()
            .justify_between()
            .border_t_1()
            .border_color(self.palette.panel_border())
            .px_3()
            .py_2()
            .child(
                flow()
                    .gap_1()
                    .child(self.picker_button(pickers::Kind::Emotes, cx))
                    .child(self.picker_button(pickers::Kind::People, cx))
                    .when(self.repost().is_none(), |bar| {
                        bar.child(self.add_pictures_button(cx))
                            .child(self.picker_button(pickers::Kind::Topics, cx))
                    })
                    .children(self.attachment_menu(cx)),
            )
            .when(self.repost().is_none(), |bar| {
                let hint = if mac {
                    "支持拖入或 ⌘V 贴图"
                } else {
                    "支持拖入或 Ctrl+V 贴图"
                };
                bar.child(
                    flow()
                        .gap_1()
                        .child(caption(hint, self.palette).text_xs())
                        .child(self.paste_picture_button(cx)),
                )
            })
            .child(
                flow()
                    .ml_auto()
                    .child(
                        Button::new("dynamic-editor-cancel")
                            .ghost()
                            .small()
                            .label("取消")
                            .disabled(busy)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(ComposerEvent::Cancel))),
                    )
                    .child(
                        Button::new("dynamic-editor-submit")
                            .primary()
                            .small()
                            .label(self.submit_label())
                            .tooltip(submit)
                            .disabled(busy)
                            .on_click(cx.listener(|view, _, window, cx| view.submit(window, cx))),
                    ),
            )
    }

    fn options(&self, cx: &Context<Self>) -> Option<Div> {
        if !matches!(self.mode, ComposeMode::New(_)) && !self.check_available() {
            return None;
        }
        let mut summary = Vec::new();
        if let Some(schedule) = &self.schedule {
            let value = schedule.read(cx).value();
            summary.push(if value.trim().is_empty() {
                "定时发布".into()
            } else {
                format!("定时：{}", value.trim())
            });
        }
        if self.check_available() && self.check_public == Some(true) {
            summary.push("检查可见性".into());
        }
        Some(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    flow()
                        .gap_1()
                        .child(
                            Button::new("dynamic-editor-more-options")
                                .ghost()
                                .small()
                                .icon(if self.options_expanded {
                                    IconName::ChevronDown
                                } else {
                                    IconName::ChevronRight
                                })
                                .label("更多发布选项")
                                .aria_expanded(self.options_expanded)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    view.options_expanded = !view.options_expanded;
                                    cx.notify();
                                })),
                        )
                        .when(!self.options_expanded && !summary.is_empty(), |row| {
                            row.child(caption(&summary.join(" · "), self.palette).text_xs())
                        }),
                )
                .when(self.options_expanded, |section| section.child(self.settings(cx))),
        )
    }

    fn settings(&self, cx: &Context<Self>) -> Div {
        let busy = self.is_submitting();
        let mut panel = div().flex().flex_col().gap_2().px_3().pb_2();
        if matches!(self.mode, ComposeMode::New(_)) {
            let scheduled = self.schedule.is_some();
            panel = panel
                .child(
                    flow()
                        .child(
                            Checkbox::new("dynamic-schedule")
                                .label("定时发布")
                                .checked(scheduled)
                                .disabled(busy || self.access == Access::Private)
                                .on_click(cx.listener(|view, _: &bool, window, cx| {
                                    view.toggle_schedule(window, cx);
                                })),
                        )
                        .when_some(self.schedule.as_ref(), |row, field| {
                            row.child(date_input(field, "发布时间", busy))
                        }),
                )
                .when(scheduled, |panel| {
                    panel.child(caption(
                        &format!(
                            "按本地时间设置，至少晚于当前时间 {} 分钟且在 {} 天内。",
                            SCHEDULE_DELAY.start() / 60,
                            SCHEDULE_DELAY.end() / 86_400
                        ),
                        self.palette,
                    ))
                });
        }
        if let Some(check_public) = self.check_public.filter(|_| self.check_available()) {
            panel = panel.child(
                Checkbox::new("dynamic-check-public")
                    .label(if self.repost().is_some() {
                        "转发后检查公开可见性"
                    } else {
                        "发布后检查公开可见性"
                    })
                    .checked(check_public)
                    .disabled(busy)
                    .on_click(cx.listener(|view, checked: &bool, _, cx| {
                        view.check_public = Some(*checked);
                        cx.notify();
                    })),
            );
        }
        panel
    }

    fn original_preview(&self, post: &RepostTarget, cx: &Context<Self>) -> Div {
        let busy = self.is_submitting();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(self.palette.panel_border())
            .p_3()
            .child(caption("原动态", self.palette))
            .when_some(post.author.as_ref(), |card, person| {
                card.child(div().font_weight(FontWeight::SEMIBOLD).child(person.name.clone()))
            })
            .when(!post.title.is_empty(), |card| {
                card.child(div().line_clamp(2).child(post.title.clone()))
            })
            .when_some(post.cover.as_ref(), |card, cover| {
                card.child(
                    div()
                        .w(px(112.))
                        .h(px(72.))
                        .rounded_md()
                        .overflow_hidden()
                        .child(ui::cover(Some(cover), ObjectFit::Cover)),
                )
            })
            .when(post.comment_subject.is_some(), |card| {
                card.child(
                    Checkbox::new("dynamic-comment-original")
                        .label("同时评论原动态")
                        .checked(self.comment_original)
                        .disabled(busy)
                        .on_click(cx.listener(|view, checked: &bool, _, cx| {
                            view.comment_original = *checked;
                            cx.notify();
                        })),
                )
            })
    }
}

impl ComposerView {
    fn canvas(&self, cx: &Context<Self>) -> Div {
        let busy = self.is_submitting();
        let palette = self.palette;
        div()
            .flex()
            .flex_col()
            .when(self.repost().is_none(), |canvas| {
                canvas.child(
                    div()
                        .mx_4()
                        .border_b_1()
                        .border_color(palette.panel_border().opacity(0.65))
                        .py_1()
                        .child(
                            Input::new(&self.title)
                                .appearance(false)
                                .focus_bordered(false)
                                .px_0()
                                .font_weight(FontWeight::MEDIUM)
                                .disabled(busy)
                                .accessibility_id("dynamic-editor-title")
                                .aria_label("标题"),
                        ),
                )
            })
            .child(
                div().px_4().py_2().child(
                    Textarea::new(self.body.input())
                        .appearance(false)
                        .px_0()
                        .disabled(busy)
                        .accessibility_id("dynamic-editor-body")
                        .aria_label(if self.repost().is_some() {
                            "转发留言"
                        } else {
                            "正文"
                        }),
                ),
            )
            .when(
                self.topic.is_some()
                    || self.repost().is_some()
                    || !self.pictures.is_empty()
                    || !self.cards.is_empty(),
                |canvas| {
                    canvas.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .px_4()
                            .pb_3()
                            .when_some(self.topic.as_ref(), |attachments, topic| {
                                attachments.child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .self_start()
                                        .max_w_full()
                                        .gap_1()
                                        .rounded_full()
                                        .bg(palette.accent_fill(0.12))
                                        .text_color(rgb(palette.accent))
                                        .pl_2()
                                        .pr_1()
                                        .child(
                                            div()
                                                .min_w_0()
                                                .truncate()
                                                .text_sm()
                                                .child(format!("#{}", topic.name)),
                                        )
                                        .child(
                                            icon_button("dynamic-remove-topic", IconName::X, "移除话题")
                                                .xsmall()
                                                .disabled(busy)
                                                .on_click(cx.listener(|view, _, _, cx| {
                                                    view.topic = None;
                                                    cx.notify();
                                                })),
                                        ),
                                )
                            })
                            .children(self.repost().map(|post| self.original_preview(post, cx)))
                            .when(!self.pictures.is_empty(), |attachments| {
                                attachments.child(self.picture_list(cx))
                            })
                            .children(
                                self.preview.as_ref().map(|preview| self.image_preview(preview, cx)),
                            )
                            .children(
                                self.cards
                                    .iter()
                                    .enumerate()
                                    .map(|(index, card)| self.card_form(index, card, cx)),
                            ),
                    )
                },
            )
    }

    fn handle_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let modifiers = key.modifiers;
        let composing = self.body.input().read(cx).is_composing()
            || self.title.read(cx).is_composing()
            || self.picker.as_ref().is_some_and(|picker| picker.is_composing(cx));
        if !composing && modifiers.number_of_modifiers() == 0 && key.key == "escape" {
            if self.dismiss_picker(window, cx) {
                cx.stop_propagation();
            }
        } else if !composing
            && modifiers.number_of_modifiers() == 1
            && (modifiers.control || (cx.platform_info().is_mac() && modifiers.platform))
            && key.key == "enter"
        {
            cx.stop_propagation();
            if !event.is_held {
                self.submit(window, cx);
            }
        } else if self.repost().is_none()
            && modifiers.number_of_modifiers() == 1
            && modifiers.secondary(cx)
            && key.key == "v"
            && self.paste_pictures(cx)
        {
            cx.stop_propagation();
        }
    }

    fn card(&self, avatar: Option<&String>, cx: &Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        div()
            .id("dynamic-editor-card")
            .flex()
            .flex_col()
            .bg(palette.surface_fill())
            .border_1()
            .border_color(palette.panel_border())
            .rounded(px(8.))
            .when(self.repost().is_none(), |card| {
                card.drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.border_color(rgb(palette.accent))
                })
                .on_drag_move(|event: &DragMoveEvent<ExternalPaths>, window, cx| {
                    if window.last_input_was_keyboard() && event.bounds.contains(&event.event.position) {
                        let motion = event.event.clone();
                        window.defer(cx, move |window, cx| {
                            if cx.has_active_drag() && window.last_input_was_keyboard() {
                                window.dispatch_event(PlatformInput::MouseMove(motion), cx);
                            }
                        });
                    }
                })
                .on_drop(cx.listener(|view, paths: &ExternalPaths, _, cx| {
                    view.drop_pictures(paths, cx);
                }))
            })
            .child(self.identity(avatar, cx))
            .child(self.canvas(cx))
            .when_some(self.message.as_ref(), |card, message| {
                card.child(
                    div()
                        .id("dynamic-editor-status")
                        .mx_3()
                        .mb_2()
                        .px_2()
                        .py_1()
                        .rounded(px(4.))
                        .bg(palette.accent_fill(0.08))
                        .text_sm()
                        .text_color(rgb(palette.accent))
                        .child(message.clone()),
                )
            })
            .child(self.toolbar(cx))
            .when_some(self.picker.as_ref(), |card, picker| {
                card.child(
                    div()
                        .border_t_1()
                        .border_color(palette.panel_border())
                        .p_2()
                        .child(picker.render(self, cx)),
                )
            })
    }
}

impl Render for ComposerView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let ComposerChrome { title_in_chrome, avatar } = (self.chrome)(self.owner(), window, cx);
        div()
            .id("dynamic-editor")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .when(!palette.has_wallpaper(), |editor| editor.bg(rgb(palette.background)))
            .text_color(rgb(palette.ink))
            .capture_key_down(cx.listener(Self::handle_key))
            .when(self.repost().is_none(), |editor| {
                editor.capture_action(cx.listener(|view, _: &Paste, _, cx| {
                    if view.paste_pictures(cx) {
                        cx.stop_propagation();
                    }
                }))
            })
            .child(ui::scroll_area_without_scrollbar(
                &self.scroll,
                div().id("dynamic-editor-scroll").child(
                    div().px_4().py_5().child(
                        div()
                            .mx_auto()
                            .w_full()
                            .max_w(px(700.))
                            .flex()
                            .flex_col()
                            .gap_2()
                            .when(!title_in_chrome, |column| {
                                column.child(
                                    div()
                                        .px_1()
                                        .text_lg()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(self.heading()),
                                )
                            })
                            .child(self.card(avatar, cx))
                            .children(self.options(cx)),
                    ),
                ),
            ))
    }
}

fn icon_button(id: impl Into<ElementId>, icon: IconName, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .icon(icon)
        .accessibility_label(label)
        .tooltip(label)
}

fn flow() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

fn caption(label: &str, palette: Palette) -> Div {
    div().text_sm().text_color(rgb(palette.muted)).child(label.to_owned())
}

fn field(label: &str, input: impl IntoElement, palette: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(caption(label, palette))
        .child(input)
}

fn new_date(
    default: DateTime<Local>,
    window: &mut Window,
    cx: &mut Context<ComposerView>,
) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .default_value(default.format(DATE_FORMAT).to_string())
            .placeholder("YYYY-MM-DD HH:MM")
    })
}

fn date_input(input: &Entity<InputState>, label: &'static str, busy: bool) -> Input {
    Input::new(input).w(px(175.)).disabled(busy).accessibility_id(label)
}

fn date_value(
    input: &Entity<InputState>,
    label: &str,
    cx: &Context<ComposerView>,
) -> Result<i64, String> {
    NaiveDateTime::parse_from_str(input.read(cx).value().trim(), DATE_FORMAT)
        .ok()
        .and_then(|date| Local.from_local_datetime(&date).single())
        .map(|date| date.timestamp())
        .ok_or_else(|| format!("请输入有效的本地{label}，格式为 YYYY-MM-DD HH:MM。"))
}

fn schedule_value(input: &Entity<InputState>, cx: &Context<ComposerView>) -> Result<i64, String> {
    let time = date_value(input, "发布时间", cx)?;
    if SCHEDULE_DELAY.contains(&time.saturating_sub(Local::now().timestamp())) {
        Ok(time)
    } else {
        Err(format!(
            "定时时间需比当前时间至少晚 {} 分钟且在 {} 天内。",
            SCHEDULE_DELAY.start() / 60,
            SCHEDULE_DELAY.end() / 86_400
        ))
    }
}
