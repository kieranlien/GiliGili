use ui_core::network::{Priority, ReadExecutor};
use std::{
    collections::BTreeSet,
    num::{NonZeroU32, NonZeroU64},
    sync::Arc,
    time::Duration,
};

use ui_core::shortcuts::{FixedAction, MovePlayerPane, SidebarCommand, SidebarSection};
use app_core::{
    Application, RequestError, VideoCard, VideoDetail,
    article::ArticleSource,
    favorites::{Folder, FolderDraft},
    links::{VideoId, VideoLink},
    messages::{ShareCard, ShareSource},
    pgc::{RelatedSeasonStat, SeasonLink},
    space::account::CoinBalance,
    video::{CoinAmount, NotePage, Vote},
};
use gpui_kit::{
    Anchor, AnyElement, AvailableSpace, ClipboardItem, Context, Div, ElementId, Entity, FontWeight,
    Pixels, RenderImage, Stateful, Subscription, Task, Window,
    assets::IconName,
    base::{Button as SurfaceButton, POPUP_PRIORITY, Placement, Positioner, actions::Cancel},
    canvas,
    component::{
        ActiveTheme, Disableable, Icon, Sizable, ThemeStyled, WindowExt,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, InputEvent, InputState},
        menu::{DropdownMenu, PopupMenuItem},
        popover::Popover,
    },
    div, img, point,
    prelude::*,
    px, rgb,
};
use media_core::playback::{Phase, Status};
use qrcode::QrCode;

use ui_kit::ui::player::vod;
use ui_core::snapshot::Load;
use ui_core::accounts::AccountChanges;
use ui_core::services::LocalHistory;
use ui_core::actions::OpenContentLink;
use ui_core::actions::ShareMessage;
use ui_kit::gallery::{VideoCardMenu, VideoCreator};
use ui_kit::ui::{self, theme::Palette};

use super::{
    ActionSite, Change, DetailView, OpenRelated, VideoIdentity, actions::Reaction, button_row, fade_in,
    finished::MAX_FINISHED_RECOMMENDATIONS, video_icon,
};
use crate::{
    Playback, Progress, RelatedAction, SeasonEvent, episodes::SidebarRow, join_metadata,
    pgc::SeasonRecommendations, timestamp,
};

pub(super) enum Panel {
    Details,
    Report,
    Coins(CoinPicker),
    Folders(FolderPicker),
    Share(Share),
    Notes(Notes),
}

pub(super) struct CoinPicker {
    also_like: bool,
    balance: Load<Option<CoinBalance>>,
}

#[derive(Debug, PartialEq, Eq)]
enum CoinChoice {
    Waiting,
    Available,
    Insufficient,
    Limit { remaining: u8 },
}

impl CoinPicker {
    fn choice(&self, submitted: Option<u8>, amount: CoinAmount) -> CoinChoice {
        let Some(submitted) = submitted else {
            return CoinChoice::Waiting;
        };
        if !amount.fits(submitted) {
            return CoinChoice::Limit {
                remaining: CoinAmount::LIMIT.saturating_sub(submitted),
            };
        }
        if matches!(self.balance, Load::Ready(Some(balance)) if !balance.covers(amount)) {
            return CoinChoice::Insufficient;
        }
        CoinChoice::Available
    }
}

pub(super) struct Share {
    link: ShareLink,
    code: Option<Arc<RenderImage>>,
    copy_feedback: Option<Task<()>>,
}

enum ShareLink {
    Video(VideoLink),
    Lesson(NonZeroU64),
}

impl ShareLink {
    fn address(&self) -> String {
        match self {
            Self::Video(link) => link.to_url().into(),
            Self::Lesson(id) => SeasonLink::Lesson(*id).address(),
        }
    }
}

const ACTION_POPOVER_GAP: Pixels = px(6.);
const FOLDER_SEARCH_THRESHOLD: usize = 6;
const FINISHED_RECOMMENDATIONS_WARMUP_SECONDS: f64 = 25.;
const RELATED_GRID_MIN_WIDTH: f32 = 560.;

#[derive(Clone, Copy)]
enum RelatedCardSite {
    PageSidebar,
    PageContent(f32),
    PlayerSidebar,
}

impl RelatedCardSite {
    fn palette(self, page: Palette) -> Palette {
        match self {
            Self::PlayerSidebar => page.player(),
            _ => page,
        }
    }

    fn action(self, page: RelatedAction) -> RelatedAction {
        match self {
            Self::PageSidebar | Self::PageContent(_) => page,
            Self::PlayerSidebar => RelatedAction::ContinueInPlayer,
        }
    }

    fn columns(self) -> usize {
        match self {
            Self::PageContent(width) if width >= RELATED_GRID_MIN_WIDTH => 2,
            _ => 1,
        }
    }
}

fn related_list() -> Div {
    div().flex().flex_col().gap_2().min_w_0()
}

fn related_loading(site: RelatedCardSite, cover: impl Fn() -> Div, cx: &Context<DetailView>) -> Div {
    related_grid(related_list(), &[0.88, 0.72, 0.8, 0.65], site.columns(), |_, width| {
        ui::player::shell::loading_row(cover(), [*width, 0.4], cx)
            .items_center()
            .p_1()
    })
}

fn related_tile(id: impl Into<ElementId>, palette: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_3()
        .min_w_0()
        .p_1()
        .rounded_md()
        .border_1()
        .border_color(rgb(palette.accent).opacity(0.))
        .cursor_pointer()
        .focusable()
        .tab_stop(true)
        .hover(move |row| row.bg(palette.hover_fill()))
}

fn related_copy(title: &str, subtitle: Option<&str>, palette: Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .gap_1()
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .font_weight(palette.title_weight())
                .line_clamp(2)
                .text_ellipsis()
                .text_size(px(14.))
                .line_height(px(22.))
                .child(title.to_owned()),
        )
        .children(subtitle.map(|subtitle| {
            ui::caption(palette)
                .text_sm()
                .font_features(ui::tabular_numbers())
                .text_color(rgb(palette.meta))
                .truncate()
                .child(subtitle.to_owned())
        }))
}

fn related_grid<T, E: IntoElement>(
    list: Div,
    cards: &[T],
    columns: usize,
    render_card: impl Fn(usize, &T) -> E,
) -> Div {
    if columns == 1 {
        return list.children(cards.iter().enumerate().map(|(index, card)| render_card(index, card)));
    }
    list.children(cards.chunks(columns).enumerate().map(|(row, cards)| {
        let cell = || div().flex_1().min_w_0();
        div()
            .flex()
            .gap_2()
            .min_w_0()
            .children(
                cards
                    .iter()
                    .enumerate()
                    .map(|(column, card)| cell().child(render_card(row * columns + column, card))),
            )
            .children((cards.len()..columns).map(|_| cell()))
    }))
}

impl Share {
    fn new(link: ShareLink) -> Self {
        Self { link, code: None, copy_feedback: None }
    }

    fn toggle_code(&mut self) {
        if self.code.take().is_some() {
            return;
        }
        self.code = QrCode::new(self.link.address()).ok().map(|code| {
            let pixels = code.render::<image::Luma<u8>>().min_dimensions(140, 140).build();
            let image = image::DynamicImage::ImageLuma8(pixels).into_rgba8();
            Arc::new(RenderImage::new(smallvec::smallvec![image::Frame::new(image)]))
        });
    }
}

pub(super) struct FolderPicker {
    selection: Load<FolderSelection>,
    query: Entity<InputState>,
    _events: Subscription,
    editor: Option<FolderEditor>,
    error: Option<String>,
}

struct FolderEditor {
    title: Entity<InputState>,
    _events: Subscription,
    public: bool,
}

struct FolderSelection {
    mid: NonZeroU64,
    folders: Vec<Folder>,
    selected: BTreeSet<NonZeroU64>,
}

impl FolderSelection {
    fn searchable(&self) -> bool {
        self.folders.len() >= FOLDER_SEARCH_THRESHOLD
    }

    fn changed_count(&self) -> usize {
        self.folders
            .iter()
            .filter(|folder| folder.contains_video != self.selected.contains(&folder.id))
            .count()
    }

    fn matching(&self, query: &str) -> impl Iterator<Item = &Folder> {
        let query = query.trim().to_lowercase();
        self.folders
            .iter()
            .filter(move |folder| query.is_empty() || folder.title.to_lowercase().contains(&query))
    }
}

pub(super) struct Notes {
    page: NonZeroU32,
    data: Load<NotePage>,
}

pub(crate) struct PanelOrigin {
    pub(super) site: ActionSite,
}

impl PanelOrigin {
    pub(super) fn new(site: ActionSite) -> Self {
        Self { site }
    }
}

#[derive(Clone, Copy)]
pub(super) struct PanelLayout {
    height: Pixels,
    bottom: Pixels,
    scroll_y: Pixels,
}

impl DetailView {
    pub(super) fn show_video_panel(
        &mut self,
        panel: Panel,
        origin: Option<PanelOrigin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(origin) = origin.or_else(|| self.tools.panel_origin.take()) else {
            return;
        };
        self.tools.close_panel();
        if matches!(panel, Panel::Details) && self.tools.tags.is_none() {
            self.load_video_tags(cx);
        }
        let has_close_button = !matches!(panel, Panel::Details | Panel::Coins(_) | Panel::Folders(_));
        self.tools.panel = Some(panel);
        self.tools.panel_origin = Some(origin);
        self.tools.error = None;
        let focus = if has_close_button {
            &self.tools.panel_close
        } else {
            &self.tools.panel_focus
        };
        window.focus(focus.get_or_init(|| cx.focus_handle()), cx);
        cx.notify();
    }

    pub(crate) fn dismiss_video_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tools.panel_open() {
            window.focus(&self.focus, cx);
            self.tools.close_panel();
            cx.notify();
        }
    }

    pub(super) fn video_panel_at(&self, site: ActionSite) -> Option<&Panel> {
        let origin = self.tools.panel_origin.as_ref()?;
        self.tools.panel.as_ref().filter(|_| origin.site == site)
    }

    pub(super) fn video_panel_has_focus(&self, window: &Window, cx: &Context<Self>) -> bool {
        self.tools.panel_open()
            && [&self.tools.panel_focus, &self.tools.panel_close]
                .into_iter()
                .filter_map(|focus| focus.get())
                .any(|focus| focus.is_focused(window) || focus.contains_focused(window, cx))
    }

    pub(crate) fn reaction_popover_open(&self, site: ActionSite) -> bool {
        matches!(self.video_panel_at(site), Some(Panel::Coins(_) | Panel::Folders(_)))
    }

    pub(crate) fn video_panel_region(
        &self,
        buttons: Div,
        metadata: Option<Div>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let site = ActionSite::Video;
        let layout = self.tools.action_layout.clone();
        let scroll = self.scroll.clone();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().flex().flex_col().gap_1().child(buttons).children(metadata))
            .children(self.video_feedback())
            .children(self.video_panel(site, cx))
            .on_children_prepainted(move |bounds, window, _| {
                let (Some(first), Some(last)) = (bounds.first(), bounds.last()) else {
                    return;
                };
                let offset = scroll.offset();
                let current = PanelLayout {
                    height: last.bottom() - first.top(),
                    bottom: last.bottom() - offset.y,
                    scroll_y: offset.y,
                };
                let Some(previous) = layout.replace(Some(current)) else {
                    return;
                };
                let height_change = current.height - previous.height;
                let original_y = if height_change < px(0.) && offset.y == -scroll.max_offset().y {
                    previous.scroll_y.min(offset.y)
                } else {
                    offset.y
                };
                let adjustment = original_y - offset.y - height_change;
                if adjustment != px(0.) && previous.bottom + original_y <= scroll.bounds().top() {
                    let scroll = scroll.clone();
                    window.on_next_frame(move |window, _| {
                        let mut offset = scroll.offset();
                        offset.y += adjustment;
                        scroll.set_offset(offset);
                        window.refresh();
                    });
                }
            })
            .id("video-actions")
    }

    fn request_panel<T: Send + Unpin + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        request: impl FnOnce(Application) -> Result<T, RequestError> + Send + 'static,
        finish: impl FnOnce(&mut Panel, Load<T>) + 'static,
    ) {
        let api = self.api.clone();
        self.tools.panel_request = Some(cx.spawn(async move |view, cx| {
            let data = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move { request(api) })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.tools.panel_request = None;
                if let Some(panel) = &mut view.tools.panel {
                    finish(panel, data.into());
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(crate) fn video_panel(&self, site: ActionSite, cx: &Context<Self>) -> Option<AnyElement> {
        let video = self.video()?;
        let panel = self.video_panel_at(site)?;
        let (title, body) = match panel {
            Panel::Details => (None, self.video_details(video, cx)),
            Panel::Report => (Some("举报视频"), self.video_report(video, cx)),
            Panel::Coins(_) | Panel::Folders(_) | Panel::Share(_) => return None,
            Panel::Notes(notes) => (Some("视频笔记"), self.video_notes(notes, cx)),
        };
        let panel = self
            .panel_box()
            .children(title.map(|title| {
                button_row()
                    .child(div().font_weight(FontWeight::BOLD).child(title))
                    .child(
                        self.video_button("close-video-panel", "关闭", false)
                            .ml_auto()
                            .track_focus(self.tools.panel_close.get_or_init(|| cx.focus_handle()))
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.dismiss_video_panel(window, cx);
                            })),
                    )
            }))
            .child(body);
        let focus = self.tools.panel_focus.get_or_init(|| cx.focus_handle());
        let duration = cx.theme().motion_tokens().duration_fast;
        Some(fade_in(
            panel
                .id("video-action-panel")
                .track_focus(focus)
                .key_context("PopoverContent")
                .on_action(cx.listener(|view, _: &Cancel, window, cx| {
                    view.dismiss_video_panel(window, cx);
                })),
            ("video-panel-entrance", self.tools.panel_revision),
            duration,
        ))
    }

    fn panel_load<T>(&self, data: &Load<T>, loading: &str, ready: impl FnOnce(&T) -> Div) -> Div {
        match data {
            Load::Loading => self.video_caption(loading),
            Load::Failed(error) => self
                .video_caption(&error.to_string())
                .text_color(rgb(self.palette.accent)),
            Load::Ready(data) => ready(data),
        }
    }

    pub(super) fn video_more_button(&self, cx: &Context<Self>) -> impl IntoElement {
        let focus = &self.action_buttons(ActionSite::Video, cx).more;
        let owner = cx.weak_entity();
        self.tool_button("video-more", "ellipsis", "更多操作", false)
            .track_focus(focus)
            .dropdown_menu_with_anchor(Anchor::BottomCenter, move |mut menu, _, cx| {
                let Some(entity) = owner.upgrade() else {
                    return menu;
                };
                let view = entity.read(cx);
                let Some(video) = view.video() else {
                    return menu;
                };
                let item = |label, icon, action: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                    let owner = owner.clone();
                    PopupMenuItem::new(label).icon(icon).on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |view, cx| action(view, window, cx));
                    })
                };
                menu = menu.accessibility_label("更多操作").max_w(px(216.));
                if let Some((season, _, label)) = view.collection_subscription_option() {
                    let owner = owner.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .icon(IconName::Bookmark)
                            .disabled(view.video_busy())
                            .on_click(move |_, window, cx| {
                                let _ = owner.update(cx, |view, cx| {
                                    view.run_video_change(
                                        Change::SeasonSubscription(season),
                                        window,
                                        cx,
                                    );
                                });
                            }),
                    );
                }
                if view.video_target().is_some() {
                    menu = menu
                        .item(
                            item("加入稍后再看", IconName::Clock, Self::add_to_watch_later)
                                .disabled(view.video_busy()),
                        )
                        .item(item("查看笔记", IconName::StickyNote, |view, window, cx| {
                            let origin = PanelOrigin::new(ActionSite::Video);
                            view.open_video_notes(NonZeroU32::MIN, Some(origin), window, cx);
                        }))
                        .item(item("举报视频", IconName::Flag, |view, window, cx| {
                            let origin = PanelOrigin::new(ActionSite::Video);
                            view.show_video_panel(Panel::Report, Some(origin), window, cx);
                        }));
                }
                if video.cover.is_some() {
                    let saving = view.tools.cover_request.is_some();
                    menu = menu.item(
                        item(
                            if saving {
                                "正在保存封面…"
                            } else {
                                "保存封面"
                            },
                            IconName::ImageDown,
                            |view, window, cx| view.save_video_cover(window, cx),
                        )
                        .disabled(saving),
                    );
                }
                menu
            })
            .on_open_change(cx.listener(|view, open: &bool, window, cx| {
                if !open && !view.video_panel_has_focus(window, cx) {
                    window.focus(&view.focus, cx);
                }
            }))
    }

    fn video_report(&self, video: &VideoDetail, cx: &Context<Self>) -> Div {
        button_row()
            .children(video.owner_id.map(|uid| {
                let name = video.owner.clone();
                self.video_button("report-video-local-block", "本地屏蔽 UP 主", false)
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let result = cx.global::<LocalHistory>().store().and_then(|store| {
                            store.block_author(uid, &name).map_err(|error| error.to_string())
                        });
                        match result {
                            Ok(()) => {
                                view.dismiss_video_panel(window, cx);
                                window.push_notification("已在本地屏蔽该 UP 主。", cx);
                            }
                            Err(error) => view.tools.error = Some(error),
                        }
                        cx.notify();
                    }))
            }))
            .children(video.target().map(|target| {
                self.video_button("report-video-web", "打开网页举报", false)
                    .on_click(move |_, _, cx| cx.open_url(&target.report_url()))
            }))
    }

    pub(crate) fn ensure_related_videos(&mut self, cx: &mut Context<Self>) {
        if self.tools.related.is_some() || self.playback_kind() != crate::PlaybackKind::Vod {
            return;
        }
        self.load_related_videos(cx);
    }

    fn load_related_videos(&mut self, cx: &mut Context<Self>) {
        let Some(bvid) = self.video().map(|video| video.bvid.clone()) else {
            return;
        };
        let api = self.api.clone();
        let identity = ui_core::feed::BrowseIdentity::recommendations(cx);
        let filters = self.related_filters.clone();
        let local = ui_core::feed::local_blocks(cx);
        self.tools.related = Some(Load::Loading);
        self.tools.related_request = Some(cx.spawn(async move |view, cx| {
            let data = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    super::related_videos(&api, &bvid, identity, &filters, &local?)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.tools.related_request.take();
                view.tools.related = Some(data.into());
                view.warm_finished_recommendations(cx);
                cx.notify();
            });
        }));
    }

    pub(crate) fn reset_related_videos(&mut self) {
        self.tools.related_request = None;
        self.tools.related = None;
        self.tools.finished_recommendations_warmed = false;
    }

    pub(crate) fn warm_finished_recommendations(&mut self, cx: &mut Context<Self>) {
        if self.tools.finished_recommendations_warmed || self.playback_kind() != crate::PlaybackKind::Vod
        {
            return;
        }
        let Playback::Active { status, progress, .. } = &self.playback else {
            return;
        };
        if status.phase != Phase::Ended && !near_playback_end(status, progress) {
            return;
        }
        if self.tools.related.is_none() && self.tools.load_secondary_content {
            self.ensure_related_videos(cx);
        }
        let Some(Load::Ready(cards)) = &self.tools.related else {
            return;
        };
        for url in cards
            .iter()
            .take(MAX_FINISHED_RECOMMENDATIONS)
            .filter_map(|card| card.cover.as_deref())
        {
            ui::warm_finished_recommendation_cover(url, cx);
        }
        self.tools.finished_recommendations_warmed = true;
    }

    pub(crate) fn related_cards(&self) -> &[VideoCard] {
        match &self.tools.related {
            Some(Load::Ready(cards)) if self.playback_kind() == crate::PlaybackKind::Vod => cards,
            _ => &[],
        }
    }

    pub(crate) const RELATED_TITLE: &'static str = "相关推荐";

    pub(crate) fn has_page_related(&self) -> bool {
        self.playback_kind().supports_related_videos()
            && (self.playback_kind() != crate::PlaybackKind::Vod || self.video().is_some())
    }

    fn related_heading() -> Div {
        div()
            .text_size(px(16.))
            .line_height(px(24.))
            .font_weight(FontWeight::MEDIUM)
            .child(Self::RELATED_TITLE)
    }

    pub(crate) fn sidebar_related(&self, window: &Window, cx: &Context<Self>) -> Option<Div> {
        let content = self.related_content(RelatedCardSite::PageSidebar, window, cx)?;
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .min_w_0()
                .child(
                    Self::related_heading().relative().children(
                        self.list_hints
                            .cap(
                                FixedAction::Sidebar(SidebarCommand::JumpTo(
                                    SidebarSection::Recommendations,
                                )),
                                cx,
                            )
                            .or_else(|| {
                                self.list_hints
                                    .cap(FixedAction::Pane(MovePlayerPane::Recommendations), cx)
                            })
                            .map(|cap| cap.absolute().right_1().top_1()),
                    ),
                )
                .child(content),
        )
    }

    pub(crate) fn narrow_related(
        &self,
        logical_width: f32,
        show_heading: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let content = self.related_content(RelatedCardSite::PageContent(logical_width), window, cx)?;
        Some(
            related_list()
                .children(show_heading.then(Self::related_heading))
                .child(content),
        )
    }

    pub fn hide_blocked_related_creator(&mut self, creator: NonZeroU64, cx: &mut Context<Self>) {
        if let Some(Load::Ready(cards)) = &mut self.tools.related {
            cards.retain(|card| card.owner_id != Some(creator));
            self.tools.finished_recommendations_warmed = false;
            self.warm_finished_recommendations(cx);
            cx.notify();
        }
    }

    pub(crate) fn player_sidebar_related(&self, window: &Window, cx: &Context<Self>) -> Div {
        let site = RelatedCardSite::PlayerSidebar;
        let body = self.related_content(site, window, cx).unwrap_or_else(|| {
            if matches!(self.detail, Load::Loading) {
                related_loading(site, || ui::related_cover(None, window), cx)
            } else {
                ui::notice(self.palette.player(), "暂无相关推荐", None)
            }
        });
        ui::scroll_area(
            &self.player_related_scroll,
            div().id("player-sidebar-related-scroll").pr_1().child(body),
        )
    }

    fn related_content(
        &self,
        site: RelatedCardSite,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        if self.mode.season().is_some() {
            return self.season_related(site, window, cx);
        }
        Some(match self.tools.related.as_ref()? {
            Load::Loading => related_loading(site, || ui::related_cover(None, window), cx),
            Load::Ready(cards) => self.related_video_cards(cards, site, window, cx),
            Load::Failed(error) => ui::request_notice(
                site.palette(self.palette),
                "相关推荐加载失败",
                error,
                ui::button("retry-page-recommendations", "重试", false)
                    .on_click(cx.listener(|view, _, _, cx| view.load_related_videos(cx))),
            ),
        })
    }

    fn season_related(&self, site: RelatedCardSite, window: &Window, cx: &Context<Self>) -> Option<Div> {
        let season = self.mode.season().filter(|season| !season.is_course())?;
        let palette = site.palette(self.palette);
        let caption = |text: &str| self.video_caption(text).text_color(rgb(palette.meta));
        let columns = site.columns();
        let cover_width = px(48.);
        let cover_height = px(64.);
        let cover_size = ui::cover_size(cover_width, cover_height, window.scale_factor());
        Some(match &season.recommendations {
            SeasonRecommendations::Pending => return None,
            SeasonRecommendations::Loading { .. } => {
                related_loading(site, || div().w(cover_width).h(cover_height).rounded_md(), cx)
            }
            SeasonRecommendations::Failed(error) => ui::request_notice(
                palette,
                "相关推荐加载失败",
                error,
                ui::button("retry-season-recommendations", "重试", false)
                    .on_click(cx.listener(|view, _, _, cx| view.load_season_recommendations(cx))),
            ),
            SeasonRecommendations::Ready(cards) if cards.is_empty() => caption("暂无相关推荐"),
            SeasonRecommendations::Ready(cards) => {
                related_grid(related_list(), cards, columns, |_, card| {
                    let id = card.season_id;
                    let rating = card.rating_score.map(|score| format!("{score:.1} 分"));
                    let stat = card.stat.map(|stat| match stat {
                        RelatedSeasonStat::Views(count) => {
                            format!("{} 播放", ui::abbreviated_count(count))
                        }
                        RelatedSeasonStat::Followers(count) => {
                            format!("{} 追看", ui::abbreviated_count(count))
                        }
                    });
                    let meta = join_metadata([rating, stat]);
                    let cover = div()
                        .relative()
                        .w(cover_width)
                        .h(cover_height)
                        .flex_none()
                        .rounded_md()
                        .overflow_hidden()
                        .child(ui::sized_cover_with_radius(card.cover.as_ref(), cover_size, px(6.)));
                    related_tile(format!("related-season-{id}"), palette)
                        .focus_visible(move |row| row.border_color(rgb(palette.accent)))
                        .child(cover)
                        .child(related_copy(&card.title, card.subtitle.as_deref(), palette).children(
                            (meta.is_some() || card.badge.is_some()).then(|| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .min_w_0()
                                    .children(
                                        card.badge
                                            .as_ref()
                                            .map(|badge| ui::badge(palette, badge.clone(), None, false)),
                                    )
                                    .children(meta.map(|text| caption(&text).min_w_0().truncate()))
                            }),
                        ))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(SeasonEvent::Open(SeasonLink::Season(id)));
                        }))
                })
            }
        })
    }

    fn related_video_cards(
        &self,
        cards: &[VideoCard],
        site: RelatedCardSite,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let palette = site.palette(self.palette);
        if cards.is_empty() {
            return match site {
                RelatedCardSite::PageSidebar | RelatedCardSite::PageContent(_) => {
                    self.video_caption("暂无相关推荐")
                }
                RelatedCardSite::PlayerSidebar => ui::notice(palette, "暂无相关推荐", None),
            };
        }
        let accent = rgb(palette.accent);
        let selected = if matches!(site, RelatedCardSite::PageSidebar) {
            self.keyboard_sidebar_row(true, window).and_then(|row| {
                let SidebarRow::Related(id) = row else {
                    return None;
                };
                cards.iter().position(|card| card.bvid == id)
            })
        } else {
            None
        };
        let columns = site.columns();
        let render_card = |index: usize, card: &VideoCard| {
            let data = card.clone();
            let target = VideoLink {
                id: VideoId::Bv(card.bvid.clone()),
                part: None,
                start: None,
            };
            let video = VideoCardMenu::new(
                target,
                &card.title,
                card.cover.as_deref(),
                VideoCreator::known(card.owner_id, &card.owner),
            );
            let element = related_tile(format!("related-{}", card.bvid), palette)
                .when(matches!(site, RelatedCardSite::PageContent(_)), |row| {
                    row.focus_visible(move |row| row.border_color(accent))
                })
                .when(selected == Some(index), |row| {
                    row.border_color(accent).bg(accent.opacity(0.12))
                })
                .child(ui::related_cover(card.cover.as_ref(), window))
                .child(related_copy(&card.title, Some(&card.owner), palette))
                .when(selected == Some(index), |row| {
                    row.relative().children(
                        self.list_hints
                            .cap(FixedAction::Sidebar(SidebarCommand::Open), cx)
                            .map(|cap| cap.absolute().left_2().top_2()),
                    )
                })
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.emit(OpenRelated {
                        card: data.clone(),
                        action: site.action(RelatedAction::Open),
                    })
                }));
            let data = card.clone();
            let video = video.on_play(cx.listener(move |_, _, _, cx| {
                cx.emit(OpenRelated {
                    card: data.clone(),
                    action: site.action(RelatedAction::Play),
                })
            }));
            video.attach(
                element.pr(ui::rem(38.)),
                cx.global::<ui_core::services::CurrentSettings>().0.scale(),
                cx,
            )
        };
        let list = related_list().when_some(selected, |list, index| {
            let pending = self.reveal_related_row.clone();
            let scroll = self.sidebar_scroll.clone();
            let row = SidebarRow::Related(cards[index].bvid.clone());
            let view = cx.weak_entity();
            list.on_children_prepainted(move |bounds, window, _| {
                if !pending.replace(false) {
                    return;
                }
                let Some(bounds) = bounds.get(index) else {
                    return;
                };
                let viewport = scroll.bounds();
                let offset = scroll.offset();
                let delta = if bounds.top() < viewport.top() {
                    viewport.top() - bounds.top()
                } else if bounds.bottom() > viewport.bottom() {
                    (viewport.bottom() - bounds.bottom()).max(viewport.top() - bounds.top())
                } else {
                    return;
                };
                let row = row.clone();
                let view = view.clone();
                let scroll = scroll.clone();
                window.on_next_frame(move |window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        if view.has_sidebar_column(cx)
                            && view.episodes_focus.is_focused(window)
                            && view.sidebar_cursor.as_ref() == Some(&row)
                            && scroll.offset() == offset
                        {
                            let mut next = offset;
                            next.y = (next.y + delta).clamp(-scroll.max_offset().y, px(0.));
                            scroll.set_offset(next);
                            cx.notify();
                        }
                    });
                });
            })
        });
        related_grid(list, cards, columns, render_card)
    }

    pub(crate) fn open_coins(
        &mut self,
        origin: PanelOrigin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.video_target().is_none() {
            return;
        }
        if self.coins_at_limit() {
            self.show_coin_limit(origin.site, cx);
            return;
        }
        if self.video_busy() {
            return;
        }
        let identity = match VideoIdentity::required(&self.api) {
            Ok(identity) => identity,
            Err(error) => {
                window.focus(&self.focus, cx);
                return self.reject_reaction(Reaction::Coin, error, window, cx);
            }
        };
        let mid = identity.mid();
        if self.relation().is_none() {
            self.refresh_coin_relation(identity, cx);
        }
        self.show_video_panel(
            Panel::Coins(CoinPicker { also_like: true, balance: Load::Loading }),
            Some(origin),
            window,
            cx,
        );
        self.request_panel(
            cx,
            move |api| Ok(api.own_space_client(mid)?.summary()?.coin_balance),
            |panel, balance| {
                if let Panel::Coins(picker) = panel {
                    picker.balance = balance;
                }
            },
        );
    }

    pub(super) fn coin_popover(
        &self,
        site: ActionSite,
        trigger: Button,
        cx: &Context<Self>,
    ) -> AnyElement {
        let picker = match self.video_panel_at(site) {
            Some(Panel::Coins(picker)) => Some(picker),
            _ => None,
        };
        let open = picker.is_some();
        if !open && self.coins_at_limit() {
            return trigger
                .on_click(cx.listener(move |view, event, window, cx| {
                    ui_kit::ui::player::input::focus_after_pointer(event, &view.focus, window, cx);
                    view.open_coins(PanelOrigin::new(site), window, cx);
                }))
                .into_any_element();
        }
        Popover::new("video-coin-popover")
            .anchor(Anchor::BottomCenter)
            .offset(px(8.
                + if site == ActionSite::Fullscreen {
                    vod::TIMELINE_HEIGHT
                } else {
                    0.
                }))
            .arrow(true)
            .open(open)
            .track_focus(self.tools.panel_focus.get_or_init(|| cx.focus_handle()))
            .trigger(trigger.aria_expanded(open))
            .on_open_change(cx.listener(move |view, open: &bool, window, cx| {
                if *open {
                    view.open_coins(PanelOrigin::new(site), window, cx);
                } else if matches!(view.video_panel_at(site), Some(Panel::Coins(_))) {
                    view.dismiss_video_panel(window, cx);
                }
            }))
            .children(picker.map(|picker| self.coin_options(picker, cx)))
            .into_any_element()
    }

    fn coin_options(&self, picker: &CoinPicker, cx: &Context<Self>) -> Stateful<Div> {
        let relation = self.relation();
        let submitted = relation.map(|relation| relation.coins);
        let liked = relation.is_some_and(|relation| relation.vote == Vote::Like);
        let accent: gpui_kit::Hsla = rgb(self.palette.accent).into();
        let options = [CoinAmount::One, CoinAmount::Two].map(|amount| {
            let count = amount.count();
            let choice = picker.choice(submitted, amount);
            let subtitle = match (&choice, amount) {
                (CoinChoice::Waiting, _) => "正在确认额度…",
                (CoinChoice::Limit { remaining: 1 }, _) => "还可补投 1 枚",
                (CoinChoice::Limit { .. }, _) => "已达投币上限",
                (CoinChoice::Insufficient, _) => "余额不足",
                (CoinChoice::Available, CoinAmount::One) => "小小心意",
                (CoinChoice::Available, CoinAmount::Two) => "大力支持 · 推荐",
            };
            let enabled =
                !self.video_busy() && matches!(choice, CoinChoice::Available | CoinChoice::Insufficient);
            SurfaceButton::new(("coin-amount", count as usize))
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .h(px(76.))
                .rounded_md()
                .border_1()
                .border_color(self.palette.panel_border())
                .bg(self.palette.surface_fill())
                .hover(move |style| {
                    style.border_color(accent).bg(accent.opacity(0.1)).text_color(accent)
                })
                .disabled(!enabled)
                .when(!enabled || choice == CoinChoice::Insufficient, |card| card.opacity(0.5))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(video_icon("coins", 18.))
                        .child(format!("{count} 枚")),
                )
                .child(div().text_xs().text_color(rgb(self.palette.muted)).child(subtitle))
                .on_click(cx.listener(move |view, _, window, cx| view.submit_coins(amount, window, cx)))
        });
        let balance_text = match &picker.balance {
            Load::Ready(Some(balance)) => format!("余额 {balance}"),
            Load::Loading => "余额查询中…".to_owned(),
            _ => "余额暂不可用".to_owned(),
        };
        div()
            .id("video-coin-options")
            .track_focus(self.tools.panel_focus.get_or_init(|| cx.focus_handle()))
            .w(px(252.))
            .flex()
            .flex_col()
            .gap_3()
            .text_sm()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("投币支持 UP 主"))
                    .child(self.video_caption(&balance_text)),
            )
            .child(div().flex().gap_2().children(options))
            .when(!liked, |panel| {
                panel.child(
                    div()
                        .border_t_1()
                        .border_color(self.palette.panel_border())
                        .pt_2()
                        .child(
                            Checkbox::new("coin-also-like")
                                .label("同时点赞视频")
                                .checked(picker.also_like)
                                .on_change(cx.listener(|view, checked: &bool, _, cx| {
                                    if let Some(Panel::Coins(picker)) = &mut view.tools.panel {
                                        picker.also_like = *checked;
                                        cx.notify();
                                    }
                                })),
                        ),
                )
            })
            .on_key_down(cx.listener(|view, event: &gpui_kit::KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() || event.is_held {
                    return;
                }
                let amount = match event.keystroke.key.as_str() {
                    "1" => CoinAmount::One,
                    "2" => CoinAmount::Two,
                    _ => return,
                };
                view.submit_coins(amount, window, cx);
                cx.stop_propagation();
            }))
    }

    fn submit_coins(&mut self, amount: CoinAmount, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(Panel::Coins(picker)), Some(relation)) = (&self.tools.panel, self.relation()) else {
            return;
        };
        if self.video_busy() {
            return;
        }
        let also_like = picker.also_like && relation.vote != Vote::Like;
        match picker.choice(Some(relation.coins), amount) {
            CoinChoice::Waiting => return,
            CoinChoice::Available => {}
            CoinChoice::Insufficient => {
                self.reject_reaction(
                    Reaction::Coin,
                    RequestError::Unavailable("硬币余额不足。".into()),
                    window,
                    cx,
                );
                return;
            }
            CoinChoice::Limit { remaining: 0 } => {
                let site = self.shortcut_panel_origin(window).site;
                self.dismiss_video_panel(window, cx);
                self.show_coin_limit(site, cx);
                return;
            }
            CoinChoice::Limit { .. } => return,
        }
        self.run_video_change(Change::Coin { amount, also_like }, window, cx);
    }

    pub(super) fn open_video_folders(
        &mut self,
        origin: PanelOrigin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.video_busy() {
            return;
        }
        let Some(target) = self.video_target() else {
            return;
        };
        let identity = match VideoIdentity::required(&self.api) {
            Ok(identity) => identity,
            Err(error) => return self.reject_reaction(Reaction::Favorite, error, window, cx),
        };
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("筛选收藏夹…"));
        let events = cx.subscribe_in(&query, window, |view, _, event, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => view.apply_video_folders(true, window, cx),
            _ => {}
        });
        self.show_video_panel(
            Panel::Folders(FolderPicker {
                selection: Load::Loading,
                query,
                _events: events,
                editor: None,
                error: None,
            }),
            Some(origin),
            window,
            cx,
        );
        self.request_panel(
            cx,
            move |api| {
                let folders = api.video_actions().video_folders(&target, &identity.account())?;
                let selected = folders
                    .iter()
                    .filter(|folder| folder.contains_video)
                    .map(|folder| folder.id)
                    .collect();
                Ok(FolderSelection { mid: identity.mid(), folders, selected })
            },
            |panel, data| {
                if let Panel::Folders(picker) = panel {
                    picker.selection = data;
                }
            },
        );
    }

    pub(super) fn folders_popover(
        &self,
        site: ActionSite,
        cx: &Context<Self>,
    ) -> Option<impl IntoElement> {
        let Some(Panel::Folders(picker)) = self.video_panel_at(site) else {
            return None;
        };
        Some(self.action_popover(self.folder_options(picker, cx), site, cx))
    }

    fn action_popover(
        &self,
        content: Stateful<Div>,
        site: ActionSite,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let owner = cx.weak_entity();
        canvas(
            move |trigger, window, cx| {
                let surface = content
                    .popover_style(cx)
                    .p_3()
                    .role(gpui_kit::Role::Dialog)
                    .tab_group()
                    .key_context("PopoverContent")
                    .on_action({
                        let owner = owner.clone();
                        move |_: &Cancel, window, cx| {
                            _ = owner.update(cx, |view, cx| {
                                view.dismiss_video_panel(window, cx);
                            });
                        }
                    })
                    .on_mouse_down_out(move |event, window, cx| {
                        if !trigger.contains(&event.position) {
                            _ = owner.update(cx, |view, cx| {
                                view.dismiss_video_panel(window, cx);
                            });
                        }
                    });
                let positioner = Positioner::side(trigger);
                let positioner = if site == ActionSite::Fullscreen {
                    positioner.placement(Placement::Top).offset(px(vod::TIMELINE_HEIGHT))
                } else {
                    positioner.placement(Placement::Bottom)
                };
                let mut popup = positioner
                    .margin(px(8.))
                    .occlude()
                    .child(div().py(ACTION_POPOVER_GAP).child(surface))
                    .into_any_element();
                popup.layout_as_root(AvailableSpace::min_size(), window, cx);
                window.defer_draw(popup, point(px(0.), px(0.)), POPUP_PRIORITY, None);
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0()
        .size_full()
    }

    fn folder_options(&self, picker: &FolderPicker, cx: &Context<Self>) -> Stateful<Div> {
        let busy = self.video_busy();
        let searchable = matches!(&picker.selection, Load::Ready(selection) if selection.searchable());
        let query = if searchable {
            picker.query.read(cx).value()
        } else {
            Default::default()
        };
        let (rows, changes, ready) = match &picker.selection {
            Load::Loading => (self.video_caption("正在加载收藏夹…"), 0, false),
            Load::Failed(error) => (self.video_caption(&error.to_string()), 0, false),
            Load::Ready(selection) => {
                (self.folder_rows(selection, &query, cx), selection.changed_count(), true)
            }
        };
        div()
            .id("video-folder-picker")
            .track_focus(self.tools.panel_focus.get_or_init(|| cx.focus_handle()))
            .w(px(180.))
            .flex()
            .flex_col()
            .gap_2()
            .children(searchable.then(|| {
                Input::new(&picker.query)
                    .small()
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false)
                    .prefix(video_icon("search", 14.))
            }))
            .child(ui::nested_vertical_scroll(
                div()
                    .id("video-folder-list")
                    .max_h(px(238.))
                    .when(searchable, |list| list.border_t_1().border_color(self.palette.panel_border()))
                    .child(rows),
            ))
            .children(
                picker
                    .error
                    .as_ref()
                    .map(|error| self.video_caption(error).text_color(rgb(self.palette.danger.ink))),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(self.palette.panel_border())
                    .map(|footer| match &picker.editor {
                        Some(editor) => footer
                            .child(Input::new(&editor.title).small().flex_1().min_w_0().disabled(busy))
                            .child(
                                self.tool_button(
                                    "new-folder-privacy",
                                    "folder",
                                    if editor.public {
                                        "公开 · 点击设为私密"
                                    } else {
                                        "私密 · 点击设为公开"
                                    },
                                    !editor.public,
                                )
                                .icon(if editor.public {
                                    IconName::LockOpen
                                } else {
                                    IconName::Lock
                                })
                                .disabled(busy)
                                .on_click(cx.listener(
                                    |view, _, _, cx| {
                                        if let Some(Panel::Folders(picker)) = &mut view.tools.panel
                                            && let Some(editor) = &mut picker.editor
                                        {
                                            editor.public = !editor.public;
                                            cx.notify();
                                        }
                                    },
                                )),
                            )
                            .child(
                                self.tool_button("create-video-folder", "check", "创建并勾选", true)
                                    .disabled(busy || editor.title.read(cx).value().trim().is_empty())
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.create_video_folder(window, cx)
                                    })),
                            ),
                        None => footer
                            .child(
                                Button::new("cancel-video-folders")
                                    .ghost()
                                    .small()
                                    .label("取消")
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.dismiss_video_panel(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("new-video-folder")
                                    .ghost()
                                    .small()
                                    .label("新建")
                                    .icon(IconName::Plus)
                                    .disabled(!ready || busy)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.edit_video_folder(window, cx)
                                    })),
                            )
                            .child(
                                Button::new("apply-video-folders")
                                    .when(changes == 0, |button| button.ghost())
                                    .when(changes > 0, |button| button.primary())
                                    .small()
                                    .label(if changes == 0 {
                                        "保存".into()
                                    } else {
                                        format!("保存 {changes}")
                                    })
                                    .child(div().text_xs().opacity(0.65).child("↵"))
                                    .disabled(changes == 0 || busy)
                                    .on_click(cx.listener(|view, _, window, cx| {
                                        view.apply_video_folders(false, window, cx)
                                    })),
                            ),
                    }),
            )
            .on_key_down(cx.listener(|view, event: &gpui_kit::KeyDownEvent, window, cx| {
                if event.is_held
                    || event.keystroke.modifiers.modified()
                    || event.keystroke.key != "enter"
                {
                    return;
                }
                if view
                    .tools
                    .panel_focus
                    .get()
                    .is_some_and(|focus| focus.is_focused(window))
                {
                    view.apply_video_folders(false, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
    }

    fn folder_rows(&self, selection: &FolderSelection, query: &str, cx: &Context<Self>) -> Div {
        let mut folders = selection.matching(query).peekable();
        if folders.peek().is_none() {
            return self
                .video_caption(if selection.folders.is_empty() {
                    "暂无收藏夹"
                } else {
                    "没有匹配的收藏夹"
                })
                .py_2();
        }
        let hover = self.palette.hover_fill();
        div().flex().flex_col().children(folders.map(|folder| {
            let id = folder.id;
            Checkbox::new(("video-folder", id.get() as usize))
                .accessibility_label(folder.title.clone())
                .checked(selection.selected.contains(&id))
                .disabled(self.video_busy() || folder.is_full() && !folder.contains_video)
                .h(px(34.))
                .px_1()
                .w_full()
                .min_w_0()
                .items_center()
                .hover(move |row| row.bg(hover))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .w_full()
                        .min_w_0()
                        .child(div().flex_1().min_w_0().truncate().child(folder.title.clone()))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .flex_none()
                                .when(!folder.public, |row| {
                                    row.text_color(rgb(self.palette.muted))
                                        .child(Icon::new(IconName::Lock).size(px(12.)))
                                })
                                .child(self.video_caption(&format!(
                                    "{} · {}",
                                    if folder.public { "公开" } else { "私密" },
                                    if folder.is_full() {
                                        "已满".into()
                                    } else {
                                        ui::reaction_count(folder.media_count)
                                    },
                                ))),
                        ),
                )
                .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                    if !view.video_busy()
                        && let Some(Panel::Folders(picker)) = &mut view.tools.panel
                        && let Load::Ready(selection) = &mut picker.selection
                    {
                        if *checked {
                            selection.selected.insert(id);
                        } else {
                            selection.selected.remove(&id);
                        }
                        cx.notify();
                    }
                }))
        }))
    }

    fn edit_video_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Panel::Folders(picker)) = &mut self.tools.panel else {
            return;
        };
        let title = cx.new(|cx| InputState::new(window, cx).placeholder("新建收藏夹名称…"));
        let events = cx.subscribe_in(&title, window, |view, _, event, window, cx| match event {
            InputEvent::Change => cx.notify(),
            InputEvent::PressEnter { .. } => view.create_video_folder(window, cx),
            _ => {}
        });
        picker.editor = Some(FolderEditor {
            title: title.clone(),
            _events: events,
            public: true,
        });
        picker.error = None;
        title.update(cx, |title, cx| title.focus(window, cx));
        cx.notify();
    }

    fn create_video_folder(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.video_busy() {
            return;
        }
        let Some(Panel::Folders(picker)) = &mut self.tools.panel else {
            return;
        };
        let (Load::Ready(selection), Some(editor)) = (&picker.selection, &picker.editor) else {
            return;
        };
        let title = editor.title.read(cx).value().trim().to_owned();
        if title.is_empty() || title.chars().count() > 20 {
            picker.error = Some("名称须为 1–20 个字符。".into());
            cx.notify();
            return;
        }
        let identity = match VideoIdentity::required(&self.api) {
            Ok(identity) if identity.mid() == selection.mid => identity,
            _ => return self.show_video_error("主账号已切换，请重新选择。", cx),
        };
        picker.error = None;
        let draft = FolderDraft {
            title,
            public: editor.public,
            intro: String::new(),
            cover: None,
        };
        let api = self.api.clone();
        let revision = self.tools.panel_revision;
        let account = AccountChanges::revision(cx, app_core::accounts::Purpose::Main);
        self.tools.folder_create_request = Some(cx.spawn_in(window, async move |view, cx| {
            let result =
                cx.background_executor()
                    .spawn(async move {
                        api.favorites().save_favorite_folder(&identity.account(), None, draft)
                    })
                    .await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.tools.folder_create_request = None;
                if account == AccountChanges::revision(cx, app_core::accounts::Purpose::Main) {
                    if view.tools.panel_revision == revision
                        && let Some(Panel::Folders(picker)) = &mut view.tools.panel
                        && let Load::Ready(selection) = &mut picker.selection
                    {
                        match result {
                            Ok(folder) => {
                                selection.selected.insert(folder.id);
                                selection.folders.insert(0, folder);
                                picker.editor = None;
                                picker.query.update(cx, |query, cx| {
                                    query.set_value("", window, cx);
                                    if selection.searchable() {
                                        query.focus(window, cx);
                                    }
                                });
                                if !selection.searchable() {
                                    window.focus(
                                        view.tools.panel_focus.get_or_init(|| cx.focus_handle()),
                                        cx,
                                    );
                                }
                            }
                            Err(error) => picker.error = Some(error.to_string()),
                        }
                    } else {
                        match result {
                            Ok(folder) => {
                                window.push_notification(format!("已新建 {}", folder.title), cx)
                            }
                            Err(error) => view.tools.error = Some(error.to_string()),
                        }
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn apply_video_folders(&mut self, from_filter: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.video_busy() {
            return;
        }
        let Some(Panel::Folders(picker)) = &mut self.tools.panel else {
            return;
        };
        let Load::Ready(selection) = &mut picker.selection else {
            return;
        };
        if picker.editor.is_some() {
            return;
        }
        if from_filter && selection.changed_count() == 0 {
            let query = picker.query.read(cx).value();
            if !query.trim().is_empty() {
                let only_match = {
                    let mut matches = selection.matching(&query);
                    match (matches.next(), matches.next()) {
                        (Some(folder), None) if !folder.is_full() => Some(folder.id),
                        _ => None,
                    }
                };
                if let Some(id) = only_match {
                    selection.selected.insert(id);
                }
            }
        }
        let mut add = Vec::new();
        let mut remove = Vec::new();
        let mut added = Vec::new();
        let mut removed = Vec::new();
        for folder in &selection.folders {
            match (folder.contains_video, selection.selected.contains(&folder.id)) {
                (false, true) if !folder.is_full() => {
                    add.push(folder.id);
                    added.push(folder.title.as_str());
                }
                (true, false) => {
                    remove.push(folder.id);
                    removed.push(folder.title.as_str());
                }
                _ => (),
            }
        }
        if add.is_empty() && remove.is_empty() {
            return;
        }
        let summary = match (added.is_empty(), removed.is_empty()) {
            (false, true) => format!("已收藏到 {}", added.join("、")),
            (true, false) => format!("已从 {} 取消收藏", removed.join("、")),
            _ => format!("已收藏到 {}，已从 {} 取消收藏", added.join("、"), removed.join("、")),
        };
        let change = Change::Folders {
            mid: selection.mid,
            add,
            remove,
            favorited: !selection.selected.is_empty(),
            summary,
        };
        self.run_video_change(change, window, cx);
    }

    pub(super) fn video_share_button(&self, video: &VideoDetail, cx: &Context<Self>) -> Div {
        let site = ActionSite::Video;
        let share = match self.video_panel_at(site) {
            Some(Panel::Share(share)) => Some(share),
            _ => None,
        };
        let trigger = self
            .tool_button("share-video", "share-ios", "分享", share.is_some())
            .track_focus(&self.action_buttons(site, cx).share)
            .aria_expanded(share.is_some())
            .on_click(cx.listener(move |view, _, window, cx| {
                if matches!(view.video_panel_at(site), Some(Panel::Share(_))) {
                    view.dismiss_video_panel(window, cx);
                } else {
                    let origin = PanelOrigin::new(site);
                    view.open_video_share(origin, window, cx);
                }
            }));
        div().relative().flex().flex_none().child(trigger).children(
            share.map(|share| self.action_popover(self.video_share(share, video, cx), site, cx)),
        )
    }

    pub(crate) fn open_video_share(
        &mut self,
        origin: PanelOrigin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let part = self
            .video()
            .and_then(|video| self.selected_part().filter(|_| video.parts().len() > 1));
        let link = if let Some(season) = self.mode.season().filter(|season| season.is_course()) {
            Some(ShareLink::Lesson(season.episode().id))
        } else {
            self.share_link(part, None).map(ShareLink::Video)
        };
        if let Some(link) = link {
            self.tools.close_panel();
            self.tools.panel = Some(Panel::Share(Share::new(link)));
            self.tools.panel_origin = Some(origin);
            window.focus(self.tools.panel_focus.get_or_init(|| cx.focus_handle()), cx);
            cx.notify();
        }
    }

    fn select_share(
        &mut self,
        part: Option<NonZeroU32>,
        position: Option<Duration>,
        cx: &mut Context<Self>,
    ) {
        if let Some(link) = self.share_link(part, position)
            && let Some(Panel::Share(share)) = &mut self.tools.panel
        {
            let show_code = share.code.is_some();
            *share = Share::new(ShareLink::Video(link));
            if show_code {
                share.toggle_code();
            }
            cx.notify();
        }
    }

    fn video_share(&self, share: &Share, video: &VideoDetail, cx: &Context<Self>) -> Stateful<Div> {
        let parts = video.parts();
        let address = share.link.address();
        let (selected, current, position, message, show_parts) = match &share.link {
            ShareLink::Video(link) => (
                link.part,
                link.start,
                link.start.or_else(|| self.share_position()).filter(|_| {
                    parts.len() <= 1 || link.part.is_some() && link.part == self.selected_part()
                }),
                self.season_share_card().or_else(|| {
                    Some(ShareCard {
                        title: video.title.clone(),
                        description: video.description.clone(),
                        cover: video.cover.clone(),
                        url: address.clone(),
                        source: ShareSource::Video(video.aid()?),
                    })
                }),
                parts.len() > 1,
            ),
            ShareLink::Lesson(_) => (None, None, None, None, false),
        };
        let copy = address.clone();
        let copy_label = if share.copy_feedback.is_some() {
            ui_kit::ui::feedback::COPIED_LABEL
        } else {
            "复制链接"
        };
        let external = address.clone();
        let row = |id, label: &str, icon| {
            Button::new(id)
                .ghost()
                .label(label.to_owned())
                .icon(icon)
                .w_full()
                .justify_start()
        };
        let options = std::iter::once((None, "整个视频".to_owned()))
            .chain(parts.iter().map(|part| {
                let title = if part.title.is_empty() {
                    format!("P{}", part.number)
                } else {
                    format!("P{} · {}", part.number, part.title)
                };
                (Some(part.number), title)
            }))
            .enumerate()
            .map(|(index, (part, title))| {
                self.video_button(("share-part", index), &title, part == selected)
                    .on_click(cx.listener(move |view, _, _, cx| view.select_share(part, None, cx)))
            });
        let content =
            div()
                .w(px(188.))
                .max_w_full()
                .flex()
                .flex_col()
                .gap_1()
                .child(row("copy-link", copy_label, IconName::Link2).on_click(cx.listener(
                    move |view, event, window, cx| {
                        let Some(Panel::Share(share)) = &mut view.tools.panel else {
                            return;
                        };
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                        share.copy_feedback = Some(cx.spawn(async move |view, cx| {
                            cx.background_executor().timer(Duration::from_millis(950)).await;
                            let _ = view.update(cx, |view, cx| {
                                if let Some(Panel::Share(share)) = &mut view.tools.panel {
                                    share.copy_feedback = None;
                                    cx.notify();
                                }
                            });
                        }));
                        if matches!(event, gpui_kit::ClickEvent::Mouse(_)) {
                            window.focus(view.tools.panel_focus.get_or_init(|| cx.focus_handle()), cx);
                        }
                        cx.notify();
                    },
                )))
                .child(row("external-video", "在浏览器打开", IconName::ExternalLink).on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.dismiss_video_panel(window, cx);
                        cx.open_url(&external);
                    }),
                ))
                .children(message.map(|card| {
                    row("share-message", "分享至站内私信", IconName::Send).on_click(cx.listener(
                        move |view, _, window, cx| {
                            view.dismiss_video_panel(window, cx);
                            window.dispatch_action(Box::new(ShareMessage(card.clone())), cx);
                        },
                    ))
                }))
                .children(position.map(|time| {
                    let hover = self.palette.hover_fill();
                    Checkbox::new("share-position")
                        .label("包含当前时间")
                        .tooltip(timestamp(time.as_secs_f64()))
                        .checked(current.is_some())
                        .h(px(34.))
                        .pl(gpui_kit::relative(0.19))
                        .w_full()
                        .items_center()
                        .rounded_sm()
                        .hover(move |row| row.bg(hover))
                        .on_change(cx.listener(move |view, checked: &bool, _, cx| {
                            view.select_share(selected, checked.then_some(time), cx);
                        }))
                }))
                .when(show_parts, |panel| {
                    panel.child(ui::nested_vertical_scroll(
                        div()
                            .id("share-parts")
                            .max_h(px(112.))
                            .flex()
                            .flex_col()
                            .gap_1()
                            .children(options),
                    ))
                })
                .child(div().border_t_1().border_color(self.palette.panel_border()))
                .child(
                    row("share-qr-code", "二维码分享", IconName::QrCode)
                        .aria_expanded(share.code.is_some())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(Panel::Share(share)) = &mut view.tools.panel {
                                share.toggle_code();
                                cx.notify();
                            }
                        })),
                )
                .children(share.code.clone().map(|code| {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_1()
                        .child(img(code).size(px(114.)).rounded_sm())
                        .child(self.video_caption("手机扫码观看"))
                }));
        div()
            .id("video-share")
            .track_focus(self.tools.panel_focus.get_or_init(|| cx.focus_handle()))
            .child(content)
    }

    fn open_video_notes(
        &mut self,
        page: NonZeroU32,
        origin: Option<PanelOrigin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(video) = self.video() else { return };
        let Some(target) = video.target() else { return };
        let owner = video.owner_id;
        self.show_video_panel(Panel::Notes(Notes { page, data: Load::Loading }), origin, window, cx);
        self.request_panel(
            cx,
            move |api| {
                let identity = VideoIdentity::selected(&api)?;
                let account = identity.as_ref().map(VideoIdentity::account);
                api.video_insights().video_notes(&target, owner, page, account.as_ref())
            },
            move |panel, data| *panel = Panel::Notes(Notes { page, data }),
        );
    }

    fn video_notes(&self, notes: &Notes, cx: &Context<Self>) -> Div {
        let hover = self.palette.hover_fill();
        let editor = self
            .video()
            .filter(|_| self.tools.actions.signed_in())
            .and_then(VideoDetail::note_editor_url);
        self.panel_load(&notes.data, "正在加载笔记…", |data| {
            let rows = data.notes.iter().enumerate().map(|(index, note)| {
                let id = note.id;
                let title = if note.summary.is_empty() {
                    "打开笔记".into()
                } else {
                    note.summary.clone()
                };
                let byline = [note.author.as_str(), note.published_at.as_str()]
                    .into_iter()
                    .filter(|text| !text.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                div()
                    .id(("video-note", index))
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .rounded_md()
                    .p_2()
                    .border_1()
                    .border_color(self.palette.panel_border())
                    .hover(move |row| row.bg(hover))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(title))
                    .children((!byline.is_empty()).then(|| self.video_caption(&byline)))
                    .on_click(move |_, window, cx| {
                        let url = ArticleSource::Read(id).url();
                        window.dispatch_action(Box::new(OpenContentLink(url)), cx);
                    })
            });
            div()
                .flex()
                .flex_col()
                .gap_2()
                .when(data.notes.is_empty(), |list| list.child(self.video_caption("暂无笔记")))
                .children(rows)
                .child(button_row().children(page_choices(notes.page, data.has_more).map(
                    |(label, page)| {
                        self.video_button(label, label, false).on_click(cx.listener(
                            move |view, _, window, cx| view.open_video_notes(page, None, window, cx),
                        ))
                    },
                )))
        })
        .children(editor.map(|url| {
            self.video_button("start-video-note", "开始记笔记", true)
                .on_click(move |_, _, cx| cx.open_url(url.as_str()))
        }))
    }
}

fn near_playback_end(status: &Status, progress: &Progress) -> bool {
    let duration = status.duration;
    if !duration.is_finite() || duration <= 0. {
        return false;
    }
    let position = match *progress {
        Progress::Following
            if status.confirmed_position.is_some()
                && matches!(
                    status.phase,
                    Phase::Playing | Phase::Paused | Phase::Buffering | Phase::Ended
                ) =>
        {
            status.position
        }
        Progress::Dragging(position) | Progress::Seeking { position, .. } => position,
        Progress::Following => return false,
    };
    position.is_finite()
        && (0. ..=duration).contains(&position)
        && duration - position <= FINISHED_RECOMMENDATIONS_WARMUP_SECONDS
}

fn page_choices(page: NonZeroU32, has_more: bool) -> impl Iterator<Item = (&'static str, NonZeroU32)> {
    [
        ("上一页", NonZeroU32::new(page.get() - 1)),
        ("下一页", has_more.then(|| page.checked_add(1)).flatten()),
    ]
    .into_iter()
    .filter_map(|(label, page)| Some((label, page?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_content_columns_reflow_at_the_logical_width_threshold() {
        assert_eq!(RelatedCardSite::PageContent(559.99).columns(), 1);
        assert_eq!(RelatedCardSite::PageContent(560.).columns(), 2);
        assert_eq!(RelatedCardSite::PageContent(700.).columns(), 2);
        assert_eq!(RelatedCardSite::PageSidebar.columns(), 1);
        assert_eq!(RelatedCardSite::PlayerSidebar.columns(), 1);
    }

    #[test]
    fn recommendation_warmup_requires_known_remaining_time() {
        let mut status = Status {
            phase: Phase::Playing,
            position: 75.,
            duration: 100.,
            ..Status::default()
        };
        assert!(!near_playback_end(&status, &Progress::Following));
        status.confirmed_position = Some(Duration::from_secs(75));
        assert!(near_playback_end(&status, &Progress::Following));
        status.position = 74.99;
        assert!(!near_playback_end(&status, &Progress::Following));
        assert!(near_playback_end(&status, &Progress::Dragging(95.)));
        assert!(near_playback_end(&status, &Progress::Seeking { position: 100., revision: 1 },));
        assert!(!near_playback_end(&status, &Progress::Dragging(101.)));
        assert!(!near_playback_end(&status, &Progress::Dragging(f64::NAN)));
        status.duration = f64::INFINITY;
        assert!(!near_playback_end(&status, &Progress::Dragging(95.)));
    }

    #[test]
    fn coin_cards_distinguish_quota_from_fractional_balance() {
        let picker = CoinPicker {
            also_like: true,
            balance: Load::Ready(CoinBalance::new(1.9)),
        };
        assert_eq!(picker.choice(None, CoinAmount::One), CoinChoice::Waiting);
        assert_eq!(picker.choice(Some(0), CoinAmount::One), CoinChoice::Available);
        assert_eq!(picker.choice(Some(0), CoinAmount::Two), CoinChoice::Insufficient);
        assert_eq!(picker.choice(Some(1), CoinAmount::Two), CoinChoice::Limit { remaining: 1 });
        assert_eq!(picker.choice(Some(2), CoinAmount::One), CoinChoice::Limit { remaining: 0 });
    }

    #[test]
    fn an_unavailable_balance_does_not_override_the_video_quota() {
        let picker = CoinPicker { also_like: false, balance: Load::Ready(None) };
        assert_eq!(picker.choice(Some(0), CoinAmount::Two), CoinChoice::Available);
        assert_eq!(picker.choice(Some(1), CoinAmount::Two), CoinChoice::Limit { remaining: 1 });
    }
}
