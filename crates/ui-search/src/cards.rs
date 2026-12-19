use std::{collections::BTreeMap, ops::Range, time::Duration};

use app_core::{
    pgc_browse::BrowseKind,
    search::{Category, SearchItem, SearchKind, SearchSeason, SearchUser},
};
use gpui_kit::{
    Animation, AnimationExt, AnyElement, Context, Div, FocusHandle, FontWeight, HighlightStyle,
    IntoElement, Stateful, StyledText, Window, accesskit::Role, div, prelude::*, px, rems, rgb,
};

use ui_kit::{
    gallery::{CardMenu, CardOverlay, SeasonAction, VideoTile},
    ui::{
        self,
        grid::{CardGrid, selection_outline},
        page::{MediaRail, section_more_link},
        theme::StatusColor,
    },
};

use super::{Results, SearchView};
use ui_core::card_follow::FollowTarget;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CardKind {
    User,
    Season,
    Live,
    Video,
    Article,
}

impl CardKind {
    fn of(item: &SearchItem) -> Self {
        match item.kind {
            SearchKind::User(_) => Self::User,
            SearchKind::Season(_) => Self::Season,
            SearchKind::Live(_) => Self::Live,
            SearchKind::Video(_) => Self::Video,
            SearchKind::Article { .. } => Self::Article,
        }
    }
}

pub(super) struct ResultCard<'a> {
    pub index: usize,
    pub item: &'a SearchItem,
    pub keyword: &'a str,
    pub focus: Option<FocusHandle>,
    pub selected: bool,
}

struct ResultGroup<'a> {
    kind: CardKind,
    grid: CardGrid,
    heading: Option<&'static str>,
    more: Option<Category>,
    items: Vec<(usize, &'a SearchItem)>,
}

pub(super) const LIVE_PREVIEW_LIMIT: usize = 15;

pub(super) fn live_preview(
    items: &mut Vec<(usize, &SearchItem)>,
    followed: impl Fn(&SearchItem) -> bool,
) {
    items.sort_by_key(|(_, item)| !followed(item));
    items.truncate(LIVE_PREVIEW_LIMIT);
}

impl SearchView {
    pub(super) fn results_grid(
        &self,
        results: &Results,
        interactive: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let combined = results.key.category == Category::All;
        let scale = f32::from(window.rem_size()) / 16.;
        let width = f32::from(self.layout.width);
        let columns = |minimum: f32, maximum: u16| {
            let gap = self.layout.grid.gap;
            let columns = ((width + gap) / (minimum * scale + gap))
                .floor()
                .clamp(1., f32::from(maximum)) as u16;
            CardGrid::fit(width, gap, columns)
        };
        let mut by_kind = BTreeMap::new();
        for (index, item) in results.ready.visible_items(self.visibility()) {
            by_kind
                .entry(CardKind::of(item))
                .or_insert_with(Vec::new)
                .push((index, item));
        }
        let groups: Vec<_> = by_kind
            .into_iter()
            .map(|(kind, mut items)| {
                let grid = match (kind, combined) {
                    (CardKind::User, true) => columns(width / scale, 1),
                    (CardKind::User, false) => columns(312., 3),
                    (CardKind::Season, true) => columns(304., 2),
                    (CardKind::Season, false) => self.layout.posters,
                    _ => self.layout.grid,
                };
                let heading = combined.then_some(match kind {
                    CardKind::Season => "番剧 / 影视",
                    CardKind::Live => "相关直播",
                    CardKind::Video => "相关视频",
                    CardKind::Article => "相关专栏",
                    CardKind::User => "相关用户",
                });
                let more = match (kind, combined) {
                    (CardKind::User, true) => {
                        items.truncate(1);
                        Some(Category::User)
                    }
                    (CardKind::Live, true) => {
                        live_preview(&mut items, |item| {
                            results
                                .ready
                                .following
                                .as_ref()
                                .is_some_and(|state| state.contains(item, cx))
                        });
                        Some(Category::Live)
                    }
                    (CardKind::Season, true) => {
                        let limit = usize::from(grid.columns) * 2;
                        let more =
                            items.get(limit).or_else(|| items.get(limit - 1)).and_then(|(_, item)| {
                                match &item.kind {
                                    SearchKind::Season(season) => Some(match season.category {
                                        BrowseKind::Anime => Category::Bangumi,
                                        BrowseKind::Film => Category::Film,
                                    }),
                                    _ => None,
                                }
                            });
                        items.truncate(limit);
                        more
                    }
                    _ => None,
                };
                ResultGroup { kind, grid, heading, more, items }
            })
            .collect();
        let keyboard = &results.ready.keyboard;
        keyboard.borrow_mut().layout(
            groups
                .iter()
                .flat_map(|group| group.items.iter().map(|(index, _)| *index)),
        );
        let active = keyboard.borrow().active().copied();
        let mut start = 0;
        div()
            .flex()
            .flex_col()
            .gap_4()
            .children(groups.into_iter().map(|group| {
                let first = start;
                start += group.items.len();
                let grid = group.grid;
                let keyboard = keyboard.clone();
                let scroll = self.scroll.clone();
                let rail = (group.more == Some(Category::Live)).then(|| {
                    MediaRail::from_grid(grid, scale, &results.ready.live_scroll, group.items.len())
                });
                let columns = if rail.is_some() {
                    group.items.len()
                } else {
                    usize::from(grid.columns)
                };
                let width = rail.as_ref().map_or(grid.width, MediaRail::width);
                let section = if group.kind == CardKind::Video {
                    self.video_grid(group.items, first, results, interactive, window, cx)
                } else {
                    let section = if let Some(rail) = &rail {
                        let selected = group.items.iter().position(|(index, _)| Some(*index) == active);
                        let selection = selected.map(|index| (index, width));
                        if results.ready.live_selection.replace(selection) != selection
                            && let Some(position) = selected
                        {
                            rail.reveal(position);
                        }
                        div().flex().flex_none().gap_x(px(rail.gap()))
                    } else {
                        grid.container()
                    }
                    .items_stretch()
                    .gap_y(px(grid.gap))
                    .on_children_prepainted({
                        let keyboard = keyboard.clone();
                        move |bounds, _, _| {
                            keyboard
                                .borrow_mut()
                                .track_measured_segment(first, columns, &scroll, &bounds);
                        }
                    })
                    .children(group.items.into_iter().map(|(index, item)| {
                        let result = ResultCard {
                            index,
                            item,
                            keyword: &results.key.keyword,
                            focus: interactive.then(|| keyboard.borrow_mut().card_focus(&index, cx)),
                            selected: active == Some(index),
                        };
                        let card = match &item.kind {
                            SearchKind::Article { subtitle } => self.result_row(result, subtitle, cx),
                            _ => self.distinct_card(
                                result,
                                VideoTile::new(width, scale, window),
                                combined,
                                window,
                                cx,
                            ),
                        };
                        if rail.is_some() {
                            div().flex_none().w(px(width)).child(card).into_any_element()
                        } else {
                            card
                        }
                    }));
                    match &rail {
                        Some(rail) => rail.row([section]).into_any_element(),
                        None => section.into_any_element(),
                    }
                };
                let more = group.more.map(|category| {
                    section_more_link(
                        format!("more-search-results-{}", category.label()),
                        "查看更多",
                        self.palette,
                        cx,
                    )
                    .tooltip(format!("查看更多{}", category.label()))
                    .on_click(cx.listener(move |view, _, _, cx| view.select_category(category, cx)))
                });
                let heading = (group.heading.is_some() || more.is_some()).then(|| {
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            div()
                                .text_sm()
                                .text_color(rgb(self.palette.muted))
                                .font_weight(FontWeight::MEDIUM)
                                .children(group.heading),
                        )
                        .child(
                            rail.as_ref()
                                .map_or_else(div, |rail| rail.controls(div()))
                                .children(more),
                        )
                });
                div().flex().flex_col().gap_2().children(heading).child(section)
            }))
    }

    fn video_grid(
        &self,
        videos: Vec<(usize, &SearchItem)>,
        first: usize,
        results: &Results,
        interactive: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let grid = self.layout.grid;
        let scale = f32::from(window.rem_size()) / 16.;
        let combined = results.key.category == Category::All;
        let positions = videos.into_iter().map(|(index, _)| index).collect::<Vec<_>>();
        let tile = VideoTile::new(grid.width, scale, window);
        let gap = px(if combined { 24. * scale } else { grid.gap });
        let height = tile.height_without_title() + tile.title_line * 2.;
        let owner = cx.weak_entity();
        let keys = results.ready.keyboard.clone();
        let active = keys.borrow().active().copied();
        let items = results.ready.items.clone();
        let keyword = results.key.keyword.clone();
        grid.uniform_rows(positions.len(), height, gap, move |rows, window, cx| {
            let visible = rows.card_range();
            keys.borrow_mut().retain_segment_focus(
                first..first + positions.len(),
                first + visible.start..first + visible.end,
                window,
            );
            if rows.is_empty() {
                return Vec::new();
            }
            owner
                .update(cx, |view, cx| {
                    let size = gpui_kit::size(px(tile.width), tile.cover_height);
                    rows.preload_covers(
                        tile.cover_height,
                        ui::reveal::CoverStyle::Feed(size),
                        |position| items[positions[position]].cover.as_ref(),
                        window,
                        cx,
                    );
                    rows.render(|position| {
                        let index = positions[position];
                        let item = &items[index];
                        let Some(video) = item.video() else {
                            return div().into_any_element();
                        };
                        let result = ResultCard {
                            index,
                            item,
                            keyword: &keyword,
                            focus: interactive.then(|| keys.borrow_mut().card_focus(&index, cx)),
                            selected: active == Some(index),
                        };
                        view.video_result(result, video, tile, cx)
                    })
                })
                .unwrap_or_default()
        })
        .keyboard(first, &self.scroll, &mut results.ready.keyboard.borrow_mut())
        .into_any_element()
    }

    pub(super) fn highlighted_title(&self, title: &str, keyword: &str) -> StyledText {
        let color = rgb(self.palette.accent).into();
        ui::inline_text(
            title.to_owned(),
            match_ranges(title, keyword)
                .into_iter()
                .map(|range| (range, HighlightStyle { color: Some(color), ..Default::default() }))
                .collect(),
            Vec::new(),
        )
    }

    pub(super) fn open_card(
        &self,
        card: Stateful<Div>,
        ResultCard { index, item, focus, .. }: ResultCard<'_>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let palette = self.palette;
        let colors = match &item.kind {
            SearchKind::Video(_) | SearchKind::Live(_) | SearchKind::Season(_) => {
                Some(palette.card_colors())
            }
            _ => None,
        };
        let card =
            card.when_some(colors, |card, (fill, _)| card.rounded_md().bg(palette.card_material(fill)));
        let Some(focus) = focus else {
            return card;
        };
        let target = item.target.clone();
        let hover =
            colors.map_or(palette.hover_fill().into(), |(_, hover)| palette.card_material(hover));
        card.role(Role::Link)
            .aria_label(format!("打开 {}", item.title))
            .track_focus(&focus)
            .cursor_pointer()
            .hover(move |card| card.bg(hover))
            .focus_visible(move |card| card.bg(palette.selection_fill()))
            .on_click(cx.listener(move |view, _, _, cx| {
                view.open_result(index, &target, false, cx);
            }))
    }

    fn distinct_card(
        &self,
        result: ResultCard<'_>,
        tile: VideoTile,
        combined: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let ResultCard { index, item, keyword, ref focus, selected } = result;
        let palette = self.palette;
        let title = || {
            div()
                .min_w_0()
                .line_clamp(2)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(palette.ink))
                .child(self.highlighted_title(&item.title, keyword))
        };
        let interactive = focus.is_some();
        let mut menu = match &item.kind {
            SearchKind::Live(live) => Some(CardMenu::live(live.room)),
            _ => CardMenu::managed(None, Some(&item.target), None),
        };
        let card = match &item.kind {
            SearchKind::User(user) => {
                let avatar_size = rems(if combined { 4.0 } else { 3.3 }).to_pixels(window.rem_size());
                let profile = div()
                    .flex()
                    .items_center()
                    .w_full()
                    .min_w_0()
                    .gap_3()
                    .child(
                        ui::comment_avatar(item.cover.as_ref(), avatar_size, window)
                            .size(avatar_size)
                            .flex_none(),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .items_start()
                            .child(title().line_clamp(1))
                            .child(self.card_metadata(user_metadata(user)))
                            .children(user.bio.as_ref().map(|bio| self.card_description(bio, 2))),
                    );
                div()
                    .flex()
                    .items_start()
                    .gap_2()
                    .p_3()
                    .rounded_md()
                    .bg(palette.surface_fill())
                    .child(profile.flex_1())
                    .pr(ui::rem(24.))
                    .children(focus.as_ref().and(item.uid).map(|uid| {
                        card_action(
                            "search-user-follow-action",
                            self.follow_control(FollowTarget::User(uid), "关注", cx),
                        )
                        .flex_none()
                        .self_center()
                    }))
            }
            SearchKind::Season(season) => {
                let cover_width = if combined {
                    px(88. * tile.scale)
                } else {
                    px(tile.width)
                };
                let cover_height = cover_width * (4. / 3.);
                let size = ui::cover_size(cover_width, cover_height, window.scale_factor());
                let cover = ui::sized_cover_with_radius(item.cover.as_ref(), size, px(7. * tile.scale))
                    .flex_none()
                    .w(cover_width)
                    .h(cover_height);
                let badge = self.season_badge(season);
                let metadata = self.card_metadata(season_metadata(season));
                let follow = if let Some(FollowTarget::Season(id, kind)) =
                    FollowTarget::season(&item.target, season.category)
                {
                    let card = app_core::pgc_browse::PgcCard {
                        target: app_core::pgc::SeasonLink::Season(id),
                        season_id: Some(id),
                        title: item.title.clone(),
                        cover: item.cover.clone(),
                        badge: None,
                        details: Vec::new(),
                    };
                    let follow = SeasonAction::new(&card, kind, false, cx);
                    let action = follow.clone();
                    let link = card.target.address();
                    menu = Some(CardMenu::new(None, move |mut menu, _, _| {
                        if let Some(action) = &action {
                            menu = menu.item(action.item()).separator();
                        }
                        menu.item(ui::feedback::copy_text_item("复制链接", link.clone()))
                    }));
                    follow
                } else {
                    None
                };
                let cover = cover.relative().children(
                    follow
                        .filter(|_| interactive)
                        .map(|action| action.overlay(palette, tile.scale).selected(selected)),
                );
                if combined {
                    let header = div().flex().items_start().gap_2().child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(badge.flex_none())
                            .child(title().flex_1().line_clamp(1).text_ellipsis()),
                    );
                    div()
                        .flex()
                        .items_start()
                        .gap_3()
                        .p_2()
                        .rounded_md()
                        .when(!palette.has_wallpaper(), |card| card.bg(palette.surface_fill()))
                        .child(cover)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap_2()
                                .child(header)
                                .child(metadata.pr(ui::rem(22.)))
                                .children(season.synopsis.as_ref().map(|synopsis| {
                                    self.card_description(synopsis, 2).pr(ui::rem(22.))
                                })),
                        )
                } else {
                    div().flex().flex_col().gap_2().child(cover).child(
                        div()
                            .min_w_0()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .items_start()
                            .child(badge)
                            .child(title())
                            .child(metadata.pr(ui::rem(22.))),
                    )
                }
            }
            SearchKind::Live(live) => {
                let cover = tile
                    .cover(item.cover.as_deref(), None, None)
                    .when(live.is_live == Some(true), |cover| cover.child(self.live_badge(cx)))
                    .when(live.is_live == Some(false), |cover| {
                        cover.child(div().absolute().top_2().left_2().child(ui::badge(
                            palette,
                            "未开播",
                            None,
                            true,
                        )))
                    })
                    .children(live.viewers.map(|count| {
                        div()
                            .absolute()
                            .bottom_2()
                            .right_2()
                            .px_1()
                            .rounded_sm()
                            .bg(rgb(0x151719).opacity(0.84))
                            .text_color(rgb(ui::theme::player::INK))
                            .text_xs()
                            .child(format!("{} 人观看", ui::abbreviated_count(count)))
                    }));
                div().flex().flex_col().gap_1().child(cover).child(title()).child(
                    self.card_metadata(live.author.iter().chain(&live.category).cloned())
                        .pr(ui::rem(22.)),
                )
            }
            _ => unreachable!(),
        };
        let card = card
            .id(("search-card", index))
            .relative()
            .min_w_0()
            .w_full()
            .when(selected, |card| card.child(selection_outline(palette)));
        let card = self.open_card(card.group(CardOverlay::GROUP), result, cx);
        match menu.filter(|_| interactive) {
            Some(menu) => menu.attach(card),
            None => card.into_any_element(),
        }
    }

    fn card_metadata(&self, values: impl IntoIterator<Item = String>) -> Div {
        let content = values.into_iter().collect::<Vec<_>>().join(" · ");
        div()
            .min_w_0()
            .max_w_full()
            .truncate()
            .text_sm()
            .text_color(rgb(self.palette.muted))
            .when(self.palette.has_wallpaper(), |text| text.font_weight(FontWeight::MEDIUM))
            .child(content)
    }

    fn card_description(&self, text: &str, lines: usize) -> Div {
        div()
            .w_full()
            .min_w_0()
            .whitespace_normal()
            .line_clamp(lines)
            .text_ellipsis()
            .text_sm()
            .text_color(rgb(self.palette.muted))
            .child(text.split_whitespace().collect::<Vec<_>>().join(" "))
    }

    fn season_badge(&self, season: &SearchSeason) -> Div {
        let palette = self.palette;
        let (label, tone): (&str, StatusColor) = match (season.category, season.kind.as_deref()) {
            (BrowseKind::Anime, kind) => (kind.unwrap_or("番剧"), palette.info),
            (_, Some(kind @ "电影")) => (kind, palette.warning),
            (_, kind) => (kind.unwrap_or("影视"), palette.success),
        };
        ui::badge(palette, label.to_owned(), Some(tone), false)
    }

    fn live_badge(&self, cx: &Context<Self>) -> Div {
        let tone = self.palette.danger;
        let dot = div().size(px(6.)).rounded_full().bg(rgb(tone.ink));
        let dot = if cx.reduce_motion() {
            dot.into_any_element()
        } else {
            dot.with_animation(
                "search-live-dot",
                Animation::new(Duration::from_millis(1400))
                    .repeat_synced()
                    .with_max_fps(12.),
                |dot, progress| dot.opacity(0.45 + 0.55 * (1. - (2. * progress - 1.).abs())),
            )
            .into_any_element()
        };
        div()
            .absolute()
            .top_2()
            .left_2()
            .flex()
            .items_center()
            .gap_1()
            .px_2()
            .py_0p5()
            .rounded_sm()
            .bg(rgb(tone.tint))
            .text_color(rgb(tone.ink))
            .text_xs()
            .child(dot)
            .child("直播中")
    }
}

pub(super) fn card_action(id: &'static str, child: impl IntoElement) -> Stateful<Div> {
    div().id(id).on_click(|_, _, cx| cx.stop_propagation()).child(child)
}

fn season_metadata(season: &SearchSeason) -> impl Iterator<Item = String> {
    [
        season.score.map(|score| format!("{score:.1} 分")),
        season.episodes.clone(),
        season.year.map(|year| year.to_string()),
    ]
    .into_iter()
    .flatten()
}

fn user_metadata(user: &SearchUser) -> impl Iterator<Item = String> {
    [
        user.followers
            .map(|count| format!("{} 粉丝", ui::abbreviated_count(count))),
        user.videos
            .map(|count| format!("{} 视频", ui::abbreviated_count(count))),
    ]
    .into_iter()
    .flatten()
}

fn match_ranges(title: &str, keyword: &str) -> Vec<Range<usize>> {
    let title = title.to_ascii_lowercase();
    let mut matches = Vec::new();
    for term in keyword.split_whitespace() {
        matches.extend(
            title
                .match_indices(&term.to_ascii_lowercase())
                .map(|(start, term)| start..start + term.len()),
        );
    }
    matches.sort_unstable_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in matches {
        if let Some(last) = merged.last_mut()
            && range.start <= last.end
        {
            last.end = last.end.max(range.end);
        } else {
            merged.push(range);
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::match_ranges;

    #[test]
    fn highlights_every_match_with_utf8_ranges() {
        let title = "孤独摇滚 · BOCCHI，孤独";
        let matches = match_ranges(title, "孤独 孤独摇滚 bocchi");
        let matched: Vec<_> = matches.into_iter().map(|range| &title[range]).collect();
        assert_eq!(matched, ["孤独摇滚", "BOCCHI", "孤独"]);
    }
}
