use ui_core::network::{Priority, ReadExecutor};
use std::{
    cell::RefCell,
    collections::HashSet,
    num::{NonZeroU32, NonZeroU64},
    rc::Rc,
};

use app_core::{
    Application, RequestError,
    accounts::Purpose,
    links::LinkTarget,
    live_browse::{LiveArea, LiveRoomCard, LiveRoomPage},
    snapshots::LIVE_AREAS,
};
use gpui_kit::{
    App, ClickEvent, Context, Div, FontWeight, Task, Window,
    component::{
        WindowExt,
        button::{Button, ButtonVariants},
        input::Input,
    },
    div,
    prelude::*,
    px, rgb,
};

use ui_core::accounts::VideoIdentity;
use ui_core::feed::{BrowseIdentity, Reader};
use ui_core::content_links::room_from_url;
use ui_core::{actions::OpenSettings, navigation::SettingsSection as Section};

use ui_core::snapshot::{AppendPage, LoadMode, Read, SnapshotRead};
use ui_core::accounts::AccountChanges;
use crate::{
    MainView, PageContent, PageState,
    browse_nav::{BrowseSubpage, LiveTab},
    content::{
        BrowseCardLayout, CardGrid, GridSelection, PaginationTrigger, adjacent_category,
        selection_outline,
    },
    navigation::chrome::ToolbarTab,
    shortcuts::GridCommand,
    ui::{
        self, DialogSize, Palette,
        reveal::{CoverReveal, CoverStyle},
        browse::{BrowseSections, StripPlacement, sub_tab, sub_tab_bar, sub_tab_row},
    },
};

mod preview;
mod subareas;

pub(crate) use preview::LivePreview;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    Hot,
    Following,
    Area(AreaSelection),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct AreaSelection {
    parent: NonZeroU32,
    child: Option<NonZeroU32>,
}

impl Scope {
    fn load(
        self,
        api: &Application,
        page: NonZeroU32,
        identity: BrowseIdentity,
    ) -> Result<Option<LiveRoomPage>, RequestError> {
        match self {
            Self::Hot => {
                let reader = identity.reader(api)?;
                api.live_directory()
                    .live_hot(page, reader.session.as_ref(), reader.buvid.as_ref())
                    .map(Some)
            }
            Self::Following => {
                let Some(identity) = VideoIdentity::selected(api)? else {
                    return Ok(None);
                };
                api.live_directory()
                    .live_following(page, identity.account().cookie)
                    .map(Some)
            }
            Self::Area(AreaSelection { parent, child }) => api
                .live_directory()
                .live_area_rooms(parent, child, page, identity.cookie(api)?.as_ref())
                .map(Some),
        }
    }
}

#[derive(Default)]
pub(crate) struct LiveBrowse {
    tab: LiveTab,
    area: Option<AreaSelection>,
    areas: SnapshotRead<Vec<LiveArea>>,
    list: RoomList,
    main_account_revision: u64,
    recommendations: BrowseIdentity,
}

#[derive(Clone, Copy)]
struct LiveCardStyle {
    show_status: bool,
    layout: BrowseCardLayout,
    scale: f32,
    palette: Palette,
}

#[derive(Default)]
struct RoomList {
    covers: RefCell<CoverReveal>,
    keyboard: RefCell<GridSelection<NonZeroU64>>,
    rooms: Vec<LiveRoomCard>,
    load: AppendPage,
    refresh: Option<Task<()>>,
}

impl RoomList {
    fn accept_rooms(&mut self, rooms: Vec<LiveRoomCard>, mode: LoadMode) {
        let previous = (mode == LoadMode::Refresh).then(|| std::mem::take(&mut self.rooms));
        let mut seen = self.rooms.iter().map(|room| room.room).collect::<HashSet<_>>();
        self.rooms
            .extend(rooms.into_iter().filter(|room| seen.insert(room.room)));
        if let Some(previous) = previous {
            self.covers.get_mut().retain_shown(self.rooms.iter().map(|room| {
                previous
                    .iter()
                    .position(|prior| prior.room == room.room && room_cover(prior) == room_cover(room))
            }));
        } else {
            self.covers.get_mut().resize(self.rooms.len());
        }
    }
}

fn room_cover(room: &LiveRoomCard) -> Option<&String> {
    room.cover.as_ref().or(room.first_frame.as_ref())
}

#[derive(Debug, PartialEq, Eq)]
enum InitialLoad {
    Areas,
    Rooms,
}

impl LiveBrowse {
    pub(crate) fn new(cx: &gpui_kit::App) -> Self {
        Self {
            main_account_revision: AccountChanges::revision(cx, Purpose::Main),
            recommendations: BrowseIdentity::recommendations(cx),
            ..Self::default()
        }
    }

    pub(crate) fn tab(&self) -> LiveTab {
        self.tab
    }

    pub(crate) fn select_tab(&mut self, tab: LiveTab) -> bool {
        if self.tab == tab {
            return false;
        }
        self.tab = tab;
        self.list = RoomList::default();
        true
    }

    fn scope(&self) -> Option<Scope> {
        match self.tab {
            LiveTab::Hot => Some(Scope::Hot),
            LiveTab::Following => Some(Scope::Following),
            LiveTab::Area => self.area.map(Scope::Area),
        }
    }

    fn sync_area_selection(&mut self) {
        let Some(areas) = self.areas.ready() else {
            return;
        };
        let selection = self
            .area
            .and_then(|selection| {
                let parent = areas.iter().find(|area| area.id == selection.parent)?;
                Some(AreaSelection {
                    parent: parent.id,
                    child: selection
                        .child
                        .filter(|id| parent.children.iter().any(|area| area.id == *id)),
                })
            })
            .or_else(|| areas.first().map(|area| AreaSelection { parent: area.id, child: None }));
        if self.area != selection {
            self.area = selection;
            if self.tab == LiveTab::Area {
                self.list = RoomList::default();
            }
        }
    }

    fn initial_load(&self) -> Option<InitialLoad> {
        if self.tab == LiveTab::Area {
            Some(InitialLoad::Areas)
        } else if self.scope().is_some()
            && matches!(self.list.load, AppendPage::Available(NonZeroU32::MIN))
        {
            Some(InitialLoad::Rooms)
        } else {
            None
        }
    }
}

impl PageState {
    fn live(&self) -> &RefCell<LiveBrowse> {
        match &self.content {
            PageContent::Live(state) => state,
            _ => unreachable!(),
        }
    }
}

impl MainView {
    fn live_page(&self) -> Option<&Rc<PageState>> {
        self.current_page()
            .filter(|page| matches!(page.content, PageContent::Live(_)))
    }

    fn live_click(
        page: &Rc<PageState>,
        cx: &Context<Self>,
        action: impl Fn(&mut Self, &Rc<PageState>, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let visit = Rc::downgrade(page);
        cx.listener(move |view, _, window, cx| {
            if let Some(page) = view.active_page(&visit) {
                action(view, &page, window, cx);
            }
        })
    }

    pub(crate) fn enter_live_browse(&mut self, tab: LiveTab, cx: &mut Context<Self>) {
        let Some(page) = self.live_page() else {
            return;
        };
        if page.live().borrow_mut().select_tab(tab) {
            page.reset_scroll();
        }
        let load = page.live().borrow().initial_load();
        match load {
            Some(InitialLoad::Areas) => {
                Self::load_live_areas(page, LoadMode::Open, cx);
                Self::ensure_area_rooms(page, cx);
            }
            Some(InitialLoad::Rooms) => Self::load_live_rooms(page, cx),
            None => {}
        }
    }

    pub(crate) fn refresh_live_browse_account(&mut self, cx: &mut Context<Self>) {
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let recommendations = BrowseIdentity::recommendations(cx);
        for (_, page) in self.history.pages() {
            if let PageContent::Live(state) = &page.content {
                let mut state = state.borrow_mut();
                let previous = std::mem::replace(&mut state.main_account_revision, revision);
                let changed =
                    std::mem::replace(&mut state.recommendations, recommendations) != recommendations;
                if changed {
                    state.areas = SnapshotRead::default();
                    state.area = None;
                }
                if (revision != previous && state.tab == LiveTab::Following)
                    || (changed && state.tab != LiveTab::Following)
                {
                    state.list = RoomList::default();
                    page.reset_scroll();
                }
            }
        }
        if let Some(page) = self.live_page() {
            let tab = page.live().borrow().tab;
            self.enter_live_browse(tab, cx);
        }
    }

    fn select_live_area(
        &mut self,
        page: &Rc<PageState>,
        area: AreaSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut state = page.live().borrow_mut();
        if state.tab != LiveTab::Area || state.area == Some(area) {
            return;
        }
        state.area = Some(area);
        state.list = RoomList::default();
        drop(state);
        self.stop_live_preview(Some(window), cx);
        page.reset_scroll();
        Self::load_live_rooms(page, cx);
        cx.notify();
    }

    fn ensure_area_rooms(page: &Rc<PageState>, cx: &mut Context<Self>) {
        let state = page.live().borrow();
        let load = state.tab == LiveTab::Area
            && matches!(state.list.load, AppendPage::Available(NonZeroU32::MIN));
        drop(state);
        if load {
            Self::load_live_rooms(page, cx);
        }
    }

    fn load_live_areas(page: &Rc<PageState>, mode: LoadMode, cx: &mut Context<Self>) {
        let api = crate::application(cx);
        let mut state = page.live().borrow_mut();
        let reader = BrowseIdentity::recommendations(cx).reader(&api);
        let snapshot = LIVE_AREAS.for_reader(reader.as_ref().ok().and_then(Reader::uid));
        let (hydrated, fetch) = state.areas.begin(
            mode,
            || {
                reader.as_ref().map_or(app_core::snapshots::SnapshotLookup::Miss, |_| {
                    snapshot.read(api.snapshots())
                })
            },
            |areas| areas,
        );
        if hydrated {
            state.sync_area_selection();
            cx.notify();
        }
        if !fetch {
            return;
        }

        let visit = Rc::downgrade(page);
        let revision = api.snapshots().revision();
        let task = cx.spawn(async move |view, cx| {
            let request = api.clone();
            let result = cx
                .background_executor()
                .spawn_read(Priority::page(hydrated), async move {
                    request.live_directory().live_areas(reader?.cookie().as_ref())
                })
                .await;
            let Some(page) = visit.upgrade() else { return };
            let _ = view.update(cx, |_, cx| {
                if let Ok(areas) = &result {
                    snapshot.write_at(api.snapshots(), revision, areas);
                }
                let mut state = page.live().borrow_mut();
                if state.areas.finish(result) {
                    state.sync_area_selection();
                    drop(state);
                    Self::ensure_area_rooms(&page, cx);
                    cx.notify();
                }
            });
        });
        if state.areas.track(task) {
            cx.notify();
        }
    }

    fn load_live_rooms(page: &Rc<PageState>, cx: &mut Context<Self>) {
        Self::request_live_rooms(page, LoadMode::Open, cx);
    }

    fn request_live_rooms(page: &Rc<PageState>, mode: LoadMode, cx: &mut Context<Self>) {
        let visit = Rc::downgrade(page);
        let mut state = page.live().borrow_mut();
        let Some(scope) = state.scope() else {
            return;
        };
        let head = mode == LoadMode::Refresh;
        let page_number = if head {
            NonZeroU32::MIN
        } else if let Some(page) =
            state.list.load.page_to_load().filter(|_| state.list.refresh.is_none())
        {
            page
        } else {
            return;
        };
        let retain = head && !state.list.rooms.is_empty();
        let identity = BrowseIdentity::recommendations(cx);
        let api = crate::application(cx);
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::page(page_number != NonZeroU32::MIN), async move {
                    scope.load(&api, page_number, identity)
                })
                .await;
            let Some(visit) = visit.upgrade() else { return };
            let _ = view.update(cx, |_, cx| {
                let list = &mut visit.live().borrow_mut().list;
                if retain {
                    list.refresh = None;
                    if result.is_err() {
                        return;
                    }
                }
                list.load = match result {
                    Ok(Some(result)) => {
                        list.accept_rooms(result.rooms, mode);
                        AppendPage::after(page_number, result.has_next)
                    }
                    Ok(None) => AppendPage::LoginRequired,
                    Err(error) => AppendPage::Failed { page: page_number, error },
                };
                cx.notify();
            });
        });
        if retain {
            state.list.refresh = Some(task);
        } else {
            state.list.load = AppendPage::Loading { _task: task };
            cx.notify();
        }
    }

    pub(crate) fn live_toolbar_tabs(&self, cx: &Context<Self>) -> Vec<ToolbarTab> {
        let Some(page) = self.live_page() else {
            return Vec::new();
        };
        let active = page.live().borrow().tab;
        [
            (LiveTab::Area, "全部分区"),
            (LiveTab::Hot, "热门"),
            (LiveTab::Following, "关注"),
        ]
        .into_iter()
        .map(|(tab, label)| {
            ToolbarTab::new(
                label,
                tab == active,
                Self::select_browse_tab(page, BrowseSubpage::Live(tab), cx),
            )
        })
        .collect()
    }

    pub(crate) fn refresh_live_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_live_preview(Some(window), cx);
        let Some(page) = self.live_page() else {
            return;
        };
        if page.live().borrow().tab == LiveTab::Area {
            Self::load_live_areas(page, LoadMode::Refresh, cx);
        }
        Self::request_live_rooms(page, LoadMode::Refresh, cx);
    }

    pub(crate) fn live_grid_available(&self, command: GridCommand) -> bool {
        let Some(page) = self.live_page() else {
            return false;
        };
        let state = page.live().borrow();
        match command {
            GridCommand::Top => true,
            GridCommand::PreviousCategory | GridCommand::NextCategory => {
                state.tab == LiveTab::Area && state.area.is_some()
            }
            _ => state.list.keyboard.borrow().has_items(),
        }
    }

    pub(crate) fn navigate_live_grid(
        &mut self,
        command: GridCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(page) = self.live_page().cloned() else {
            return false;
        };
        match command {
            GridCommand::Top => {
                self.stop_live_preview(Some(window), cx);
                page.live().borrow().list.keyboard.borrow_mut().clear();
                page.reset_scroll();
            }
            GridCommand::PreviousCategory | GridCommand::NextCategory => {
                let state = page.live().borrow();
                let (LiveTab::Area, Some(selection), Read::Ready(areas)) =
                    (state.tab, state.area, &state.areas.read)
                else {
                    return false;
                };
                let parents: Vec<_> = areas.iter().map(|area| area.id).collect();
                let parent =
                    adjacent_category(&parents, selection.parent, command == GridCommand::NextCategory);
                drop(state);
                if let Some(parent) = parent {
                    self.select_live_area(&page, AreaSelection { parent, child: None }, window, cx);
                }
            }
            _ => {
                let state = page.live().borrow();
                let mut keyboard = state.list.keyboard.borrow_mut();
                keyboard.sync_focus(window);
                let room = keyboard.navigate(command);
                let Some(room) =
                    room.filter(|room| state.list.rooms.iter().any(|card| card.room == *room))
                else {
                    return false;
                };
                drop(keyboard);
                drop(state);
                match command {
                    GridCommand::Open => self.open_live(room, window, cx),
                    GridCommand::OpenInNewWindow => {
                        if let Some(link) =
                            LinkTarget::parse(&format!("https://live.bilibili.com/{room}"))
                        {
                            self.stop_live_preview(Some(window), cx);
                            self.open_link_in_new_window(link, window, cx);
                        }
                    }
                    _ => self.grid_focus.focus(window, cx),
                }
            }
        }
        cx.notify();
        true
    }

    pub(crate) fn live_browse_contents(
        &self,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let Some(page) = self.live_page() else {
            return div();
        };
        let state = page.live().borrow();
        let show_rooms = state.scope().is_some();
        let area_tab = state.tab == LiveTab::Area;
        drop(state);
        let sections = if area_tab {
            BrowseSections::tabbed(Self::live_area_controls(page, palette, cx), palette)
        } else {
            BrowseSections::new()
        };
        sections.render().when(show_rooms, |body| {
            body.child(self.live_room_cards(page, grid, palette, window, cx))
        })
    }

    pub(crate) fn open_live_room_dialog(&self, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.weak_entity();
        let input = self.live_input.clone();
        window.open_dialog(cx, move |dialog, window, cx| {
            let invalid = view.upgrade().is_some_and(|view| view.read(cx).live_input_invalid);
            let palette = Palette::current(window, cx);
            let view = view.clone();
            ui::dialog(dialog, window, DialogSize::Small)
                .title("打开直播间")
                .close_button(false)
                .on_ok(|_, _, _| false)
                .child(Input::new(&input).accessibility_id("live-room-number"))
                .children(invalid.then(|| {
                    div()
                        .text_sm()
                        .text_color(rgb(palette.accent))
                        .child("请输入有效的直播间号或直播链接")
                }))
                .footer(div().flex().justify_end().child(
                    ui::button("open-live-room", "打开", true).on_click(move |_, window, cx| {
                        let _ = view.update(cx, |view, cx| view.submit_live_room(window, cx));
                    }),
                ))
        });
    }

    pub(crate) fn submit_live_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.live_input.read(cx).value();
        let text = text.trim();
        let room = text.parse().ok().or_else(|| match LinkTarget::parse(text)? {
            LinkTarget::Page(url) => room_from_url(&url),
            _ => None,
        });
        self.live_input_invalid = room.is_none();
        if let Some(room) = room {
            window.close_dialog(cx);
            self.open_live(room, window, cx);
        } else {
            cx.notify();
        }
    }

    fn live_area_controls(page: &Rc<PageState>, palette: Palette, cx: &Context<Self>) -> Div {
        let state = page.live().borrow();
        let retry = || {
            ui::button("live-areas-retry", "重新加载分区", false).on_click(Self::live_click(
                page,
                cx,
                |_, page, _, cx| Self::load_live_areas(page, LoadMode::Refresh, cx),
            ))
        };
        let areas = match &state.areas.read {
            Read::Idle | Read::Loading { .. } => {
                return ui::notice(palette, "正在加载分区…", None);
            }
            Read::Failed(error) => {
                return ui::notice(palette, "分区加载失败", Some(&error.to_string())).child(retry());
            }
            Read::Ready(areas) if areas.is_empty() => {
                return ui::notice(palette, "暂无直播分区", None).child(retry());
            }
            Read::Ready(areas) => areas,
        };
        let selection = state.area;
        let tabs = sub_tab_bar(
            "live-area-tabs",
            areas.iter().map(|area| {
                let parent = area.id;
                let selected = selection.is_some_and(|selection| selection.parent == parent);
                sub_tab(("live-area", parent.get()), area.name.clone(), None, selected, palette)
                    .on_click(Self::live_click(page, cx, move |view, page, window, cx| {
                        view.select_live_area(page, AreaSelection { parent, child: None }, window, cx);
                    }))
            }),
            palette,
            StripPlacement::InPage,
        );
        let tools = selection.and_then(|selection| {
            let area = areas.iter().find(|area| area.id == selection.parent)?;
            let subareas = Self::live_subarea_picker(page, area, selection.child, palette, cx);
            Some(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .child(div().w(px(1.)).h_4().bg(palette.panel_border()))
                    .child(subareas),
            )
        });
        sub_tab_row()
            .child(div().flex().flex_1().min_w_0().child(tabs))
            .children(tools)
    }

    fn live_room_cards(
        &self,
        page: &Rc<PageState>,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let state = page.live().borrow();
        let list = &state.list;
        let empty = list.rooms.is_empty();
        let status = match &list.load {
            AppendPage::Available(_) | AppendPage::Loading { .. } if empty => {
                Some(ui::notice(palette, "正在加载直播…", None).into_any_element())
            }
            AppendPage::Loading { .. } => Some(ui::append_loading(cx).into_any_element()),
            AppendPage::Failed { error, .. } => {
                let retry = ui::button("live-load-rooms", "重新加载", false).on_click(Self::live_click(
                    page,
                    cx,
                    |_, page, _, cx| Self::load_live_rooms(page, cx),
                ));
                Some(
                    ui::status(palette, ui::Notice::Error, "直播列表加载失败", Some(&error.to_string()))
                        .child(retry)
                        .into_any_element(),
                )
            }
            AppendPage::LoginRequired => {
                Some(
                    ui::status(palette, ui::Notice::SignIn, "登录后查看关注的直播", None)
                        .child(ui::button("live-sign-in", "账号与登录", true).on_click(
                            Self::live_click(page, cx, |view, _, window, cx| {
                                view.open_settings(OpenSettings::Section(Section::Accounts), window, cx)
                            }),
                        ))
                        .into_any_element(),
                )
            }
            AppendPage::Finished if empty => {
                Some(ui::notice(palette, state.tab.empty_text(), None).into_any_element())
            }
            AppendPage::Available(_) | AppendPage::Finished => None,
        };

        list.keyboard
            .borrow_mut()
            .layout(list.rooms.iter().map(|room| room.room));
        let scope = state.scope();
        let scale = self.settings.scale();
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .when(!empty, |body| {
                let layout = BrowseCardLayout::new(grid.width * 9. / 16., scale, window);
                let size = [grid.width, f32::from(layout.cover)];
                let style = CoverStyle::Sized {
                    size: ui::cover_size(px(grid.width), layout.cover, window.scale_factor()),
                    radius: ui::COVER_RADIUS,
                };
                let preview = self.live_preview.as_ref().and_then(|preview| {
                    let index = list.rooms.iter().position(|room| room.room == preview.room)?;
                    Some((index / usize::from(grid.columns), preview.frame.entity_id()))
                });
                let card_style = LiveCardStyle {
                    show_status: list.rooms.iter().any(|card| !card.live),
                    layout,
                    scale,
                    palette,
                };
                let visit = Rc::downgrade(page);
                let view = cx.weak_entity();
                body.child(
                    grid.visible_rows(
                        list.rooms.len(),
                        layout.height(),
                        scale,
                        window,
                        move |rows, window, cx| {
                            if let Some((row, id)) = preview
                                && !rows.cover_visible(row, layout.height())
                            {
                                let view = view.clone();
                                window.defer(cx, move |window, cx| {
                                    let _ = view.update(cx, |view, cx| {
                                        if view.live_preview_is(id) {
                                            view.stop_live_preview(Some(window), cx);
                                        }
                                    });
                                });
                            }
                            view.update(cx, |view, cx| {
                                let Some(page) = view.active_page(&visit) else {
                                    return Vec::new();
                                };
                                let state = page.live().borrow();
                                let mut keyboard = state.list.keyboard.borrow_mut();
                                keyboard.retain_visible_focus(rows.card_range(), window);
                                let cover = |index: usize| room_cover(&state.list.rooms[index]);
                                rows.preload_covers(layout.cover, style, cover, window, cx);
                                let batch = state.list.covers.borrow_mut().prepare(
                                    rows.cover_viewport(layout.cover, &page.scroll),
                                    style,
                                    |index| (index, cover(index)),
                                    window,
                                    cx,
                                );
                                rows.render(|index| {
                                    let room = &state.list.rooms[index];
                                    let cover = batch.render(index, room_cover(room), cx);
                                    let id = room.room;
                                    let tile = div()
                                        .id(("live-room-card", room.room.get()))
                                        .relative()
                                        .child(ui::wallpaper::card_background(palette))
                                        .child(
                                            Self::live_room_card(
                                                &page,
                                                room,
                                                view.live_card_cover(room, cover, size, window, cx),
                                                |cover| {
                                                    Self::live_card_hover(
                                                        cover, &page, scope, room, size, cx,
                                                    )
                                                },
                                                card_style,
                                                cx,
                                            )
                                            .track_focus(&keyboard.card_focus(&room.room, cx)),
                                        )
                                        .when(keyboard.active() == Some(&room.room), |card| {
                                            card.child(selection_outline(palette))
                                        });
                                    ui_kit::gallery::CardMenu::live(id).attach(tile)
                                })
                            })
                            .unwrap_or_default()
                        },
                    )
                    .keyboard(0, &page.scroll, &mut list.keyboard.borrow_mut()),
                )
            })
            .children(status);
        let Some(next) = list.load.available() else {
            return body;
        };
        self.on_list_near_bottom(
            body,
            PaginationTrigger::HalfViewportBeforeBottom,
            cx,
            move |_, page, cx| {
                let state = page.live().borrow();
                let ready = state.scope() == scope && state.list.load.available() == Some(next);
                drop(state);
                if ready {
                    Self::load_live_rooms(page, cx);
                }
            },
        )
    }

    fn live_room_card(
        page: &Rc<PageState>,
        card: &LiveRoomCard,
        cover: ui::reveal::CoverTile,
        hover: impl FnOnce(gpui_kit::Stateful<Div>) -> gpui_kit::Stateful<Div>,
        LiveCardStyle { show_status, layout, scale, palette }: LiveCardStyle,
        cx: &Context<Self>,
    ) -> Button {
        let visual = cover.visual;
        let room = card.room;
        let details = card
            .streamer
            .iter()
            .chain(card.area.iter())
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" · ");
        Button::new(format!("live-room-{room}"))
            .ghost()
            .p_0()
            .h_auto()
            .w_full()
            .min_w_0()
            .accessibility_label(card.title.clone())
            .on_click(Self::live_click(page, cx, move |view, _, window, cx| {
                view.open_live(room, window, cx);
            }))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(layout.gap)
                    .child(
                        cover
                            .image
                            .id(("live-cover", room.get()))
                            .when(card.live, hover)
                            .when(show_status, |cover| {
                                cover.child(
                                    div().absolute().opacity(visual.opacity).top_2().left_2().child(
                                        ui::badge(
                                            palette,
                                            if card.live { "直播中" } else { "未开播" },
                                            card.live.then_some(palette.danger),
                                            false,
                                        ),
                                    ),
                                )
                            })
                            .children(card.online.map(|online| {
                                div().absolute().opacity(visual.opacity).right_2().bottom_2().child(
                                    ui::badge(Palette::DARK, format!("{online} 人在线"), None, false),
                                )
                            })),
                    )
                    .child(
                        div()
                            .w_full()
                            .opacity(visual.text)
                            .h(layout.title)
                            .overflow_hidden()
                            .text_size(px(14. * scale))
                            .line_height(layout.title * 0.5)
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_normal()
                            .line_clamp(2)
                            .child(card.title.clone()),
                    )
                    .child(
                        div()
                            .opacity(visual.text)
                            .h(layout.metadata)
                            .pr(ui::rem(22.))
                            .truncate()
                            .text_size(px(12. * scale))
                            .line_height(layout.metadata)
                            .text_color(rgb(palette.muted))
                            .child(details),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_covers_follow_rooms_through_append_reorder_and_snapshot_changes() {
        let room = |room, snapshot: &str| LiveRoomCard {
            room: NonZeroU64::new(room).unwrap(),
            title: String::new(),
            streamer: None,
            area: None,
            cover: None,
            first_frame: Some(snapshot.into()),
            live: true,
            online: None,
        };
        let mut list = RoomList::default();
        list.accept_rooms(vec![room(1, "a")], LoadMode::Open);
        list.covers.get_mut().mark_shown(0);
        list.accept_rooms(vec![room(1, "a"), room(2, "b")], LoadMode::Open);
        assert_eq!(list.rooms.len(), 2);
        assert!(!list.covers.get_mut().tracks(0));
        assert!(list.covers.get_mut().tracks(1));
        list.covers.get_mut().mark_shown(1);
        list.accept_rooms(vec![room(2, "new"), room(1, "a")], LoadMode::Refresh);
        assert!(list.covers.get_mut().tracks(0));
        assert!(!list.covers.get_mut().tracks(1));
    }

    #[test]
    fn stale_live_areas_are_selectable_before_validation_and_refresh_bypasses_cache() {
        use ui_core::snapshot::fixtures::Snapshots;
        use app_core::live_browse::LiveSubarea;

        let areas = || {
            vec![LiveArea {
                id: NonZeroU32::MIN,
                name: "音乐".into(),
                children: vec![LiveSubarea { id: NonZeroU32::MAX, name: "演奏".into() }],
            }]
        };
        let store = Snapshots::stale();
        LIVE_AREAS.write(&store, &areas());
        let mut page = LiveBrowse::default();
        assert_eq!(
            page.areas
                .begin(LoadMode::Open, || LIVE_AREAS.read(&store), |value| value),
            (true, true)
        );
        page.sync_area_selection();
        assert_eq!(page.area.map(|selection| selection.parent), Some(NonZeroU32::MIN));
        assert_eq!(page.areas.ready().unwrap()[0].children[0].id, NonZeroU32::MAX);
        assert!(!page.areas.finish(Ok(areas())));
        assert_eq!(
            page.areas.begin(
                LoadMode::Refresh,
                || -> app_core::snapshots::SnapshotLookup<Vec<LiveArea>> { panic!() },
                |value| value
            ),
            (false, true)
        );
        assert!(!page.areas.finish(Err(RequestError::Retryable("offline".into()))));
        assert_eq!(page.areas.ready().unwrap()[0].name, "音乐");
    }

    #[test]
    fn entering_the_saved_live_tab_only_loads_when_its_list_is_missing() {
        let mut page = LiveBrowse::default();
        assert_eq!(page.initial_load(), Some(InitialLoad::Areas));

        assert!(page.select_tab(LiveTab::Following));
        assert_eq!(page.initial_load(), Some(InitialLoad::Rooms));
        page.list.load = AppendPage::Finished;

        assert!(!page.select_tab(LiveTab::Following));
        assert_eq!(page.initial_load(), None);

        assert!(page.select_tab(LiveTab::Hot));
        assert_eq!(page.initial_load(), Some(InitialLoad::Rooms));
    }
}
