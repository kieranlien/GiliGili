use ui_core::network::{Priority, ReadExecutor};
use std::{num::NonZeroU64, sync::Arc};

use app_core::{
    Application, RequestError,
    accounts::Purpose,
    article::{Article, ArticleBlock, ArticleImage, ArticleSource, ArticleSpan, TextKind},
    comments::Picture,
    dynamics::{DynamicAction, DynamicId},
    links::{CommentAnchor, SpaceLink},
    space::relations::{RelationEdit, RelationshipChange},
    video::VideoAccount,
};
use gpui_kit::{
    Anchor, AnyElement, AppContext, Context, Div, Entity, EventEmitter, FontWeight, ObjectFit,
    ListState, ListOffset, ListAlignment, Subscription, Task, Window,
    accesskit::Role,
    assets::IconName,
    base::text::TextView,
    component::{
        Disableable, WindowExt,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb,
};

use ui_core::preferences::{CommentPrefs, InteractionPrefs};
use ui_core::snapshot::Read;
use ui_core::accounts::AccountChanges;
use crate::{
    OpenContentLink, OpenSpace, ShareMessage,
    comments::{CommentCountChanged, CommentsView},
    dynamics_view::{
        DynamicsView, Reader, Writer,
        compose::{ComposeMode, ComposerEvent, ComposerView, RepostTarget},
    },
    gallery::{pictures},
    ui::{self, Palette},
};

const COLUMN: f32 = 700.;
const GUTTER: f32 = 24.;

pub(crate) enum ArticleEvent {
    Loaded,
    Dynamic(DynamicId),
    SignIn,
}

#[derive(Clone, Copy)]
enum Update {
    Like(bool, DynamicId),
    Favorite(bool, ArticleSource),
}

struct Reading {
    article: Article,
    photos: Arc<[Picture]>,
    image_blocks: Vec<usize>,
    rows: ListState,
}

impl Reading {
    fn comments_row(&self) -> usize {
        self.article.blocks.len() + 2
    }

    fn scroll_to_comments(&self) {
        self.rows.scroll_to(ListOffset {
            item_ix: self.comments_row(),
            offset_in_item: px(0.),
        });
    }
}

pub(crate) struct ArticleView {
    api: Application,
    source: ArticleSource,
    opening: Option<CommentAnchor>,
    account_revision: u64,
    reader: Result<Reader, RequestError>,
    page: Read<Reading>,
    following: Read<bool>,
    comments: Option<(Entity<CommentsView>, Subscription)>,
    work: Option<Task<()>>,
    editor: Option<(Entity<ComposerView>, Subscription)>,
    notice: Option<String>,
    palette: Palette,
    width: f32,
}

impl EventEmitter<ArticleEvent> for ArticleView {}

impl ArticleView {
    pub(crate) fn new(
        source: ArticleSource,
        opening: Option<CommentAnchor>,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self {
            api: crate::application(cx),
            source,
            opening,
            account_revision: AccountChanges::revision(cx, Purpose::Main),
            reader: Reader::selected(&crate::application(cx)),
            page: Read::Idle,
            following: Read::Idle,
            comments: None,
            work: None,
            editor: None,
            notice: None,
            palette: Palette::LIGHT,
            width: 680.,
        };
        view.load(cx);
        view
    }

    pub(crate) fn location(&self) -> (ArticleSource, Option<CommentAnchor>) {
        (self.source, self.opening)
    }

    pub(crate) fn activate(&mut self, cx: &mut Context<Self>) {
        self.account_changed(cx);
        if let Some((comments, _)) = &self.comments {
            comments.update(cx, |comments, cx| comments.activate(cx));
        }
    }

    pub(crate) fn title(&self) -> String {
        self.article().map_or_else(
            || match self.source {
                ArticleSource::Opus(_) => "动态详情".into(),
                ArticleSource::Read(_) => "专栏".into(),
            },
            Article::display_title,
        )
    }

    fn init_comments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Read::Ready(reading) = &self.page else { return };
        let Some(content) = reading.article.comment_content() else {
            return;
        };
        let url = reading.article.source.url();
        let anchor = self.opening.take();
        if anchor.is_some() {
            reading.scroll_to_comments();
        }
        let url = anchor.map_or_else(|| url.clone(), |anchor| anchor.url(&url));
        let comments =
            cx.new(|cx| CommentsView::inline_in_list(content, url, reading.rows.clone(), window, cx));
        let events = cx.subscribe(&comments, |view, _, event: &CommentCountChanged, cx| {
            if let Read::Ready(reading) = &mut view.page
                && reading.article.subject == Some(event.subject)
                && let Some(count) = &mut reading.article.comments
            {
                *count = event.change.apply(*count);
                cx.notify();
            }
        });
        self.comments = Some((comments, events));
        cx.notify();
    }

    pub(crate) fn account_changed(&mut self, cx: &mut Context<Self>) {
        let revision = AccountChanges::revision(cx, Purpose::Main);
        if self.account_revision != revision {
            self.account_revision = revision;
            self.reader = Reader::selected(&crate::application(cx));
            self.work.take();
            self.notice = None;
            let current = self
                .reader
                .as_ref()
                .ok()
                .and_then(|reader| reader.writer.as_ref())
                .map(|writer| writer.session.account().mid);
            if self.editor.as_ref().is_some_and(|(editor, _)| {
                let editor = editor.read(cx);
                Some(editor.owner()) != current && !editor.is_submitting()
            }) {
                self.editor.take();
            }
            self.load(cx);
        }
    }

    pub(crate) fn set_layout(
        &mut self,
        width: f32,
        palette: Palette,
        prefs: &CommentPrefs,
        interactions: InteractionPrefs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.comments.is_none() && self.article().is_some_and(|a| a.subject.is_some()) {
            self.init_comments(window, cx);
        }
        if let Some((comments, _)) = &self.comments {
            comments.update(cx, |comments, cx| {
                comments.set_layout(column_width(width), palette, prefs, interactions, cx)
            });
        }
        if self.width != width || self.palette != palette {
            self.width = width;
            self.palette = palette;
            if let Some((editor, _)) = &self.editor {
                editor.update(cx, |editor, cx| editor.set_palette(palette, cx));
            }
            cx.notify();
        }
    }

    pub(crate) fn has_overlay(&self, cx: &gpui_kit::App) -> bool {
        self.editor.is_some()
            || self
                .comments
                .as_ref()
                .is_some_and(|(view, _)| view.read(cx).has_panel())
    }

    pub(crate) fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some((editor, _)) = &self.editor else {
            return self.comments.as_ref().is_some_and(|(view, _)| {
                view.update(cx, |comments, cx| comments.dismiss_panel(window, cx))
            });
        };
        if !editor.read(cx).is_submitting() {
            self.editor.take();
            cx.notify();
        }
        true
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        self.comments = None;
        self.following = Read::Idle;
        let api = self.api.clone();
        let source = self.source;
        let cookie = self.reader.as_ref().ok().and_then(Reader::cookie).cloned();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    api.articles().article(source, cookie.as_ref())
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.page = result
                    .map(|article| {
                        let (image_blocks, photos): (Vec<_>, Vec<_>) = article
                            .blocks
                            .iter()
                            .enumerate()
                            .filter_map(|(index, block)| match block {
                                ArticleBlock::Image(image) => Some((
                                    index,
                                    Picture {
                                        url: image.still.clone(),
                                        width: image.size.map_or(0, |size| size.0),
                                        height: image.size.map_or(0, |size| size.1),
                                        motion: image.motion.clone(),
                                    },
                                )),
                                _ => None,
                            })
                            .unzip();
                        let rows = ListState::new(
                            article.blocks.len() + 2 + usize::from(article.subject.is_some()),
                            ListAlignment::Top,
                            px(480.),
                        );
                        Reading { article, photos: photos.into(), image_blocks, rows }
                    })
                    .into();
                view.load_following(cx);
                cx.emit(ArticleEvent::Loaded);
                cx.notify();
            });
        });
        self.page = Read::Loading { _task: task };
        cx.notify();
    }

    fn article(&self) -> Option<&Article> {
        match &self.page {
            Read::Ready(reading) => Some(&reading.article),
            _ => None,
        }
    }

    fn writer(&mut self, cx: &mut Context<Self>) -> Option<Writer> {
        match self.reader.as_ref() {
            Ok(reader) if let Some(writer) = &reader.writer => Some(writer.clone()),
            Ok(_) => {
                cx.emit(ArticleEvent::SignIn);
                None
            }
            Err(error) => {
                self.notice = Some(error.to_string());
                cx.notify();
                None
            }
        }
    }

    fn update_article(&mut self, update: Update, cx: &mut Context<Self>) {
        if self.work.is_some() {
            return;
        }
        let Some(writer) = self.writer(cx) else {
            return;
        };
        self.notice = None;
        let api = self.api.clone();
        self.work = Some(cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    match update {
                        Update::Like(active, id) => api.dynamic_write().dynamic_action(
                            &writer.session,
                            &writer.cookie,
                            id,
                            DynamicAction::Like(active),
                        ),
                        Update::Favorite(active, source) => {
                            let account = VideoAccount {
                                cookie: &writer.cookie,
                                mid: writer.session.account().mid,
                                csrf: writer.session.csrf(),
                                access_key: None,
                            };
                            api.articles().set_article_favorite(source, active, &account)
                        }
                    }
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.work.take();
                match result {
                    Ok(()) => {
                        if let Read::Ready(reading) = &mut view.page {
                            let stat = match update {
                                Update::Like(..) => &mut reading.article.likes,
                                Update::Favorite(..) => &mut reading.article.favorites,
                            };
                            if let Some(stat) = stat {
                                stat.toggle();
                            }
                        }
                        if matches!(update, Update::Like(..)) {
                            DynamicsView::note_change(cx);
                        }
                    }
                    Err(error) => view.notice = Some(error.to_string()),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn repost(&mut self, id: DynamicId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(article) = self.article() else {
            return;
        };
        let target = RepostTarget {
            id,
            author: article.author.clone(),
            title: article.title.as_ref().unwrap_or(&article.summary).clone(),
            cover: article.cover.clone(),
            comment_subject: article.subject.filter(|_| !article.comments_closed),
        };
        let Some(writer) = self.writer(cx) else {
            return;
        };
        let editor = cx.new(|cx| {
            ComposerView::new(
                ComposeMode::Repost(target),
                self.api.clone(),
                writer,
                None,
                crate::composer_chrome,
                window,
                cx,
            )
        });
        editor.update(cx, |editor, cx| editor.set_palette(self.palette, cx));
        let events = cx.subscribe_in(&editor, window, |view, _, event: &ComposerEvent, window, cx| {
            view.editor.take();
            if let ComposerEvent::Published { warning, .. } = event {
                view.notice = warning.clone();
                if warning.is_none() {
                    window.push_notification("已转发到动态", cx);
                }
                if let Read::Ready(reading) = &mut view.page {
                    reading.article.forwards =
                        reading.article.forwards.map(|count| count.saturating_add(1));
                }
                DynamicsView::note_change(cx);
            }
            cx.notify();
        });
        self.editor = Some((editor, events));
        cx.notify();
    }

    fn load_following(&mut self, cx: &mut Context<Self>) {
        let Some(uid) = self.article().and_then(|a| a.author.as_ref()).map(|a| a.id) else {
            return;
        };
        let Ok(reader) = &self.reader else {
            return;
        };
        let Some(writer) = &reader.writer else {
            self.following = Read::Ready(false);
            return;
        };
        let account = writer.session.account().mid;
        if account == uid {
            return;
        }
        let api = self.api.clone();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    api.space_client()?.relationship(account, uid)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.following = match result {
                    Ok(relation) if relation.blocked() => Read::Idle,
                    Ok(relation) => Read::Ready(relation.follows()),
                    Err(error) => Read::Failed(error),
                };
                cx.notify();
            });
        });
        self.following = Read::Loading { _task: task };
        cx.notify();
    }

    fn toggle_follow(&mut self, uid: NonZeroU64, cx: &mut Context<Self>) {
        let Read::Ready(follows) = self.following else {
            return;
        };
        let Some(writer) = self.writer(cx) else { return };
        let account = writer.session.account().mid;
        let api = self.api.clone();
        let change = if follows {
            RelationshipChange::Unfollow
        } else {
            RelationshipChange::Follow
        };
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let client = api.space_client()?;
                    if client.uid() != Some(account) {
                        return Err(RequestError::Unavailable("主账号已切换，请重试。".into()));
                    }
                    client.edit_relations(account, RelationEdit::Relationship(uid, change))
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.following = result.map(|()| !follows).into();
                if matches!(view.following, Read::Ready(_)) {
                    DynamicsView::note_change(cx);
                }
                cx.notify();
            });
        });
        self.following = Read::Loading { _task: task };
        cx.notify();
    }

    fn follow_button(&self, uid: NonZeroU64, cx: &Context<Self>) -> Option<Button> {
        let button = Button::new("article-follow").flex_none();
        Some(match &self.following {
            Read::Idle => return None,
            Read::Loading { .. } => button.ghost().label("处理中…").disabled(true),
            Read::Failed(error) => button
                .ghost()
                .label("重查关注状态")
                .tooltip(error.to_string())
                .on_click(cx.listener(|view, _, _, cx| view.load_following(cx))),
            Read::Ready(follows) => button
                .when(*follows, |b| b.secondary().label("已关注").tooltip("取消关注"))
                .when(!*follows, |b| b.primary().icon(IconName::Plus).label("关注"))
                .on_click(cx.listener(move |view, _, _, cx| view.toggle_follow(uid, cx))),
        })
    }

    fn more(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        let source = self.article().map_or(self.source, |a| a.source);
        let share = self.article().and_then(Article::share_card);
        let dynamic = match self.source {
            ArticleSource::Opus(id) if self.article().and_then(Article::column_id).is_none() => {
                Some(DynamicId(id))
            }
            _ => None,
        };
        let view = cx.weak_entity();
        ui::page::more_button("article-more").dropdown_menu_with_anchor(
            Anchor::TopCenter,
            move |menu, _, _| {
                menu.item(ui::feedback::copy_text_item("复制链接", source.url().to_string()))
                    .item(
                        PopupMenuItem::new("网页打开")
                            .on_click(move |_, _, cx| crate::browser::open(source.url().as_str(), cx)),
                    )
                    .when_some(share.clone(), |menu, share| {
                        menu.item(PopupMenuItem::new("分享至私信").on_click(move |_, window, cx| {
                            window.dispatch_action(Box::new(ShareMessage(share.clone())), cx)
                        }))
                    })
                    .when_some(dynamic, |menu, id| {
                        let view = view.clone();
                        menu.item(PopupMenuItem::new("查看动态").on_click(move |_, _, cx| {
                            let _ = view.update(cx, |_, cx| cx.emit(ArticleEvent::Dynamic(id)));
                        }))
                    })
            },
        )
    }

    fn interactions(&self, article: &Article, cx: &Context<Self>) -> Div {
        let busy = self.work.is_some();
        let action = |id: &'static str, icon, label: &'static str, count: Option<u64>, selected| {
            let count = count.map_or_else(String::new, |n| n.to_string());
            ui::chip(id, count.clone(), selected, self.palette)
                .icon(icon)
                .tooltip(label)
                .accessibility_label(format!("{label} {count}"))
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div()
                    .id("article-interactions")
                    .flex()
                    .flex_wrap()
                    .gap_4()
                    .border_t_1()
                    .border_color(self.palette.panel_border())
                    .pt_3()
                    .when_some(article.dynamic.zip(article.likes), |bar, (id, likes)| {
                        let label = if likes.active { "取消点赞" } else { "点赞" };
                        bar.child(
                            action("article-like", IconName::ThumbsUp, label, likes.count, likes.active)
                                .disabled(busy)
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.update_article(Update::Like(!likes.active, id), cx);
                                })),
                        )
                    })
                    .when_some(article.dynamic.zip(article.forwards), |bar, (id, forwards)| {
                        bar.child(
                            action("article-repost", IconName::Repeat2, "转发", Some(forwards), false)
                                .on_click(
                                    cx.listener(move |view, _, window, cx| view.repost(id, window, cx)),
                                ),
                        )
                    })
                    .when(article.subject.is_some(), |bar| {
                        bar.child(
                            action(
                                "article-comments",
                                IconName::MessageCircle,
                                "评论",
                                article.comments,
                                false,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                if let Read::Ready(reading) = &view.page {
                                    reading.scroll_to_comments();
                                    cx.notify();
                                }
                            })),
                        )
                    })
                    .when_some(article.favorites, |bar, favorite| {
                        let source = article.source;
                        let label = if favorite.active { "取消收藏" } else { "收藏" };
                        bar.child(
                            action(
                                "article-favorite",
                                IconName::Star,
                                label,
                                favorite.count,
                                favorite.active,
                            )
                            .disabled(busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.update_article(Update::Favorite(!favorite.active, source), cx);
                            })),
                        )
                    }),
            )
            .when_some(self.notice.as_ref(), |bar, notice| {
                bar.child(
                    div()
                        .text_sm()
                        .text_color(rgb(self.palette.accent))
                        .child(notice.clone()),
                )
            })
    }

    fn document(&self, reading: &Reading, cx: &Context<Self>) -> Div {
        let article = &reading.article;
        let author = article.author.as_ref();
        div()
            .flex()
            .flex_col()
            .gap_4()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .id("article-author")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_3()
                            .when_some(author, |row, author| {
                                let link = SpaceLink::home(author.id);
                                let accent = rgb(self.palette.accent);
                                row.role(Role::Link)
                                    .focusable()
                                    .hover(move |row| row.text_color(accent))
                                    .focus_visible(move |row| row.text_color(accent).underline())
                                    .tab_stop(true)
                                    .cursor_pointer()
                                    .on_click(move |_, window, cx| {
                                        window.dispatch_action(Box::new(OpenSpace(link)), cx)
                                    })
                                    .child(ui_account::avatar(
                                        author.avatar.as_ref(),
                                        px(40.),
                                        self.palette,
                                    ))
                            })
                            .child(
                                div()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .gap_0p5()
                                    .when_some(author, |col, author| {
                                        col.child(
                                            div()
                                                .truncate()
                                                .font_weight(FontWeight::MEDIUM)
                                                .child(author.name.clone()),
                                        )
                                    })
                                    .when_some(article.published.as_ref(), |col, time| {
                                        col.child(
                                            div()
                                                .truncate()
                                                .text_sm()
                                                .text_color(rgb(self.palette.muted))
                                                .child(time.clone()),
                                        )
                                    }),
                            ),
                    )
                    .children(author.and_then(|a| self.follow_button(a.id, cx)))
                    .child(self.more(cx)),
            )
            .child(div().w_full().h(px(1.)).bg(self.palette.panel_border()))
    }

    fn document_row(&self, row: usize, cx: &Context<Self>) -> Option<AnyElement> {
        let Read::Ready(reading) = &self.page else {
            return None;
        };
        let footer = row + 1 == reading.comments_row();
        let content = if row == reading.comments_row() {
            self.comments.as_ref()?.0.clone().into_any_element()
        } else if footer {
            self.interactions(&reading.article, cx).into_any_element()
        } else if let Some(index) = row.checked_sub(1) {
            match reading.article.blocks.get(index)? {
                ArticleBlock::Text { kind, spans } => text_block(index, *kind, spans, self.palette),
                ArticleBlock::Image(image) => self.image(
                    reading.image_blocks.binary_search(&index).ok()?,
                    image,
                    reading.photos.clone(),
                ),
                ArticleBlock::Rule => div()
                    .my_2()
                    .w_full()
                    .h(px(1.))
                    .bg(self.palette.panel_border())
                    .into_any_element(),
            }
        } else {
            self.document(reading, cx).into_any_element()
        };
        Some(
            div()
                .w_full()
                .max_w(px(COLUMN + 2. * GUTTER))
                .mx_auto()
                .px(px(GUTTER))
                .when(row == 0, |row| row.pt(px(28.)))
                .pb(px(if row == reading.comments_row() { 28. } else { 18. }))
                .child(content)
                .into_any_element(),
        )
    }

    fn image(&self, index: usize, image: &ArticleImage, photos: Arc<[Picture]>) -> AnyElement {
        let available = column_width(self.width);
        let (width, height) = match image.size {
            Some((width, height)) => {
                let ratio = height as f32 / width as f32;
                let width = (width as f32).min(available).min(560. / ratio);
                (width, (width * ratio).max(1.))
            }
            None => (available.min(520.), 340.),
        };
        div()
            .id(("article-image", index))
            .relative()
            .focusable()
            .tab_stop(true)
            .cursor_pointer()
            .w(px(width))
            .h(px(height))
            .max_w_full()
            .mx_auto()
            .overflow_hidden()
            .child(ui::display_cover(Some(&image.still), ObjectFit::Contain, px(8.)))
            .children(pictures::actions(photos.clone(), index, width, height, self.palette))
            .on_click(move |_, window, cx| pictures::open(photos.clone(), index, window, cx))
            .into_any_element()
    }
}

impl Render for ArticleView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((editor, _)) = &self.editor {
            return editor.clone().into_any_element();
        }
        let palette = self.palette;
        let body = match &self.page {
            Read::Idle | Read::Loading { .. } => {
                div().text_color(rgb(palette.muted)).child("正在加载正文…")
            }
            Read::Ready(reading) => {
                ui::virtual_list("article-scroll", &reading.rows, cx, Self::document_row)
            }
            Read::Failed(error) => div()
                .flex()
                .flex_col()
                .items_start()
                .gap_3()
                .child(div().text_color(rgb(palette.muted)).child(error.to_string()))
                .child(
                    Button::new("article-retry")
                        .secondary()
                        .label("重新加载")
                        .on_click(cx.listener(|view, _, _, cx| view.load(cx))),
                ),
        };
        div()
            .id("article-reader")
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(palette.reading_surface().unwrap_or_else(|| rgb(palette.surface)))
            .child(if matches!(self.page, Read::Ready(_)) {
                body
            } else {
                body.when(matches!(self.page, Read::Failed(_)), |body| body.child(self.more(cx)))
                    .max_w(px(COLUMN + 2. * GUTTER))
                    .mx_auto()
                    .px(px(GUTTER))
                    .py_6()
            })
            .into_any_element()
    }
}

fn column_width(width: f32) -> f32 {
    (width - 2. * GUTTER).clamp(1., COLUMN)
}

fn text_block(index: usize, kind: TextKind, spans: &[ArticleSpan], palette: Palette) -> AnyElement {
    let block = div()
        .text_size(px(16.))
        .line_height(px(29.))
        .text_color(rgb(palette.ink).opacity(
            if palette.is_dark() && !matches!(kind, TextKind::Heading) {
                0.88
            } else {
                1.
            },
        ));
    if !matches!(kind, TextKind::Code) && spans.iter().any(|span| span.link.is_some()) {
        let mut text = String::new();
        let mut highlights = Vec::new();
        let mut ranges = Vec::new();
        let mut links = Vec::new();
        for span in spans {
            let start = text.len();
            text.push_str(&span.text);
            let range = start..text.len();
            if let Some(url) = &span.link {
                ranges.push(range.clone());
                links.push(url.clone());
            }
            highlights.push((
                range,
                gpui_kit::HighlightStyle {
                    color: span.link.as_ref().map(|_| rgb(palette.accent).into()),
                    font_weight: span.bold.then_some(FontWeight::BOLD),
                    font_style: span.italic.then_some(gpui_kit::FontStyle::Italic),
                    strikethrough: span
                        .strike
                        .then_some(gpui_kit::StrikethroughStyle { thickness: px(1.), color: None }),
                    ..Default::default()
                },
            ));
        }
        let paragraph = ui::inline_text::InlineText::new(("article-text", index), text.into(), palette)
            .highlights(highlights)
            .link_previews(links.iter().map(Some))
            .on_activate(ranges, move |index, window, cx| {
                window.dispatch_action(Box::new(OpenContentLink(links[index].clone())), cx);
            })
            .build();
        return block
            .when(matches!(kind, TextKind::Heading), |el| {
                el.text_xl().font_weight(FontWeight::BOLD)
            })
            .when(matches!(kind, TextKind::Quote), |el| {
                el.border_l_2().border_color(rgb(palette.border)).pl_3()
            })
            .child(paragraph)
            .into_any_element();
    }
    let mut html = String::new();
    let (open, close) = match kind {
        TextKind::Paragraph => ("<p>", "</p>"),
        TextKind::Heading => ("<h2>", "</h2>"),
        TextKind::Quote => ("<blockquote><p>", "</p></blockquote>"),
        TextKind::Code => ("<pre><code>", "</code></pre>"),
    };
    html.push_str(open);
    for span in spans {
        let text = escape(&span.text);
        if matches!(kind, TextKind::Code) {
            html.push_str(&text);
            continue;
        }
        for (enabled, tag) in [(span.bold, "<strong>"), (span.italic, "<em>"), (span.strike, "<del>")] {
            if enabled {
                html.push_str(tag);
            }
        }
        html.push_str(&text.replace('\n', "<br>"));
        for (enabled, tag) in [
            (span.strike, "</del>"),
            (span.italic, "</em>"),
            (span.bold, "</strong>"),
        ] {
            if enabled {
                html.push_str(tag);
            }
        }
    }
    html.push_str(close);
    block
        .child(TextView::html(("article-text", index), html))
        .into_any_element()
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}
