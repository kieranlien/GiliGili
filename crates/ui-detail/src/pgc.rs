use ui_core::network::{Priority, ReadExecutor};
use media_core::playlist::{EndBehavior, Order, Playlist};
use std::sync::Arc;
use std::{num::NonZeroU64, time::Duration};

use app_core::{
    RequestError,
    accounts::Purpose,
    links::VideoLink,
    messages::{ShareCard, ShareSource},
    pgc::{FollowStatus, PlaybackEpisode, RelatedSeason, Season, SeasonEpisode, SeasonKind, SeasonLink},
    pgc_browse::FollowChange,
};
use gpui_kit::{
    Anchor, AnyElement, Context, Div, FontWeight, UniformListScrollHandle, Task, Window,
    assets::IconName,
    component::{
        Disableable, Icon,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb, transparent_black, uniform_list,
};

use ui_core::snapshot::Load;
use ui_core::accounts::AccountChanges;
use ui_core::snapshot::publish_follow_change;
use ui_kit::ui;

use super::{
    DetailView, PlaybackMode, PlaybackTitlePlacement, ReadyVideo, VideoIdentity, VideoTools,
    episodes::{EpisodeListLayout, SidebarRow, playback_position},
    join_metadata,
};

pub enum SeasonEvent {
    Open(SeasonLink),
    Reviews {
        media: NonZeroU64,
        rating: Option<app_core::pgc::Rating>,
        title: String,
    },
    Collection {
        id: NonZeroU64,
        owner: Option<NonZeroU64>,
        title: String,
    },
    SignIn,
}

pub struct SeasonPlayback {
    pub(super) work: Arc<Season>,
    pub(super) section: usize,
    pub(super) shown_section: usize,
    pub(super) queue: Playlist<usize>,
    pub(super) scroll: UniformListScrollHandle,
    follow: Follow,
    pub(super) recommendations: SeasonRecommendations,
}

#[derive(Default)]
pub(super) enum SeasonRecommendations {
    #[default]
    Pending,
    Loading {
        _task: Task<()>,
    },
    Ready(Vec<RelatedSeason>),
    Failed(RequestError),
}

#[derive(Default)]
struct Follow {
    revision: Option<u64>,
    status: Option<Load<FollowStatus>>,
    pending: Option<Task<()>>,
    saving: bool,
    notice: Option<String>,
}

impl Follow {
    fn busy(&self) -> bool {
        self.saving || self.pending.is_some()
    }
}

impl SeasonPlayback {
    pub fn new(work: Season) -> Option<(Self, VideoLink)> {
        let (section, index) = work.selected?;
        Self::restore(Arc::new(work), section, index, section, Order::Forward)
    }

    pub(super) fn restore(
        work: Arc<Season>,
        section: usize,
        index: usize,
        shown_section: usize,
        order: Order,
    ) -> Option<(Self, VideoLink)> {
        let episode = work.sections.get(section)?.episodes.get(index)?;
        let link = episode.video_link()?;
        let queue = Self::queue(&work, section, index, order)?;
        Some((
            Self {
                work,
                section,
                shown_section,
                queue,
                scroll: UniformListScrollHandle::new(),
                follow: Follow::default(),
                recommendations: SeasonRecommendations::default(),
            },
            link,
        ))
    }

    fn queue(work: &Season, section: usize, index: usize, order: Order) -> Option<Playlist<usize>> {
        let episodes = &work.sections.get(section)?.episodes;
        let indices: Vec<_> = episodes
            .iter()
            .enumerate()
            .filter(|&(position, episode)| {
                episode.bvid.is_some() && (position == index || episode.cid.is_some())
            })
            .map(|(position, _)| position)
            .collect();
        let current = indices.iter().position(|&position| position == index)?;
        Playlist::new(indices, current, order)
    }

    pub(super) fn episode(&self) -> &SeasonEpisode {
        &self.work.sections[self.section].episodes[*self.queue.current()]
    }

    pub(super) fn playback_episode(&self) -> Option<PlaybackEpisode> {
        self.episode().playback(self.work.kind)
    }

    pub(super) fn is_course(&self) -> bool {
        self.work.kind == SeasonKind::Course
    }

    pub(super) fn episode_list_height(&self, row_limit: Option<usize>) -> f32 {
        let rows = self.work.sections[self.shown_section].episodes.len();
        let rows = row_limit.map_or(rows, |limit| rows.min(limit));
        rows as f32 * (SEASON_ROW_HEIGHT + SEASON_ROW_GAP)
    }
}

const SEASON_ROW_HEIGHT: f32 = 52.;
const SEASON_ROW_GAP: f32 = 4.;

fn anime_detail_metadata(work: &Season) -> Option<String> {
    join_metadata([
        Some(work.areas.join(" / ")),
        work.published.clone(),
        Some(work.styles.join(" / ")),
        work.stats.follow_text.clone(),
        work.rating
            .as_ref()
            .and_then(|rating| rating.count)
            .map(|count| format!("{count}人评分")),
    ])
}

fn season_metadata_text(
    work: &Season,
    episode_title: &str,
    placement: PlaybackTitlePlacement,
) -> Option<String> {
    let episode = (placement == PlaybackTitlePlacement::Page
        && episode_title.trim() != work.title.trim())
    .then(|| episode_title.trim().to_owned());
    let views = work
        .stats
        .views
        .map(|count| format!("{} 播放", ui::abbreviated_count(count)));
    let danmakus = work
        .stats
        .danmakus
        .map(|count| format!("{} 弹幕", ui::abbreviated_count(count)));
    match work.kind {
        SeasonKind::Anime => join_metadata([episode, views, danmakus, work.update.clone()]),
        SeasonKind::Film => join_metadata([
            episode,
            views,
            Some(work.areas.join(" / ")),
            work.published.clone(),
            Some(
                work.styles
                    .iter()
                    .map(|style| style.trim())
                    .filter(|style| !style.is_empty())
                    .take(3)
                    .collect::<Vec<_>>()
                    .join(" / "),
            ),
        ]),
        SeasonKind::Course => join_metadata([episode, views, work.update.clone()]),
    }
}

impl DetailView {
    pub(super) fn ensure_season_recommendations(&mut self, cx: &mut Context<Self>) {
        if self.mode.season().is_some_and(|season| {
            !season.is_course() && matches!(season.recommendations, SeasonRecommendations::Pending)
        }) {
            self.load_season_recommendations(cx);
        }
    }

    pub(super) fn load_season_recommendations(&mut self, cx: &mut Context<Self>) {
        let Some(season) = self.mode.season_mut().filter(|season| !season.is_course()) else {
            return;
        };
        if !matches!(
            season.recommendations,
            SeasonRecommendations::Pending | SeasonRecommendations::Failed(_)
        ) {
            return;
        }
        let id = season.work.id;
        let api = self.api.clone();
        season.recommendations = SeasonRecommendations::Loading {
            _task: cx.spawn(async move |view, cx| {
                let result = cx
                    .background_executor()
                    .spawn_read(Priority::Background, async move {
                        let account = api.playback_account()?;
                        api.seasons().related_seasons(id, account.cookie.as_ref())
                    })
                    .await;
                let _ = view.update(cx, |view, cx| {
                    let Some(season) = view.mode.season_mut().filter(|season| season.work.id == id)
                    else {
                        return;
                    };
                    season.recommendations = match result {
                        Ok(cards) => SeasonRecommendations::Ready(cards),
                        Err(error) => {
                            let reason = error.diagnostic();
                            eprintln!("读取作品 {id} 的相关推荐失败。{reason}。");
                            SeasonRecommendations::Failed(error)
                        }
                    };
                    cx.notify();
                });
            }),
        };
        cx.notify();
    }

    pub(super) fn prepare_season_episode(&mut self, cx: &mut Context<Self>) {
        self.tools = VideoTools::default();
        self.reset_session_controls();
        let PlaybackMode::Season { link, playback } = &self.mode else {
            return;
        };
        let Some(detail) = playback.episode().detail(&playback.work) else {
            self.detail =
                Load::Failed(RequestError::Unavailable("哔哩哔哩未提供此分集的视频编号。".into()));
            cx.notify();
            return;
        };
        self.card = None;
        self.opening_cover = detail.cover.as_deref().and_then(|url| ui::decoded_poster(url, cx));
        self.detail = Load::Ready(ReadyVideo::new(detail, link, self.restart_is_private(), cx));
        self.refresh_options(cx);
        self.refresh_video_relation(cx);
    }

    pub(super) fn pick_season_episode(
        &mut self,
        section: usize,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(season) = self.mode.season_mut() else {
            return;
        };
        if season.section == section && *season.queue.current() == index {
            return;
        }
        if season.section == section
            && let Some(position) = season.queue.entries().iter().position(|&entry| entry == index)
        {
            season.queue.select(position);
            self.play_selected_season_episode(None, window, cx);
            return;
        }
        let Some(queue) = SeasonPlayback::queue(&season.work, section, index, season.queue.order())
        else {
            return;
        };
        season.section = section;
        season.queue = queue;
        self.play_selected_season_episode(None, window, cx);
    }

    fn play_selected_season_episode(
        &mut self,
        start: Option<Duration>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut link) = self.mode.season().and_then(|season| season.episode().video_link()) else {
            return;
        };
        self.history_pending = false;
        self.return_playback = None;
        link.start = start;
        self.timer.update(cx, |timer, cx| timer.cancel_waiting(cx));
        self.stop_for_episode_switch(false, window, cx);
        let PlaybackMode::Season { link: selected, .. } = &mut self.mode else {
            return;
        };
        *selected = link;
        self.prepare_season_episode(cx);
        self.play(window, cx);
    }

    pub(super) fn step_season_episode(
        &mut self,
        direction: super::input::Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(season) = self.mode.season_mut()
            && let Some(index) = super::episodes::episode_index_in_direction(&season.queue, direction)
        {
            season.queue.select(index);
            season.shown_section = season.section;
            self.play_selected_season_episode(None, window, cx);
        }
    }

    pub(super) fn finish_season_episode(
        &mut self,
        behavior: EndBehavior,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(season) = self.mode.season_mut() else {
            return false;
        };
        let current = season.queue.current_index();
        if season.queue.on_finished(behavior).is_none() {
            return false;
        }
        if current == season.queue.current_index() {
            self.toggle(window, cx);
        } else {
            season.shown_section = season.section;
            self.play_selected_season_episode(Some(Duration::ZERO), window, cx);
        }
        true
    }

    pub(super) fn refresh_season_follow(&mut self, retry: bool, cx: &mut Context<Self>) {
        let Some(season) = self.mode.season_mut().filter(|season| !season.is_course()) else {
            return;
        };
        let revision = AccountChanges::revision(cx, Purpose::Main);
        if !retry && season.follow.revision == Some(revision) {
            return;
        }
        season.follow = Follow { revision: Some(revision), ..Follow::default() };
        let identity = match VideoIdentity::selected(&self.api) {
            Ok(Some(identity)) => identity,
            Ok(None) => {
                cx.notify();
                return;
            }
            Err(error) => {
                season.follow.status = Some(Load::Failed(error));
                cx.notify();
                return;
            }
        };
        let api = self.api.clone();
        let id = season.work.id;
        season.follow.status = Some(Load::Loading);
        season.follow.pending = Some(cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    api.seasons().season_follow(id, &identity.account())
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                let Some(season) = view.mode.season_mut() else {
                    return;
                };
                season.follow.pending = None;
                season.follow.status = Some(result.into());
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn set_season_follow(&mut self, next: FollowStatus, cx: &mut Context<Self>) {
        let Some(season) = self.mode.season_mut() else {
            return;
        };
        let Some(Load::Ready(previous)) = season.follow.status else {
            return;
        };
        if previous == next || season.follow.busy() {
            return;
        }
        let identity = match VideoIdentity::required(&self.api) {
            Ok(identity) => identity,
            Err(error) => {
                season.follow.notice = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let api = self.api.clone();
        let id = season.work.id;
        let revision = api.snapshots().revision();
        let change = FollowChange::for_season(identity.mid(), &season.work, next);
        let account_revision = AccountChanges::revision(cx, Purpose::Main);
        season.follow.notice = None;
        season.follow.saving = true;
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    api.seasons().set_season_follow(id, previous, next, &identity.account())
                })
                .await;
            if result.is_ok() {
                cx.update(|cx| publish_follow_change(cx, change, revision));
            }
            let _ = view.update(cx, |view, cx| {
                if account_revision != AccountChanges::revision(cx, Purpose::Main) {
                    return;
                }
                let Some(season) = view.mode.season_mut() else {
                    return;
                };
                if season.work.id != id {
                    return;
                }
                season.follow.saving = false;
                match result {
                    Ok(()) => season.follow.status = Some(Load::Ready(next)),
                    Err(error) => season.follow.notice = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn season_byline(&self, cx: &Context<Self>) -> Option<Div> {
        let season = self.mode.season()?;
        if season.is_course() {
            return self
                .video_owner_button("讲师", cx)
                .map(|owner| div().flex().min_w_0().items_center().child(owner));
        }
        let rating = season.work.rating.as_ref().and_then(|rating| {
            self.season_reviews_button("season-score", format!("{:.1} 评价", rating.score), cx)
                .map(|button| {
                    button
                        .accessibility_label(format!("评分 {:.1}，查看作品评价", rating.score))
                        .child(Icon::new(IconName::ChevronRight).size(px(12.)))
                })
        });
        Some(
            div()
                .flex()
                .flex_wrap()
                .min_w_0()
                .items_center()
                .gap_1()
                .child(self.season_follow(season, cx))
                .children(rating),
        )
    }

    pub(super) fn season_caption(&self) -> Option<String> {
        let season = self.mode.season()?;
        season_metadata_text(&season.work, &season.episode().title, self.title_placement)
    }

    pub(super) fn season_feedback(&self) -> Option<&str> {
        self.mode.season()?.follow.notice.as_deref()
    }

    pub(super) fn course_description(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let season = self.mode.season().filter(|season| season.is_course())?;
        let description = season.work.description.trim();
        (!description.is_empty()).then(|| {
            div()
                .id("course-description")
                .flex()
                .flex_col()
                .gap_2()
                .border_t_1()
                .border_color(self.palette.panel_border())
                .pt_3()
                .child(div().text_base().font_weight(FontWeight::MEDIUM).child("课程简介"))
                .child(self.description(description, cx))
        })
    }

    fn season_follow(&self, season: &SeasonPlayback, cx: &Context<Self>) -> AnyElement {
        let (follow, followed, cancel) = if season.work.kind == SeasonKind::Anime {
            ("追番", "已追番", "取消追番")
        } else {
            ("追剧", "已追剧", "取消追剧")
        };
        let button = |label, following| {
            ui::chip("season-follow", label, following, self.palette)
                .flex_none()
                .rounded(px(12.))
                .icon(IconName::Heart)
        };
        match &season.follow.status {
            None => button(follow.to_owned(), false)
                .primary()
                .on_click(cx.listener(|_, _, _, cx| cx.emit(SeasonEvent::SignIn)))
                .into_any_element(),
            Some(Load::Loading) => button(follow.to_owned(), false)
                .disabled(true)
                .accessibility_label("正在查询追更状态")
                .into_any_element(),
            Some(Load::Failed(error)) => button("重试查询".into(), false)
                .tooltip(error.to_string())
                .on_click(cx.listener(|view, _, _, cx| view.refresh_season_follow(true, cx)))
                .into_any_element(),
            Some(Load::Ready(FollowStatus::Unfollowed)) => button(follow.to_owned(), false)
                .primary()
                .disabled(season.follow.busy())
                .on_click(cx.listener(|view, _, _, cx| {
                    view.set_season_follow(FollowStatus::Watching, cx);
                }))
                .into_any_element(),
            Some(Load::Ready(status)) => {
                let status = *status;
                let label = format!("{followed} · {}", status.label());
                let view = cx.weak_entity();
                button(label, true)
                    .child(Icon::new(IconName::ChevronDown).size(px(12.)))
                    .disabled(season.follow.busy())
                    .dropdown_menu_with_anchor(Anchor::TopCenter, move |mut menu, _, _| {
                        for next in FollowStatus::FOLLOWING.into_iter().chain([FollowStatus::Unfollowed])
                        {
                            let view = view.clone();
                            let label = if next == FollowStatus::Unfollowed {
                                cancel
                            } else {
                                next.label()
                            };
                            menu =
                                menu.item(PopupMenuItem::new(label).checked(status == next).on_click(
                                    move |_, _, cx| {
                                        let _ =
                                            view.update(cx, |view, cx| view.set_season_follow(next, cx));
                                    },
                                ));
                        }
                        menu
                    })
                    .into_any_element()
            }
        }
    }

    fn season_reviews_button(
        &self,
        id: &'static str,
        label: impl Into<gpui_kit::SharedString>,
        cx: &Context<Self>,
    ) -> Option<Button> {
        let season = self.mode.season().filter(|season| !season.is_course())?;
        let media = season.work.media_id?;
        let title = season.work.title.clone();
        let rating = season.work.rating;
        Some(ui::chip(id, label, false, self.palette).on_click(cx.listener(
            move |view, _, window, cx| {
                view.dismiss_video_panel(window, cx);
                cx.emit(SeasonEvent::Reviews { media, rating, title: title.clone() });
            },
        )))
    }

    pub(super) fn season_share_card(&self) -> Option<ShareCard> {
        let season = self.mode.season().filter(|season| !season.is_course())?;
        let work = &season.work;
        let episode = season.episode();
        Some(ShareCard {
            title: format!("{} · {}", work.title, episode.title),
            description: work.description.clone(),
            cover: episode.cover.clone().or_else(|| work.cover.clone()),
            url: SeasonLink::Episode(episode.id).address(),
            source: ShareSource::Season(episode.id),
        })
    }

    pub(super) fn is_anime(&self) -> bool {
        self.mode
            .season()
            .is_some_and(|season| season.work.kind == SeasonKind::Anime)
    }

    pub(super) fn season_metadata(&self, cx: &Context<Self>) -> Option<Div> {
        let season = self.mode.season()?;
        let work = &season.work;
        let caption = |value: String| div().text_sm().text_color(rgb(self.palette.muted)).child(value);
        if work.kind == SeasonKind::Anime {
            return anime_detail_metadata(work).map(caption);
        }
        let metadata = [
            work.rating.as_ref().map(|rating| match rating.count {
                Some(count) => format!("评分 {:.1} · {count} 人", rating.score),
                None => format!("评分 {:.1}", rating.score),
            }),
            Some(work.areas.join(" / ")).filter(|text| !text.is_empty()),
            Some(work.styles.join(" / ")).filter(|text| !text.is_empty()),
            work.stats
                .danmakus
                .map(|count| format!("{} 弹幕", ui::abbreviated_count(count))),
            work.stats.follow_text.clone().filter(|text| !text.is_empty()),
            work.published.clone(),
            work.update.clone(),
        ];
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .children(
                    work.subtitle
                        .as_ref()
                        .filter(|title| !metadata.iter().flatten().any(|text| text == *title))
                        .map(|title| caption(title.clone())),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x_3()
                        .gap_y_1()
                        .children(metadata.into_iter().flatten().map(caption))
                        .children(self.season_reviews_button("season-reviews", "作品评价", cx)),
                ),
        )
    }

    pub(super) fn season_episodes(
        &self,
        layout: EpisodeListLayout<'_>,
        keyboard_row: Option<&SidebarRow>,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let season = self.mode.season()?;
        let work = &season.work;
        let section = &work.sections[season.shown_section];
        let reverse = season.queue.order() == Order::Reverse;
        let (order_label, order) = match season.queue.order() {
            Order::Forward => ("正序", Order::Reverse),
            Order::Reverse => ("倒序", Order::Shuffle),
            Order::Shuffle => ("随机", Order::Forward),
        };
        let palette = layout.palette(self.palette);
        let group = season.shown_section;
        let episodes = work.clone();
        let selected = (season.section == group).then_some(*season.queue.current());
        let focused = match keyboard_row {
            Some(SidebarRow::Season { section, index }) if *section == group => Some(*index),
            _ => None,
        };
        let owner = cx.weak_entity();
        let direction = season.queue.order();
        let len = section.episodes.len();
        let popup = matches!(layout, EpisodeListLayout::Popover(_));
        let hints = self.list_hints.clone();
        let rows = uniform_list("season-episode-list", len, move |range, _, cx| {
            range
                .map(|position| {
                    let index = playback_position(position, len, direction);
                    let item = &episodes.sections[group].episodes[index];
                    let selected = selected == Some(index);
                    let focused = focused == Some(index);
                    let owner = owner.clone();
                    let row = div()
                        .id(("season-episode", index))
                        .relative()
                        .h(px(SEASON_ROW_HEIGHT))
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap_2()
                        .p_1()
                        .pr_2()
                        .rounded_sm()
                        .border_1()
                        .border_color(if focused {
                            rgb(palette.accent).into()
                        } else {
                            transparent_black()
                        })
                        .when(selected, |row| row.bg(palette.accent_fill(0.10)))
                        .children(selected.then(|| {
                            div()
                                .absolute()
                                .left_0()
                                .top_1()
                                .bottom_1()
                                .w(px(2.))
                                .rounded_full()
                                .bg(rgb(palette.primary_fill()))
                        }))
                        .when(item.bvid.is_some(), |row| {
                            row.cursor_pointer()
                                .focusable()
                                .tab_stop(true)
                                .hover(move |style| {
                                    if selected {
                                        style.bg(rgb(palette.accent).opacity(0.16))
                                    } else {
                                        style.bg(palette.hover_fill())
                                    }
                                })
                                .focus_visible(move |style| style.border_color(rgb(palette.accent)))
                                .on_click(move |_, window, cx| {
                                    let _ = owner.update(cx, |view, cx| {
                                        if popup {
                                            view.close_control_panel();
                                            window.focus(&view.focus, cx);
                                            cx.notify();
                                        }
                                        view.pick_season_episode(group, index, window, cx)
                                    });
                                })
                        })
                        .when(item.bvid.is_none(), |row| row.opacity(0.6))
                        .child(
                            div()
                                .relative()
                                .w(px(72.))
                                .h(px(42.))
                                .flex_none()
                                .rounded_sm()
                                .overflow_hidden()
                                .child(ui::video_cover(item.cover.as_ref()))
                                .children(item.badge.as_ref().map(|badge| {
                                    div()
                                        .absolute()
                                        .top_0()
                                        .right_0()
                                        .rounded_bl_sm()
                                        .bg(rgb(palette.ink).opacity(0.85))
                                        .text_color(rgb(palette.background))
                                        .px_1()
                                        .text_size(px(10.))
                                        .child(badge.clone())
                                })),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .flex_1()
                                .text_sm()
                                .line_clamp(2)
                                .child(item.title.clone()),
                        );
                    let row = row
                        .when(focused, |row| row.children(crate::guide::sidebar_open_cap(&hints, cx)));
                    div().w_full().pb(px(SEASON_ROW_GAP)).child(row)
                })
                .collect()
        });
        let picker = (work.seasons.len() > 1).then(|| {
            let current = work.id;
            let choices: Vec<_> = work
                .seasons
                .iter()
                .map(|choice| (choice.id, choice.title.clone()))
                .collect();
            let view = cx.weak_entity();
            let label = format!("{}（共 {} 季）", work.title, choices.len());
            ui::chip("season-picker", "", false, palette)
                .w_full()
                .accessibility_label(label.clone())
                .child(div().min_w_0().flex_1().truncate().child(label))
                .child(Icon::new(IconName::ChevronDown).size(px(14.)))
                .dropdown_menu_with_anchor(Anchor::TopCenter, move |mut menu, _, _| {
                    for (id, title) in &choices {
                        let id = *id;
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(title.clone()).checked(current == id).on_click(
                                move |_, _, cx| {
                                    if current != id {
                                        let _ = view.update(cx, |_, cx| {
                                            cx.emit(SeasonEvent::Open(SeasonLink::Season(id)));
                                        });
                                    }
                                },
                            ),
                        );
                    }
                    menu.max_h(px(360.)).scrollable(true)
                })
        });
        Some(
            div()
                .w_full()
                .min_w_0()
                .min_h_0()
                .flex()
                .flex_col()
                .gap_1()
                .when(layout.in_player_sidebar(), |list| list.flex_1())
                .children(picker)
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_1()
                        .pb_1()
                        .border_b_1()
                        .border_color(palette.panel_border())
                        .child(div().flex().flex_1().min_w_0().flex_wrap().children(
                            work.sections.iter().enumerate().map(|(index, section)| {
                                ui::chip(
                                    ("season-group", index),
                                    &section.title,
                                    group == index,
                                    palette,
                                )
                                .on_click(cx.listener(
                                    move |view, _, _, cx| {
                                        if let Some(season) = view.mode.season_mut() {
                                            season.shown_section = index;
                                            season.scroll = UniformListScrollHandle::new();
                                            cx.notify();
                                        }
                                    },
                                ))
                            }),
                        ))
                        .child(
                            ui::chip("season-order", order_label, false, palette)
                                .flex_none()
                                .child(
                                    Icon::empty()
                                        .path(if reverse {
                                            "iconoir/sort-descending.svg"
                                        } else {
                                            "iconoir/sort-ascending.svg"
                                        })
                                        .size(px(14.)),
                                )
                                .on_click(cx.listener(move |view, _, _, cx| {
                                    view.set_queue_order(order, cx);
                                })),
                        ),
                )
                .child(layout.rows(rows, &season.scroll, season.episode_list_height(None)))
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_core::{links::Bvid, pgc::EpisodeSection};

    fn season(selected: Option<(usize, usize)>) -> Season {
        Season {
            id: NonZeroU64::MIN,
            kind: SeasonKind::Anime,
            media_id: None,
            title: "Season".into(),
            subtitle: None,
            description: String::new(),
            cover: None,
            areas: Vec::new(),
            styles: Vec::new(),
            rating: None,
            stats: Default::default(),
            update: None,
            published: None,
            seasons: Vec::new(),
            sections: vec![EpisodeSection {
                title: "Episodes".into(),
                episodes: vec![SeasonEpisode {
                    id: NonZeroU64::MIN,
                    title: "Episode".into(),
                    cover: None,
                    badge: None,
                    restriction: None,
                    preview: None,
                    aid: None,
                    bvid: Some(Bvid::from_aid(NonZeroU64::MIN).unwrap()),
                    cid: None,
                    duration_ms: 0,
                }],
            }],
            selected,
            resume: None,
            owner: None,
        }
    }

    #[test]
    fn anime_details_only_include_supplemental_metadata() {
        let mut work = season(None);
        work.subtitle = Some("已观看626.1万次".into());
        work.update = Some("已完结，全12话".into());
        work.stats.danmakus = Some(32000);
        work.rating = Some(app_core::pgc::Rating { score: 9.7, count: None });
        assert_eq!(anime_detail_metadata(&work), None);
        work.areas = vec!["日本".into()];
        work.published = Some("2013年1月2日".into());
        work.styles = vec!["日常".into(), "泡面".into(), "萌系".into()];
        work.stats.follow_text = Some("70.9万系列追番".into());
        work.rating.as_mut().unwrap().count = Some(3181);
        assert_eq!(
            anime_detail_metadata(&work).as_deref(),
            Some("日本 · 2013年1月2日 · 日常 / 泡面 / 萌系 · 70.9万系列追番 · 3181人评分")
        );
    }

    #[test]
    fn season_playback_requires_an_available_selection() {
        for (selected, available) in [
            (Some((0, 0)), true),
            (None, false),
            (Some((1, 0)), false),
            (Some((0, 1)), false),
        ] {
            let work = season(selected);
            assert_eq!(SeasonPlayback::new(work).is_some(), available, "{selected:?}");
        }
    }

    #[test]
    fn season_caption_omits_episode_in_title_bar_and_prioritizes_kind_metadata() {
        let mut work = season(Some((0, 0)));
        work.stats.views = Some(270_000_000);
        work.stats.danmakus = Some(4_200_000);
        work.update = Some("已完结，全8话".into());
        work.areas = vec!["日本".into()];
        work.published = Some("2020".into());
        work.styles = ["动画", "治愈", "剧情", "奇幻"].map(str::to_owned).to_vec();
        assert_eq!(
            season_metadata_text(&work, "第1话", PlaybackTitlePlacement::TitleBar).as_deref(),
            Some("2.7亿 播放 · 420.0万 弹幕 · 已完结，全8话"),
        );
        assert_eq!(
            season_metadata_text(&work, "第1话", PlaybackTitlePlacement::Page).as_deref(),
            Some("第1话 · 2.7亿 播放 · 420.0万 弹幕 · 已完结，全8话"),
        );

        work.kind = SeasonKind::Film;
        assert_eq!(
            season_metadata_text(&work, "原版", PlaybackTitlePlacement::TitleBar).as_deref(),
            Some("2.7亿 播放 · 日本 · 2020 · 动画 / 治愈 / 剧情"),
        );

        work.kind = SeasonKind::Course;
        work.stats.views = Some(41_191);
        work.update = Some("已完结 | 共110课时".into());
        assert_eq!(
            season_metadata_text(&work, "第一课", PlaybackTitlePlacement::TitleBar).as_deref(),
            Some("4.1万 播放 · 已完结 | 共110课时"),
        );
    }
}
