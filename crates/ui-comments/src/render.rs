mod emotes;

use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use std::{cell::Cell, collections::BTreeMap, ops::Range, rc::Rc, sync::Arc};

use app_core::{
    RequestError,
    accounts::Purpose,
    download,
    comments::{Action, Comment, Pin, Sort, Source, Vote},
    links::{CommentAnchor, SpaceLink},
};
use gpui_kit::{
    AnyElement, App, Context, Div, Entity, FontWeight, HighlightStyle, KeyContext, ListSizingBehavior,
    MouseButton, MouseDownEvent, ObjectFit, Pixels, Rems, Stateful, Window,
    assets::IconName,
    base::{
        Button as RowButton, ElementExt, GlobalState, TextSelection,
        input::{Escape as InputEscape, TextareaState},
    },
    component::{
        ActiveTheme, Disableable, Icon, Selectable, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        collapsible::Collapsible,
        input::{Input, InputToken, Textarea},
        menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem},
        tab::Tab,
        tooltip::Tooltip,
    },
    div, img, list,
    prelude::*,
    px, rems, rgb,
};
use url::Url;

use super::{
    CommentsView, Id, Pagination, Panel, Thread, ThreadMode,
    compose::{Destination, Editor, MAX_PICTURES, Picker, SendOrigin, emote_url},
    format,
    sent::{Filter, Sent},
};
use ui_core::{
    actions::{Dismiss, OpenSpace},
    browser,
    services::CurrentSettings,
    snapshot::{Load, Read},
    shortcuts::{
        COMMENT_INPUT_CONTEXT, COMMENT_REPLIES_CONTEXT, CommentCommand, FixedAction, MovePlayerPane,
        SEND_COMMENT_SHORTCUT, SendComment,
    },
};
use ui_kit::ui::{
    self,
    keycaps::shortcut_keycaps,
    picture_input::{PictureInput, PictureSource},
    rem,
    scroll_latch::NestedListRouting,
};

const AVATAR_SIZE: f32 = 32.;
const REPLY_AVATAR_SIZE: f32 = 24.;
const COMMENT_GAP: f32 = 12.;
const COMMENT_PADDING: f32 = 14.;
const REPLY_INDENT: Rems = rem(AVATAR_SIZE + COMMENT_GAP);
#[cfg(test)]
const REPLY_TEXT_INDENT: Rems = rem(REPLY_AVATAR_SIZE + COMMENT_GAP);
const TREE_INDENT: Rems = rem(60.);
const TREE_PADDING: Rems = rem(12.);
const COMMENT_CARD: &str = "comment-card";
const THREAD_PADDING: Rems = rems(0.75);
const PAGE_PADDING: Rems = rems(1.);
const COMMENTS_MAX_WIDTH: Pixels = px(ui_core::preferences::DEFAULT_COMMENT_WIDTH);
const BODY_MAX_WIDTH: Rems = rem(720.);
const COMMENT_SORTS: [Sort; 2] = [Sort::Hot, Sort::New];
pub(super) const INLINE_REPLY_LIMIT: usize = 12;

fn prefetch_comments(rows: Div, append: impl FnOnce(&mut App) + Clone + 'static) -> Div {
    ui::page::on_list_near_bottom(
        rows,
        ui::page::PaginationTrigger::HalfViewportBeforeBottom,
        px(0.),
        append,
    )
}

fn sidebar_viewport(
    frame: &ui::scroll_latch::ScrollFrame<gpui_kit::ElementId>,
    scroll: &gpui_kit::ScrollHandle,
    section: impl IntoElement,
) -> Div {
    frame
        .scroll_area(scroll, div().id("player-sidebar-comments-scroll").child(section), true)
        .size_full()
}

fn nested_picker(
    frame: Option<&ui::scroll_latch::ScrollFrame<gpui_kit::ElementId>>,
    id: &'static str,
    scroll: &gpui_kit::ScrollHandle,
    height: Rems,
    content: impl IntoElement,
) -> Stateful<Div> {
    let picker = div()
        .id(id)
        .max_h(height)
        .overflow_y_scroll()
        .track_scroll(scroll)
        .child(content);
    match frame {
        Some(frame) => frame.chain_vertical_scroll(id.into(), scroll, picker),
        None => picker,
    }
}

fn expansion_action(expanded: bool) -> (&'static str, &'static str) {
    if expanded {
        ("chevron-up", "收起")
    } else {
        ("chevron-down", "展开")
    }
}

impl Render for CommentsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let can_toggle_replies = self.sync_keyboard(window).is_some();
        if self.pending_reveal.is_some() {
            self.keyboard.clear_reveal();
        }
        if self.scroll.presentation == super::CommentsPresentation::PlayerSidebar {
            let frame = self.scroll.latch.frame();
            self.scroll.frame = Some(frame.clone());
            return sidebar_viewport(
                &frame,
                self.scroll.active().target.area(),
                self.section(can_toggle_replies, window, cx),
            )
            .into_any_element();
        }
        let local_frame = self.scroll.page_frame.is_none().then(|| self.scroll.latch.frame());
        self.scroll.frame = self.scroll.page_frame.clone().or_else(|| local_frame.clone());
        if self.source.is_none() {
            return self
                .section(can_toggle_replies, window, cx)
                .when_some(local_frame, |section, frame| frame.observe(section))
                .into_any_element();
        }

        let shell = div()
            .id("content-comments")
            .when_some(self.palette.reading_surface(), |shell, fill| shell.bg(fill))
            .flex_1()
            .min_h_0()
            .px(PAGE_PADDING)
            .py_5();
        let title = match self.source {
            Some(Source::Episode(_) | Source::Season(_) | Source::Media(_)) => "番剧",
            Some(Source::Article(_)) => "专栏",
            _ => "动态",
        };
        let url = self.url.clone();
        let header = flow()
            .justify_between()
            .child(
                div().text_lg().font_weight(FontWeight::SEMIBOLD).child(
                    self.content()
                        .map(|content| content.title.clone())
                        .unwrap_or_else(|| title.into()),
                ),
            )
            .child(
                Button::new("open-content-source")
                    .secondary()
                    .label("打开原内容")
                    .on_click(move |_, _, cx| browser::open(url.as_str(), cx)),
            )
            .when_some(self.source.and_then(bangumi_source), |header, source| {
                header.child(
                    Button::new("cache-bangumi")
                        .secondary()
                        .label(if self.download_panel.is_some() {
                            "收起缓存面板"
                        } else {
                            "缓存番剧"
                        })
                        .on_click(cx.listener(move |view, _, window, cx| {
                            if view.download_panel.take().is_none() {
                                view.download_panel =
                                    Some((view.integrations.download_panel)(source.clone(), window, cx));
                            }
                            cx.notify();
                        })),
                )
            });

        let body = match &self.content {
            Load::Loading => ui::notice(self.palette, "正在加载内容…", None).into_any_element(),
            Load::Failed(error) => self
                .request_notice(
                    "内容加载失败",
                    error,
                    |view, cx| {
                        if !view.sync_reader(cx) {
                            view.start(cx);
                        }
                    },
                    cx,
                )
                .into_any_element(),
            Load::Ready(content) => {
                let bangumi = matches!(
                    self.source,
                    Some(Source::Episode(_) | Source::Season(_) | Source::Media(_))
                );
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when(!content.description.trim().is_empty(), |body| {
                        let links = BTreeMap::new();
                        let summary = format::comment_body(
                            &content.description,
                            &content.emotes,
                            &BTreeMap::new(),
                            &links,
                            false,
                        );
                        let message =
                            super::inline::Message::from_fragments(summary.fragments, window.rem_size());
                        body.child(
                            div()
                                .id("content-summary")
                                .text_sm()
                                .line_height(message.line_height())
                                .text_color(rgb(self.palette.muted))
                                .child(message.into_text(Vec::new(), true, self.palette)),
                        )
                    })
                    .when(!content.episodes.is_empty(), |body| {
                        body.child(
                            flow().child(
                                Button::new("comment-episodes")
                                    .secondary()
                                    .label(if self.episodes_open {
                                        "收起选集"
                                    } else {
                                        "选择剧集"
                                    })
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.episodes_open = !view.episodes_open;
                                        cx.notify();
                                    })),
                            ),
                        )
                        .when(self.episodes_open, |body| {
                            let width = f32::from(self.content_width(window));
                            let scale = f32::from(window.rem_size()) / f32::from(ui::BASE_REM_SIZE);
                            let columns = (width / (160. * scale)).floor().clamp(1., 5.) as u16;
                            let grid = ui::grid::CardGrid::fit(width, 6. * scale, columns);
                            let episodes = grid.items(
                                content.episodes.len(),
                                px(30. * scale),
                                cx,
                                |view, index, cx| {
                                    let Load::Ready(content) = &view.content else {
                                        return None;
                                    };
                                    let (episode, title) = content.episodes.get(index)?;
                                    let episode = *episode;
                                    Some(
                                        Button::new(("comment-episode", episode.get() as usize))
                                            .secondary()
                                            .w_full()
                                            .min_w_0()
                                            .tooltip(title.clone())
                                            .child(div().min_w_0().truncate().child(title.clone()))
                                            .selected(view.source == Some(Source::Episode(episode)))
                                            .disabled(view.work.is_some())
                                            .on_click(cx.listener(move |view, _, window, cx| {
                                                view.switch_episode(episode, window, cx);
                                            }))
                                            .into_any_element(),
                                    )
                                },
                            );
                            body.child(nested_picker(
                                self.scroll.frame.as_ref(),
                                "comment-episode-list",
                                &self.scroll.episodes,
                                rem(178.),
                                episodes,
                            ))
                        })
                    })
                    .when(
                        !bangumi || self.prefs.show_bangumi || CommentAnchor::parse(&self.url).is_some(),
                        |body| body.child(self.section(can_toggle_replies, window, cx)),
                    )
                    .into_any_element()
            }
        };
        let shell = shell.child(
            div()
                .w_full()
                .max_w(COMMENTS_MAX_WIDTH)
                .mx_auto()
                .flex()
                .flex_col()
                .gap_4()
                .child(header)
                .children(self.download_panel.clone())
                .child(body),
        );
        let scroll = self.scroll.active().target.area();
        match local_frame {
            Some(frame) => frame.scroll_area(scroll, shell, false),
            None => ui::scroll_area_without_scrollbar(scroll, shell),
        }
        .into_any_element()
    }
}

impl CommentsView {
    pub(super) fn content_width(&self, window: &Window) -> Pixels {
        let width = px(self.width);
        if self.player_pane && self.scroll.presentation == super::CommentsPresentation::Page {
            return width.max(px(1.));
        }
        let width = if self.source.is_none() {
            width
        } else {
            width - PAGE_PADDING.to_pixels(window.rem_size()) * 2.
        };
        width.clamp(px(1.), COMMENTS_MAX_WIDTH)
    }

    fn switch_episode(&mut self, episode: Id, window: &mut Window, cx: &mut Context<Self>) {
        let source = Source::Episode(episode);
        if self.source == Some(source) {
            return;
        }
        let url = match Url::parse(&format!("https://www.bilibili.com/bangumi/play/ep{episode}")) {
            Ok(url) => url,
            Err(error) => {
                eprintln!("无法生成剧集 {episode} 的评论地址：{error}");
                return;
            }
        };
        self.source = Some(source);
        self.download_panel = None;
        self.url = url;
        self.content = Load::Loading;
        self.page = Load::Loading;
        self.panel = Panel::Comments;
        self.clear_selection();
        self.keyboard.reset();
        self.expanded.clear();
        self.notice = None;
        self.row_notice = None;
        self.episodes_open = false;
        self.request.take();
        self.thread_request.take();
        self.sent = Sent::default();
        self.checks.clear();
        self.composers = super::Composers::new(window, cx);
        self.start(cx);
    }

    fn section(&self, can_toggle_replies: bool, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        let show_main = !matches!(self.panel, Panel::Blocked);
        let in_sidebar = self.scroll.presentation == super::CommentsPresentation::PlayerSidebar;
        let count = self.total_count().filter(|_| show_main);
        let busy = self.work.is_some();
        let controls = if show_main {
            flow()
                .child(
                    div()
                        .relative()
                        .child(
                            ui::page::segmented_filter("comments-sort")
                                .last_empty_space(div())
                                .child(Tab::from("热门").disabled(busy))
                                .child(Tab::from("最新").disabled(busy))
                                .when(self.sent.available(), |tabs| {
                                    tabs.child(Tab::from("我的").disabled(busy))
                                })
                                .selected_index(if self.sent.active() {
                                    COMMENT_SORTS.len()
                                } else {
                                    usize::from(self.sort == Sort::New)
                                })
                                .on_click(cx.listener(|view, &index: &usize, window, cx| {
                                    if let Some(&sort) = COMMENT_SORTS.get(index) {
                                        view.sort_page(sort, cx);
                                    } else {
                                        view.select_sent(window, cx);
                                    }
                                })),
                        )
                        .children(
                            self.shortcut_hints
                                .cap(FixedAction::Comment(CommentCommand::Sort), cx)
                                .map(|cap| cap.absolute().right(px(-4.)).top(px(-6.))),
                        ),
                )
                .when(!in_sidebar, |controls| {
                    controls.child(div().w(px(1.)).h(rem(14.)).bg(self.palette.panel_border()))
                })
                .child(
                    ui::page::icon_button("comments-refresh", IconName::RefreshCw, "刷新")
                        .when(in_sidebar, |button| button.ml_auto())
                        .disabled(busy)
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.refresh(cx);
                        })),
                )
                .when(!in_sidebar && !self.blocked.is_empty(), |bar| {
                    bar.child(
                        Button::new("blocked-authors")
                            .ghost()
                            .label("已屏蔽作者")
                            .disabled(busy)
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.thread_request.take();
                                view.panel = Panel::Blocked;
                                view.notice = None;
                                view.scroll_to_top(window, cx);
                            })),
                    )
                })
        } else {
            flow().child(
                Button::new("all-comments")
                    .ghost()
                    .label("返回全部评论")
                    .track_focus(&self.thread_buttons.back)
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| view.close_panel(window, cx))),
            )
        };
        let rows = match &self.panel {
            Panel::Comments | Panel::Thread(_) => self.main_rows(window, cx),
            Panel::Blocked => div()
                .flex()
                .flex_col()
                .gap_2()
                .when(self.blocked.is_empty(), |body| {
                    body.child(ui::notice(self.palette, "没有已屏蔽的作者", None))
                })
                .children(self.blocked.iter().map(|blocked| {
                    let uid = blocked.uid;
                    flow().justify_between().child(div().child(blocked.label())).child(
                        Button::new(("unblock-author", uid.get() as usize))
                            .secondary()
                            .label("解除屏蔽")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.change_block(uid, None, cx);
                            })),
                    )
                }))
                .into_any_element(),
        };
        let heading = (!in_sidebar).then(|| {
            self.section_heading
                .as_ref()
                .and_then(|heading| heading(self.total_count(), window, cx))
                .unwrap_or_else(|| {
                    flow()
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(if show_main {
                            "评论"
                        } else {
                            "已屏蔽作者"
                        }))
                        .children(count.map(|count| {
                            div()
                                .text_xs()
                                .text_color(rgb(self.palette.muted))
                                .font_features(ui::tabular_numbers())
                                .child(ui::grouped_count(count))
                        }))
                        .into_any_element()
                })
        });
        let mut key_context = KeyContext::default();
        key_context.add("CommentList");
        if self.player_pane {
            key_context.add("PlayerLists");
        }
        if can_toggle_replies {
            key_context.add(COMMENT_REPLIES_CONTEXT);
        }
        let header = if in_sidebar {
            controls.w_full().gap_x_1()
        } else {
            flow()
                .justify_between()
                .child(
                    div().relative().children(heading).children(
                        self.shortcut_hints
                            .cap(FixedAction::Pane(MovePlayerPane::Down), cx)
                            .map(|cap| cap.absolute().left_full().ml_2().top_1()),
                    ),
                )
                .child(controls)
        };
        div()
            .id("comment-section")
            .key_context(key_context)
            .track_focus(&self.keyboard_focus)
            .on_action(cx.listener(|view, command: &CommentCommand, window, cx| {
                view.keyboard_command(*command, window, cx);
            }))
            .on_action(cx.listener(|view, _: &Dismiss, window, cx| {
                if view.keyboard_thread_focused(window) {
                    view.close_panel(window, cx);
                } else {
                    cx.propagate();
                }
            }))
            .map(|element| self.scroll.active().top.attach(element))
            .w_full()
            .when(!self.player_pane || in_sidebar, |section| section.max_w(COMMENTS_MAX_WIDTH))
            .mx_auto()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_3()
            .child(header)
            .when(show_main, |body| {
                body.child(self.editor(Destination::Main, self.content_width(window), window, cx))
            })
            .children(self.notice.as_ref().map(|notice| {
                div()
                    .text_sm()
                    .text_color(rgb(self.palette.accent))
                    .child(notice.clone())
            }))
            .child(rows)
    }

    pub(super) fn sort_page(&mut self, sort: Sort, cx: &mut Context<Self>) {
        if self.sent.active() {
            self.sent.filter = Filter::Off;
            self.thread_request.take();
            self.panel = Panel::Comments;
            self.clear_selection();
            self.keyboard.reset();
            self.notice = None;
            cx.notify();
        }
        if self.sort != sort {
            self.sort = sort;
            if self.inline_thread().is_none() {
                self.clear_selection();
            }
            if !self.sync_reader(cx) {
                self.load_page(true, cx);
            }
        }
    }

    fn main_rows(&self, window: &Window, cx: &Context<Self>) -> AnyElement {
        let thread = self.inline_thread();
        let visible = self.feed_entries();
        let count = visible.len();
        let status = match &self.sent.filter {
            Filter::Loading { .. } => {
                Some(ui::notice(self.palette, "正在加载我的评论…", None).into_any_element())
            }
            Filter::Ready(_) | Filter::Failed => None,
            Filter::Off => match &self.page {
                Load::Loading if self.player_pane => Some(
                    ui::player::shell::loading_row(
                        div().size(rem(AVATAR_SIZE)).rounded_full(),
                        [0.24, 0.68],
                        cx,
                    )
                    .py(rem(COMMENT_PADDING))
                    .into_any_element(),
                ),
                Load::Loading => {
                    Some(ui::notice(self.palette, "正在加载评论…", None).into_any_element())
                }
                Load::Failed(error) => Some(
                    self.request_notice(
                        "评论加载失败",
                        error,
                        |view, cx| {
                            if !view.sync_reader(cx) {
                                view.load_page(true, cx);
                            }
                        },
                        cx,
                    )
                    .into_any_element(),
                ),
                Load::Ready(page) if count == 0 => Some(
                    ui::notice(
                        self.palette,
                        if page.items.is_empty() {
                            "暂无评论"
                        } else {
                            "本页评论已被过滤"
                        },
                        None,
                    )
                    .into_any_element(),
                ),
                Load::Ready(_) => None,
            },
        };
        let rows = div()
            .flex()
            .flex_col()
            .children(
                thread
                    .filter(|thread| visible.iter().all(|(_, row)| row.id != thread.root))
                    .map(|thread| {
                        self.thread_panel(
                            thread.root,
                            0,
                            Some(thread),
                            self.content_width(window),
                            window,
                            cx,
                        )
                    }),
            )
            .children(self.feed_elements(visible, window, cx))
            .children(status)
            .when(!self.sent.active() && self.history_truncated, |rows| {
                rows.child(self.more_button(
                    "reload-cached-comments",
                    "重新加载评论",
                    self.request.is_some(),
                    |view, cx| {
                        if !view.sync_reader(cx) {
                            view.load_page(true, cx);
                        }
                    },
                    cx,
                ))
            });
        let Some(offset) = self.next_offset() else {
            return rows.into_any_element();
        };
        let rows = match &self.pagination {
            Pagination::Failed(error) => {
                rows.child(self.request_notice("更多评论加载失败", error, Self::append_page, cx))
            }
            Pagination::Manual => rows.child(self.more_button(
                "more-comments",
                "加载更多评论",
                false,
                Self::append_page,
                cx,
            )),
            _ if self.request.is_some() => rows.child(
                div()
                    .pt_2()
                    .text_center()
                    .text_sm()
                    .text_color(rgb(self.palette.muted))
                    .child("正在加载更多评论…"),
            ),
            _ if self.prefetch_offset().is_some() => {
                let owner = cx.weak_entity();
                let offset = offset.to_owned();
                let subject = self.subject();
                let sort = self.sort;
                prefetch_comments(rows, move |cx| {
                    let _ = owner.update(cx, |view, cx| {
                        if view.subject() == subject
                            && view.sort == sort
                            && view.prefetch_offset() == Some(offset.as_str())
                        {
                            view.append_page(cx);
                        }
                    });
                })
            }
            _ => rows,
        };
        rows.into_any_element()
    }

    pub(super) fn feed_row(
        &self,
        row: &Comment,
        separated: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let active = self.inline_thread().filter(|thread| thread.root == row.id);
        let width = self.content_width(window);
        let has_replies = self.can_open_replies(row);
        let content = div()
            .id(("comment-row", row.id.get()))
            .w_full()
            .relative()
            .child(self.card(row, 0, false, width, window, cx))
            .when(has_replies, |item| {
                let width = width - REPLY_INDENT.to_pixels(window.rem_size());
                item.child(
                    self.thread_panel(row.id, row.reply_count, active, width, window, cx)
                        .ml(REPLY_INDENT)
                        .mt_1(),
                )
            })
            .children(active.and_then(|thread| {
                self.thread_reveal_marker(thread, cx)
                    .map(|marker| marker.absolute().inset_0())
            }))
            .when_some(active.map(|thread| thread.root), |item, root| {
                item.on_action(cx.listener(move |view, _: &Dismiss, window, cx| {
                    view.dismiss_thread(root, window, cx);
                }))
            })
            .when(active.is_some(), |item| item.child(self.thread_guide(cx)));
        div()
            .w_full()
            .child(content.when(has_replies, |content| content.mb(rem(COMMENT_PADDING))))
            .when(separated, |item| {
                item.child(div().ml(REPLY_INDENT).h(px(1.)).bg(self.palette.panel_border()))
            })
            .into_any_element()
    }

    fn thread_guide(&self, cx: &Context<Self>) -> impl IntoElement {
        let border = self.palette.panel_border().opacity(0.7);
        let accent = rgb(self.palette.accent);
        div()
            .id("collapse-thread-guide")
            .group("thread-guide")
            .absolute()
            .left(rem((AVATAR_SIZE - COMMENT_GAP) / 2.))
            .top(rem(AVATAR_SIZE + COMMENT_PADDING))
            .bottom_0()
            .w(rem(COMMENT_GAP))
            .flex()
            .justify_center()
            .items_stretch()
            .cursor_pointer()
            .role(gpui_kit::accesskit::Role::Button)
            .aria_label("沿引导线收起回复")
            .managed_tooltip(|window, cx| Tooltip::new("点击收起回复").build(window, cx))
            .on_click(cx.listener(|view, _, window, cx| view.close_panel(window, cx)))
            .child(
                div()
                    .w(px(1.))
                    .bg(border)
                    .group_hover("thread-guide", move |line| line.bg(accent)),
            )
    }

    fn thread_panel(
        &self,
        root: Id,
        reply_count: u64,
        thread: Option<&Thread>,
        width: Pixels,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let expanded = thread.is_some();
        let total = match thread.map(|thread| &thread.data) {
            Some(Load::Ready(data)) if reply_count == 0 => data.replies.root.reply_count,
            _ => reply_count,
        };
        let label = match (expanded, total) {
            (true, 0) => "收起回复".into(),
            (true, total) => format!("收起 {} 条回复", ui::grouped_count(total)),
            (false, total) => format!("查看 {} 条回复", ui::grouped_count(total)),
        };
        let header = flow().flex_none().pr_2().items_start().justify_between().child(
            self.row_button("toggle-comment-thread")
                .pl_0()
                .text_xs()
                .text_color(rgb(self.palette.accent))
                .font_features(ui::tabular_numbers())
                .child(label)
                .when(self.keyboard_row_focused(root, window), |button| {
                    button.relative().children(
                        self.shortcut_hints
                            .cap(FixedAction::Comment(CommentCommand::ToggleReplies), cx)
                            .map(|cap| cap.absolute().left_full().top_1()),
                    )
                })
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    })
                    .size(rem(12.)),
                )
                .aria_expanded(expanded)
                .disabled(!expanded && self.work.is_some())
                .when(self.thread_buttons.opener == Some(root), |button| {
                    button.track_focus(&self.thread_buttons.open)
                })
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_thread_from_list(root, window, cx);
                })),
        );
        let border = self.palette.panel_border();
        div()
            .id(("inline-replies", root.get()))
            .min_w_0()
            .flex()
            .flex_col()
            .map(|panel| match thread {
                None => panel.child(header),
                Some(thread) => {
                    let (height, measurement) = self.scroll.active().thread_viewport(window);
                    let width = width - THREAD_PADDING.to_pixels(window.rem_size()) * 2.;
                    panel
                        .max_h(height)
                        .relative()
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .left(rems(-0.25))
                                .rounded_md()
                                .border_1()
                                .border_color(border)
                                .bg(self.palette.surface_fill()),
                        )
                        .child(measurement.absolute().inset_0())
                        .on_action(cx.listener(move |view, _: &Dismiss, window, cx| {
                            view.dismiss_thread(root, window, cx);
                        }))
                        .child(
                            header
                                .border_b_1()
                                .border_color(border)
                                .when(matches!(thread.data, Load::Ready(_)), |header| {
                                    header.child(self.thread_sort(thread, cx))
                                }),
                        )
                        .child(self.thread_body(thread, height, width, window, cx))
                }
            })
    }

    fn thread_body(
        &self,
        thread: &Thread,
        height: Pixels,
        width: Pixels,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let body = div().min_w_0().min_h_0().flex().flex_col().px(THREAD_PADDING).pb_2();
        let data = match &thread.data {
            Load::Loading => {
                return body
                    .child(ui::notice(self.palette, "正在加载回复…", None))
                    .into_any_element();
            }
            Load::Failed(error) => {
                return body
                    .child(self.request_notice("回复加载失败", error, Self::load_thread, cx))
                    .into_any_element();
            }
            Load::Ready(replies) => replies,
        };
        let replies = &data.replies;
        let rem_size = window.rem_size();
        let rows = thread.layout_rows(self, self.keyboard_row_to_reveal(window), rem_size);
        let compact =
            rows.len() <= INLINE_REPLY_LIMIT && data.previous().is_none() && replies.next.is_none();
        let empty = rows.is_empty();
        let automatic = thread.time_list() && thread.page_error.is_none();
        let loading = self.thread_request.is_some();
        let scrollbar = super::scroll::ReplyScrollbar::new(thread, data, rem_size);
        let rows = (!empty).then(|| {
            let owner = cx.weak_entity();
            let root = thread.root;
            let pending = ui::scroll_latch::PendingEdges {
                before: automatic && data.previous().is_some(),
                after: automatic && replies.next.is_some(),
            };
            let overscroll = &thread.scroll.overscroll;
            let (travel, glow) = overscroll.frame(&thread.list, pending, self.palette, cx);
            let routing = self.scroll.frame.as_ref().map(|frame| NestedListRouting {
                frame,
                id: ("inline-replies", root.get()).into(),
                pending,
                overscroll: overscroll.clone(),
            });
            let rows = list(thread.list.clone(), move |index, window, cx| {
                owner
                    .update(cx, |view, cx| {
                        let Some(row) = rows.get(index) else {
                            return div().into_any_element();
                        };
                        if let Some(thread) = view.inline_thread()
                            && thread.root == root
                            && let Load::Ready(data) = &thread.data
                            && let Some(comment) = data.replies.items.get(row.index)
                            && comment.id == row.id
                        {
                            reply_row(width, travel, |card_width| {
                                view.card(comment, row.depth, row.branch, card_width, window, cx)
                            })
                        } else {
                            div().into_any_element()
                        }
                    })
                    .unwrap_or_else(|_| div().into_any_element())
            })
            .w_full()
            .min_h_0()
            .max_h(height);
            let rows = if compact {
                rows.with_sizing_behavior(ListSizingBehavior::Infer)
            } else {
                rows.h(height)
            };
            ui::nested_list(&thread.list, rows, &scrollbar, routing)
                .children(glow.map(|glow| glow.absolute().inset_0()))
                .when(automatic && !loading && self.work.is_none(), |list| {
                    list.child(scrollbar.prefetch(root, cx).absolute().inset_0())
                })
        });
        body.when(matches!(thread.mode, ThreadMode::Context(_)), |body| {
            body.child(
                div()
                    .flex_none()
                    .text_sm()
                    .text_color(rgb(self.palette.muted))
                    .child("回复上下文"),
            )
        })
        .children(rows)
        .when(empty && automatic && !loading && self.work.is_none(), |body| {
            body.relative()
                .child(scrollbar.prefetch(thread.root, cx).absolute().inset_0())
        })
        .when(empty && !loading && thread.page_error.is_none(), |body| {
            body.child(ui::notice(
                self.palette,
                if replies.items.is_empty() {
                    "暂无回复"
                } else {
                    "本页回复已被过滤"
                },
                None,
            ))
        })
        .when(loading, |body| {
            body.relative().child(
                div()
                    .when(!empty, |status| status.absolute().bottom_0().right_3())
                    .rounded_sm()
                    .px_2()
                    .bg(self.palette.surface_fill())
                    .text_xs()
                    .text_color(rgb(self.palette.muted))
                    .child(if thread.time_list() {
                        "正在加载回复…"
                    } else {
                        "正在加载全部回复…"
                    }),
            )
        })
        .when_some(thread.page_error.as_ref(), |body, (_, error)| {
            body.child(
                flow()
                    .flex_none()
                    .child(
                        div()
                            .text_xs()
                            .text_color(rgb(self.palette.muted))
                            .child(error.to_string()),
                    )
                    .children(error.can_retry().then(|| {
                        self.row_button("retry-replies")
                            .px_0()
                            .text_xs()
                            .text_color(rgb(self.palette.accent))
                            .disabled(self.work.is_some())
                            .child("重试")
                            .on_click(cx.listener(|view, _, _, cx| view.load_thread(cx)))
                    })),
            )
        })
        .into_any_element()
    }

    fn thread_sort(&self, thread: &Thread, cx: &Context<Self>) -> impl IntoElement {
        let busy = self.work.is_some();
        ui::page::segmented_filter("thread-sort")
            .last_empty_space(div())
            .child(Tab::from("热度").disabled(busy))
            .child(Tab::from("时间").disabled(busy))
            .selected_index(usize::from(thread.sort == Sort::New))
            .on_click(
                cx.listener(|view, &index: &usize, _, cx| view.sort_thread(COMMENT_SORTS[index], cx)),
            )
    }

    fn card(
        &self,
        row: &Comment,
        depth: usize,
        branch: bool,
        width: Pixels,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let id = row.id;
        let focused = self.keyboard_row_focused(id, window);
        let row_hint = |command| {
            if focused {
                self.shortcut_hints.cap(FixedAction::Comment(command), cx)
            } else {
                None
            }
        };
        let selected = self.selected == Some(id);
        let palette = self.palette;
        let author = row.author.id;
        let own = self.uid().is_some_and(|uid| author == Some(uid));
        let owner = self.content().and_then(|content| content.owner);
        let can_manage = self.uid().is_some_and(|uid| owner == Some(uid));
        let is_publisher = author.is_some() && author == owner;
        let expanded = self.expanded.contains(&id);
        let platform_fold = row.folded && !expanded;
        let rem_size = window.rem_size();
        let is_reply = row.root.is_some();
        let avatar = rem(if is_reply { REPLY_AVATAR_SIZE } else { AVATAR_SIZE }).to_pixels(rem_size);
        let gap = rem(COMMENT_GAP).to_pixels(rem_size);
        let tree_indent = tree_text_indent(depth > 0, rem_size);
        let text_width =
            (width - avatar - gap - tree_indent).clamp(px(1.), BODY_MAX_WIDTH.to_pixels(rem_size));
        let lines = usize::from(self.prefs.fold_lines);
        let body = format::comment_body(
            &row.message,
            &row.emotes,
            &row.mentions,
            &row.links,
            self.seek_timestamp.is_some(),
        );
        let message = super::inline::Message::from_fragments(body.fragments, rem_size);
        let inline_actions: std::rc::Rc<[_]> = if platform_fold {
            std::rc::Rc::default()
        } else {
            let mut seen = std::collections::HashSet::new();
            message
                .actions()
                .filter(|(_, action)| seen.insert(*action))
                .map(|(label, action)| (label.to_owned(), action.clone()))
                .chain(body.additional_links)
                .collect()
        };
        let long = message.exceeds_lines(text_width, lines, window);
        let clamped = long && !expanded;
        let card = div()
            .id(("comment-card", id.get() as usize))
            .group(COMMENT_CARD)
            .relative()
            .when(focused, |card| {
                card.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded_md()
                        .border_1()
                        .border_color(rgb(palette.accent).opacity(0.45)),
                )
            })
            .when(self.keyboard_row_to_reveal(window) == Some(id), |card| {
                card.child(self.keyboard_reveal_marker(id, cx).absolute().inset_0())
            })
            .when(selected, |card| card.rounded_md().bg(palette.accent_fill(0.12)))
            .when(selected && self.pending_reveal == Some(id), |card| {
                self.track_selected_card(card, id, cx)
            })
            .min_w_0()
            .flex()
            .gap(gap)
            .py(rem(if is_reply { 8. } else { COMMENT_PADDING }))
            .when(self.can_open_replies(row), |card| card.pb_0())
            .border_color(palette.panel_border())
            .when(depth > 0, |card| card.ml(TREE_INDENT).border_l_1().pl(TREE_PADDING))
            .child(
                div()
                    .size(avatar)
                    .flex_none()
                    .rounded_full()
                    .overflow_hidden()
                    .child(ui::comment_avatar(row.author.avatar.as_ref(), avatar, window)),
            );
        let name = match author {
            Some(uid) => self
                .row_button(("comment-author", id.get() as usize))
                .px_0()
                .font_weight(FontWeight::SEMIBOLD)
                .accessibility_label(row.author.name.clone())
                .child(row.author.name.clone())
                .on_click(move |_, window, cx| {
                    window.dispatch_action(Box::new(OpenSpace(SpaceLink::home(uid))), cx);
                })
                .into_any_element(),
            None => div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(row.author.name.clone())
                .into_any_element(),
        };
        let full_time = format::timestamp(row.posted_at);
        let muted = rgb(palette.muted);
        let author_bar = flow()
            .gap_x_1()
            .flex_1()
            .min_w_0()
            .child(name)
            .when(is_publisher, |bar| {
                let accent = rgb(palette.accent);
                bar.child(
                    div()
                        .px_1()
                        .rounded_sm()
                        .border_1()
                        .border_color(palette.accent_fill(0.24))
                        .bg(palette.accent_fill(0.08))
                        .text_xs()
                        .text_color(accent)
                        .child("UP"),
                )
            })
            .when_some(row.author.level.filter(|_| self.prefs.show_level), |bar, level| {
                bar.child(ui::caption(palette).text_xs().child(format!("LV{level}")))
            })
            .when(self.prefs.show_vip && row.author.vip, |bar| {
                bar.child(ui::caption(palette).text_xs().child("大会员"))
            })
            .when(self.prefs.show_author_liked && row.author_liked, |bar| {
                bar.child(ui::badge(palette, "UP 主点赞", None, false))
            })
            .child(
                ui::caption(palette)
                    .id("comment-time")
                    .text_xs()
                    .font_features(ui::tabular_numbers())
                    .managed_tooltip(move |window, cx| Tooltip::new(full_time.clone()).build(window, cx))
                    .child(format!("· {}", format::timestamp_label(row.posted_at))),
            )
            .when_some(
                row.ip_location.as_deref().filter(|_| self.prefs.show_ip_location),
                |bar, location| bar.child(ui::caption(palette).text_xs().child(format!("· {location}"))),
            );

        let content = if platform_fold {
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .child("平台已折叠这条评论")
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .max_w(BODY_MAX_WIDTH)
                .gap_1()
                .when(!message.text().trim().is_empty(), |body| {
                    let height = message.line_height();
                    let inline = message.has_images();
                    let message = message.into_interactive_text(
                        Vec::new(),
                        true,
                        palette,
                        self.seek_timestamp.clone(),
                    );
                    body.child(
                        div()
                            .text_base()
                            .line_height(height)
                            .when(clamped, |text| {
                                text.overflow_hidden()
                                    .when(inline, |text| text.max_h(height * lines as f32))
                                    .when(!inline, |text| text.line_clamp(lines).text_ellipsis())
                            })
                            .child(message),
                    )
                })
                .when(!row.pictures.is_empty(), |body| {
                    let pictures: Arc<[_]> = row.pictures.clone().into();
                    body.child(flow().children((0..pictures.len()).map(|index| {
                        let thumbnail = super::pictures::Thumbnail { pictures: pictures.clone(), index };
                        let hint = if index == 0 {
                            row_hint(CommentCommand::OpenPicture)
                        } else {
                            None
                        };
                        match hint {
                            Some(cap) => div()
                                .relative()
                                .child(thumbnail)
                                .child(cap.absolute().top_1().left_1())
                                .into_any_element(),
                            None => thumbnail.into_any_element(),
                        }
                    })))
                })
                .into_any_element()
        };
        let busy = self.work.is_some() || self.request.is_some() || self.thread_request.is_some();
        let vote = |target, label, key, icon| {
            let previous = row.vote;
            let active = previous == target;
            self.action_with_hint(
                key,
                icon,
                label,
                active,
                if target == Vote::Like {
                    row_hint(CommentCommand::Like)
                } else {
                    None
                },
            )
            .when(target == Vote::Dislike, |button| button.w_6().px_0())
            .when(target == Vote::Like, |button| {
                button.pl_0().child(
                    div()
                        .font_features(ui::tabular_numbers())
                        .child(ui::grouped_count(row.likes)),
                )
            })
            .disabled(busy)
            .on_click(
                cx.listener(move |view, _, window, cx| view.vote(id, previous, target, window, cx)),
            )
        };
        let reply = row.clone();
        let mut operations = flow()
            .gap_x_1()
            .child(vote(
                Vote::Like,
                if row.vote == Vote::Like {
                    "取消点赞"
                } else {
                    "点赞"
                },
                "comment-like",
                "thumbs-up",
            ))
            .child(vote(
                Vote::Dislike,
                if row.vote == Vote::Dislike {
                    "取消点踩"
                } else {
                    "点踩"
                },
                "comment-dislike",
                "thumbs-down",
            ))
            .child(
                self.action_with_hint(
                    "reply-to-comment",
                    "chat-lines",
                    "回复",
                    false,
                    row_hint(CommentCommand::Reply),
                )
                .child("回复")
                .disabled(self.work.is_some())
                .on_click(cx.listener(move |view, _, window, cx| view.reply_to(&reply, window, cx))),
            )
            .when(long || row.folded, |bar| {
                let (icon, label) = expansion_action(expanded);
                bar.child(
                    self.action_icon("expand-comment", icon, label, false)
                        .child(label)
                        .aria_expanded(expanded)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if !view.expanded.remove(&id) {
                                view.expanded.insert(id);
                            }
                            cx.notify();
                        })),
                )
            });
        if branch && let Panel::Thread(thread) = &self.panel {
            operations = operations.child(
                self.row_button("expand-branch")
                    .relative()
                    .children(
                        row_hint(CommentCommand::ToggleReplies)
                            .map(|cap| cap.absolute().right_0().top(px(-6.))),
                    )
                    .h_8()
                    .px_2p5()
                    .text_sm()
                    .child(if thread.open_branches.contains(&id) {
                        "折叠子线程"
                    } else {
                        "展开子线程"
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.toggle_reply_branch(id, cx);
                    })),
            );
        }
        let copy = row.message.clone();
        let link = self.link_for(row);
        let export = row.clone();
        let author_name = row.author.name.clone();
        let pinned = row.pin == Some(Pin::Owner);
        let anchor = CommentAnchor { id, root: row.root };
        let has_reply_context = row.parent.is_some() && row.parent != row.root;
        let view = cx.weak_entity();
        let seek = self.seek_timestamp.clone();
        let menu = move |mut menu: PopupMenu, window: &mut Window, cx: &mut Context<PopupMenu>| {
            let selection = TextSelection::selected_text(window, cx);
            if !selection.is_empty() {
                menu = menu.item(ui::feedback::copy_text_item("复制所选文字", selection));
            }
            let copy = copy.clone();
            let link = link.to_string();
            menu = menu
                .item(ui::feedback::copy_text_item("复制整条评论", copy))
                .item(ui::feedback::copy_text_item("复制评论链接", link));
            if !inline_actions.is_empty() {
                let inline_actions = inline_actions.clone();
                let seek = seek.clone();
                menu = menu.submenu("正文链接", window, cx, move |mut menu, _, _| {
                    for (label, action) in inline_actions.iter() {
                        let item = match action {
                            format::InlineAction::Open(_) | format::InlineAction::Mention(_) => {
                                PopupMenuItem::new(label.clone())
                            }
                            format::InlineAction::Seek(_) => {
                                PopupMenuItem::new(format!("跳转到 {label}"))
                            }
                        };
                        let action = action.clone();
                        let seek = seek.clone();
                        menu = menu.item(item.on_click(move |_, window, cx| {
                            action.activate(seek.as_ref(), window, cx);
                        }));
                    }
                    menu
                });
            }
            menu = super::export::menu(menu, &view, &export, window, cx);
            if has_reply_context {
                let handle = view.clone();
                menu = menu.item(PopupMenuItem::new("查看对话上下文").disabled(busy).on_click(
                    move |_, _, cx| {
                        let _ =
                            handle.update(cx, |view, cx| view.thread_mode(ThreadMode::Context(id), cx));
                    },
                ));
            }
            if let Some(mode) = view.upgrade().and_then(|view| {
                view.read(cx)
                    .inline_thread()
                    .filter(|thread| thread.root == id)
                    .map(|thread| thread.mode)
            }) {
                let (label, mode) = match mode {
                    ThreadMode::Tree => ("平铺查看回复", ThreadMode::List),
                    _ => ("按回复关系查看", ThreadMode::Tree),
                };
                let handle = view.clone();
                menu = menu.item(PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    let _ = handle.update(cx, |view, cx| view.thread_mode(mode, cx));
                }));
            }
            if own {
                let handle = view.clone();
                menu = menu.item(PopupMenuItem::new("检查可见性").on_click(move |_, _, cx| {
                    let _ = handle.update(cx, |view, cx| {
                        if view.writer(cx).is_some() {
                            view.check_visibility(anchor, false, cx);
                        }
                    });
                }));
            }
            if own || can_manage {
                let handle = view.clone();
                let message = export.message.clone();
                menu = menu.item(PopupMenuItem::new("删除").on_click(move |_, window, cx| {
                    let _ = handle.update(cx, |view, cx| {
                        view.confirm_delete(id, &message, window, cx);
                    });
                }));
            }
            if can_manage && !is_reply {
                let handle = view.clone();
                menu = menu.item(PopupMenuItem::new(if pinned { "取消置顶" } else { "置顶" }).on_click(
                    move |_, window, cx| {
                        let _ = handle
                            .update(cx, |view, cx| view.action(id, Action::Pin(!pinned), window, cx));
                    },
                ));
            }
            if !own {
                let handle = view.clone();
                let report_author = author.map(|uid| (uid, author_name.clone()));
                menu = menu.item(PopupMenuItem::new("举报").on_click(move |_, window, cx| {
                    let _ = handle.update(cx, |view, cx| {
                        view.start_report(id, report_author.clone(), window, cx);
                    });
                }));
                if let Some(uid) = author {
                    let handle = view.clone();
                    let name = author_name.clone();
                    menu =
                        menu.item(PopupMenuItem::new("屏蔽评论作者").on_click(move |_, window, cx| {
                            let _ = handle.update(cx, |view, cx| {
                                if view.change_block(uid, Some(&name), cx) {
                                    window.push_notification(format!("已在本地屏蔽 {name} 的评论"), cx);
                                }
                            });
                        }));
                }
            }
            menu
        };
        let menu_button = ui::page::icon_button("comment-menu", IconName::Ellipsis, "更多")
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, menu.clone());
        let menu_button = if is_reply {
            ui::page::RowActions::in_group(COMMENT_CARD)
                .child(menu_button)
                .into_any_element()
        } else {
            menu_button.into_any_element()
        };
        card.child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div().w_full().flex().items_start().gap_2().child(author_bar).child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_1()
                            .when(row.pin.is_some(), |bar| {
                                bar.child(
                                    flow()
                                        .gap_x_1()
                                        .text_xs()
                                        .text_color(muted)
                                        .child(Icon::new(IconName::Pin).size(rem(12.)))
                                        .child("置顶"),
                                )
                            })
                            .child(menu_button),
                    ),
                )
                .child(content)
                .child(operations)
                .when(self.composers.replying_to(id), |body| {
                    body.child(self.editor(
                        Destination::Reply(id),
                        width - avatar - gap - tree_indent,
                        window,
                        cx,
                    ))
                })
                .children(self.row_notice.as_ref().filter(|(target, _)| *target == id).map(
                    |(_, notice)| div().text_sm().text_color(rgb(palette.accent)).child(notice.clone()),
                )),
        )
        .context_menu(menu)
    }

    fn row_button(&self, id: impl Into<gpui_kit::ElementId>) -> RowButton {
        let hover = self.palette.hover_fill();
        let accent = rgb(self.palette.accent);
        RowButton::new(id)
            .h_6()
            .px_2()
            .gap_1()
            .flex_shrink_0()
            .rounded_md()
            .text_sm()
            .line_height(gpui_kit::relative(1.25))
            .whitespace_nowrap()
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                GlobalState::suppress_text_selection(cx);
            })
            .hover(move |button| button.bg(hover))
            .active(move |button| button.bg(accent.opacity(0.18)))
            .focus_visible(move |button| {
                button.shadow(vec![
                    gpui_kit::BoxShadow::new(px(0.), px(0.), accent.into())
                        .spread_radius(px(1.))
                        .inset(),
                ])
            })
            .styles(|styles| styles.disabled(|button| button.opacity(0.5).cursor_default()))
    }

    fn action_icon(&self, id: &'static str, icon: &str, label: &str, active: bool) -> RowButton {
        self.action_with_hint(id, icon, label, active, None)
    }

    fn action_with_hint(
        &self,
        id: &'static str,
        icon: &str,
        label: &str,
        active: bool,
        hint: Option<Div>,
    ) -> RowButton {
        let label: gpui_kit::SharedString = label.to_owned().into();
        let accent = rgb(self.palette.selection_ink());
        self.row_button(id)
            .when(self.palette.has_wallpaper(), |button| button.font_weight(FontWeight::MEDIUM))
            .text_color(rgb(self.palette.muted))
            .when(active, |button| button.bg(self.palette.soft_fill(0.15)).text_color(accent))
            .map(|button| match hint {
                Some(cap) => {
                    button.child(div().size(rem(15.)).flex().items_center().justify_center().child(cap))
                }
                None => button.child(Icon::empty().path(format!("iconoir/{icon}.svg")).size(rem(15.))),
            })
            .managed_tooltip({
                let label = label.clone();
                move |window, cx| Tooltip::new(label.clone()).build(window, cx)
            })
            .accessibility_label(label)
    }

    fn editor(
        &self,
        destination: Destination,
        width: Pixels,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let editor = destination.editor();
        let composer = &self.composers[editor];
        let busy = self.work.is_some();
        let focused = composer.focus.contains_focused(window, cx);
        let expanded = focused
            || !composer.input.read(cx).content().text().is_empty()
            || editor == Editor::Reply
            || composer.picker.is_some()
            || !composer.pictures.is_empty()
            || composer.picture_import.is_some();
        let platform = cx.platform_info();
        let keys = cx
            .global::<CurrentSettings>()
            .0
            .shortcuts
            .fixed_keys(&SEND_COMMENT_SHORTCUT)
            .collect::<Vec<_>>();
        let shortcut = shortcut_keycaps(&keys, platform.os)
            .into_iter()
            .map(|caps| caps.join(if platform.is_mac() { "" } else { "+" }))
            .collect::<Vec<_>>()
            .join(" / ");
        let math = if composer.math_on(cx) {
            "恢复 LaTeX 原文"
        } else {
            "LaTeX 转 Unicode"
        };
        let owner = cx.weak_entity();
        let field = comment_input(&composer.input, move |inputs, cx| {
            let _ = owner.update(cx, |view, cx| view.paste_pictures(editor, inputs, cx));
        })
        .disabled(busy)
        .accessibility_id(match editor {
            Editor::Main => "comment-editor",
            Editor::Reply => "comment-reply-editor",
        });
        let draft = div()
            .id("comment-draft")
            .when(editor == Editor::Main, |element| self.scroll.active().draft.attach(element))
            .track_focus(&composer.focus)
            .when(composer.picker == Some(Picker::Emotes), |draft| {
                draft
                    .on_action(cx.listener(move |view, _: &Dismiss, window, cx| {
                        view.dismiss_emotes(editor, window, cx);
                    }))
                    .capture_action(cx.listener(move |view, _: &InputEscape, window, cx| {
                        view.dismiss_emotes(editor, window, cx);
                    }))
                    .when(
                        composer.reveal_emotes && matches!(self.composers.emotes, Read::Ready(_)),
                        |draft| {
                            draft
                                .relative()
                                .child(self.emote_reveal_marker(editor, cx).absolute().inset_0())
                        },
                    )
            })
            .flex()
            .flex_col()
            .rounded_md()
            .border_1()
            .border_color(if focused {
                rgb(self.palette.accent)
            } else {
                self.palette.panel_border()
            })
            .bg(self.palette.control_fill())
            .child(
                div()
                    .key_context(COMMENT_INPUT_CONTEXT)
                    .on_action(cx.listener(move |view, _: &SendComment, window, cx| {
                        if !view.composers[editor].input.read(cx).is_composing() {
                            view.send(destination, SendOrigin::Shortcut, window, cx);
                        }
                    }))
                    .child(field)
                    .when(editor == Editor::Main && !focused, |field| {
                        field.relative().children(
                            self.shortcut_hints
                                .cap(FixedAction::Comment(CommentCommand::Compose), cx)
                                .map(|cap| cap.absolute().right_2().top_2()),
                        )
                    }),
            )
            .children(self.composers.for_editor(editor).map(|reply| {
                flow()
                    .px_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(self.palette.accent))
                            .child(format!("回复 @{}", reply.name)),
                    )
                    .child(
                        Button::new("cancel-reply")
                            .ghost()
                            .label("取消回复")
                            .disabled(busy)
                            .on_click(cx.listener(move |view, _, _, cx| {
                                view.composers.cancel_reply();
                                cx.notify();
                            })),
                    )
            }))
            .when(!composer.pictures.is_empty(), |draft| {
                draft.child(flow().p_2().children(composer.pictures.iter().enumerate().map(
                    |(index, picture)| {
                        let label = match picture {
                            PictureSource::File(path) => path
                                .file_name()
                                .unwrap_or(path.as_os_str())
                                .to_string_lossy()
                                .into_owned(),
                            PictureSource::Clipboard(_) => format!("剪贴板图片 {}", index + 1),
                        };
                        let remove = format!("移除{label}");
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                img(picture.path().to_owned())
                                    .size(rem(44.))
                                    .rounded_sm()
                                    .object_fit(ObjectFit::Cover),
                            )
                            .child(
                                Button::new(("remove-picture", index))
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::X)
                                    .accessibility_label(remove.clone())
                                    .tooltip(remove)
                                    .disabled(busy || composer.picture_import.is_some())
                                    .on_click(cx.listener(move |view, _, _, cx| {
                                        let composer = &mut view.composers[editor];
                                        if index < composer.pictures.len() {
                                            composer.pictures.remove(index);
                                            composer.notice = None;
                                            cx.notify();
                                        }
                                    })),
                            )
                    },
                )))
            });
        let emotes_open = composer.picker == Some(Picker::Emotes);
        let emote_button = ui::chip("pick-emotes", "", emotes_open, self.palette)
            .icon(Icon::empty().path("iconoir/emoji-satisfied.svg").size(rem(15.)))
            .track_focus(&composer.emote_trigger)
            .aria_expanded(emotes_open)
            .tooltip("表情")
            .accessibility_label("表情")
            .disabled(busy)
            .on_click(cx.listener(move |view, _, window, cx| {
                view.toggle_picker(editor, Picker::Emotes, window, cx)
            }));
        let trigger_bounds = Rc::new(Cell::new(None));
        let tools = flow()
            .w_full()
            .gap_x_1()
            .px_2()
            .py_1()
            .border_t_1()
            .border_color(self.palette.panel_border())
            .child(
                self.action_icon("pick-pictures", "image", "添加图片，也可直接粘贴", false)
                    .disabled(
                        busy || composer.picture_import.is_some()
                            || composer.pictures.len() >= MAX_PICTURES,
                    )
                    .on_click(cx.listener(move |view, _, _, cx| view.choose_pictures(editor, cx))),
            )
            .child(
                div()
                    .relative()
                    .when(emotes_open, |trigger| {
                        let bounds = trigger_bounds.clone();
                        trigger.on_prepaint(move |rect, _, _| bounds.set(Some(rect)))
                    })
                    .child(emote_button),
            )
            .child(
                self.action_icon(
                    "pick-user",
                    "at-sign",
                    "@ 用户",
                    composer.picker == Some(Picker::Users),
                )
                .disabled(busy)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.toggle_picker(editor, Picker::Users, window, cx)
                })),
            )
            .child(
                self.action_icon("comment-math", "asterisk", math, composer.math_on(cx))
                    .disabled(busy)
                    .on_click(
                        cx.listener(move |view, _, window, cx| view.toggle_math(editor, window, cx)),
                    ),
            )
            .child(div().flex_1().min_w_0())
            .when(!shortcut.is_empty(), |tools| {
                tools.child(
                    div()
                        .px_1()
                        .text_xs()
                        .text_color(rgb(self.palette.muted))
                        .child(shortcut),
                )
            })
            .child(
                ui::submit_button(
                    "send-comment",
                    if editor == Editor::Reply {
                        "发送回复"
                    } else {
                        "发表评论"
                    },
                    busy || self.request.is_some()
                        || self.thread_request.is_some()
                        || composer.picture_import.is_some(),
                )
                .small()
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.send(destination, SendOrigin::Button, window, cx)
                })),
            );
        draft
            .child(
                Collapsible::new()
                    .motion_id("comment-composer-tools")
                    .w_full()
                    .open(expanded)
                    .content(tools),
            )
            .children(match composer.picker {
                Some(Picker::Emotes) => Some(
                    div()
                        .on_mouse_down_out(cx.listener(move |view, event: &MouseDownEvent, _, cx| {
                            if trigger_bounds.get().is_some_and(|rect| rect.contains(&event.position)) {
                                return;
                            }
                            let composer = &mut view.composers[editor];
                            if composer.picker == Some(Picker::Emotes) {
                                composer.picker = None;
                                cx.notify();
                            }
                        }))
                        .child(self.emote_picker(editor, width, window, cx))
                        .into_any_element(),
                ),
                Some(Picker::Users) => Some(self.user_picker(editor, cx)),
                None => None,
            })
            .children(composer.notice.as_ref().map(|notice| {
                div()
                    .px_2()
                    .text_sm()
                    .text_color(rgb(self.palette.accent))
                    .child(notice.clone())
            }))
            .when(editor == Editor::Main, |draft| {
                draft.children(
                    self.composers
                        .report
                        .as_ref()
                        .map(|report| self.report_form(report, cx)),
                )
            })
    }

    fn user_picker(&self, editor: Editor, cx: &Context<Self>) -> AnyElement {
        let user = |uid: Id, name: &str| {
            let name = name.to_owned();
            Button::new(("mention-result", uid.get() as usize))
                .secondary()
                .label(format!("@{name}"))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.insert_mention(editor, &name, uid, window, cx)
                }))
        };
        let reply_user = self
            .composers
            .for_editor(editor)
            .and_then(|reply| reply.author.map(|uid| (uid, reply.name.as_str())));
        let controls = flow()
            .child(Input::new(&self.composers[editor].user_input).w(rem(190.)))
            .child(
                Button::new("search-mention-user")
                    .secondary()
                    .label("查找")
                    .on_click(cx.listener(move |view, _, _, cx| view.search_users(editor, cx))),
            );
        let mut body = div().flex().flex_col().gap_2().child(controls);
        if let Some((uid, name)) = reply_user {
            body = body.child(flow().child(user(uid, name)));
        }
        match &self.composers[editor].users {
            Some(Load::Ready(items)) if items.is_empty() => body = body.child("没有匹配的用户"),
            Some(Load::Ready(items)) => {
                body = body.child(flow().children(items.iter().filter_map(|item| {
                    let uid = item.uid?;
                    (reply_user.map(|(id, _)| id) != Some(uid)).then(|| user(uid, item.title.as_str()))
                })));
            }
            Some(Load::Loading) => body = body.child("正在查找用户…"),
            Some(Load::Failed(error)) => body = body.child(error.to_string()),
            None => {}
        }
        body.into_any_element()
    }

    fn report_form(&self, report: &super::compose::Report, cx: &Context<Self>) -> impl IntoElement {
        let selected = report.reason;
        let causes = [
            (9, "违法违规"),
            (2, "色情"),
            (10, "低俗"),
            (12, "赌博诈骗"),
            (23, "违法信息外链"),
            (19, "涉政谣言"),
            (22, "虚假不实信息"),
            (20, "涉社会事件谣言"),
            (7, "人身攻击"),
            (15, "侵犯隐私"),
            (1, "垃圾广告"),
            (4, "引战"),
            (5, "剧透"),
            (3, "刷屏"),
            (8, "视频不相关"),
            (18, "违规抽奖"),
            (17, "青少年不良信息"),
            (0, "其他"),
        ];
        div()
            .flex()
            .flex_col()
            .p_3()
            .gap_2()
            .bg(self.palette.field_fill())
            .rounded_md()
            .child(div().font_weight(FontWeight::SEMIBOLD).child("举报评论"))
            .child(flow().children(causes.map(|(reason, label)| {
                Button::new(("report-reason", reason as usize))
                    .secondary()
                    .label(label)
                    .selected(selected == Some(reason))
                    .disabled(self.work.is_some())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if let Some(report) = &mut view.composers.report {
                            report.reason = Some(reason);
                        }
                        cx.notify();
                    }))
            })))
            .child(Input::new(&self.composers.report_input).disabled(self.work.is_some()))
            .child(
                flow()
                    .children(report.author.clone().map(|(uid, name)| {
                        Button::new("report-block-author")
                            .label("本地屏蔽")
                            .disabled(self.work.is_some())
                            .on_click(cx.listener(move |view, _, window, cx| {
                                if view.change_block(uid, Some(&name), cx) {
                                    view.composers.report = None;
                                    window.push_notification(format!("已在本地屏蔽 {name} 的评论"), cx);
                                }
                            }))
                    }))
                    .child(
                        Button::new("submit-report")
                            .primary()
                            .label("提交举报")
                            .disabled(self.work.is_some())
                            .on_click(cx.listener(|view, _, window, cx| view.report(window, cx))),
                    )
                    .child(
                        Button::new("cancel-report")
                            .ghost()
                            .label("取消")
                            .disabled(self.work.is_some())
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.composers.report = None;
                                cx.notify();
                            })),
                    ),
            )
    }

    fn request_notice(
        &self,
        title: &str,
        error: &RequestError,
        retry: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> Div {
        if error.needs_sign_in() {
            let login =
                (self.integrations.login_button)("login-comments", Purpose::Main, cx, |view, _, cx| {
                    if !view.sync_reader(cx) {
                        view.start(cx);
                    }
                });
            return ui::status(self.palette, ui::Notice::SignIn, "登录后查看评论", None).child(login);
        }
        ui::request_notice(
            self.palette,
            title,
            error,
            Button::new("retry-comments")
                .secondary()
                .label("重试")
                .on_click(cx.listener(move |view, _, _, cx| retry(view, cx))),
        )
    }

    fn more_button(
        &self,
        id: &'static str,
        title: &'static str,
        loading: bool,
        load: fn(&mut Self, &mut Context<Self>),
        cx: &Context<Self>,
    ) -> Div {
        div().flex().justify_center().pt_2().child(
            Button::new(id)
                .secondary()
                .label(if loading { "加载中…" } else { title })
                .disabled(loading || self.work.is_some())
                .on_click(cx.listener(move |view, _, _, cx| load(view, cx))),
        )
    }
}

fn comment_input(
    input: &Entity<TextareaState>,
    add_pictures: impl Fn(Vec<PictureInput>, &mut App) + 'static,
) -> Textarea {
    Textarea::new(input)
        .appearance(false)
        .token(|context, _, cx| {
            let Some(url) = emote_url(context.token()) else {
                return InputToken::new(context).into_any_element();
            };
            div()
                .size(context.line_height().min(context.available_width()))
                .when(context.is_selected(), |el| el.bg(cx.theme().selection))
                .when(context.is_disabled(), |el| el.opacity(0.5))
                .child(ui::emote::inline_image(
                    ("comment-emote", context.range().start),
                    ui::emote::inline_source(url),
                ))
                .into_any_element()
        })
        .on_paste(move |item, _, cx| {
            let Some(inputs) = PictureInput::from_clipboard(item) else {
                return false;
            };
            add_pictures(inputs, cx);
            true
        })
}

fn flow() -> Div {
    div().flex().flex_wrap().items_center().gap_x_2().gap_y_1()
}

fn reply_row<E: IntoElement>(
    width: Pixels,
    travel: Pixels,
    card: impl FnOnce(Pixels) -> E,
) -> AnyElement {
    let scrollbar = px(ui::theme::SCROLLBAR_TRACK_WIDTH);
    let row = div().w_full().max_w(width).pr(scrollbar);
    let card = card((width - scrollbar).max(px(1.)));
    if travel == Pixels::ZERO {
        row.child(card)
    } else {
        row.child(div().relative().top(travel).child(card))
    }
    .into_any_element()
}

fn tree_text_indent(nested: bool, rem_size: Pixels) -> Pixels {
    if nested {
        (TREE_INDENT + TREE_PADDING).to_pixels(rem_size) + px(1.)
    } else {
        Pixels::ZERO
    }
}

pub(super) fn highlights(
    text: &str,
    tokens: impl IntoIterator<Item = String>,
    accent: u32,
) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut ranges = tokens
        .into_iter()
        .filter(|token| !token.is_empty())
        .flat_map(|token| {
            text.match_indices(&token)
                .map(|(start, value)| start..start + value.len())
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    ranges.sort_by_key(|range| (range.start, std::cmp::Reverse(range.end)));
    let mut end = 0;
    ranges
        .into_iter()
        .filter_map(|range| {
            if range.start < end {
                return None;
            }
            end = range.end;
            Some((
                range,
                HighlightStyle {
                    color: Some(rgb(accent).into()),
                    ..Default::default()
                },
            ))
        })
        .collect()
}

fn bangumi_source(source: Source) -> Option<download::Source> {
    match source {
        Source::Episode(id) => Some(download::Source::Episode(id)),
        Source::Season(id) => Some(download::Source::Season(id)),
        Source::Media(id) => Some(download::Source::Media(id)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{
        ClipboardEntry, ClipboardItem, ClipboardString, Image, TestAppContext, TestDispatcher,
        component::{Root, input::Paste},
    };

    #[test]
    fn comments_prefetch_with_half_a_viewport_left_in_both_scroll_containers() {
        use gpui_kit::{ListAlignment, ListState, ScrollHandle, point, size};

        struct Feed {
            in_list: bool,
            height: Pixels,
            loaded: Rc<Cell<bool>>,
        }

        impl Render for Feed {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let height = self.height;
                let signal = self.loaded.clone();
                let rows = move || {
                    let signal = signal.clone();
                    prefetch_comments(div().w_full().child(div().h(height)), move |_| {
                        signal.set(true);
                    })
                    .into_any_element()
                };
                if self.in_list {
                    let state = ListState::new(1, ListAlignment::Top, px(480.));
                    list(state, move |_, _, _| rows()).size_full().into_any_element()
                } else {
                    div()
                        .id("comments")
                        .size_full()
                        .overflow_y_scroll()
                        .track_scroll(&ScrollHandle::new())
                        .child(rows())
                        .into_any_element()
                }
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        let cx = app.add_empty_window();
        for in_list in [false, true] {
            for (height, expected) in [(601., false), (600., true), (240., true)] {
                let loaded = Rc::new(Cell::new(false));
                let feed = cx.update(|_, cx| {
                    cx.new(|_| Feed {
                        in_list,
                        height: px(height),
                        loaded: loaded.clone(),
                    })
                });
                cx.draw(point(px(0.), px(0.)), size(px(360.), px(400.)), |_, _| {
                    feed.clone().into_any_element()
                });
                assert_eq!(loaded.get(), expected, "in_list={in_list} height={height}");
            }
        }
    }

    #[test]
    fn emote_picker_keeps_each_scroll_gesture_in_its_starting_view() {
        use crate::CommentScroll;
        use gpui_kit::{ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, TouchPhase, point};

        struct Page(CommentScroll, ScrollHandle);

        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let frame = self.0.latch.frame();
                div().size(px(300.)).flex().child(
                    frame.scroll_area(
                        self.0.active().target.area(),
                        div()
                            .id("page")
                            .child(div().h(px(100.)))
                            .child(nested_picker(
                                Some(&frame),
                                "comment-emote-grid",
                                &self.1,
                                rem(100.),
                                div().h(px(500.)),
                            ))
                            .child(div().h(px(500.))),
                        false,
                    ),
                )
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let page = ScrollHandle::new();
        let grid = ScrollHandle::new();
        let (_, cx) = app.add_window_view(|_, _| Page(CommentScroll::new(page.clone()), grid.clone()));
        cx.run_until_parked();
        let mut scroll = |source, phase, dy| {
            cx.simulate_event(ScrollEvent {
                position: point(px(50.), px(80.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(dy))),
                source,
                touch_phase: phase,
                ..Default::default()
            });
        };
        scroll(ScrollSource::Trackpad, TouchPhase::Started, -40.);
        scroll(ScrollSource::Trackpad, TouchPhase::Moved, -10.);
        assert_eq!(page.offset().y, px(-50.));
        assert_eq!(grid.offset().y, px(0.));
        scroll(ScrollSource::Trackpad, TouchPhase::Ended, 0.);
        scroll(ScrollSource::Trackpad, TouchPhase::Started, -20.);
        assert_eq!(grid.offset().y, px(-20.));
        assert_eq!(page.offset().y, px(-50.));
        scroll(ScrollSource::Trackpad, TouchPhase::Ended, 0.);
        scroll(ScrollSource::Wheel, TouchPhase::Moved, 20.);
        assert_eq!(grid.offset().y, px(0.));
        assert_eq!(page.offset().y, px(-50.));
        scroll(ScrollSource::Wheel, TouchPhase::Moved, 10.);
        assert_eq!(grid.offset().y, px(0.));
        assert_eq!(page.offset().y, px(-40.));
        scroll(ScrollSource::Wheel, TouchPhase::Moved, -6.);
        scroll(ScrollSource::Wheel, TouchPhase::Moved, 15.);
        assert_eq!(grid.offset().y, px(0.));
        assert_eq!(page.offset().y, px(-31.));
    }

    #[test]
    fn comment_expansion_uses_registered_directional_icons() {
        use gpui_kit::AssetSource;
        use ui::icons::Icons;

        for (expanded, arrow) in [(false, IconName::ChevronDown), (true, IconName::ChevronUp)] {
            let (icon, _) = expansion_action(expanded);
            let path = format!("iconoir/{icon}.svg");
            let expected = Icons.load(arrow.path().as_ref()).unwrap().unwrap();
            assert!(Icons.load(&path).unwrap() == Some(expected), "{path}");
        }
    }

    #[test]
    fn cached_sidebar_viewport_follows_the_panel_instead_of_comment_width() {
        use gpui_kit::{ScrollHandle, StyleRefinement, point, size};

        struct Comments(ScrollHandle, Pixels);

        impl Render for Comments {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                sidebar_viewport(
                    &ui::scroll_latch::ScrollLatch::default().frame(),
                    &self.0,
                    div().w(self.1).h(px(700.)),
                )
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let cx = app.add_empty_window();
        let scroll = ScrollHandle::new();
        let comments = cx.update(|_, cx| cx.new(|_| Comments(scroll.clone(), px(0.))));
        for (width, content) in [(360., 90.), (360., 560.), (270., 90.)] {
            cx.update(|_, cx| {
                comments.update(cx, |view, cx| {
                    view.1 = px(content);
                    cx.notify();
                })
            });
            let panel = size(px(width), px(400.));
            cx.draw(point(px(0.), px(0.)), panel, |_, _| {
                div().size_full().flex().flex_col().child(
                    comments
                        .clone()
                        .cached(StyleRefinement::default().min_h_0().flex_1().w_full()),
                )
            });
            assert_eq!(scroll.bounds().size, panel);
        }
    }

    #[test]
    fn reply_bounce_moves_the_card_without_resizing_the_row() {
        use gpui_kit::{canvas, point, size};

        let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
        let cx = cx.add_empty_window();
        for travel in [px(0.), px(12.), px(-12.), px(0.)] {
            let card = Rc::new(Cell::new(None));
            let next = Rc::new(Cell::new(None));
            let card_top = card.clone();
            let next_top = next.clone();
            cx.draw(point(px(0.), px(0.)), size(px(360.), px(200.)), |_, _| {
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(reply_row(px(360.), travel, |_| {
                        canvas(move |bounds, _, _| card_top.set(Some(bounds.top())), |_, _, _, _| ())
                            .w_full()
                            .h(px(72.))
                    }))
                    .child(
                        canvas(move |bounds, _, _| next_top.set(Some(bounds.top())), |_, _, _, _| ())
                            .w_full()
                            .h(px(30.)),
                    )
                    .into_any_element()
            });
            assert_eq!(card.get(), Some(travel));
            assert_eq!(next.get(), Some(px(72.)));
        }
    }

    #[test]
    fn long_replies_wrap_before_the_scrollbar() {
        use gpui_kit::{AvailableSpace, point, size};

        let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
        let cx = cx.add_empty_window();
        for (width, nested, available) in [
            (px(360.), false, AvailableSpace::Definite(px(360.))),
            (px(270.), true, AvailableSpace::Definite(px(270.))),
            (px(360.), true, AvailableSpace::MaxContent),
        ] {
            let text = ui::inline_text(
                format!("{}{}", ui::INLINE_OBJECT, "这是一条很长的回复".repeat(12)),
                vec![],
                vec![(0, px(22.))],
            );
            let layout = text.layout().clone();
            let space = size(available, AvailableSpace::MinContent);
            cx.draw(point(px(0.), px(0.)), space, |_, _| {
                reply_row(width, Pixels::ZERO, |_| {
                    div()
                        .flex()
                        .min_w_0()
                        .when(nested, |row| row.ml(TREE_INDENT).border_l_1().pl(TREE_PADDING))
                        .child(div().w(REPLY_TEXT_INDENT).flex_none())
                        .child(div().flex_1().min_w_0().child(text))
                })
            });
            assert!(layout.bounds().right() <= width - px(ui::theme::SCROLLBAR_TRACK_WIDTH));
            assert!(!layout.line_layouts()[0].wrap_boundaries().is_empty());
        }
    }

    #[test]
    fn paste_action_routes_images_to_attachments_and_leaves_text_editable() {
        struct EditorView {
            input: Entity<TextareaState>,
            images: Rc<Cell<usize>>,
        }

        impl Render for EditorView {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let images = self.images.clone();
                comment_input(&self.input, move |inputs, _| images.set(images.get() + inputs.len()))
            }
        }

        let mut cx = TestAppContext::build(TestDispatcher::new(0), None);
        cx.update(gpui_kit::init);
        let images = Rc::new(Cell::new(0));
        let mut state = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let input = cx.new(|cx| TextareaState::new(window, cx));
            state = Some(input.clone());
            let editor = cx.new(|_| EditorView { input, images: images.clone() });
            Root::new(editor, window, cx)
        });
        let input = state.unwrap();
        cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
        cx.run_until_parked();
        for item in [
            ClipboardItem::new_string("保留文字".into()),
            ClipboardItem {
                entries: vec![
                    ClipboardEntry::Image(Image::empty()),
                    ClipboardEntry::String(ClipboardString::new("图片说明".into())),
                ],
            },
        ] {
            cx.update(|window, cx| {
                cx.write_to_clipboard(item);
                window.dispatch_action(Box::new(Paste), cx);
            });
            cx.run_until_parked();
        }
        assert_eq!(images.get(), 1);
        cx.update(|_, cx| assert_eq!(input.read(cx).content().text(), "保留文字"));
    }
}
