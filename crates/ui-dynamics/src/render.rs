mod body;
pub use body::upload_title;
mod card;
mod followed;
mod panel;

use app_core::{
    Episode,
    accounts::Purpose,
    dynamics::{MediaKind, Person, Post, Source, Topic, TopicAction, topic_report_url},
    links::LinkTarget,
    list::ListAction,
};
use gpui_kit::{
    AnyElement, Context, Div, Entity, FontWeight, Stateful, Window,
    assets::IconName,
    component::{
        Disableable, Selectable,
        button::{Button, ButtonVariants},
    },
    div, list,
    prelude::*,
    px, rgb,
};

use ui_core::snapshot::Load;
use ui_core::playback::ListPlayback;
use ui_kit::ui::{
    self,
    page::PAGE_INSET as INSET,
    toolbar::{TOOLBAR_BUTTON, ToolbarButton, ToolbarTab, icon_button},
};

use super::{
    Body, Discussion, DiscussionTab, DynamicsEvent, DynamicsView, FeedRow, FeedTab, Listing, Reader,
    ReadingPage, Screen, actions::ReactionKind, allows_post, compose::ComposeMode, feed::Feed,
};

fn dynamic_video(post: &Post) -> Option<Episode> {
    if let Some(media) = &post.media
        && let MediaKind::Video { duration, .. } = media.kind
        && let Some(url) = &media.target
        && let Some(LinkTarget::Video(link)) = LinkTarget::parse(url.as_str())
    {
        return Some(Episode {
            cover: media.cover.clone(),
            cid: None,
            link,
            title: media.label.clone(),
            duration,
        });
    }
    post.original.as_deref().and_then(dynamic_video)
}

impl Render for DynamicsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        if let Some((composer, _)) = &self.composer {
            return div().size_full().min_h_0().child(composer.clone()).into_any_element();
        }

        if matches!(self.body, Body::Feed(_)) {
            match &self.reader {
                Ok(reader) if reader.writer.is_none() => {
                    return ui::AuthGateEmptyState::Dynamics
                        .render(palette, cx, ui_account::open_guest_login)
                        .into_any_element();
                }
                Err(error) => {
                    return ui::status(
                        palette,
                        ui::Notice::Error,
                        "无法读取动态账号",
                        Some(&error.to_string()),
                    )
                    .child(Button::new("retry-dynamic-account").label("重试").on_click(cx.listener(
                        |view, _, _, cx| {
                            view.reader = Reader::selected(&view.api);
                            view.refresh(cx);
                        },
                    )))
                    .into_any_element();
                }
                Ok(_) => {}
            }
        }

        if self.panel.is_none() {
            self.ensure_detail_comments(window, cx);
            if let Some(listing) = self.body.listing_mut() {
                let prefs = &self.prefs;
                let blocked = &self.blocked_authors;
                let restoring = listing.viewport.resume.is_some();
                listing.sync(|post| allows_post(prefs, blocked, post));
                if restoring && listing.viewport.resume.is_none() {
                    let state = listing.viewport.state.clone();
                    let anchor = state.logical_scroll_top();
                    let owner = cx.weak_entity();
                    window.on_next_frame(move |_, cx| {
                        if state.logical_scroll_top() != anchor {
                            state.scroll_to(anchor);
                            let _ = owner.update(cx, |_, cx| cx.notify());
                        }
                    });
                }
            }
        }

        let panel = self.panel.as_ref();
        let header = panel.map_or_else(
            || self.header(cx),
            |panel| {
                Some(
                    flow().justify_between().child(heading(panel.title())).child(
                        Button::new("dynamic-panel-close")
                            .label("返回动态")
                            .disabled(self.work.is_some())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.close_panel();
                                cx.notify();
                            })),
                    ),
                )
            },
        );
        let content = panel.map_or_else(|| self.content(cx), |panel| self.panel(panel, cx));
        let feed = panel.is_none() && matches!(self.body, Body::Feed(_));
        let detail = panel.is_none() && matches!(self.body, Body::Post(..));
        let inset = !feed && !detail && (self.space.is_none() || panel.is_some());
        let max_width = px(self.reading_width());
        let virtualized = panel.is_none()
            && (self.body.listing().is_some()
                || matches!(&self.body, Body::Post(_, Load::Ready(_), discussion)
                if matches!(discussion.active, DiscussionTab::Reactions(_))));
        let scroll = if panel.is_some() {
            &self.panel_scroll
        } else {
            self.scroll_handle()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .size_full()
            .relative()
            .children(
                palette
                    .reading_surface()
                    .filter(|_| self.space.is_none() || panel.is_some() || self.body.listing().is_none())
                    .map(|fill| div().absolute().inset_0().w_full().max_w(max_width).mx_auto().bg(fill)),
            )
            .children((header.is_some() || self.notice.is_some()).then(|| {
                div()
                    .w_full()
                    .flex_none()
                    .when_else(
                        feed || detail,
                        |header| {
                            header.max_w(max_width).mx_auto().px(ui::rem(if feed {
                                FEED_PADDING
                            } else {
                                DETAIL_GUTTER
                            }))
                        },
                        |header| header.px(ui::rem(INSET)),
                    )
                    .when(!feed, |header| {
                        header
                            .py_2()
                            .border_b_1()
                            .border_color(palette.panel_border())
                            .when(!palette.has_wallpaper(), |header| header.bg(rgb(palette.background)))
                    })
                    .child(
                        div()
                            .w_full()
                            .max_w(max_width)
                            .mx_auto()
                            .flex()
                            .flex_col()
                            .gap_2()
                            .children(header)
                            .children(self.notice.as_ref().map(|notice| {
                                self.muted(notice.clone())
                                    .px_2()
                                    .py_1()
                                    .rounded_md()
                                    .bg(palette.subtle_fill())
                            })),
                    )
            }))
            .child({
                let column = div()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .w_full()
                    .when(!virtualized || detail, |column| column.max_w(max_width).mx_auto())
                    .when(!detail, |column| column.pb_3())
                    .when(inset, |column| column.pt_3())
                    .when(virtualized, |column| column.flex_1())
                    .child(content);
                if virtualized {
                    div()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .when(inset, |viewport| viewport.px(ui::rem(INSET)))
                        .child(column)
                } else {
                    ui::scroll_area(
                        scroll,
                        div()
                            .id(if panel.is_some() {
                                "dynamic-panel-scroll"
                            } else {
                                "dynamic-feed-scroll"
                            })
                            .w_full()
                            .when(inset, |viewport| viewport.px(ui::rem(INSET)))
                            .child(column.min_h_full()),
                    )
                }
            })
            .children(feed.then(|| self.feed_status(max_width, cx)).flatten())
            .into_any_element()
    }
}

const AVATAR_SIZE: f32 = 36.;
const AUTHOR_GAP: f32 = 12.;
const DETAIL_GUTTER: f32 = 16.;
const SPACE_CARD_PADDING: f32 = 14.;
const FEED_PADDING: f32 = 17.;
const INLINE_COMMENTS_PADDING: f32 = 10.5;

impl DynamicsView {
    pub fn composer_title(&self, cx: &gpui_kit::App) -> Option<&'static str> {
        self.composer.as_ref().map(|(editor, _)| editor.read(cx).heading())
    }

    pub fn topic_query(&self) -> Option<&Entity<gpui_kit::base::input::InputState>> {
        match &self.body {
            Body::Topics { query, .. } if self.composer.is_none() => Some(query),
            _ => None,
        }
    }

    pub fn reading_width(&self) -> f32 {
        let (reference, inset) = match (&self.panel, &self.body) {
            (None, Body::Feed(_)) => (ReadingPage::DynamicsFeed.default_width(self.scale), 0.),
            (None, Body::Post(..)) => (ReadingPage::DynamicDetail.default_width(self.scale), 0.),
            (None, Body::User(..)) if self.space.is_some() => (self.width, 0.),
            (None, Body::Topics { .. }) => (920. * self.scale, INSET),
            _ => (ReadingPage::DynamicDetail.default_width(self.scale), INSET),
        };
        let available = (self.width - 2. * inset * self.scale).max(1.);
        self.column_width.unwrap_or(reference).min(available)
    }

    fn post_body_width(&self, detail: bool) -> f32 {
        let inset = if detail {
            2. * DETAIL_GUTTER
        } else {
            let padding = if matches!(self.body, Body::Feed(_)) {
                2. * FEED_PADDING
            } else {
                0.
            };
            padding + AVATAR_SIZE + AUTHOR_GAP
        };
        let card_inset = if !detail && self.space.is_some() {
            2. * (SPACE_CARD_PADDING * self.scale + 1.)
        } else {
            0.
        };
        (self.reading_width() - inset * self.scale - card_inset).max(1.)
    }

    pub(super) fn comments_width(&self) -> f32 {
        let detail = matches!(self.body, Body::Post(..));
        let inset = if detail {
            0.
        } else {
            2. * (INLINE_COMMENTS_PADDING * self.scale + 1.)
        };
        (self.post_body_width(detail) - inset).max(1.)
    }

    fn toolbar_feed(&self) -> Option<&Feed> {
        let Body::Feed(feed) = &self.body else {
            return None;
        };
        (self.signed_in().is_some() && self.composer.is_none() && self.panel.is_none()).then_some(feed)
    }

    pub fn toolbar_actions(&self, entity: &Entity<Self>) -> Option<[ToolbarButton; 2]> {
        self.toolbar_feed()?;
        let topics = entity.downgrade();
        let compose = entity.downgrade();
        Some([
            ToolbarButton::icon(
                icon_button("dynamic-topics", IconName::Hash, "话题广场", TOOLBAR_BUTTON).on_click(
                    move |_, _, cx| {
                        let _ = topics.update(cx, |_, cx| {
                            cx.emit(DynamicsEvent::Open(Screen::Topics(String::new())));
                        });
                    },
                ),
            ),
            ToolbarButton::icon(
                icon_button("dynamic-compose", IconName::FileText, "发布动态", TOOLBAR_BUTTON)
                    .disabled(self.work.is_some())
                    .on_click(move |_, window, cx| {
                        let _ = compose.update(cx, |view, cx| {
                            view.open_editor(ComposeMode::New(None), window, cx);
                        });
                    }),
            ),
        ])
    }

    pub fn toolbar_tabs(&self, entity: &Entity<Self>) -> Vec<ToolbarTab> {
        let Some(feed) = self.toolbar_feed() else {
            return Vec::new();
        };
        let feed_tab = |target, label| {
            let entity = entity.downgrade();
            ToolbarTab::new(label, target == feed.tab, move |event, _, cx| {
                let _ = entity.update(cx, |view, cx| {
                    let Body::Feed(feed) = &view.body else { return };
                    if feed.scroll_reselected_feed(target, event.click_count()) {
                        cx.stop_propagation();
                        cx.notify();
                    } else if feed.tab == target {
                        view.select_feed_tab(target, cx);
                    } else {
                        cx.emit(DynamicsEvent::SelectFeed(target));
                    }
                });
            })
        };
        vec![
            feed_tab(FeedTab::All, "全部"),
            feed_tab(FeedTab::Video, "投稿"),
            feed_tab(FeedTab::TextAndImage, "图文"),
            feed_tab(FeedTab::Forward, "转发"),
            feed_tab(FeedTab::Pgc, "番剧"),
        ]
    }

    pub fn can_refresh(&self) -> bool {
        self.composer.is_none()
            && self.panel.is_none()
            && self.work.is_none()
            && (!matches!(self.body, Body::Feed(_)) || self.signed_in().is_some())
    }

    pub fn refresh_feedback(&self, cx: &gpui_kit::App) -> (bool, bool) {
        match &self.body {
            Body::Feed(feed) => (
                feed.active
                    .refreshed_unchanged
                    .as_ref()
                    .is_some_and(|feedback| feedback.read(cx).active()),
                feed.active.loading_head(),
            ),
            Body::Topics { .. } => (false, self.request.is_some()),
            _ => (false, false),
        }
    }

    fn queued_videos<'a>(&'a self, listing: &'a Listing) -> impl Iterator<Item = Episode> + 'a {
        listing.posts.rows.items.iter().filter_map(|row| match row {
            FeedRow::Post(post) if self.allows_post(post) => dynamic_video(post),
            _ => None,
        })
    }

    fn play_loaded(&mut self, action: ListAction, _: &mut Window, cx: &mut Context<Self>) {
        let Some(listing) = self.body.listing() else {
            return;
        };
        let mut seen = std::collections::HashSet::new();
        let entries = self
            .queued_videos(listing)
            .filter(|episode| seen.insert((episode.link.id.clone(), episode.link.part)))
            .collect();
        if let Some(playback) = ListPlayback::new(entries, action, cx) {
            cx.emit(DynamicsEvent::Playlist(playback));
        }
    }

    fn header(&self, cx: &Context<Self>) -> Option<Div> {
        let busy = self.work.is_some();
        let actions = |listing| {
            flow().children(self.queued_videos(listing).next().is_some().then(|| {
                ui::page::list_playback_button(
                    "dynamic-playback",
                    !busy,
                    "播放已加载的动态视频",
                    self.palette,
                    cx,
                    Self::play_loaded,
                )
            }))
        };
        let row = flow().justify_between();
        Some(match &self.body {
            Body::Feed(_) | Body::Topics { .. } => return None,
            Body::User(..) if self.space.is_some() => return None,
            Body::User(person, listing) => {
                let own = self.signed_in().is_some_and(|writer| writer.uid() == person.id);
                row.child(heading(if own {
                    "我的动态".into()
                } else {
                    person.name.clone()
                }))
                .child(
                    actions(listing)
                        .when(own, |actions| actions.child(self.compose_button(None, busy, cx))),
                )
            }
            Body::Topic { topic, listing, .. } => row
                .child(heading(if topic.name.is_empty() {
                    "话题".into()
                } else {
                    format!("#{}#", topic.name)
                }))
                .child(actions(listing).child(self.compose_button(
                    Some(topic.clone()),
                    busy || topic.name.is_empty(),
                    cx,
                ))),
            Body::Folded(topic, listing) => row
                .child(heading(if topic.name.is_empty() {
                    "折叠的动态".into()
                } else {
                    format!("#{}# 折叠的动态", topic.name)
                }))
                .child(actions(listing)),
            Body::Post(..) => row.child(heading("动态详情")),
        })
    }

    fn content(&self, cx: &Context<Self>) -> Div {
        match &self.body {
            Body::Feed(feed) => div()
                .flex()
                .flex_col()
                .flex_1()
                .min_h_0()
                .children(feed.shows_followed().then(|| {
                    div()
                        .flex_none()
                        .w_full()
                        .max_w(px(self.reading_width()))
                        .mx_auto()
                        .px(ui::rem(FEED_PADDING))
                        .child(self.followed_rail(feed, cx))
                }))
                .child(self.listing(&feed.active.listing, cx)),
            Body::User(_, listing) | Body::Folded(_, listing) => self.listing(listing, cx),
            Body::Post(_, post, discussion) => match post {
                Load::Loading => ui::notice(self.palette, "正在加载动态…", None)
                    .mx(ui::rem(DETAIL_GUTTER))
                    .my_3(),
                Load::Ready(_) if matches!(discussion.active, DiscussionTab::Reactions(_)) => {
                    self.reaction_list(discussion, cx)
                }
                Load::Ready(post) => div()
                    .child(div().px(ui::rem(DETAIL_GUTTER)).child(self.post_card(post, true, cx)))
                    .child(self.discussion(post, cx)),
                Load::Failed(error) => {
                    ui::request_notice(self.palette, "无法打开动态", error, self.refresh_button(cx))
                        .mx(ui::rem(DETAIL_GUTTER))
                        .my_3()
                }
            },
            Body::Topics { results, keyword, .. } => match results {
                Load::Loading => ui::notice(self.palette, "正在加载话题…", None),
                Load::Failed(error) => {
                    ui::request_notice(self.palette, "无法加载话题", error, self.refresh_button(cx))
                }
                Load::Ready(items) if items.is_empty() => ui::notice(
                    self.palette,
                    if keyword.is_empty() {
                        "暂无热门话题"
                    } else {
                        "没有匹配的话题"
                    },
                    None,
                ),
                Load::Ready(items) => {
                    let columns = if self.width >= 560. * self.scale { 2 } else { 1 };
                    self.section()
                        .p_4()
                        .rounded_lg()
                        .bg(self.palette.surface_fill())
                        .border_1()
                        .border_color(self.palette.panel_border())
                        .child(heading(if keyword.is_empty() {
                            "热门话题"
                        } else {
                            "话题搜索结果"
                        }))
                        .child(ui::page::ranked_columns(items, columns, |index, topic| {
                            let topic = topic.clone();
                            ui::page::ranked_row(
                                format!("dynamic-topic-{}", topic.id),
                                index + 1,
                                topic.name.clone(),
                                self.palette,
                            )
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(DynamicsEvent::Open(Screen::Topic(topic.clone())));
                            }))
                        }))
                }
            },
            Body::Topic { listing, .. } => self.listing(listing, cx),
        }
    }

    fn listing_header(&self, cx: &Context<Self>) -> Div {
        let controls = match &self.body {
            Body::Topic { details, listing, .. } => {
                let busy = self.work.is_some();
                let section = match details {
                    Load::Loading => self.muted("正在加载话题信息…"),
                    Load::Failed(error) => self.muted(error.to_string()),
                    Load::Ready(detail) => {
                        let like = detail.topic.clone();
                        let favorite = detail.topic.clone();
                        let share = detail.topic.url();
                        let report = topic_report_url(&detail.topic);
                        let liked = detail.liked;
                        let saved = detail.favorite;
                        self.section()
                            .children(
                                (!detail.description.is_empty())
                                    .then(|| div().child(detail.description.clone())),
                            )
                            .child(
                                flow()
                                    .child(
                                        Button::new("dyn-topic-like")
                                            .ghost()
                                            .disabled(busy)
                                            .selected(liked)
                                            .label(format!(
                                                "{} {}",
                                                if liked { "已点赞" } else { "点赞" },
                                                detail.likes
                                            ))
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.topic_action(
                                                    like.clone(),
                                                    TopicAction::Like(!liked),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(
                                        Button::new("dyn-topic-favorite")
                                            .ghost()
                                            .disabled(busy)
                                            .selected(saved)
                                            .label(if saved { "取消收藏" } else { "收藏" })
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.topic_action(
                                                    favorite.clone(),
                                                    TopicAction::Favorite(!saved),
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                    .child(ui::feedback::copy_button(
                                        "dyn-topic-share",
                                        "复制话题链接",
                                        share.to_string(),
                                        |button| button.ghost(),
                                    ))
                                    .child(
                                        Button::new("dyn-topic-report")
                                            .ghost()
                                            .label("举报话题")
                                            .on_click(move |_, _, cx| cx.open_url(report.as_str())),
                                    ),
                            )
                    }
                };
                let active = match listing.source {
                    Source::Topic { sort, .. } => sort,
                    _ => None,
                };
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(section)
                    .when(!listing.sorts.is_empty(), |body| {
                        body.child(flow().children(listing.sorts.iter().map(|sort| {
                            let id = sort.id;
                            Button::new(format!("dynamic-sort-{id}"))
                                .ghost()
                                .label(sort.label.clone())
                                .selected(Some(id) == active)
                                .on_click(cx.listener(move |view, _, _, cx| view.choose_sort(id, cx)))
                        })))
                    })
            }
            _ => div(),
        };
        div().w_full().child(controls)
    }

    pub(super) fn discussion_tabs(&self, owner: &Entity<Self>) -> Option<AnyElement> {
        let Body::Post(_, Load::Ready(post), discussion) = &self.body else {
            return None;
        };
        let tabs = [
            (DiscussionTab::Comments, "discussion-comments", "评论", post.stats.comments),
            (
                DiscussionTab::Reactions(ReactionKind::Reposts),
                "discussion-reposts",
                ReactionKind::Reposts.label(),
                post.stats.forwards,
            ),
            (
                DiscussionTab::Reactions(ReactionKind::Likes),
                "discussion-likes",
                ReactionKind::Likes.label(),
                post.stats.likes,
            ),
        ];
        let owner = owner.downgrade();
        Some(
            ui::page::underline_tabs("dynamic-discussion-tabs")
                .font_features(ui::tabular_numbers())
                .children(tabs.map(|(tab, id, label, count)| {
                    let owner = owner.clone();
                    ui::page::underline_tab(
                        id,
                        format!("{label} {}", ui::reaction_count(count)),
                        discussion.active == tab,
                        self.palette,
                    )
                    .px_0()
                    .mr_3()
                    .on_click(move |_, _, cx| {
                        let _ = owner.update(cx, |view, cx| view.select_discussion(tab, cx));
                    })
                }))
                .into_any_element(),
        )
    }

    fn discussion(&self, post: &Post, cx: &Context<Self>) -> Stateful<Div> {
        let section = div()
            .id("dynamic-discussion")
            .anchor_scroll(Some(self.discussion_anchor.clone()))
            .w_full()
            .min_h(self.scroll.bounds().size.height)
            .border_t_1()
            .border_color(self.palette.panel_border())
            .px(ui::rem(DETAIL_GUTTER))
            .py_3();
        if let Some(comments) = self.visible_comments() {
            return section.child(comments.view.clone());
        }
        section
            .flex()
            .flex_col()
            .gap_3()
            .children(self.discussion_tabs(&cx.entity()))
            .child(self.muted(if post.comments_closed {
                "评论已关闭"
            } else {
                "评论不可用"
            }))
    }

    fn reaction_list(&self, discussion: &Discussion, cx: &Context<Self>) -> Div {
        let DiscussionTab::Reactions(kind) = discussion.active else {
            return div();
        };
        let count = discussion.reactions(kind).rows.len() + 3;
        let state = discussion.reaction_list.get_or_init(|| {
            let state = gpui_kit::ListState::new(count, gpui_kit::ListAlignment::Top, px(320.));
            state.scroll_to(gpui_kit::ListOffset {
                item_ix: 0,
                offset_in_item: -self.scroll.offset().y,
            });
            state
        });
        let previous = state.item_count();
        if previous != count {
            let stable = count.min(previous) - 1;
            state.splice(stable..previous, count - stable);
        }
        ui::virtual_list("dynamic-reactions", state, cx, move |view, index, cx| {
            let Body::Post(_, Load::Ready(post), discussion) = &view.body else {
                return None;
            };
            let people = discussion.reactions(kind);
            let row = div().w_full().px(ui::rem(DETAIL_GUTTER));
            let element = match index {
                0 => row.child(view.post_card(post, true, cx)),
                1 => row
                    .border_t_1()
                    .border_color(view.palette.panel_border())
                    .py_3()
                    .children(view.discussion_tabs(&cx.entity())),
                _ => match people.rows.get(index - 2) {
                    Some(reaction) => row.pb_2().child(view.reaction_row(index - 2, reaction, cx)),
                    None => row.pb_3().child(view.reaction_status(kind, people, cx)),
                },
            };
            Some(element.into_any_element())
        })
    }

    fn listing(&self, listing: &Listing, cx: &Context<Self>) -> Div {
        let count = listing.viewport.len();
        let state = listing.viewport.state.clone();
        let owner = cx.weak_entity();
        let source = listing.source;
        let rows = list(state.clone(), move |index, _, cx| {
            owner
                .update(cx, |view, cx| {
                    if let Some(listing) =
                        view.body.listing_mut().filter(|listing| listing.source == source)
                        && let Some(position) = listing.viewport.position(index)
                    {
                        listing.posts.rows.prepare(position);
                    }
                    let element = (|| {
                        let Some(listing) =
                            view.body.listing().filter(|listing| listing.source == source)
                        else {
                            return div().into_any_element();
                        };
                        if index == 0 {
                            return view.listing_header(cx).into_any_element();
                        }
                        let Some(position) = listing.viewport.position(index) else {
                            return view.listing_status(listing, count == 0, cx).into_any_element();
                        };
                        let Some(row) = listing.posts.rows.get(position) else {
                            return div().into_any_element();
                        };
                        match row {
                            FeedRow::Post(post) => view
                                .post_card(post, false, cx)
                                .when(view.space.is_some(), |row| {
                                    row.rounded_lg()
                                        .border_1()
                                        .border_color(view.palette.panel_border())
                                        .bg(view.palette.surface_fill())
                                        .px(ui::rem(SPACE_CARD_PADDING))
                                        .mb_3()
                                })
                                .when(view.space.is_none() && index < count, |row| {
                                    row.border_b_1().border_color(view.palette.panel_border())
                                })
                                .into_any_element(),
                            FeedRow::Folded(label) => {
                                let target = match (&view.body, listing.source) {
                                    (Body::Topic { topic, .. }, Source::Topic { sort, .. }) => {
                                        Some(Screen::FoldedTopic { topic: topic.clone(), sort })
                                    }
                                    _ => None,
                                };
                                view.section()
                                    .child(
                                        Button::new(("dynamic-folded-topic", position))
                                            .ghost()
                                            .label(label.clone())
                                            .disabled(target.is_none())
                                            .on_click(cx.listener(move |_, _, _, cx| {
                                                if let Some(target) = &target {
                                                    cx.emit(DynamicsEvent::Open(target.clone()));
                                                }
                                            })),
                                    )
                                    .into_any_element()
                            }
                        }
                    })();
                    let feed = matches!(view.body, Body::Feed(_));
                    div()
                        .w_full()
                        .child(
                            div()
                                .w_full()
                                .max_w(px(view.reading_width()))
                                .mx_auto()
                                .when(feed, |row| row.px(ui::rem(FEED_PADDING)))
                                .child(element),
                        )
                        .into_any_element()
                })
                .unwrap_or_else(|_| div().into_any_element())
        })
        .size_full();
        let owner = cx.weak_entity();
        let cursor = listing.posts.next.clone();
        let can_append = cursor.is_some()
            && !listing.pagination_paused()
            && listing.posts.request.is_none()
            && listing.posts.error.is_none();
        div().flex().flex_col().flex_1().min_h_0().w_full().child(
            div()
                .relative()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(ui::scrolling_list("dynamic-timeline", &state, rows))
                .child(ui::theme::EdgeScrollbarTheme::scope(
                    gpui_kit::component::scroll::Scrollbar::vertical(&listing.viewport.state),
                    cx,
                ))
                .when(can_append, |body| {
                    body.on_children_prepainted(move |_, window, cx| {
                        let viewport = state.viewport_bounds();
                        let near_bottom = state.bounds_for_item(count + 1).is_some_and(|last| {
                            last.top() <= viewport.bottom() + viewport.size.height / 2.
                        });
                        if viewport.size.height <= px(0.) || !near_bottom {
                            return;
                        }
                        let owner = owner.clone();
                        let cursor = cursor.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = owner.update(cx, |view, cx| {
                                if view.panel.is_none()
                                    && view.composer.is_none()
                                    && view.body.listing().is_some_and(|listing| {
                                        listing.source == source
                                            && listing.posts.next == cursor
                                            && listing.posts.error.is_none()
                                            && listing.posts.request.is_none()
                                    })
                                {
                                    view.load_feed(true, cx);
                                }
                            });
                        });
                    })
                }),
        )
    }

    fn listing_status(&self, listing: &Listing, empty: bool, cx: &Context<Self>) -> Div {
        let state = &listing.posts;
        let loading = state.request.is_some()
            || matches!(&self.body, Body::Feed(feed) if feed.active.loading_head());
        div()
            .w_full()
            .min_h(px(1.))
            .when(
                empty && state.loaded && !loading && state.error.is_none() && state.next.is_none(),
                |body| {
                    let title = match listing.source {
                        _ if self.space.as_ref().is_some_and(|(_, keyword)| !keyword.is_empty()) => {
                            "没有匹配的动态"
                        }
                        Source::Video => "暂无视频动态",
                        Source::TextAndImage => "暂无图文动态",
                        Source::Forward => "暂无转发动态",
                        Source::Pgc => "暂无追番或追剧更新",
                        _ => "暂无动态",
                    };
                    body.child(ui::notice(self.palette, title, None))
                },
            )
            .when(!loading && state.error.is_none() && listing.pagination_paused(), |body| {
                body.child(
                    ui::notice(self.palette, "这几页没有匹配的动态", None).child(
                        Button::new("dynamic-continue")
                            .label("查看更早的动态")
                            .on_click(cx.listener(|view, _, _, cx| view.load_feed(true, cx))),
                    ),
                )
            })
            .when(loading, |body| body.child(ui::notice(self.palette, "正在加载动态…", None)))
            .children(state.error.as_ref().map(|error| {
                let append = error.append;
                if error.error.needs_sign_in() {
                    return ui::status(self.palette, ui::Notice::SignIn, "登录后查看动态", None).child(
                        ui_account::login_button(
                            "dynamic-feed-login",
                            Purpose::Main,
                            cx,
                            move |view, _, cx| view.load_feed(append, cx),
                        )
                        .secondary(),
                    );
                }
                ui::request_notice(
                    self.palette,
                    "无法加载动态",
                    &error.error,
                    Button::new("dynamic-feed-retry")
                        .label("重试")
                        .on_click(cx.listener(move |view, _, _, cx| view.load_feed(append, cx))),
                )
            }))
    }

    fn refresh_button(&self, cx: &Context<Self>) -> Button {
        Button::new("dynamic-refresh")
            .ghost()
            .label("刷新")
            .disabled(self.work.is_some())
            .on_click(cx.listener(|view, _, _, cx| view.refresh(cx)))
    }

    fn feed_status(&self, width: gpui_kit::Pixels, cx: &Context<Self>) -> Option<Div> {
        let Body::Feed(feed) = &self.body else {
            return None;
        };
        let entry = &feed.active;
        if let Some(error) = &entry.refresh_error {
            let status = div()
                .flex()
                .items_center()
                .gap_2()
                .block_mouse_except_scroll()
                .rounded_md()
                .bg(self.palette.field_fill())
                .border_1()
                .border_color(self.palette.panel_border())
                .pl_3()
                .child(self.muted(error.to_string()))
                .children(error.can_retry().then(|| {
                    Button::new("dynamic-refresh-retry")
                        .ghost()
                        .label("重试")
                        .on_click(cx.listener(|view, _, _, cx| view.refresh(cx)))
                }));
            return Some(
                div()
                    .absolute()
                    .top_3()
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(status),
            );
        }
        (entry.has_new_page() && !entry.loading_head()).then(|| {
            let action = ui::browse::scroll_button("dynamic-new-posts", IconName::ArrowUp, "有新动态")
                .on_click(cx.listener(|view, _, _, cx| view.accept_new_feed(cx)));
            ui::browse::scroll_actions(self.palette, width, None, action, cx)
        })
    }

    fn compose_button(&self, topic: Option<Topic>, busy: bool, cx: &Context<Self>) -> Button {
        Button::new("dynamic-compose")
            .primary()
            .label("发布动态")
            .disabled(busy)
            .on_click(cx.listener(move |view, _, window, cx| {
                view.open_editor(ComposeMode::New(topic.clone()), window, cx);
            }))
    }

    fn avatar(&self, person: Option<&Person>) -> Div {
        div()
            .size(ui::rem(AVATAR_SIZE))
            .flex_none()
            .rounded_full()
            .overflow_hidden()
            .child(ui::original_avatar(person.and_then(|person| person.avatar.as_ref())))
    }

    fn section(&self) -> Div {
        div().w_full().min_w_0().flex().flex_col().gap_3().py(ui::rem(12.))
    }

    fn muted(&self, text: impl Into<gpui_kit::SharedString>) -> Div {
        ui::caption(self.palette).text_sm().child(text.into())
    }
}

fn flow() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

fn heading(text: impl Into<gpui_kit::SharedString>) -> Div {
    div().text_base().font_weight(FontWeight::SEMIBOLD).child(text.into())
}
