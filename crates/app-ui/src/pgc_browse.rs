mod library;

use ui_core::network::{Priority, ReadExecutor};
use std::{
    borrow::Cow,
    cell::{OnceCell, RefCell},
    num::{NonZeroU32, NonZeroU64},
    rc::Rc,
};

use app_core::{
    Application, RequestError,
    links::LinkTarget,
    pgc::{FollowStatus, SeasonLink},
    pgc_browse::{
        AirDay, CardPage, FilmCategory, FollowedSeason, IndexCategory, IndexField, IndexFilters,
        IndexGroup, IndexPageSnapshot, PgcCard,
    },
    snapshots::{self, SnapshotLookup, SnapshotStore},
    streams::PreviewProgress,
};
use gpui_kit::{
    Anchor, App, ClickEvent, Context, Div, ElementId, FontWeight, Pixels, Task, Window,
    assets::IconName,
    base::Tabs,
    black,
    component::{
        button::{Button, ButtonCustomVariant, ButtonVariants},
        menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, relative, rems, rgb, white,
};

use ui_core::feed::{BrowseIdentity, Reader};
use ui_kit::gallery::{CoverActivation, VideoCover};
use ui_core::snapshot::{AppendPage, LoadMode, Read, SnapshotRead};
use crate::{
    MainView, PageContent, PageState, PlaybackLink,
    browse_nav::{BrowseSubpage, FilmTab, PgcCardList as CardList, PgcMode as Mode},
    content::{
        BrowseCardLayout, CardGrid, GridSelection, PaginationTrigger, adjacent_category, copy_link_menu,
        selection_outline,
    },
    navigation::{Route, Subpage, chrome::ToolbarTab},
    shortcuts::GridCommand,
    ui::{
        self, Palette,
        browse::{
            BrowseSections, FilterBar, FilterSelection, StripPlacement, filter_select, reset_filters,
            sort_select, sub_tab, sub_tab_bar,
        },
        page::section_more_link,
        reveal::{CoverBatch, CoverReveal, CoverStyle, CoverTile, CoverVisual},
    },
};

pub(crate) use app_core::pgc_browse::BrowseKind;
use library::{FollowAction, episode_unit, follow_details};
pub(crate) use library::PgcLibrary;

const ANIME_TABS: [(Mode, &str); 4] = [
    (Mode::Cards(CardList::Recommendations), "精选"),
    (Mode::Cards(CardList::Follows), "我的追番"),
    (Mode::Schedule, "时间表"),
    (Mode::Cards(CardList::Index), "全部番剧"),
];
const FILM_INDEX_FILTERS_ID: &str = "film-index-filters";

impl Route {
    pub(crate) fn pgc_kind(&self) -> Option<BrowseKind> {
        match self {
            Self::List(page, _) => page.pgc_kind(),
            _ => None,
        }
    }
}

#[derive(Default)]
pub(crate) struct PgcBrowse {
    keyboard: RefCell<GridSelection<SeasonLink>>,
    grid_reveal: RefCell<PgcGridReveal>,
    rail_reveal: RefCell<library::RailReveal>,
    mode: Mode,
    recommendations: PagedCards,
    index: Index,
    schedule: Schedule,
}

#[derive(Default)]
struct PgcGridReveal {
    covers: CoverReveal,
    follow_revision: Option<(BrowseKind, u64, u64)>,
}

impl PgcGridReveal {
    fn prepare(&mut self, count: usize, follow_revision: Option<(BrowseKind, u64, u64)>) {
        if self.follow_revision != follow_revision {
            self.follow_revision = follow_revision;
            self.covers = CoverReveal::new(count);
        } else {
            self.covers.resize(count);
        }
    }
}

impl PgcBrowse {
    fn toolbar_tabs(&self, kind: BrowseKind) -> Vec<(BrowseSubpage, &'static str)> {
        match kind {
            BrowseKind::Anime => ANIME_TABS
                .map(|(mode, label)| (BrowseSubpage::Anime(mode), label))
                .into(),
            BrowseKind::Film => [
                (FilmTab::Featured, "精选"),
                (FilmTab::Following, "我的追剧"),
                (FilmTab::Category(self.index.film_category), "全部影视"),
            ]
            .map(|(tab, label)| (BrowseSubpage::Film(tab), label))
            .into(),
        }
    }

    pub(crate) fn mode(&self) -> Mode {
        self.mode
    }

    fn select_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.mode = mode;
            self.keyboard.get_mut().clear();
            *self.grid_reveal.get_mut() = PgcGridReveal::default();
            *self.rail_reveal.get_mut() = library::RailReveal::default();
        }
    }

    pub(crate) fn film_tab(&self) -> FilmTab {
        match self.mode {
            Mode::Cards(CardList::Recommendations) => FilmTab::Featured,
            Mode::Cards(CardList::Follows) => FilmTab::Following,
            Mode::Cards(CardList::Index) => FilmTab::Category(self.index.film_category),
            Mode::Schedule => unreachable!(),
        }
    }

    fn select_film_tab(&mut self, tab: FilmTab) {
        let list = match tab {
            FilmTab::Featured => CardList::Recommendations,
            FilmTab::Following => CardList::Follows,
            FilmTab::Category(category) => {
                if self.index.film_category != category {
                    self.index = Index { film_category: category, ..Index::default() };
                    self.keyboard.get_mut().clear();
                    *self.grid_reveal.get_mut() = PgcGridReveal::default();
                }
                CardList::Index
            }
        };
        self.select_mode(Mode::Cards(list));
    }

    fn active_cards(&self) -> &[PgcCard] {
        match self.mode {
            Mode::Cards(CardList::Follows) => &[],
            Mode::Cards(list) => &self.cards(list).cards,
            Mode::Schedule => self.schedule.selected_day().map_or(&[], |day| day.cards.as_slice()),
        }
    }

    fn cards(&self, list: CardList) -> &PagedCards {
        match list {
            CardList::Recommendations => &self.recommendations,
            CardList::Follows => unreachable!(),
            CardList::Index => &self.index.cards,
        }
    }

    fn cards_mut(&mut self, list: CardList) -> &mut PagedCards {
        match list {
            CardList::Recommendations => &mut self.recommendations,
            CardList::Follows => unreachable!(),
            CardList::Index => &mut self.index.cards,
        }
    }

    fn index_category(&self, kind: BrowseKind) -> IndexCategory {
        match kind {
            BrowseKind::Anime => IndexCategory::Anime,
            BrowseKind::Film => IndexCategory::Film(self.index.film_category),
        }
    }
}

struct Index {
    film_category: FilmCategory,
    filters: SnapshotRead<IndexFilters>,
    cards: PagedCards,
}

impl Default for Index {
    fn default() -> Self {
        Self {
            film_category: FilmCategory::Movie,
            filters: SnapshotRead::default(),
            cards: PagedCards::default(),
        }
    }
}

enum IndexEdit {
    Select { group: usize, option: usize },
    Reset,
}

type EditIndex = Rc<dyn Fn(IndexEdit, &mut App)>;

#[derive(Clone)]
struct IndexChoices {
    group: usize,
    selected: usize,
    labels: Vec<String>,
}

impl IndexChoices {
    fn new(group: usize, filter: &IndexGroup) -> Self {
        Self {
            group,
            selected: filter.selected(),
            labels: filter.options().map(str::to_owned).collect(),
        }
    }

    fn menu(&self, mut menu: PopupMenu, edit: &EditIndex) -> PopupMenu {
        menu = menu.scrollable(true).max_h(px(340.));
        let group = self.group;
        for (option, label) in self.labels.iter().enumerate() {
            let edit = edit.clone();
            menu = menu.item(
                PopupMenuItem::new(label.clone())
                    .checked(option == self.selected)
                    .on_click(move |_, _, cx| edit(IndexEdit::Select { group, option }, cx)),
            );
        }
        menu
    }
}

#[derive(Default)]
struct Schedule {
    selected: Option<u64>,
    days: SnapshotRead<Vec<AirDay>>,
}

impl Schedule {
    fn pick_day(selected: Option<u64>, days: &[AirDay]) -> Option<&AirDay> {
        days.iter()
            .find(|day| Some(day.timestamp) == selected)
            .or_else(|| days.iter().find(|day| day.today))
            .or_else(|| days.first())
    }

    fn sync_selection(&mut self) {
        self.selected = self
            .days
            .ready()
            .and_then(|days| Self::pick_day(self.selected, days))
            .map(|day| day.timestamp);
    }

    fn selected_day(&self) -> Option<&AirDay> {
        let Read::Ready(days) = &self.days.read else {
            return None;
        };
        days.iter().find(|day| Some(day.timestamp) == self.selected)
    }
}

#[derive(Default)]
struct PagedCards {
    cards: Vec<PgcCard>,
    head: Option<(usize, bool)>,
    query_changed: bool,
    status: AppendPage,
    refresh: Option<Task<()>>,
}

impl PagedCards {
    fn replace_head(&mut self, page: CardPage, covers: Option<&mut CoverReveal>) -> bool {
        let head = (page.cards.len(), page.has_next);
        if !self.query_changed
            && self.head == Some(head)
            && self.cards.get(..head.0) == Some(page.cards.as_slice())
        {
            return false;
        }
        if let Some(covers) = covers {
            retain_posters(covers, &self.cards, &page.cards);
        }
        self.cards = page.cards;
        self.head = Some(head);
        self.query_changed = false;
        self.status = AppendPage::after(NonZeroU32::MIN, page.has_next);
        true
    }
}

fn retain_posters(covers: &mut CoverReveal, previous: &[PgcCard], cards: &[PgcCard]) {
    covers.retain_shown(cards.iter().map(|card| {
        previous
            .iter()
            .position(|prior| prior.target == card.target && prior.cover == card.cover)
    }));
}

enum CardRequest {
    Recommendations(BrowseKind),
    Index(IndexCategory, IndexFilters),
}

impl CardRequest {
    fn read_snapshot(
        &self,
        store: &dyn SnapshotStore,
        uid: Option<NonZeroU64>,
    ) -> SnapshotLookup<CardPage> {
        match self {
            Self::Recommendations(kind) => snapshots::featured(*kind).for_reader(uid).read(store),
            Self::Index(category, filters) if filters.is_default() => snapshots::index_page(*category)
                .for_reader(uid)
                .read(store)
                .and_then(|snapshot| snapshot.for_query(filters)),
            _ => SnapshotLookup::Miss,
        }
    }

    fn write_snapshot(
        &self,
        store: &dyn SnapshotStore,
        uid: Option<NonZeroU64>,
        revision: u64,
        page: &CardPage,
    ) {
        match self {
            Self::Recommendations(kind) => {
                snapshots::featured(*kind)
                    .for_reader(uid)
                    .write_at(store, revision, page);
            }
            Self::Index(category, filters) if filters.is_default() => {
                snapshots::index_page(*category).for_reader(uid).write_at(
                    store,
                    revision,
                    &IndexPageSnapshot::new(filters.clone(), page.clone()),
                );
            }
            _ => {}
        }
    }

    fn fetch(
        &self,
        api: &Application,
        page: NonZeroU32,
        reader: &Reader,
    ) -> Result<CardPage, RequestError> {
        let cookie = reader.cookie();
        match self {
            Self::Recommendations(kind) => {
                api.season_directory().pgc_recommendations(*kind, page, cookie.as_ref())
            }
            Self::Index(category, filters) => {
                api.season_directory()
                    .pgc_index_page(*category, filters, page, cookie.as_ref())
            }
        }
    }
}

#[derive(Clone, Copy)]
struct PgcCardStyle {
    size: app_core::CoverSize,
    kind: BrowseKind,
    scale: f32,
    layout: BrowseCardLayout,
}

enum PgcRows<'a> {
    Cards(&'a [PgcCard]),
    Scheduled(&'a [PgcCard], &'a PgcLibrary),
    Following(Vec<&'a FollowedSeason>),
}

impl<'a> PgcRows<'a> {
    fn len(&self) -> usize {
        match self {
            Self::Cards(cards) | Self::Scheduled(cards, _) => cards.len(),
            Self::Following(items) => items.len(),
        }
    }

    fn card(&self, index: usize) -> &'a PgcCard {
        match self {
            Self::Cards(cards) | Self::Scheduled(cards, _) => &cards[index],
            Self::Following(items) => &items[index].card,
        }
    }

    fn targets(&self) -> impl Iterator<Item = SeasonLink> {
        (0..self.len()).map(|index| self.card(index).target)
    }

    fn preview(&self, index: usize) -> PgcCardPreview<'a> {
        match self {
            Self::Cards(cards) => PgcCardPreview::Standard(&cards[index]),
            Self::Scheduled(cards, library) => {
                let card = &cards[index];
                PgcCardPreview::Scheduled(
                    card,
                    card.season_id.is_some_and(|id| library.follows_anime(id)),
                )
            }
            Self::Following(items) => {
                PgcCardPreview::Following(items[index], FollowCardPresentation::Full)
            }
        }
    }
}

enum PgcPoster<'a> {
    Grid { batch: &'a CoverBatch, index: usize },
    Rail { batch: Rc<OnceCell<CoverBatch>>, index: usize },
}

enum PgcCardPreview<'a> {
    Standard(&'a PgcCard),
    Following(&'a FollowedSeason, FollowCardPresentation),
    Scheduled(&'a PgcCard, bool),
}

#[derive(Clone, Copy)]
enum FollowCardPresentation {
    Compact,
    Full,
}

impl<'a> PgcCardPreview<'a> {
    fn play(
        &self,
        page: &Rc<PageState>,
        kind: BrowseKind,
        cx: &Context<MainView>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let visit = Rc::downgrade(page);
        let target = self.card().target;
        let follow_id = match self {
            Self::Following(item, _) => Some(item.id),
            _ => None,
        };
        cx.listener(move |view, _, window, cx| {
            if view.active_page(&visit).is_some() {
                if let Some(id) = follow_id {
                    view.activate_follow(kind, id, FollowAction::Resume, window, cx);
                } else {
                    view.open_playback_link(PlaybackLink::Season(target, None), None, window, cx);
                }
            }
        })
    }

    fn quick_look(
        &self,
        page: &Rc<PageState>,
        kind: BrowseKind,
        cx: &Context<MainView>,
    ) -> impl Fn(&mut App) -> Option<VideoCover> + 'static {
        let card = self.card();
        let target = card.target;
        let title = card.title.clone();
        let image = card.cover.clone();
        let play = Rc::new(self.play(page, kind, cx));
        let progress = match self {
            Self::Following(item, _) if item.is_complete() => PreviewProgress::Finished,
            Self::Following(item, _) => PreviewProgress::Watching {
                episode: item.watch.map(|watch| watch.episode),
                position: item.position(),
            },
            _ => PreviewProgress::Unknown,
        };
        move |cx| {
            let play = play.clone();
            VideoCover::season(
                target,
                progress,
                &title,
                image.as_deref(),
                move |event, window, cx| play(event, window, cx),
                cx,
            )
        }
    }

    fn card(&self) -> &'a PgcCard {
        match self {
            Self::Standard(card) | Self::Scheduled(card, _) => card,
            Self::Following(item, _) => &item.card,
        }
    }
}

impl PgcCardStyle {
    fn new(kind: BrowseKind, grid: CardGrid, scale: f32, window: &Window) -> Self {
        let cover = grid.width * 4. / 3.;
        let layout = BrowseCardLayout::compact_poster(cover, scale, window);
        let size = ui::cover_size(px(grid.width), layout.cover, window.scale_factor());
        Self { kind, scale, layout, size }
    }

    fn radius(self) -> Pixels {
        px(7. * self.scale)
    }

    fn cover_style(self) -> CoverStyle {
        CoverStyle::Sized { size: self.size, radius: self.radius() }
    }

    fn badge(self, label: &str, palette: Palette) -> Div {
        let vip = label.contains("会员");
        let label = if label == "会员" { "大会员" } else { label };
        if vip {
            ui::badge(palette, label.to_owned(), Some(palette.warning), false)
        } else {
            ui::badge(palette, label.to_owned(), None, false)
                .bg(black().opacity(0.65))
                .text_color(white().opacity(0.92))
                .border_1()
                .border_color(white().opacity(0.14))
        }
    }
}

fn compact_pgc_details(details: &[String], kind: BrowseKind) -> String {
    if let [detail] = details
        && !detail.contains(" · ")
    {
        return compact_pgc_detail(detail, kind).into_owned();
    }
    details
        .iter()
        .flat_map(|detail| detail.split(" · "))
        .map(|detail| compact_pgc_detail(detail, kind))
        .collect::<Vec<_>>()
        .join(" · ")
}

fn compact_pgc_detail(detail: &str, kind: BrowseKind) -> Cow<'_, str> {
    if kind == BrowseKind::Film
        && let Some((year, date)) = detail.strip_suffix("上映").and_then(|date| date.split_once('年'))
        && year.len() == 4
        && year.bytes().all(|digit| digit.is_ascii_digit())
        && (date.is_empty()
            || date
                .strip_suffix('日')
                .and_then(|date| date.split_once('月'))
                .is_some_and(|(month, day)| {
                    month.parse::<u8>().is_ok_and(|month| (1..=12).contains(&month))
                        && day.parse::<u8>().is_ok_and(|day| (1..=31).contains(&day))
                }))
    {
        return Cow::Borrowed(year);
    }
    if let Some(count) = detail.strip_suffix("次播放")
        && count.chars().next().is_some_and(|first| first.is_ascii_digit())
        && count
            .chars()
            .all(|digit| digit.is_ascii_digit() || matches!(digit, '.' | ',' | '万' | '亿'))
    {
        return Cow::Owned(format!("{count}播放"));
    }
    Cow::Borrowed(detail)
}

impl PageState {
    fn pgc(&self) -> &RefCell<PgcBrowse> {
        match &self.content {
            PageContent::Pgc(state) => state,
            _ => unreachable!(),
        }
    }
}

impl MainView {
    fn pgc_page(&self) -> Option<&Rc<PageState>> {
        self.current_page()
            .filter(|page| matches!(page.content, PageContent::Pgc(_)))
    }

    pub(crate) fn enter_anime(&mut self, mode: Mode, cx: &mut Context<Self>) {
        let Some(page) = self.pgc_page() else {
            return;
        };
        if page.pgc().borrow().mode() != mode {
            page.pgc().borrow_mut().select_mode(mode);
            page.reset_scroll();
        }
        if mode != Mode::Cards(CardList::Follows) {
            Self::enter_pgc(page, BrowseKind::Anime, cx);
        }
        if mode != Mode::Cards(CardList::Index) {
            self.load_follow_library(BrowseKind::Anime, false, cx);
        }
    }

    pub(crate) fn enter_film(&mut self, tab: FilmTab, cx: &mut Context<Self>) {
        let Some(page) = self.pgc_page() else {
            return;
        };
        if page.pgc().borrow().film_tab() != tab {
            page.pgc().borrow_mut().select_film_tab(tab);
            page.reset_scroll();
        }
        if tab == FilmTab::Following {
            self.load_follow_library(BrowseKind::Film, false, cx);
        } else {
            Self::enter_pgc(page, BrowseKind::Film, cx);
        }
    }

    fn enter_pgc(page: &Rc<PageState>, kind: BrowseKind, cx: &mut Context<Self>) {
        let mode = page.pgc().borrow().mode;
        match mode {
            Mode::Cards(CardList::Index) => Self::load_pgc_filters(page, kind, LoadMode::Open, cx),
            Mode::Cards(list @ CardList::Recommendations) => {
                Self::load_pgc_head(page, kind, list, LoadMode::Open, cx);
            }
            Mode::Schedule => Self::load_pgc_schedule(page, LoadMode::Open, cx),
            Mode::Cards(CardList::Follows) => {}
        }
    }

    pub(crate) fn reset_pgc_browse(&self, cx: &mut Context<Self>) {
        for (_, page) in self.history.pages() {
            if let PageContent::Pgc(state) = &page.content {
                let mut state = state.borrow_mut();
                state.recommendations = PagedCards::default();
                state.index.filters = SnapshotRead::default();
                state.index.cards = PagedCards::default();
                state.schedule = Schedule::default();
                if state.mode != Mode::Cards(CardList::Follows) {
                    page.reset_scroll();
                }
            }
        }
        if let Some(kind) = self.history.current().pgc_kind()
            && let Some(page) = self.pgc_page()
        {
            Self::enter_pgc(page, kind, cx);
        }
    }

    pub(crate) fn refresh_pgc_account(&mut self, cx: &mut Context<Self>) {
        self.pgc_library.reset_account();
        self.ensure_pgc_follows(false, cx);
    }

    pub(crate) fn refresh_pgc_privacy(&mut self, cx: &mut Context<Self>) {
        self.pgc_library.invalidate_reads();
        self.ensure_pgc_follows(true, cx);
    }

    fn ensure_pgc_follows(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let Some(kind) = self.history.current().pgc_kind() else {
            return;
        };
        let Some(page) = self.pgc_page() else {
            return;
        };
        let mode = page.pgc().borrow().mode;
        match (kind, mode) {
            (
                BrowseKind::Anime,
                Mode::Schedule | Mode::Cards(CardList::Recommendations | CardList::Follows),
            )
            | (BrowseKind::Film, Mode::Cards(CardList::Follows)) => {
                self.load_follow_library(kind, refresh, cx);
            }
            _ => {}
        }
    }

    fn pgc_card_request(state: &PgcBrowse, kind: BrowseKind, list: CardList) -> Option<CardRequest> {
        match list {
            CardList::Recommendations => Some(CardRequest::Recommendations(kind)),
            CardList::Index => Some(CardRequest::Index(
                state.index_category(kind),
                state.index.filters.ready()?.clone(),
            )),
            CardList::Follows => None,
        }
    }

    fn load_pgc_cards(visit: &Rc<PageState>, kind: BrowseKind, list: CardList, cx: &mut Context<Self>) {
        let mut state = visit.pgc().borrow_mut();
        let cards = state.cards(list);
        let Some(page) = cards
            .status
            .page_to_load()
            .filter(|_| cards.refresh.is_none() && !cards.query_changed)
        else {
            return;
        };
        if page == NonZeroU32::MIN {
            drop(state);
            Self::load_pgc_head(visit, kind, list, LoadMode::Refresh, cx);
            return;
        }
        let Some(request) = Self::pgc_card_request(&state, kind, list) else {
            return;
        };
        let target = Rc::downgrade(visit);
        let api = crate::application(cx);
        let identity = BrowseIdentity::recommendations(cx);
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Background, async move {
                    request.fetch(&api, page, &identity.reader(&api)?)
                })
                .await;
            let Some(target) = target.upgrade() else {
                return;
            };
            let _ = view.update(cx, |_, cx| {
                let mut state = target.pgc().borrow_mut();
                let state = state.cards_mut(list);
                state.status = match result {
                    Ok(result) => {
                        state.cards.extend(result.cards);
                        AppendPage::after(page, result.has_next)
                    }
                    Err(error) => AppendPage::Failed { page, error },
                };
                cx.notify();
            });
        });
        state.cards_mut(list).status = AppendPage::Loading { _task: task };
        cx.notify();
    }

    fn load_pgc_head(
        visit: &Rc<PageState>,
        kind: BrowseKind,
        list: CardList,
        mode: LoadMode,
        cx: &mut Context<Self>,
    ) {
        let mut state = visit.pgc().borrow_mut();
        let Some(request) = Self::pgc_card_request(&state, kind, list) else {
            return;
        };
        let cards = state.cards(list);
        if mode == LoadMode::Open
            && (cards.refresh.is_some()
                || matches!(&request, CardRequest::Index(_, filters) if !filters.is_default())
                    && cards.head.is_some()
                    && !cards.query_changed
                || cards.head.is_none() && matches!(cards.status, AppendPage::Loading { .. }))
        {
            return;
        }

        let api = crate::application(cx);
        let reader = BrowseIdentity::recommendations(cx).reader(&api);
        let uid = reader.as_ref().ok().and_then(Reader::uid);
        let (cached, fetch) = mode.plan(|| {
            reader
                .as_ref()
                .map_or(SnapshotLookup::Miss, |_| request.read_snapshot(api.snapshots(), uid))
        });
        let priority = Priority::page(cached.is_some() && mode == LoadMode::Open);
        if (state.cards(list).head.is_none() || state.cards(list).query_changed)
            && let Some(page) = cached
        {
            state.cards_mut(list).replace_head(page, None);
            cx.notify();
        }
        if !fetch {
            return;
        }

        let target = Rc::downgrade(visit);
        let revision = api.snapshots().revision();
        let task = cx.spawn(async move |view, cx| {
            let request_api = api.clone();
            let (request, result) = cx
                .background_executor()
                .spawn_read(priority, async move {
                    let result =
                        reader.and_then(|reader| request.fetch(&request_api, NonZeroU32::MIN, &reader));
                    (request, result)
                })
                .await;
            let Some(target) = target.upgrade() else {
                return;
            };
            let _ = view.update(cx, |_, cx| {
                let mut state = target.pgc().borrow_mut();
                let retain = state.mode == Mode::Cards(list);
                let PgcBrowse { recommendations, index, grid_reveal, .. } = &mut *state;
                let cards = match list {
                    CardList::Recommendations => recommendations,
                    CardList::Index => &mut index.cards,
                    CardList::Follows => unreachable!(),
                };
                cards.refresh = None;
                match result {
                    Ok(page) => {
                        request.write_snapshot(api.snapshots(), uid, revision, &page);
                        if cards.replace_head(page, retain.then(|| &mut grid_reveal.get_mut().covers)) {
                            cx.notify();
                        }
                    }
                    Err(error) if cards.head.is_none() => {
                        cards.status = AppendPage::Failed { page: NonZeroU32::MIN, error };
                        cx.notify();
                    }
                    Err(_) => {}
                }
            });
        });
        let cards = state.cards_mut(list);
        if cards.head.is_some() {
            cards.refresh = Some(task);
        } else {
            cards.status = AppendPage::Loading { _task: task };
            cx.notify();
        }
    }

    fn load_pgc_filters(
        visit: &Rc<PageState>,
        kind: BrowseKind,
        mode: LoadMode,
        cx: &mut Context<Self>,
    ) {
        let api = crate::application(cx);
        let mut state = visit.pgc().borrow_mut();
        let category = state.index_category(kind);
        let reader = BrowseIdentity::recommendations(cx).reader(&api);
        let snapshot =
            snapshots::index_filters(category).for_reader(reader.as_ref().ok().and_then(Reader::uid));
        let (hydrated, fetch) = state.index.filters.begin(
            mode,
            || {
                reader
                    .as_ref()
                    .map_or(SnapshotLookup::Miss, |_| snapshot.read(api.snapshots()))
            },
            |filters| filters,
        );
        let has_filters = state.index.filters.ready().is_some();
        drop(state);
        if has_filters {
            Self::load_pgc_head(visit, kind, CardList::Index, mode, cx);
        }
        if hydrated {
            cx.notify();
        }
        if !fetch {
            return;
        }

        let target = Rc::downgrade(visit);
        let revision = api.snapshots().revision();
        let task = cx.spawn(async move |view, cx| {
            let request = api.clone();
            let result = cx
                .background_executor()
                .spawn_read(Priority::page(hydrated), async move {
                    request
                        .season_directory()
                        .pgc_index_filters(category, reader?.cookie().as_ref())
                })
                .await;
            let Some(target) = target.upgrade() else {
                return;
            };
            let _ = view.update(cx, |_, cx| {
                let mut state = target.pgc().borrow_mut();
                let mut query_changed = false;
                let result = result.map(|mut filters| {
                    snapshot.write_at(api.snapshots(), revision, &filters);
                    if let Some(previous) = state.index.filters.ready() {
                        filters.retain_selections(previous);
                        query_changed = !filters.same_query(previous);
                    }
                    filters
                });
                let first = state.index.filters.ready().is_none() && result.is_ok();
                let changed = state.index.filters.finish(result);
                if query_changed {
                    state.index.cards.query_changed = true;
                    state.index.cards.refresh = None;
                    if matches!(state.index.cards.status, AppendPage::Loading { .. }) {
                        state.index.cards.status = AppendPage::Finished;
                    }
                }
                drop(state);
                if first || query_changed {
                    let mode = if query_changed { LoadMode::Refresh } else { mode };
                    Self::load_pgc_head(&target, kind, CardList::Index, mode, cx);
                }
                if changed {
                    cx.notify();
                }
            });
        });
        if visit.pgc().borrow_mut().index.filters.track(task) {
            cx.notify();
        }
    }

    fn load_pgc_schedule(visit: &Rc<PageState>, mode: LoadMode, cx: &mut Context<Self>) {
        let api = crate::application(cx);
        let mut state = visit.pgc().borrow_mut();
        let reader = BrowseIdentity::recommendations(cx).reader(&api);
        let snapshot = snapshots::SCHEDULE.for_reader(reader.as_ref().ok().and_then(Reader::uid));
        let (hydrated, fetch) = state.schedule.days.begin(
            mode,
            || {
                reader
                    .as_ref()
                    .map_or(SnapshotLookup::Miss, |_| snapshot.read(api.snapshots()))
            },
            |days| days,
        );
        if hydrated {
            state.schedule.sync_selection();
            cx.notify();
        }
        if !fetch {
            return;
        }

        let target = Rc::downgrade(visit);
        let revision = api.snapshots().revision();
        let task = cx.spawn(async move |view, cx| {
            let request = api.clone();
            let result = cx
                .background_executor()
                .spawn_read(Priority::page(hydrated), async move {
                    request.season_directory().pgc_schedule(reader?.cookie().as_ref())
                })
                .await;
            let Some(target) = target.upgrade() else {
                return;
            };
            let _ = view.update(cx, |_, cx| {
                if let Ok(days) = &result {
                    snapshot.write_at(api.snapshots(), revision, days);
                }
                let mut state = target.pgc().borrow_mut();
                let PgcBrowse { schedule, grid_reveal, mode, .. } = &mut *state;
                if *mode == Mode::Schedule
                    && let Ok(days) = &result
                    && let Some(previous) = schedule.selected_day()
                {
                    let next = Schedule::pick_day(schedule.selected, days);
                    if let Some(next) = next.filter(|next| next.timestamp == previous.timestamp) {
                        if next.cards != previous.cards {
                            retain_posters(
                                &mut grid_reveal.get_mut().covers,
                                &previous.cards,
                                &next.cards,
                            );
                        }
                    } else {
                        *grid_reveal.get_mut() = PgcGridReveal::default();
                    }
                }
                if schedule.days.finish(result) {
                    schedule.sync_selection();
                    cx.notify();
                }
            });
        });
        if state.schedule.days.track(task) {
            cx.notify();
        }
    }

    pub(crate) fn anime_shortcut_tabs(&self, cx: &Context<Self>) -> Vec<ToolbarTab> {
        self.pgc_shortcut_tabs(BrowseKind::Anime, cx)
    }

    pub(crate) fn film_shortcut_tabs(&self, cx: &Context<Self>) -> Vec<ToolbarTab> {
        self.pgc_shortcut_tabs(BrowseKind::Film, cx)
    }

    fn pgc_shortcut_tabs(&self, kind: BrowseKind, cx: &Context<Self>) -> Vec<ToolbarTab> {
        let active = self.browse_subpage();
        let Some(page) = self.pgc_page() else {
            return Vec::new();
        };
        let tabs = page.pgc().borrow().toolbar_tabs(kind);
        tabs.into_iter()
            .map(|(tab, label)| {
                ToolbarTab::new(label, Some(tab) == active, Self::select_browse_tab(page, tab, cx))
            })
            .collect()
    }

    fn select_pgc_tab(
        &self,
        tab: BrowseSubpage,
        cx: &Context<Self>,
    ) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
        let visit = self.pgc_page().map(Rc::downgrade);
        cx.listener(move |view, _, window, cx| {
            if visit.as_ref().and_then(|visit| view.active_page(visit)).is_some() {
                view.open_subpage(Subpage::Browse(tab), window, cx);
            }
        })
    }

    pub(crate) fn refresh_pgc(&mut self, kind: BrowseKind, cx: &mut Context<Self>) {
        let Some(page) = self.pgc_page().cloned() else {
            return;
        };
        let mode = page.pgc().borrow().mode;
        self.ensure_pgc_follows(true, cx);
        match mode {
            Mode::Cards(CardList::Follows) => {}
            Mode::Cards(CardList::Index) => Self::load_pgc_filters(&page, kind, LoadMode::Refresh, cx),
            Mode::Cards(list) => Self::load_pgc_head(&page, kind, list, LoadMode::Refresh, cx),
            Mode::Schedule => Self::load_pgc_schedule(&page, LoadMode::Refresh, cx),
        }
    }

    pub(crate) fn pgc_grid_available(&self, kind: BrowseKind, command: GridCommand) -> bool {
        let Some(page) = self.pgc_page() else {
            return false;
        };
        let state = page.pgc().borrow();
        match command {
            GridCommand::Top => true,
            GridCommand::PreviousCategory | GridCommand::NextCategory => {
                state.mode == Mode::Schedule
                    || (kind == BrowseKind::Film && state.mode == Mode::Cards(CardList::Index))
            }
            _ => state.keyboard.borrow().has_items(),
        }
    }

    pub(crate) fn navigate_pgc_grid(
        &mut self,
        kind: BrowseKind,
        command: GridCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(page) = self.pgc_page().cloned() else {
            return false;
        };
        match command {
            GridCommand::Top => {
                page.pgc().borrow().keyboard.borrow_mut().clear();
                page.reset_scroll();
            }
            GridCommand::PreviousCategory | GridCommand::NextCategory => {
                let mut state = page.pgc().borrow_mut();
                let next = command == GridCommand::NextCategory;
                match state.mode {
                    Mode::Cards(CardList::Index) if kind == BrowseKind::Film => {
                        let item =
                            adjacent_category(&FilmTab::CATEGORIES, state.index.film_category, next);
                        drop(state);
                        if let Some(item) = item {
                            self.open_subpage(
                                Subpage::Browse(BrowseSubpage::Film(FilmTab::Category(item))),
                                window,
                                cx,
                            );
                        }
                    }
                    Mode::Schedule => {
                        if let (Some(active), Read::Ready(days)) =
                            (state.schedule.selected, &state.schedule.days.read)
                        {
                            let dates: Vec<_> = days.iter().map(|day| day.timestamp).collect();
                            if let Some(date) = adjacent_category(&dates, active, next) {
                                state.schedule.selected = Some(date);
                                state.keyboard.get_mut().clear();
                                *state.grid_reveal.get_mut() = PgcGridReveal::default();
                                page.reset_scroll();
                            }
                        }
                    }
                    _ => return false,
                }
            }
            _ => {
                let state = page.pgc().borrow();
                let following = state.mode == Mode::Cards(CardList::Follows);
                let mut keyboard = state.keyboard.borrow_mut();
                keyboard.sync_focus(window);
                if command == GridCommand::QuickLook {
                    let Some(target) = keyboard.pointed_or_active() else {
                        return false;
                    };
                    let rows = self.pgc_rows(kind, &state);
                    let Some(index) = rows.targets().position(|key| key == target) else {
                        return false;
                    };
                    let Some(cover) = rows.preview(index).quick_look(&page, kind, cx)(cx) else {
                        return false;
                    };
                    window.prevent_default();
                    window.dispatch_action(Box::new(CoverActivation::Open(cover)), cx);
                    return true;
                }
                let target = keyboard.navigate(command);
                let Some(target) = target
                    .filter(|target| self.pgc_rows(kind, &state).targets().any(|key| key == *target))
                else {
                    return false;
                };
                drop(keyboard);
                drop(state);
                match command {
                    GridCommand::Open if following => {
                        if let SeasonLink::Season(id) = target {
                            self.activate_follow(kind, id, FollowAction::Resume, window, cx);
                        }
                    }
                    GridCommand::Open => {
                        self.open_playback_link(PlaybackLink::Season(target, None), None, window, cx);
                    }
                    GridCommand::OpenInNewWindow => {
                        if let Some(link) = LinkTarget::parse(&target.address()) {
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

    pub(crate) fn pgc_contents(
        &self,
        kind: BrowseKind,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let Some(page) = self.pgc_page() else {
            return div();
        };
        let state = page.pgc().borrow();
        let row_count = {
            let rows = self.pgc_rows(kind, &state);
            state.keyboard.borrow_mut().layout(rows.targets());
            rows.len()
        };
        match state.mode {
            Mode::Cards(CardList::Index) => {
                let (controls, contents) = match &state.index.filters.read {
                    Read::Ready(filters) => (
                        Some(self.pgc_index_controls(
                            page,
                            kind,
                            state.index_category(kind),
                            filters,
                            palette,
                            cx,
                        )),
                        self.pgc_card_list(kind, CardList::Index, grid, palette, window, cx),
                    ),
                    status => (None, self.pgc_index_notice(page, kind, status, palette, cx)),
                };
                let sections = match kind {
                    BrowseKind::Film => BrowseSections::tabbed(
                        self.film_index_header(page, state.index.film_category, controls, palette, cx),
                        palette,
                    ),
                    BrowseKind::Anime => controls.map_or_else(BrowseSections::new, |controls| {
                        BrowseSections::tabbed(controls, palette)
                    }),
                };
                sections.render().child(contents)
            }
            Mode::Cards(CardList::Follows) => {
                self.follow_contents(kind, row_count, grid, palette, window, cx)
            }
            Mode::Cards(CardList::Recommendations) if kind == BrowseKind::Anime => BrowseSections::new()
                .render()
                .children(self.continue_following(grid, palette, window, cx))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(self.anime_section_header(
                            "featured-recommendations-all",
                            "精选推荐",
                            "查看全部",
                            CardList::Index,
                            palette,
                            cx,
                        ))
                        .child(self.pgc_card_list(
                            kind,
                            CardList::Recommendations,
                            grid,
                            palette,
                            window,
                            cx,
                        )),
                ),
            Mode::Cards(list) => BrowseSections::new()
                .render()
                .child(self.pgc_card_list(kind, list, grid, palette, window, cx)),
            Mode::Schedule => self.pgc_schedule(page, &state.schedule, grid, palette, window, cx),
        }
    }

    fn film_index_header(
        &self,
        page: &Rc<PageState>,
        selected: FilmCategory,
        controls: Option<FilterBar>,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let tabs = Tabs::new("film-category-tabs").flex().items_center().gap_1().children(
            FilmTab::CATEGORIES.into_iter().enumerate().map(|(index, category)| {
                let tab = BrowseSubpage::Film(FilmTab::Category(category));
                sub_tab(
                    ("film-category", index),
                    category.label(),
                    None,
                    category == selected,
                    palette,
                )
                .on_click(Self::select_browse_tab(page, tab, cx))
                .into_tab()
            }),
        );
        let has_filters = controls.is_some();
        let controls = controls.unwrap_or_else(|| FilterBar::scrolling(FILM_INDEX_FILTERS_ID, palette));
        let leading = div()
            .flex()
            .items_center()
            .gap_2()
            .child(tabs)
            .when(has_filters, |group| {
                group
                    .pr_1()
                    .child(div().h(rems(1.1)).w(px(1.)).bg(palette.panel_border()))
            });
        div().min_w_0().child(controls.leading_filter(leading))
    }

    fn anime_section_header(
        &self,
        id: &'static str,
        title: &'static str,
        link: &'static str,
        list: CardList,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
            .child(
                section_more_link(id, link, palette, cx)
                    .on_click(self.select_pgc_tab(BrowseSubpage::Anime(Mode::Cards(list)), cx)),
            )
    }

    fn pgc_card_list(
        &self,
        kind: BrowseKind,
        list: CardList,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let Some(page) = self.pgc_page() else {
            return div();
        };
        let pgc = page.pgc().borrow();
        let state = pgc.cards(list);
        let empty = state.cards.is_empty();
        let footer = match &state.status {
            AppendPage::Available(_) | AppendPage::Loading { .. } if empty => {
                Some(ui::notice(palette, "正在加载…", None).into_any_element())
            }
            AppendPage::Loading { .. } => Some(ui::append_loading(cx).into_any_element()),
            AppendPage::Failed { error, .. } => {
                let visit = Rc::downgrade(page);
                let retry = ui::button("pgc-load-cards", "重新加载", false).on_click(cx.listener(
                    move |view, _, _, cx| {
                        if let Some(page) = view.active_page(&visit) {
                            Self::load_pgc_cards(&page, kind, list, cx);
                        }
                    },
                ));
                Some(
                    ui::notice(palette, "列表加载失败", Some(&error.to_string()))
                        .child(retry)
                        .into_any_element(),
                )
            }
            AppendPage::LoginRequired => None,
            AppendPage::Finished if empty => {
                let label = match list {
                    CardList::Recommendations => "暂无推荐作品",
                    CardList::Follows => match kind {
                        BrowseKind::Anime => "暂无追番",
                        BrowseKind::Film => "暂无追剧",
                    },
                    CardList::Index => "没有符合条件的作品",
                };
                Some(ui::notice(palette, label, None).into_any_element())
            }
            AppendPage::Available(_) | AppendPage::Finished => None,
        };
        let body = div()
            .flex()
            .flex_col()
            .gap_3()
            .when(!empty, |section| {
                section.child(self.pgc_grid(kind, state.cards.len(), grid, palette, window, cx))
            })
            .children(footer);
        let Some(next) = state.status.available().filter(|_| !state.query_changed) else {
            return body;
        };
        let category = (list == CardList::Index).then(|| pgc.index_category(kind));
        self.on_list_near_bottom(
            body,
            PaginationTrigger::OneViewportBeforeBottom,
            cx,
            move |_, page, cx| {
                let state = page.pgc().borrow();
                let ready = state.mode == Mode::Cards(list)
                    && category.is_none_or(|category| category == state.index_category(kind))
                    && state.cards(list).status.available() == Some(next);
                drop(state);
                if ready {
                    Self::load_pgc_cards(page, kind, list, cx);
                }
            },
        )
    }

    fn pgc_index_notice(
        &self,
        page: &Rc<PageState>,
        kind: BrowseKind,
        status: &Read<IndexFilters>,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Div {
        let (loading, failed) = match kind {
            BrowseKind::Anime => ("正在加载索引…", "索引加载失败"),
            BrowseKind::Film => ("正在加载筛选…", "筛选加载失败"),
        };
        if let Read::Failed(error) = status {
            let visit = Rc::downgrade(page);
            ui::notice(palette, failed, Some(&error.to_string())).child(
                ui::button("pgc-filter-retry", "重新加载", false).on_click(cx.listener(
                    move |view, _, _, cx| {
                        if let Some(page) = view.active_page(&visit) {
                            Self::load_pgc_filters(&page, kind, LoadMode::Refresh, cx);
                        }
                    },
                )),
            )
        } else {
            ui::notice(palette, loading, None)
        }
    }

    fn pgc_index_controls(
        &self,
        page: &Rc<PageState>,
        kind: BrowseKind,
        category: IndexCategory,
        filters: &IndexFilters,
        palette: Palette,
        cx: &Context<Self>,
    ) -> FilterBar {
        let view = cx.weak_entity();
        let visit = Rc::downgrade(page);
        let edit: EditIndex = Rc::new(move |edit, cx| {
            let _ = view.update(cx, |view, cx| {
                if let Some(page) = view.active_page(&visit) {
                    Self::edit_pgc_index(&page, kind, category, edit, cx);
                }
            });
        });
        let mut visible = Vec::new();
        let mut hidden = Vec::new();
        let mut hidden_active = 0;
        let mut can_reset = false;
        let mut sort = None;
        for (index, filter) in filters.groups().iter().enumerate() {
            let choices = IndexChoices::new(index, filter);
            let field = filter.field();
            if matches!(field, IndexField::Order) {
                let edit = edit.clone();
                sort = Some(
                    sort_select("pgc-index-sort", &filter.selected_option().name, palette, cx)
                        .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                            choices.menu(menu, &edit)
                        })
                        .into_any_element(),
                );
                continue;
            }
            let name = if matches!(field, IndexField::Version) {
                "版本"
            } else {
                filter.name()
            };
            let selection = FilterSelection::Value {
                name,
                selected: filter.active_option().map(|option| option.name.as_str()),
            };
            let active = selection.active();
            can_reset |= active;
            let position = match (kind, field) {
                (BrowseKind::Film, _) => index,
                (_, IndexField::Region) => 0,
                (_, IndexField::Style) => 1,
                (_, IndexField::Year) => 2,
                (_, IndexField::Status) => 3,
                _ => {
                    hidden_active += usize::from(active);
                    hidden.push((selection.label(), choices));
                    continue;
                }
            };
            let edit = edit.clone();
            visible.push((
                position,
                filter_select(("pgc-filter", index), selection, palette, cx)
                    .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                        choices.menu(menu, &edit)
                    })
                    .into_any_element(),
            ));
        }
        visible.sort_by_key(|(position, _)| *position);
        let more = (!hidden.is_empty()).then(|| {
            let edit = edit.clone();
            filter_select("pgc-more-filters", FilterSelection::More(hidden_active), palette, cx)
                .dropdown_menu_with_anchor(Anchor::TopCenter, move |mut menu, window, cx| {
                    for (label, choices) in &hidden {
                        let choices = choices.clone();
                        let edit = edit.clone();
                        menu = menu.submenu(label.clone(), window, cx, move |menu, _, _| {
                            choices.menu(menu, &edit)
                        });
                    }
                    menu
                })
                .into_any_element()
        });
        let reset = can_reset.then(|| {
            reset_filters("pgc-reset-filters", palette, cx)
                .on_click(move |_, _, cx| edit(IndexEdit::Reset, cx))
                .into_any_element()
        });
        let id = match kind {
            BrowseKind::Anime => "anime-index-filters",
            BrowseKind::Film => FILM_INDEX_FILTERS_ID,
        };
        FilterBar::scrolling(id, palette)
            .filters(visible.into_iter().map(|(_, control)| control).chain(more))
            .actions(reset.into_iter().chain(sort))
    }

    fn edit_pgc_index(
        page: &Rc<PageState>,
        kind: BrowseKind,
        category: IndexCategory,
        edit: IndexEdit,
        cx: &mut Context<Self>,
    ) {
        let mut state = page.pgc().borrow_mut();
        if state.mode != Mode::Cards(CardList::Index) || state.index_category(kind) != category {
            return;
        }
        let Read::Ready(filters) = &mut state.index.filters.read else {
            return;
        };
        let changed = match edit {
            IndexEdit::Select { group, option } => filters.select(group, option),
            IndexEdit::Reset => filters.reset(),
        };
        if changed {
            state.index.cards = PagedCards::default();
            *state.grid_reveal.get_mut() = PgcGridReveal::default();
            drop(state);
            page.reset_scroll();
            Self::load_pgc_head(page, kind, CardList::Index, LoadMode::Open, cx);
        }
    }

    fn pgc_schedule(
        &self,
        page: &Rc<PageState>,
        state: &Schedule,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let refresh = || {
            let visit = Rc::downgrade(page);
            ui::button("pgc-refresh-schedule", "刷新时间表", false).on_click(cx.listener(
                move |view, _, _, cx| {
                    if let Some(page) = view.active_page(&visit) {
                        Self::load_pgc_schedule(&page, LoadMode::Refresh, cx);
                    }
                },
            ))
        };
        let Read::Ready(days) = &state.days.read else {
            let notice = match &state.days.read {
                Read::Failed(error) => {
                    ui::notice(palette, "时间表加载失败", Some(&error.to_string())).child(refresh())
                }
                _ => ui::notice(palette, "正在加载时间表…", None),
            };
            return BrowseSections::new().render().child(notice);
        };
        let contents = match state.selected_day() {
            Some(day) if !day.cards.is_empty() => {
                self.pgc_grid(BrowseKind::Anime, day.cards.len(), grid, palette, window, cx)
            }
            Some(_) => ui::notice(palette, "当天暂无更新", None),
            None => ui::notice(palette, "暂无更新日期", None),
        };
        let visit = Rc::downgrade(page);
        let dates = sub_tab_bar(
            "pgc-schedule-dates",
            days.iter().map(|day| {
                let timestamp = day.timestamp;
                let weekday = match day.weekday {
                    1 => "周一",
                    2 => "周二",
                    3 => "周三",
                    4 => "周四",
                    5 => "周五",
                    6 => "周六",
                    7 => "周日",
                    _ => "",
                };
                let label = format!("{} {}", day.date, if day.today { "今天" } else { weekday });
                sub_tab(
                    ("pgc-schedule-date", timestamp),
                    label,
                    None,
                    Some(timestamp) == state.selected,
                    palette,
                )
                .on_click(cx.listener({
                    let visit = visit.clone();
                    move |view, _, _, cx| {
                        let Some(page) = view.active_page(&visit) else {
                            return;
                        };
                        let mut state = page.pgc().borrow_mut();
                        if state.schedule.selected == Some(timestamp) {
                            return;
                        }
                        state.schedule.selected = Some(timestamp);
                        state.keyboard.get_mut().clear();
                        *state.grid_reveal.get_mut() = PgcGridReveal::default();
                        page.reset_scroll();
                        cx.notify();
                    }
                }))
            }),
            palette,
            StripPlacement::InPage,
        );
        BrowseSections::tabbed(dates, palette).render().child(contents)
    }

    fn pgc_grid(
        &self,
        kind: BrowseKind,
        count: usize,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let scale = self.settings.scale();
        let Some(page) = self.pgc_page() else {
            return div();
        };
        let state = page.pgc().borrow();
        let style = PgcCardStyle::new(kind, grid, scale, window);
        let visit = Rc::downgrade(page);
        let view = cx.weak_entity();
        div().w_full().child(
            grid.visible_rows(count, style.layout.height(), scale, window, move |rows, window, cx| {
                view.update(cx, |view, cx| {
                    let Some(page) = view.active_page(&visit) else {
                        return Vec::new();
                    };
                    let state = page.pgc().borrow();
                    let mut keyboard = state.keyboard.borrow_mut();
                    keyboard.retain_visible_focus(rows.card_range(), window);
                    if rows.is_empty() {
                        return Vec::new();
                    }
                    let cards = view.pgc_rows(kind, &state);
                    let follow_revision = matches!(cards, PgcRows::Following(_))
                        .then(|| view.pgc_library.cover_revision(style.kind));
                    let mut covers = state.grid_reveal.borrow_mut();
                    covers.prepare(cards.len(), follow_revision);
                    let cover = |index| cards.card(index).cover.as_ref();
                    rows.preload_covers(style.layout.cover, style.cover_style(), cover, window, cx);
                    let batch = covers.covers.prepare(
                        rows.cover_viewport(style.layout.cover, &page.scroll),
                        style.cover_style(),
                        |index| (index, cover(index)),
                        window,
                        cx,
                    );
                    rows.render(|index| {
                        let preview = cards.preview(index);
                        let card = preview.card();
                        let selected = keyboard.active() == Some(&card.target);
                        let tile = div()
                            .id(("pgc-card-menu", index))
                            .relative()
                            .child(ui::wallpaper::card_background(palette))
                            .child(
                                Self::pgc_card(
                                    &page,
                                    ("pgc-card", index),
                                    &preview,
                                    PgcPoster::Grid { batch: &batch, index },
                                    style,
                                    palette,
                                    cx,
                                )
                                .track_focus(&keyboard.card_focus(&card.target, cx)),
                            )
                            .when(selected, |card| card.child(selection_outline(palette)));
                        let tile = keyboard.track_hover(tile, card.target);
                        if let PgcCardPreview::Following(item, _) = preview {
                            let visit = Rc::downgrade(&page);
                            let id = item.id;
                            let kind = style.kind;
                            let menu = view.follow_menu(item, kind, cx);
                            let control_size = px(26. * scale);
                            let control_border = white().opacity(0.5);
                            let control_colors = ButtonCustomVariant::new(cx)
                                .color(control_border)
                                .foreground(white())
                                .hover(black().opacity(0.88))
                                .active(black().opacity(0.94));
                            let hover_button = |id, icon, label| {
                                ui::page::icon_button(id, icon, label)
                                    .custom(control_colors)
                                    .outline()
                                    .p_0()
                                    .size(control_size)
                                    .bg(black().opacity(0.76))
                                    .border_color(control_border)
                            };
                            tile.group("follow-card")
                                .child(
                                    div()
                                        .id("follow-card-actions")
                                        .absolute()
                                        .right_2()
                                        .top(style.layout.cover - control_size - px(16. * scale))
                                        .flex()
                                        .gap_1()
                                        .opacity(if selected || window.last_input_was_touch() {
                                            1.
                                        } else {
                                            0.
                                        })
                                        .group_hover("follow-card", |controls| controls.opacity(1.))
                                        .child(
                                            hover_button("follow-play", IconName::Play, "继续观看")
                                                .on_click(cx.listener(move |view, _, window, cx| {
                                                    if view.active_page(&visit).is_some() {
                                                        view.activate_follow(
                                                            kind,
                                                            id,
                                                            FollowAction::Resume,
                                                            window,
                                                            cx,
                                                        );
                                                    }
                                                })),
                                        )
                                        .child(
                                            hover_button("follow-menu", IconName::Ellipsis, "管理追番")
                                                .dropdown_menu_with_anchor(
                                                    Anchor::TopCenter,
                                                    view.follow_menu(item, kind, cx),
                                                ),
                                        ),
                                )
                                .context_menu(menu)
                                .into_any_element()
                        } else {
                            let target = card.target;
                            tile.context_menu(copy_link_menu(move || target.address()))
                                .into_any_element()
                        }
                    })
                })
                .unwrap_or_default()
            })
            .keyboard(0, &page.scroll, &mut state.keyboard.borrow_mut()),
        )
    }

    fn pgc_rows<'a>(&'a self, kind: BrowseKind, state: &'a PgcBrowse) -> PgcRows<'a> {
        if state.mode == Mode::Cards(CardList::Follows) {
            PgcRows::Following(self.pgc_library.visible(kind, self.settings.pgc_follow_filter))
        } else if state.mode == Mode::Schedule {
            PgcRows::Scheduled(state.active_cards(), &self.pgc_library)
        } else {
            PgcRows::Cards(state.active_cards())
        }
    }

    fn pgc_card(
        page: &Rc<PageState>,
        id: impl Into<ElementId>,
        preview: &PgcCardPreview<'_>,
        cover: PgcPoster<'_>,
        style: PgcCardStyle,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Button {
        let PgcCardStyle { kind, scale, layout, .. } = style;
        let card = preview.card();
        let compact = matches!(preview, PgcCardPreview::Following(_, FollowCardPresentation::Compact));
        let (followed, details) = match preview {
            PgcCardPreview::Following(item, presentation) => {
                (Some(*item), follow_details(item, kind, *presentation))
            }
            _ => (None, compact_pgc_details(&card.details, kind)),
        };
        let play = preview.play(page, kind, cx);
        let quick_look = preview.quick_look(page, kind, cx);
        let callout = match preview {
            PgcCardPreview::Following(item, _) if item.has_update() => Some(item.latest.map_or_else(
                || "新".into(),
                |latest| format!("更新至第{latest}{}", episode_unit(kind)),
            )),
            PgcCardPreview::Scheduled(_, true) => Some("已追番".into()),
            _ => None,
        };
        let badge = card
            .badge
            .as_ref()
            .map(|label| div().absolute().top_2().right_2().child(style.badge(label, palette)));
        let callout = callout.map(|label| {
            div().absolute().top_2().left_2().child(
                ui::badge(palette, label, None, false)
                    .bg(rgb(palette.primary_fill()))
                    .text_color(rgb(palette.on_accent())),
            )
        });
        let progress = followed
            .filter(|item| item.status == FollowStatus::Watching && !item.is_complete())
            .and_then(FollowedSeason::completion)
            .map(|progress| {
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(3.))
                    .bg(black().opacity(0.6))
                    .child(div().h_full().w(relative(progress)).bg(rgb(palette.primary_fill())))
            });
        let title = card.title.clone();
        let subtitle = details.clone();
        let content = move |tile: CoverTile| {
            let poster = tile
                .image
                .on_mouse_down(gpui_kit::MouseButton::Left, move |event, window, cx| {
                    if let Some(cover) = quick_look(cx) {
                        window
                            .dispatch_action(Box::new(CoverActivation::Hold(cover, event.position)), cx);
                    }
                })
                .relative()
                .w_full()
                .h(layout.cover)
                .rounded(style.radius())
                .overflow_hidden()
                .children(
                    [badge, callout, progress]
                        .into_iter()
                        .flatten()
                        .map(|overlay| overlay.opacity(tile.visual.opacity)),
                )
                .child(ui::CoverOutline(style.radius()));
            div()
                .w_full()
                .flex()
                .flex_col()
                .child(poster)
                .child(
                    div()
                        .w_full()
                        .opacity(tile.visual.text)
                        .mt(layout.gap)
                        .h(layout.title)
                        .text_size(px(14. * scale))
                        .font_weight(FontWeight::MEDIUM)
                        .truncate()
                        .line_height(layout.title)
                        .child(title),
                )
                .child(
                    div()
                        .opacity(tile.visual.text)
                        .mt(layout.metadata_gap)
                        .when(compact, |subtitle| subtitle.min_h(layout.metadata).w_full())
                        .when(!compact, |subtitle| subtitle.h(layout.metadata).truncate())
                        .text_size(px(12. * scale))
                        .line_height(layout.metadata)
                        .text_color(rgb(palette.muted))
                        .child(subtitle),
                )
        };
        Button::new(id)
            .ghost()
            .p_0()
            .h_auto()
            .w_full()
            .min_w_0()
            .accessibility_label(if followed.is_some() && !details.is_empty() {
                format!("{}，{details}", card.title)
            } else {
                card.title.clone()
            })
            .when(followed.is_none() && kind == BrowseKind::Anime, |button| {
                let tooltip = if details.is_empty() {
                    card.title.clone()
                } else {
                    format!("{}\n{details}", card.title)
                };
                button.tooltip(tooltip)
            })
            .child(match cover {
                PgcPoster::Grid { batch, index } => {
                    content(batch.render(index, card.cover.as_ref(), cx))
                }
                PgcPoster::Rail { batch, index } => {
                    let url = card.cover.clone();
                    div()
                        .w_full()
                        .h(layout.height())
                        .child(ui::deferred_cover(move |_, _, cx| {
                            let tile = match batch.get() {
                                Some(batch) => batch.render(index, url.as_ref(), cx),
                                None => CoverTile {
                                    image: style.cover_style().fallback(url.as_ref()),
                                    visual: CoverVisual::EMPTY,
                                },
                            };
                            content(tile)
                        }))
                }
            })
            .on_click(play)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn featured_snapshot_skips_fresh_fetch_and_an_unchanged_head_keeps_appended_cards() {
        use ui_core::snapshot::fixtures::Snapshots;

        let card = |id: std::num::NonZeroU64| PgcCard {
            target: SeasonLink::Season(id),
            season_id: Some(id),
            title: id.to_string(),
            cover: None,
            badge: None,
            details: Vec::new(),
        };
        let first = || CardPage {
            cards: vec![card(std::num::NonZeroU64::MIN)],
            has_next: true,
        };
        let request = CardRequest::Recommendations(BrowseKind::Anime);
        let store = Snapshots::default();
        let owner = Some(std::num::NonZeroU64::MIN);
        request.write_snapshot(&store, owner, 0, &first());
        for other in [None, Some(std::num::NonZeroU64::MAX)] {
            assert!(matches!(
                request.read_snapshot(&store, other),
                app_core::snapshots::SnapshotLookup::Miss
            ));
        }
        let (cached, fetch) = LoadMode::Open.plan(|| request.read_snapshot(&store, owner));
        assert!(!fetch);
        let mut cards = PagedCards::default();
        assert!(cards.replace_head(cached.unwrap(), None));
        cards.cards.push(card(std::num::NonZeroU64::MAX));
        cards.status = AppendPage::Finished;
        assert!(!cards.replace_head(first(), None));
        assert_eq!(cards.cards.len(), 2);
        assert!(matches!(cards.status, AppendPage::Finished));

        let store = Snapshots::stale();
        request.write_snapshot(&store, None, 0, &first());
        let (cached, fetch) = LoadMode::Open.plan(|| request.read_snapshot(&store, None));
        assert!(cached.is_some() && fetch);
        let (cached, fetch) = LoadMode::Refresh.plan::<CardPage>(|| panic!());
        assert!(cached.is_none() && fetch);
    }

    #[test]
    fn default_index_cards_are_not_reused_after_the_default_query_changes() {
        use ui_core::snapshot::fixtures::Snapshots;
        use app_core::pgc_browse::{IndexCategory, IndexField, IndexFilters, IndexGroup, IndexOption};

        let filters = |keyword: &str| {
            IndexFilters(vec![
                IndexGroup::new(
                    "排序".into(),
                    IndexField::Order,
                    vec![IndexOption {
                        name: "默认".into(),
                        keyword: keyword.into(),
                        sort: None,
                    }],
                )
                .unwrap(),
            ])
        };
        let store = Snapshots::default();
        let request = CardRequest::Index(IndexCategory::Anime, filters("1"));
        request.write_snapshot(&store, None, 0, &CardPage { cards: Vec::new(), has_next: false });
        assert!(matches!(
            request.read_snapshot(&store, None),
            app_core::snapshots::SnapshotLookup::Fresh(_)
        ));
        let changed = CardRequest::Index(IndexCategory::Anime, filters("2"));
        assert!(matches!(
            changed.read_snapshot(&store, None),
            app_core::snapshots::SnapshotLookup::Miss
        ));
    }

    use super::{
        AppendPage, BrowseKind, BrowseSubpage, CardPage, CardRequest, FilmCategory, FilmTab, LoadMode,
        PagedCards, PgcBrowse, PgcCard, SeasonLink, compact_pgc_details,
    };

    #[test]
    fn anime_toolbar_tabs_match_the_shortcut_order() {
        use super::{CardList, Mode};

        assert_eq!(
            PgcBrowse::default().toolbar_tabs(BrowseKind::Anime),
            [
                (BrowseSubpage::Anime(Mode::Cards(CardList::Recommendations)), "精选"),
                (BrowseSubpage::Anime(Mode::Cards(CardList::Follows)), "我的追番"),
                (BrowseSubpage::Anime(Mode::Schedule), "时间表"),
                (BrowseSubpage::Anime(Mode::Cards(CardList::Index)), "全部番剧"),
            ],
        );
    }

    #[test]
    fn film_library_toolbar_tab_targets_the_remembered_category() {
        let mut state = PgcBrowse::default();
        let expected_tabs = |category| {
            [
                (BrowseSubpage::Film(FilmTab::Featured), "精选"),
                (BrowseSubpage::Film(FilmTab::Following), "我的追剧"),
                (BrowseSubpage::Film(FilmTab::Category(category)), "全部影视"),
            ]
        };
        assert_eq!(state.toolbar_tabs(BrowseKind::Film), expected_tabs(FilmCategory::Movie),);

        for category in FilmTab::CATEGORIES {
            let library = FilmTab::Category(category);
            state.select_film_tab(library);
            for tab in [FilmTab::Featured, FilmTab::Following, library] {
                state.select_film_tab(tab);
                let tabs = state.toolbar_tabs(BrowseKind::Film);
                assert_eq!(tabs, expected_tabs(category));
                let selected = tabs
                    .iter()
                    .position(|(target, _)| *target == BrowseSubpage::Film(state.film_tab()));
                assert_eq!(
                    selected,
                    match tab {
                        FilmTab::Featured => Some(0),
                        FilmTab::Following => Some(1),
                        FilmTab::Category(_) => Some(2),
                    }
                );
            }
        }
    }

    #[test]
    fn poster_targets_and_previews_preserve_season_and_episode_identity() {
        use super::{PgcCard, PgcCardPreview, PgcLibrary, PgcRows, SeasonLink};
        use std::num::NonZeroU64;
        let id = NonZeroU64::MIN;
        let targets = [SeasonLink::Episode(id), SeasonLink::Season(id), SeasonLink::Episode(id)];
        let cards = targets.map(|target| PgcCard {
            target,
            season_id: Some(id),
            title: String::new(),
            cover: None,
            badge: None,
            details: Vec::new(),
        });
        let library = PgcLibrary::default();
        for rows in [PgcRows::Cards(&cards), PgcRows::Scheduled(&cards, &library)] {
            assert!(rows.targets().eq(targets));
            for i in [2, 0, 1] {
                assert!(std::ptr::eq(rows.preview(i).card(), &cards[i]));
            }
        }
        assert!(matches!(
            PgcRows::Scheduled(&cards, &library).preview(0),
            PgcCardPreview::Scheduled(_, false)
        ));
    }

    #[test]
    fn anime_details_keep_dates_and_episode_information() {
        assert_eq!(
            compact_pgc_details(&["2021年12月25日上映 · 9.6亿次播放".into()], BrowseKind::Anime,),
            "2021年12月25日上映 · 9.6亿播放",
        );
        assert_eq!(
            compact_pgc_details(
                &["19:30".into(), "第12话".into(), "延期至1月6日".into()],
                BrowseKind::Anime,
            ),
            "19:30 · 第12话 · 延期至1月6日",
        );
    }

    #[test]
    fn film_details_fit_a_short_metadata_line() {
        assert_eq!(
            compact_pgc_details(&["2021年12月25日上映 · 837.4万追剧".into()], BrowseKind::Film),
            "2021 · 837.4万追剧",
        );
        assert_eq!(
            compact_pgc_details(&["全16集".into(), "9.6亿次播放".into()], BrowseKind::Film),
            "全16集 · 9.6亿播放",
        );
        assert_eq!(
            compact_pgc_details(&["看到第3集".into(), "尚未上映".into()], BrowseKind::Film),
            "看到第3集 · 尚未上映",
        );
    }
}
