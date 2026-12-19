use std::{
    rc::{Rc, Weak},
    time::Duration,
};

use app_core::{
    feed::{Card, CardTarget, RankCategory, Source},
    links::{LinkTarget, SpaceLink, VideoId, VideoLink},
};
use chrono::{DateTime, Local};
use gpui_kit::{
    Anchor, AnyElement, App, Context, Div, FontWeight, Pixels, Window,
    assets::IconName,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb,
};

use crate::{
    InterfaceFonts, MainView, PageState,
    content::{CardGrid, PaginationTrigger, plain_browse_grid},
    gallery::{VideoCardMenu, VideoCreator, VideoTile},
    navigation::HomeTab,
    shortcuts::GridCommand,
    ui::{
        self, Palette,
        reveal::CoverStyle,
        browse::{BrowseSections, StripPlacement, sub_tab, sub_tab_bar},
    },
};

use super::{AppendTrigger, CardFocus, Feed, Status, actions::Feedback};

pub(super) struct TitleLayout {
    font: gpui_kit::Font,
    width: f32,
    scale: f32,
    wraps: Vec<Option<bool>>,
}

struct FeedCard<'a> {
    card: &'a Card,
    keyboard: &'a std::cell::RefCell<super::super::GridSelection<CardTarget>>,
    feed: Feed,
    visit: Weak<PageState>,
    focus: CardFocus,
    selected: bool,
    cover: ui::reveal::CoverTile,
    title_height: Pixels,
}

impl MainView {
    pub(crate) fn home_grid_available(&self, tab: HomeTab, command: GridCommand) -> bool {
        let Some(page) = self.feed_page() else {
            return false;
        };
        match command {
            GridCommand::PreviousCategory | GridCommand::NextCategory => tab == HomeTab::Ranking,
            GridCommand::Top => true,
            _ => {
                let home = page.feed().borrow();
                home.current(tab)
                    .and_then(|feed| home.lists.get(&feed))
                    .is_some_and(|state| state.keyboard.borrow().has_items())
            }
        }
    }

    pub(crate) fn navigate_home_feed(
        &mut self,
        tab: HomeTab,
        command: GridCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(page) = self.feed_page() else {
            return false;
        };
        match command {
            GridCommand::PreviousCategory | GridCommand::NextCategory => {
                if tab != HomeTab::Ranking {
                    return false;
                }
                let category = page
                    .feed()
                    .borrow()
                    .adjacent_rank_category(command == GridCommand::NextCategory);
                if let Some(category) = category {
                    self.select_ranking(category, cx);
                }
                return true;
            }
            GridCommand::Top => {
                let home = page.feed().borrow();
                if let Some(state) = home.current(tab).and_then(|feed| home.lists.get(&feed)) {
                    state.keyboard.borrow_mut().clear();
                }
                page.reset_scroll();
                cx.notify();
                return true;
            }
            _ => {}
        }
        let (feed, target) = {
            let home = page.feed().borrow();
            let Some((feed, state)) = home
                .current(tab)
                .and_then(|feed| home.lists.get(&feed).map(|state| (feed, state)))
            else {
                return false;
            };
            let mut keyboard = state.keyboard.borrow_mut();
            if command == GridCommand::QuickLook {
                let focused = home.focus.borrow();
                let target = if self.grid_owns_focus(window, cx) {
                    keyboard.pointed_or_active()
                } else {
                    let card = focused
                        .iter()
                        .find(|(_, focus)| focus.play.is_focused(window))
                        .map(|(target, _)| target);
                    keyboard.pointed_or_focused(card)
                };
                let Some(CardTarget::Video(id)) = &target else {
                    return false;
                };
                let Some(card) = state.cards.iter().find(|card| {
                    Some(&card.target) == target.as_ref()
                        && self.home_feeds.allows(&self.settings.feed, feed, card)
                }) else {
                    return false;
                };
                let (menu, _) = self.feed_video_menu(feed, card, id, cx);
                return menu.quick_look(window, cx);
            }
            if let Some((target, _)) = home
                .focus
                .borrow()
                .iter()
                .find(|(_, focus)| focus.play.is_focused(window) || focus.later.is_focused(window))
            {
                keyboard.select(target);
            }
            let Some(target) = keyboard.navigate(command) else {
                return false;
            };
            if !state.cards.iter().any(|card| {
                card.target == target && self.home_feeds.allows(&self.settings.feed, feed, card)
            }) {
                return false;
            }
            (feed, target)
        };
        match command {
            GridCommand::Open => {
                *page.resume_focus.borrow_mut() = Some(self.grid_focus.clone());
                self.open_card(feed, &target, true, window, cx);
            }
            GridCommand::OpenInNewWindow => {
                self.open_link_in_new_window(card_link(&target), window, cx);
            }
            _ => self.grid_focus.focus(window, cx),
        }
        cx.notify();
        true
    }

    pub(crate) fn feed_contents(
        &self,
        tab: HomeTab,
        grid: CardGrid,
        width: f32,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let Some(page) = self.feed_page() else {
            return div();
        };
        let body = match tab {
            HomeTab::Ranking => {
                BrowseSections::tabbed(self.ranking_categories(page, palette, cx), palette).render()
            }
            HomeTab::Weekly => {
                BrowseSections::tabbed(self.weekly_toolbar(page, width, palette, cx), palette).render()
            }
            HomeTab::Recommend | HomeTab::Popular | HomeTab::Classics => {
                plain_browse_grid(self.settings.scale())
            }
        };
        body.children(
            page.feed()
                .borrow()
                .current(tab)
                .map(|feed| self.feed_items(page, feed, grid, palette, window, cx)),
        )
    }

    fn ranking_categories(
        &self,
        page: &Rc<PageState>,
        palette: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let region = page.feed().borrow().region;
        let tabs = RankCategory::ALL.map(|category| {
            let label = category.label();
            sub_tab(label, label, None, region == category, palette)
                .on_click(cx.listener(move |view, _, _, cx| view.select_ranking(category, cx)))
        });
        sub_tab_bar("ranking-categories", tabs, palette, StripPlacement::InPage)
    }

    fn feed_items(
        &self,
        page: &Rc<PageState>,
        feed: Feed,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let mut body = div().flex().flex_col().gap_3();
        let home = page.feed().borrow();
        let Some(state) = home.lists.get(&feed) else {
            return body;
        };
        let mut indices: Vec<_> = state
            .cards
            .iter()
            .enumerate()
            .filter_map(|(index, card)| {
                self.home_feeds.allows(&self.settings.feed, feed, card).then_some(index)
            })
            .collect();
        state
            .keyboard
            .borrow_mut()
            .layout(indices.iter().map(|&index| state.cards[index].target.clone()));
        let visible_cards = indices.len();
        let any = visible_cards > 0;
        if any {
            let scale = self.settings.scale();
            let card = VideoTile::new(grid.width, scale, window);
            let columns = usize::from(grid.columns);
            let mut title_style = window.text_style();
            title_style.font_family =
                cx.global::<InterfaceFonts>().resolve(&self.settings).to_owned().into();
            title_style.font_weight = VideoTile::TITLE_WEIGHT;
            let font = title_style.font();
            let mut cache = state.titles.borrow_mut();
            if cache.as_ref().is_some_and(|layout| {
                layout.width != card.width || layout.scale != scale || layout.font != font
            }) {
                *cache = None;
            }
            let layout = cache.get_or_insert_with(|| TitleLayout {
                font,
                width: card.width,
                scale,
                wraps: Vec::new(),
            });
            layout.wraps.resize(state.cards.len(), None);
            let mut cards = |first, indices: Vec<usize>| {
                let heights = indices.chunks(columns).map(|row| {
                    let wraps = row.iter().any(|&index| {
                        *layout.wraps[index].get_or_insert_with(|| {
                            card.title_wraps(&state.cards[index].title, &title_style, window)
                        })
                    });
                    let lines = if wraps { 2. } else { 1. };
                    card.height_without_title() + card.title_line * lines
                });
                let preview = self.home_feeds.preview.as_ref().and_then(|preview| {
                    let position = indices.iter().position(|&index| {
                        matches!(&state.cards[index].target, CardTarget::Video(id) if *id == preview.id)
                    })?;
                    Some((position / columns, preview.frame.entity_id()))
                });
                let view = cx.weak_entity();
                let visit = Rc::downgrade(page);
                grid.visible_rows_with_heights(
                    indices.len(),
                    heights.collect::<Vec<_>>().into_iter(),
                    scale,
                    window,
                    move |rows, window, cx| {
                        if let Some((row, frame)) = preview
                            && !rows.cover_visible(row, card.cover_height)
                        {
                            let view = view.clone();
                            window.defer(cx, move |window, cx| {
                                let _ = view.update(cx, |view, cx| {
                                    if view
                                        .home_feeds
                                        .preview
                                        .as_ref()
                                        .is_some_and(|preview| preview.frame.entity_id() == frame)
                                    {
                                        view.stop_feed_preview(window, cx);
                                    }
                                });
                            });
                        }
                        if rows.is_empty() {
                            return Vec::new();
                        }
                        view.update(cx, |view, cx| {
                            let Some(page) = view.active_page(&visit) else {
                                return Vec::new();
                            };
                            let home = page.feed().borrow();
                            let Some(state) = home.lists.get(&feed) else {
                                return Vec::new();
                            };
                            let active_target = state.keyboard.borrow().active().cloned();
                            let style =
                                CoverStyle::Feed(gpui_kit::size(px(card.width), card.cover_height));
                            let cover = |position: usize| state.cards[indices[position]].cover.as_ref();
                            rows.preload_covers(card.cover_height, style, cover, window, cx);
                            let covers = state.cover_reveal.borrow_mut().prepare(
                                rows.cover_viewport(card.cover_height, &page.scroll),
                                style,
                                |position| (indices[position], cover(position)),
                                window,
                                cx,
                            );
                            rows.render_with_height(|position, height| {
                                let index = indices[position];
                                let item = &state.cards[index];
                                let cover = covers.render(position, item.cover.as_ref(), cx);
                                let focus = home
                                    .focus
                                    .borrow_mut()
                                    .entry(item.target.clone())
                                    .or_insert_with(|| CardFocus {
                                        play: cx.focus_handle().tab_stop(true),
                                        later: cx.focus_handle().tab_stop(true),
                                    })
                                    .clone();
                                view.feed_card(
                                    FeedCard {
                                        card: item,
                                        keyboard: &state.keyboard,
                                        feed,
                                        visit: visit.clone(),
                                        focus,
                                        selected: active_target.as_ref() == Some(&item.target),
                                        cover,
                                        title_height: height - card.height_without_title(),
                                    },
                                    card,
                                    palette,
                                    window,
                                    cx,
                                )
                            })
                        })
                        .unwrap_or_default()
                    },
                )
                .keyboard(first, &page.scroll, &mut state.keyboard.borrow_mut())
            };
            let marker = state
                .retained
                .as_ref()
                .filter(|_| self.settings.feed.keep_on_refresh)
                .and_then(|range| {
                    let split = indices.partition_point(|&index| index < range.start);
                    (split > 0 && indices.get(split).is_some_and(|&index| index < range.end))
                        .then_some(split)
                });
            body = match marker {
                Some(at) => {
                    let retained = indices.split_off(at);
                    body.child(cards(0, indices))
                        .child(
                            div()
                                .text_center()
                                .py_2()
                                .text_sm()
                                .border_y_1()
                                .border_color(palette.panel_border())
                                .text_color(rgb(palette.muted))
                                .child("上次看到这里"),
                        )
                        .child(cards(at, retained))
                }
                None => body.child(cards(0, indices)),
            };
        }
        let retry = |kind| {
            let visit = Rc::downgrade(page);
            cx.listener(move |view, _, _, cx| {
                if let Some(page) = view.active_page(&visit) {
                    Self::load_home_feed(&page, feed, kind, cx);
                }
            })
        };
        match &state.status {
            Status::Loading { .. } if !any => body = body.child(self.feed_skeleton(grid, palette, cx)),
            Status::Loading { visible: true, .. } => {
                body = body.child(ui::append_loading(cx));
            }
            Status::Loading { visible: false, .. } => {}
            Status::Failed(kind, error) if matches!(feed, Feed::Recommended(_)) && any => {
                let kind = *kind;
                body = body.child(
                    ui::browse::pagination_footer(palette)
                        .child(format!("加载失败 · {error}"))
                        .child(ui::button("retry-feed", "点击重试", false).on_click(retry(kind))),
                );
            }
            Status::Failed(kind, error) => {
                let kind = *kind;
                body = body.child(
                    ui::status(palette, ui::Notice::Error, "列表加载失败", Some(&error.to_string()))
                        .child(
                            Button::new("retry-feed")
                                .primary()
                                .mt_2()
                                .label("重试")
                                .on_click(retry(kind)),
                        ),
                );
            }
            Status::Ready if !any => body = body.child(ui::notice(palette, "暂无符合条件的内容", None)),
            Status::Ready if matches!(feed, Feed::Recommended(_)) && state.next.is_none() => {
                body = body.child(ui::browse::pagination_footer(palette).child("— 已显示全部结果 —"));
            }
            Status::Ready => {}
        }
        if let Some(cursor) = state.ready_cursor() {
            if !matches!(feed, Feed::Recommended(_)) || state.can_prefetch(visible_cards) {
                body = self.on_list_near_bottom(
                    body,
                    if matches!(feed, Feed::Recommended(_)) {
                        PaginationTrigger::OneViewportBeforeBottom
                    } else {
                        PaginationTrigger::HalfViewportBeforeBottom
                    },
                    cx,
                    move |view, page, cx| {
                        view.append_home_feed(
                            page,
                            feed,
                            cursor,
                            AppendTrigger::Prefetch { visible_cards },
                            cx,
                        );
                    },
                );
            } else {
                let visit = Rc::downgrade(page);
                body = body.child(
                    ui::browse::pagination_footer(palette)
                        .child("这批没有可显示的新推荐")
                        .child(ui::button("more-recommendations", "点击重试", false).on_click(
                            cx.listener(move |view, _, _, cx| {
                                if let Some(page) = view.active_page(&visit) {
                                    view.append_home_feed(
                                        &page,
                                        feed,
                                        cursor,
                                        AppendTrigger::Button,
                                        cx,
                                    );
                                }
                            }),
                        )),
                );
            }
        }
        body
    }

    fn feed_skeleton(&self, grid: CardGrid, palette: Palette, cx: &Context<Self>) -> Div {
        let card_width = grid.width;
        let scale = self.settings.scale();
        let placeholder = |width: f32, height: f32| {
            div()
                .w(px(width))
                .h(px(height))
                .rounded(px(4.))
                .bg(palette.subtle_fill())
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(grid.container().gap_y(px(24. * scale)).children(
                (0..usize::from(grid.columns) * 2).map(|_| {
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            placeholder(card_width, card_width * 9. / 16.)
                                .relative()
                                .rounded(ui::COVER_RADIUS)
                                .child(ui::CoverOutline(ui::COVER_RADIUS)),
                        )
                        .child(placeholder(card_width * 0.9, 14. * scale))
                        .child(placeholder(card_width * 0.66, 14. * scale))
                        .child(placeholder(card_width * 0.42, 12. * scale))
                }),
            ))
            .when(cx.reduce_motion(), |status| status.child(div().text_center().child("加载中")))
    }

    fn feed_card(
        &self,
        input: FeedCard<'_>,
        layout: VideoTile,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let FeedCard {
            card,
            keyboard,
            feed,
            visit,
            focus,
            selected,
            cover,
            title_height,
        } = input;
        let (width, scale) = (layout.width, layout.scale);
        let target = card.target.clone();
        let (video, preview, later) = match &card.target {
            CardTarget::Video(id) => {
                let (menu, later) = self.feed_video_menu(feed, card, id, cx);
                let preview = self.home_feeds.preview.as_ref().filter(|preview| preview.id == *id);
                let later = later
                    .button(scale)
                    .when(window.last_input_was_touch(), |button| button.min_w(px(36.)).min_h(px(36.)))
                    .track_focus(&focus.later)
                    .bg(rgb(palette.popover))
                    .border_1()
                    .border_color(palette.panel_border());
                (Some(menu), preview.map(|preview| preview.frame.clone()), Some(later))
            }
            _ => (None, None, None),
        };
        let keyboard_focus = window.last_input_was_keyboard()
            && (focus.play.is_focused(window) || focus.later.is_focused(window));
        let date = match feed {
            Feed::Recommended(Source::Web | Source::Desktop) if width >= 350. * scale => card
                .published
                .and_then(|unix| DateTime::from_timestamp(unix, 0))
                .map(|date| date.with_timezone(&Local).format("%Y-%m-%d").to_string()),
            _ => None,
        };
        let creator = match card.owner_id {
            Some(uid) => Button::new("card-creator")
                .ghost()
                .compact()
                .p_0()
                .w_full()
                .h(px(22. * scale))
                .max_w_full()
                .justify_start()
                .text_color(rgb(palette.panel_ink()))
                .tooltip(format!("打开 {} 的主页", card.owner))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12. * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .line_height(px(18. * scale))
                        .child(card.owner.clone()),
                )
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_space(SpaceLink::home(uid), window, cx);
                }))
                .into_any_element(),
            None => div()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(palette.panel_ink()))
                .child(card.owner.clone())
                .into_any_element(),
        };
        let shared = Rc::new(card.clone());
        let hover_card = shared.clone();
        let hover_end = hover_card.clone();
        let play_focus = focus.play.clone();
        let title = card.title.clone();
        let cover_badge = match &card.target {
            CardTarget::Season(_) => card.badge.as_deref().or(Some("番剧")),
            CardTarget::Dynamic(_) => Some("动态"),
            CardTarget::Video(_) => card.badge.as_deref(),
        };
        let open = Rc::new(cx.listener(move |view, _: &gpui_kit::ClickEvent, window, cx| {
            if let Some(page) = view.active_page(&visit) {
                *page.resume_focus.borrow_mut() = Some(play_focus.clone());
                view.open_card(feed, &target, false, window, cx);
            }
        }));
        let open_cover = open.clone();
        let visual = cover.visual;
        let cover = layout
            .cover_content(
                cover,
                preview.map(IntoElement::into_any_element),
                card.duration.map(Duration::from_secs),
            )
            .children(cover_badge.map(|label| {
                div()
                    .absolute()
                    .opacity(visual.opacity)
                    .top(px(6. * scale))
                    .left(px(6. * scale))
                    .child(ui::badge(palette, label.to_owned(), None, false))
            }));
        let id = match &card.target {
            CardTarget::Video(VideoId::Av(id)) => gpui_kit::ElementId::from(("feed-card-av", id.get())),
            CardTarget::Video(VideoId::Bv(id)) => format!("feed-card-{id}").into(),
            CardTarget::Season(url) => format!("feed-card-season-{url}").into(),
            CardTarget::Dynamic(url) => format!("feed-card-dynamic-{url}").into(),
        };
        let cover_container = div();
        #[cfg(feature = "playback-test")]
        let cover_container = crate::playback_test::track_cover(cover_container, &card.target);
        let element = div()
            .id(id)
            .relative()
            .child(ui::wallpaper::card_background(palette))
            .w_full()
            .min_w_0()
            .child(
                cover_container
                    .id("card-cover")
                    .group(FEED_COVER)
                    .relative()
                    .on_mouse_move(cx.listener(move |view, _, window, cx| {
                        view.hover_feed_cover(&hover_card, true, width, window, cx);
                    }))
                    .on_hover(cx.listener(move |view, hovered, window, cx| {
                        if !hovered {
                            view.hover_feed_cover(&hover_end, false, width, window, cx);
                        }
                    }))
                    .child(
                        Button::new("play-card")
                            .ghost()
                            .p_0()
                            .h(layout.cover_height)
                            .w_full()
                            .track_focus(&focus.play)
                            .accessibility_label(format!("播放 {title}"))
                            .on_click(move |event, window, cx| open_cover(event, window, cx))
                            .child(cover),
                    )
                    .children(later.map(|button| {
                        watch_later_overlay(
                            button,
                            keyboard_focus || window.last_input_was_touch(),
                            scale,
                        )
                    })),
            )
            .child(
                layout
                    .title(title, title_height, palette)
                    .opacity(visual.text)
                    .id("card-title")
                    .cursor_pointer()
                    .hover(move |title| title.text_color(rgb(palette.panel_accent())))
                    .on_click(move |event, window, cx| open(event, window, cx)),
            )
            .child(
                layout
                    .metadata(palette)
                    .opacity(visual.text)
                    .child(div().flex_1().min_w_0().truncate().child(creator))
                    .children(card.followed.then(|| ui::badge(palette, "已关注", None, false)))
                    .children(date.map(|date| div().flex_none().child(date)))
                    .children(card.views.map(|count| layout.metric(IconName::Eye, count)))
                    .children(card.danmaku.map(|count| layout.metric(IconName::Captions, count)))
                    .child(layout.more_button("feed-card-more").dropdown_menu_with_anchor(
                        Anchor::TopRight,
                        self.card_menu_items(feed, shared.clone(), true, cx),
                    )),
            );
        let element =
            element.when(selected, |element| element.child(super::super::selection_outline(palette)));
        let menu = self.card_menu_items(feed, shared, video.is_none(), cx);
        let element = keyboard.borrow().track_hover(element, card.target.clone());
        VideoCardMenu::bind_with_menu(element, video, menu)
    }

    fn feed_video_menu(
        &self,
        feed: Feed,
        card: &Card,
        id: &VideoId,
        cx: &Context<Self>,
    ) -> (VideoCardMenu, LaterAction) {
        let added = self.home_feeds.actions.later.added(id);
        let accounts = super::AccountRevision::read(cx);
        let play = id.clone();
        let id = id.clone();
        let aid = card.aid;
        let later = LaterAction {
            added,
            pending: self.home_feeds.actions.later.pending(&id),
            click: Rc::new(cx.listener(move |view, _, window, cx| {
                if view.card_accounts_current(accounts, window, cx) {
                    view.set_feed_watch_later(id.clone(), aid, !added, window, cx);
                }
            })),
        };
        let menu_action = later.clone();
        let menu = VideoCardMenu::new(
            VideoLink { id: play.clone(), part: None, start: None },
            &card.title,
            card.cover.as_deref(),
            VideoCreator::known(card.owner_id, &card.owner),
        )
        .metrics(card.duration.map(Duration::from_secs), card.views, card.danmaku)
        .watch_later_item(added, move || menu_action.item())
        .on_play(cx.listener(move |view, _, window, cx| {
            view.open_feed_video(feed, &play, true, window, cx);
        }));
        (menu, later)
    }

    fn card_menu_items(
        &self,
        feed: Feed,
        card: Rc<Card>,
        standalone: bool,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
        let quick_look = match &card.target {
            CardTarget::Video(id) if standalone => Some(self.feed_video_menu(feed, &card, id, cx)),
            _ => None,
        };
        let view = cx.weak_entity();
        let accounts = super::AccountRevision::read(cx);
        move |mut menu, window, cx| {
            let pending = view
                .upgrade()
                .is_none_or(|view| view.read(cx).home_feeds.actions.pending());
            let action = |label, command: MenuAction| {
                let disabled =
                    pending && matches!(command, MenuAction::Feedback(..) | MenuAction::Block(..));
                let view = view.clone();
                PopupMenuItem::new(label)
                    .disabled(disabled)
                    .on_click(move |_, window, cx| {
                        let command = command.clone();
                        let _ = view.update(cx, |view, cx| {
                            if view.card_accounts_current(accounts, window, cx) {
                                command.run(view, window, cx);
                            }
                        });
                    })
            };
            if let Some(reason) = &card.reason {
                menu = menu.label(reason.clone()).separator();
            }
            if let Some((video, _)) = &quick_look {
                menu = video.quick_look_item(menu, cx);
            }
            if standalone {
                let link = match &card.target {
                    CardTarget::Video(id) => VideoLink { id: id.clone(), part: None, start: None }
                        .to_url()
                        .to_string(),
                    CardTarget::Season(url) | CardTarget::Dynamic(url) => url.to_string(),
                };
                menu = menu.item(ui::feedback::copy_text_item("复制链接", link));
            }
            if let CardTarget::Video(_) = &card.target {
                if let Some(bvid) = card.bvid() {
                    menu = menu.item(ui::feedback::copy_text_item("复制 BV 号", bvid.to_string()));
                }
                if let Some((_, later)) = &quick_look {
                    menu = menu.item(later.item());
                }
            }
            if let Feed::Recommended(source) = feed {
                if source == Source::App {
                    if pending && card.app_feedback.is_some() {
                        menu = menu.item(PopupMenuItem::new("不感兴趣").disabled(true));
                    } else if let Some(feedback) = &card.app_feedback {
                        let view = view.clone();
                        let feedback = feedback.clone();
                        let target = card.target.clone();
                        menu = menu.submenu(
                            "不感兴趣",
                            window,
                            cx,
                            move |mut menu: PopupMenu, _, _| {
                                for reason in &feedback.reasons {
                                    let view = view.clone();
                                    let reason = reason.clone();
                                    let target = target.clone();
                                    let feedback = feedback.clone();
                                    menu = menu.item(PopupMenuItem::new(reason.label.clone()).on_click(
                                        move |_, window, cx| {
                                            let _ = view.update(cx, |view, cx| {
                                                if view.card_accounts_current(accounts, window, cx) {
                                                    view.submit_feedback(
                                                        source,
                                                        target.clone(),
                                                        Feedback::App(feedback.clone(), reason.clone()),
                                                        window,
                                                        cx,
                                                    );
                                                }
                                            });
                                        },
                                    ));
                                }
                                menu
                            },
                        );
                    }
                } else if let Some(aid) = card.aid {
                    menu = menu.item(action(
                        "点踩 · 不感兴趣",
                        MenuAction::Feedback(source, card.target.clone(), Feedback::Dislike(aid)),
                    ));
                }
            }
            if let Some(uid) = card.owner_id {
                menu = menu
                    .separator()
                    .item(action("打开 UP 主主页", MenuAction::Creator(uid)))
                    .item(action("本地屏蔽 UP 主", MenuAction::Hide(uid, card.owner.clone())))
                    .item(action("拉黑 UP 主", MenuAction::Block(uid, card.owner.clone())));
            }
            menu
        }
    }
}

fn card_link(target: &CardTarget) -> LinkTarget {
    match target {
        CardTarget::Video(id) => {
            LinkTarget::Video(VideoLink { id: id.clone(), part: None, start: None })
        }
        CardTarget::Season(url) | CardTarget::Dynamic(url) => LinkTarget::Page(url.clone()),
    }
}

#[derive(Clone)]
enum MenuAction {
    Feedback(Source, CardTarget, Feedback),
    Creator(std::num::NonZeroU64),
    Hide(std::num::NonZeroU64, String),
    Block(std::num::NonZeroU64, String),
}

impl MenuAction {
    fn run(self, view: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
        match self {
            Self::Feedback(source, target, feedback) => {
                view.submit_feedback(source, target, feedback, window, cx)
            }
            Self::Creator(uid) => view.open_space(SpaceLink::home(uid), window, cx),
            Self::Hide(uid, name) => view.hide_creator(uid, &name, window, cx),
            Self::Block(uid, name) => view.confirm_creator_block(uid, &name, window, cx),
        }
    }
}

type LaterClick = dyn Fn(&gpui_kit::ClickEvent, &mut Window, &mut App);

#[derive(Clone)]
struct LaterAction {
    added: bool,
    pending: bool,
    click: Rc<LaterClick>,
}

impl LaterAction {
    fn label(&self) -> &'static str {
        if self.added {
            "移出稍后再看"
        } else {
            "加入稍后再看"
        }
    }

    fn button(self, scale: f32) -> Button {
        let icon = if self.added {
            IconName::Check
        } else {
            IconName::Clock
        };
        ui::toolbar::icon_button("watch-later", icon, self.label(), 28. * scale)
            .disabled(self.pending)
            .on_click(move |event, window, cx| (self.click)(event, window, cx))
    }

    fn item(&self) -> PopupMenuItem {
        let click = self.click.clone();
        PopupMenuItem::new(self.label())
            .disabled(self.pending)
            .on_click(move |event, window, cx| click(event, window, cx))
    }
}

const FEED_COVER: &str = "feed-cover";

fn watch_later_overlay(button: Button, keyboard_focus: bool, scale: f32) -> Div {
    div()
        .absolute()
        .top(px(6. * scale))
        .right(px(6. * scale))
        .when(!keyboard_focus, |overlay| {
            overlay.opacity(0.).group_hover(FEED_COVER, |style| style.opacity(1.))
        })
        .on_mouse_down(gpui_kit::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(button)
}

#[test]
fn watch_later_is_visible_without_preview_and_does_not_open_cover() {
    use gpui_kit::{Render, TestAppContext, TestDispatcher, point};

    #[derive(Default)]
    struct CardView {
        later: usize,
        pending: bool,
        opened: usize,
    }

    impl Render for CardView {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .relative()
                .group(FEED_COVER)
                .size(px(100.))
                .child(
                    Button::new("play-card")
                        .size_full()
                        .on_click(cx.listener(|view, _, _, _| view.opened += 1)),
                )
                .child(
                    watch_later_overlay(
                        LaterAction {
                            added: false,
                            pending: self.pending,
                            click: Rc::new(cx.listener(|view, _, _, cx| {
                                view.later += 1;
                                view.pending = true;
                                cx.notify();
                            })),
                        }
                        .button(1.),
                        false,
                        1.,
                    )
                    .bg(rgb(0x123456)),
                )
        }
    }

    let mut app = TestAppContext::build(TestDispatcher::new(0), None);
    app.update(gpui_kit::init);
    let (view, cx) = app.add_window_view(|_, _| CardView::default());
    cx.run_until_parked();
    cx.deactivate_window();
    let visible = |cx: &mut gpui_kit::VisualTestContext| {
        cx.update(|window, app| {
            window.draw(app).clear(app);
            window
                .painted_quads()
                .iter()
                .any(|quad| quad.background == rgb(0x123456).into())
        })
    };
    cx.simulate_mouse_move(point(px(-10.), px(-10.)), None, Default::default());
    assert!(!visible(cx));
    cx.simulate_mouse_move(point(px(80.), px(20.)), None, Default::default());
    assert!(visible(cx));
    cx.simulate_mouse_move(point(px(110.), px(20.)), None, Default::default());
    assert!(!visible(cx));
    cx.update(|window, _| window.activate_window());
    cx.simulate_click(point(px(80.), px(20.)), Default::default());
    cx.run_until_parked();
    cx.simulate_click(point(px(80.), px(20.)), Default::default());
    view.update(cx, |view, _| assert_eq!((view.later, view.opened), (1, 0)));
    cx.simulate_click(point(px(30.), px(20.)), Default::default());
    view.update(cx, |view, _| assert_eq!((view.later, view.opened), (1, 1)));
}
