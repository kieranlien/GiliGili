use ui_core::network::{Priority, ReadExecutor};
use std::num::{NonZeroU32, NonZeroU64};

use app_core::{
    Application, RequestError,
    live_browse::{LiveRoomCard, LiveRoomPage},
    streams::LiveRoomInfo,
};
use gpui_kit::{
    Context, Div, FontWeight,
    component::button::{Button, ButtonVariants},
    div,
    prelude::*,
    px, rgb,
};
use http::HeaderValue;

use ui_core::accounts::VideoIdentity;
use ui_core::feed::{BrowseIdentity, Reader};
use ui_core::playback::PlaybackSurface;

use ui_core::actions::OpenContentLink;
use ui_kit::ui::{self, Palette, player};

use super::LiveView;

const MAX_COLUMNS: usize = 4;
const WIDE_ROW: f32 = 700.;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Tab {
    #[default]
    Nearby,
    Following,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Area { parent: NonZeroU64, child: NonZeroU64 },
    Hot,
    Following,
}

impl Source {
    fn new(tab: Tab, info: &LiveRoomInfo) -> Self {
        match tab {
            Tab::Nearby => info
                .area
                .map_or(Self::Hot, |area| Self::Area { parent: area.parent_id, child: area.id }),
            Tab::Following => Self::Following,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Area { .. } => "同分区热门",
            Self::Hot => "热门直播",
            Self::Following => "关注在播",
        }
    }

    fn empty_label(self) -> &'static str {
        match self {
            Self::Area { .. } => "当前分区暂无其他直播",
            Self::Hot => "暂无其他热门直播",
            Self::Following => "关注的主播暂无其他直播",
        }
    }

    fn query(self, api: &Application, identity: BrowseIdentity) -> Result<Query, RequestError> {
        match self {
            Self::Area { parent, child } => {
                let to_id = |id: NonZeroU64| {
                    NonZeroU32::try_from(id)
                        .map_err(|_| RequestError::InvalidResponse("直播分区编号超出范围。".into()))
                };
                Ok(Query::Area {
                    parent: to_id(parent)?,
                    child: to_id(child)?,
                    cookie: identity.cookie(api)?,
                })
            }
            Self::Hot => Ok(Query::Hot(identity.reader(api)?)),
            Self::Following => {
                Ok(Query::Following(VideoIdentity::required(api)?.account().cookie.clone()))
            }
        }
    }
}

#[derive(Clone)]
enum Query {
    Area {
        parent: NonZeroU32,
        child: NonZeroU32,
        cookie: Option<HeaderValue>,
    },
    Hot(Reader),
    Following(HeaderValue),
}

impl Query {
    fn page(&self, api: &Application, page: NonZeroU32) -> Result<LiveRoomPage, RequestError> {
        let directory = api.live_directory();
        match self {
            Self::Area { parent, child, cookie } => {
                directory.live_area_rooms(*parent, Some(*child), page, cookie.as_ref())
            }
            Self::Hot(reader) => {
                directory.live_hot(page, reader.session.as_ref(), reader.buvid.as_ref())
            }
            Self::Following(cookie) => directory.live_following(page, cookie),
        }
    }
}

#[derive(Default)]
pub(super) struct RelatedRooms {
    tab: Tab,
    request: Option<RelatedRequest>,
}

struct RelatedRequest {
    room: NonZeroU64,
    source: Source,
    state: RelatedState,
}

enum RelatedState {
    Loading { _task: gpui_kit::Task<()> },
    Ready(Vec<LiveRoomCard>),
    Failed(RequestError),
}

impl LiveView {
    pub(super) fn refresh_nearby_rooms(&mut self, cx: &mut Context<Self>) {
        if self.related.tab == Tab::Nearby {
            self.related.request = None;
            self.load_related_rooms(false, cx);
        }
    }

    pub(super) fn refresh_followed_rooms(&mut self, cx: &mut Context<Self>) {
        if self.related.tab == Tab::Following {
            self.load_related_rooms(true, cx);
        }
    }

    pub(super) fn load_related_rooms(&mut self, retry: bool, cx: &mut Context<Self>) {
        if self.surface != PlaybackSurface::Page {
            return;
        }
        let Some(info) = &self.info else {
            return;
        };
        let room = self.canonical_room();
        let source = Source::new(self.related.tab, info);
        if !retry
            && self
                .related
                .request
                .as_ref()
                .is_some_and(|request| request.room == room && request.source == source)
        {
            return;
        }

        let api = ui_core::services::application(cx);
        let identity = BrowseIdentity::recommendations(cx);
        self.related.request = Some(RelatedRequest {
            room,
            source,
            state: RelatedState::Loading {
                _task: cx.spawn(async move |view, cx| {
                    let executor = cx.background_executor();
                    let query = executor
                        .spawn_read(Priority::Background, {
                            let api = api.clone();
                            async move { source.query(&api, identity) }
                        })
                        .await;
                    let result = match query {
                        Ok(query) => {
                            let mut cards = Vec::with_capacity(MAX_COLUMNS);
                            let mut page = NonZeroU32::MIN;
                            loop {
                                let response = executor
                                    .spawn_read(Priority::Background, {
                                        let api = api.clone();
                                        let query = query.clone();
                                        async move { query.page(&api, page) }
                                    })
                                    .await;
                                let response = match response {
                                    Ok(response) => response,
                                    Err(error) => {
                                        break if cards.is_empty() || error.needs_sign_in() {
                                            Err(error)
                                        } else {
                                            log_failure(room, source, &error);
                                            Ok(cards)
                                        };
                                    }
                                };
                                append_cards(&mut cards, response.rooms, room);
                                let Some(next) = page
                                    .checked_add(1)
                                    .filter(|_| response.has_next && cards.len() < MAX_COLUMNS)
                                else {
                                    break Ok(cards);
                                };
                                page = next;
                            }
                        }
                        Err(error) => Err(error),
                    };
                    let _ = view.update(cx, |view, cx| {
                        let Some(request) = view
                            .related
                            .request
                            .as_mut()
                            .filter(|request| request.room == room && request.source == source)
                        else {
                            return;
                        };
                        request.state = match result {
                            Ok(cards) => RelatedState::Ready(cards),
                            Err(error) => {
                                if !error.needs_sign_in() {
                                    log_failure(room, source, &error);
                                }
                                RelatedState::Failed(error)
                            }
                        };
                        cx.notify();
                    });
                }),
            },
        });
        cx.notify();
    }

    pub(super) fn related_room_row(&self, width: f32, scale: f32, cx: &Context<Self>) -> Option<Div> {
        let request = self.related.request.as_ref()?;
        let info = self.info.as_ref()?;
        let palette = self.palette;
        let tabs = [Tab::Nearby, Tab::Following].map(|tab| {
            let label = Source::new(tab, info).label();
            ui::chip(("live-related-tab", tab as usize), label, self.related.tab == tab, palette)
                .rounded(px(6.))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.related.tab = tab;
                    view.load_related_rooms(false, cx);
                }))
        });
        let caption = |label| {
            div()
                .text_sm()
                .text_color(rgb(palette.muted))
                .px_1()
                .py_1()
                .child(label)
        };
        let content = match &request.state {
            RelatedState::Loading { .. } => caption("正在加载直播…"),
            RelatedState::Ready(cards) if cards.is_empty() => caption(request.source.empty_label()),
            RelatedState::Failed(error) if error.needs_sign_in() => {
                caption("登录主账号后可查看关注在播")
            }
            RelatedState::Failed(error) => div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    caption("直播推荐加载失败")
                        .when(!error.can_retry(), |caption| caption.child(format!(" · {error}"))),
                )
                .children(error.can_retry().then(|| {
                    ui::chip("live-related-retry", "重试", false, palette)
                        .on_click(cx.listener(|view, _, _, cx| view.load_related_rooms(true, cx)))
                })),
            RelatedState::Ready(cards) => {
                let columns = if width / scale >= WIDE_ROW { MAX_COLUMNS } else { 3 };
                let gap = 8. * scale;
                let card_width = (width - gap * (columns - 1) as f32) / columns as f32;
                div().flex().gap(px(gap)).children(
                    cards
                        .iter()
                        .take(columns)
                        .map(|card| related_card(card, card_width, palette)),
                )
            }
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap_2()
                .border_t_1()
                .border_color(palette.panel_border())
                .pt_2()
                .child(div().flex().items_center().gap_1().children(tabs))
                .child(content),
        )
    }
}

fn append_cards(cards: &mut Vec<LiveRoomCard>, page: Vec<LiveRoomCard>, room: NonZeroU64) {
    for card in page {
        if cards.len() == MAX_COLUMNS {
            break;
        }
        if card.live && card.room != room && cards.iter().all(|current| current.room != card.room) {
            cards.push(card);
        }
    }
}

fn log_failure(room: NonZeroU64, source: Source, error: &RequestError) {
    let reason = error.diagnostic();
    eprintln!("直播间 {room} 加载「{}」失败：{reason}", source.label());
}

fn related_card(card: &LiveRoomCard, width: f32, palette: Palette) -> gpui_kit::AnyElement {
    let room = card.room;
    let card = Button::new(format!("live-related-{}", card.room))
        .ghost()
        .w(px(width))
        .min_w_0()
        .h_auto()
        .p_0()
        .rounded(px(6.))
        .border_1()
        .border_color(palette.panel_border())
        .accessibility_label(card.title.clone())
        .on_click(move |_, window, cx| {
            match url::Url::parse(&format!("https://live.bilibili.com/{room}")) {
                Ok(address) => window.dispatch_action(Box::new(OpenContentLink(address)), cx),
                Err(error) => eprintln!("无法生成直播间 {room} 的地址：{error}"),
            }
        })
        .child(
            div()
                .w_full()
                .min_w_0()
                .overflow_hidden()
                .rounded(px(5.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .relative()
                        .w_full()
                        .aspect_ratio(player::ASPECT_RATIO)
                        .child(ui::video_cover(card.cover.as_ref().or(card.first_frame.as_ref())))
                        .children(card.online.map(|count| {
                            div().absolute().right_1().bottom_1().child(ui::badge(
                                Palette::DARK,
                                format!("{} 人气", ui::abbreviated_count(count)),
                                None,
                                false,
                            ))
                        })),
                )
                .child(
                    div()
                        .px_2()
                        .py_1()
                        .flex()
                        .flex_col()
                        .items_start()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_sm()
                                .font_weight(palette.title_weight())
                                .child(card.title.clone()),
                        )
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_xs()
                                .pr(ui::rem(20.))
                                .text_color(rgb(palette.panel_muted()))
                                .when(palette.has_wallpaper(), |text| {
                                    text.font_weight(FontWeight::MEDIUM)
                                })
                                .child(card.streamer.clone().unwrap_or_else(|| "主播未署名".into())),
                        ),
                ),
        );
    ui_kit::gallery::CardMenu::live(room).attach(
        div()
            .id(("live-related-card", room.get()))
            .w(px(width))
            .flex_none()
            .child(card),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_switch_excludes_current_offline_and_duplicate_rooms_across_pages() {
        let room = |id, live| LiveRoomCard {
            room: NonZeroU64::new(id).unwrap(),
            title: id.to_string(),
            streamer: None,
            area: None,
            cover: None,
            first_frame: None,
            live,
            online: None,
        };
        let mut cards = Vec::new();
        let current = NonZeroU64::MIN;
        append_cards(&mut cards, vec![room(1, true), room(2, false), room(3, true)], current);
        append_cards(&mut cards, (3..=7).map(|id| room(id, true)).collect(), current);
        assert_eq!(cards.iter().map(|card| card.room.get()).collect::<Vec<_>>(), vec![3, 4, 5, 6]);
    }
}
