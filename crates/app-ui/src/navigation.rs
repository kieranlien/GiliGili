use ui_core::{playback::Departure, preferences::NavigationPrefs};

pub(crate) mod chrome;
mod inactive;
mod settings;
pub(crate) use settings::SettingsPanel;
mod privacy;
pub(crate) mod links;
mod returning;
mod snapshots;
mod session;
pub(crate) use session::Session;
mod subpages;
pub(crate) mod swipe;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    rc::Rc,
};

use app_core::comments::Source as CommentSource;
use gpui_kit::{App, Entity, Subscription};

use crate::{
    browse_nav::{BrowseSubpage, FilmTab, LiveTab, PgcMode},
    detail::{DetailView, DetailVisit},
};

pub(crate) use inactive::InactiveRoute;
pub(crate) use returning::PlaybackReturn;
pub(crate) use snapshots::{PageSnapshot, PageSnapshotCache};
pub(crate) use ui_core::navigation::{
    Destination, HomeTab, Library, MessageTab, MineTab, Page, PrimaryNavigationPosition, VisitKey,
};

use ui_kit::ui::ImageClaimScope;

const RECENT_VIEWS: usize = 6;
const MAX_VISITS: usize = 64;

pub(crate) type DetailSubscriptions = Rc<[Subscription; 7]>;

impl Route {
    pub(crate) fn image_claim_scope(&self) -> ImageClaimScope {
        match self {
            Route::Dynamics { .. }
            | Route::List(
                Page::Section(Destination::Live | Destination::Anime | Destination::Film),
                _,
            ) => ImageClaimScope::Frame,
            _ => ImageClaimScope::Visit,
        }
    }
}

#[derive(Clone)]
pub enum Route {
    List(Page, Rc<crate::PageState>),
    Comments {
        view: Entity<crate::comments::CommentsView>,
        visit: Rc<CommentsVisit>,
    },
    Article {
        view: Entity<crate::article_view::ArticleView>,
        _events: Rc<Subscription>,
    },
    PgcReviews(Entity<crate::pgc_reviews::PgcReviews>),
    Dynamics {
        view: Entity<crate::dynamics_view::DynamicsView>,
        _subscriptions: Rc<[Subscription; 2]>,
    },
    Space {
        view: Entity<crate::space_view::SpaceView>,
        _events: Rc<Subscription>,
    },
    Favorites {
        view: Entity<crate::favorites_view::FavoritesView>,
        _events: Rc<Subscription>,
        mine: Option<MineTab>,
    },
    Detail {
        view: Entity<DetailView>,
        _subscriptions: DetailSubscriptions,
    },
    Live {
        view: Entity<crate::live_view::LiveView>,
        _subscriptions: Rc<[Subscription; 2]>,
    },
    Archived(ArchivedRoute),
}

#[derive(Clone)]
pub(crate) enum ArchivedRoute {
    Detail(Rc<DetailVisit>),
    Live(crate::live_view::LiveVisit),
    Comments(Rc<CommentsVisit>),
    Inactive(Rc<InactiveRoute>),
}

pub(crate) struct CommentsVisit {
    pub source: CommentSource,
    pub url: url::Url,
}

impl Route {
    pub(crate) fn list_page(&self) -> Option<Page> {
        match self {
            Self::List(page, _) => Some(*page),
            Self::Archived(ArchivedRoute::Inactive(route)) => route.page(),
            _ => None,
        }
    }

    pub(crate) fn same_view(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::List(_, a), Self::List(_, b)) => Rc::ptr_eq(a, b),
            (Self::Article { view: a, .. }, Self::Article { view: b, .. }) => a == b,
            (Self::PgcReviews(a), Self::PgcReviews(b)) => a == b,
            (Self::Dynamics { view: a, .. }, Self::Dynamics { view: b, .. }) => a == b,
            (Self::Space { view: a, .. }, Self::Space { view: b, .. }) => a == b,
            (Self::Favorites { view: a, .. }, Self::Favorites { view: b, .. }) => a == b,
            _ => self.same_player(other),
        }
    }

    pub(crate) fn same_player(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Detail { view: a, .. }, Self::Detail { view: b, .. }) => a == b,
            (Self::Live { view: a, .. }, Self::Live { view: b, .. }) => a == b,
            _ => false,
        }
    }

    pub(crate) fn is_playback(&self) -> bool {
        matches!(
            self,
            Self::Detail { .. }
                | Self::Live { .. }
                | Self::Archived(ArchivedRoute::Detail(_) | ArchivedRoute::Live(_))
        )
    }

    fn destination(&self) -> Option<Destination> {
        match self {
            Self::List(page, _) => Some(page.destination()),
            Self::Favorites { mine: Some(_), .. } => Some(Destination::Me),
            Self::Live { .. } | Self::Archived(ArchivedRoute::Live(_)) => Some(Destination::Live),
            Self::Archived(ArchivedRoute::Inactive(route)) => route.destination(),
            Self::Dynamics { .. } => Some(Destination::Dynamics),
            _ => None,
        }
    }

    pub(crate) fn mine_tab(&self) -> Option<MineTab> {
        match self {
            Self::List(Page::Mine(tab), _) => Some(*tab),
            Self::Favorites { mine, .. } => *mine,
            Self::Archived(ArchivedRoute::Inactive(route)) => route.mine_tab(),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RouteEntry {
    Open,
    History,
    NewLive,
    NewDetail,
}

pub(crate) struct RouteTransition {
    departure: Departure,
    entry: RouteEntry,
}

impl RouteTransition {
    pub(crate) fn open(departure: Departure) -> Self {
        Self { departure, entry: RouteEntry::Open }
    }

    pub(crate) fn new_live() -> Self {
        Self {
            departure: Departure::Playback,
            entry: RouteEntry::NewLive,
        }
    }

    pub(crate) fn new_detail(departure: Departure) -> Self {
        Self { departure, entry: RouteEntry::NewDetail }
    }

    pub(crate) fn travel(history: &History, direction: isize, home_mini_player: bool) -> Option<Self> {
        let target = history.route_at_offset(direction)?;
        let departure = if target.is_playback() {
            Departure::Playback
        } else if target.same_view(history.current()) {
            Departure::SameView
        } else if let Some(page) = target.list_page() {
            Departure::to_page(page, home_mini_player)
        } else {
            Departure::Other
        };
        Some(Self { departure, entry: RouteEntry::History })
    }

    pub(crate) fn run<S, R>(
        self,
        state: &mut S,
        leave: impl FnOnce(&mut S, Departure, RouteEntry),
        change: impl FnOnce(&mut S) -> R,
        enter: impl FnOnce(&mut S, RouteEntry),
    ) -> R {
        leave(state, self.departure, self.entry);
        let result = change(state);
        enter(state, self.entry);
        result
    }
}

pub struct History {
    routes: VecDeque<Visit>,
    current: usize,
    next_visit_id: u64,
    previous_destination: Option<Destination>,
    recent: VecDeque<Route>,
    retained_pages: HashMap<Page, Rc<crate::PageState>>,
    live_tab: Option<LiveTab>,
    anime_tab: Option<PgcMode>,
    film_tab: Option<FilmTab>,
    dynamics_tab: Option<crate::dynamics_view::FeedTab>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Subpage {
    Settings(ui_settings::SettingsDetail),
    Browse(crate::browse_nav::BrowseSubpage),
    Search(app_core::search::Category),
    Dynamics(crate::dynamics_view::FeedTab),
    Mine(crate::mine::MineSubpage),
    Space(crate::space_view::SpaceSubpage),
}

impl Subpage {
    fn belongs_to(&self, route: &Route) -> bool {
        match (self, route) {
            (Self::Settings(_), Route::List(Page::Settings(_), _)) => true,
            (Self::Browse(tab), Route::List(page, _)) => *page == tab.page(),
            (Self::Search(_), Route::List(Page::Section(Destination::Search), _)) => true,
            (Self::Mine(tab), Route::List(Page::Mine(page), _)) => *page == tab.page(),
            (Self::Space(tab), Route::List(Page::Mine(MineTab::Media), _)) => tab.is_media(),
            (Self::Dynamics(_), Route::Dynamics { .. })
            | (Self::Space(_), Route::Space { .. } | Route::List(Page::Mine(MineTab::Profile), _)) => {
                true
            }
            _ => false,
        }
    }
}

struct Visit {
    id: u64,
    route: Route,
    subpage: Option<Subpage>,
}

impl History {
    pub fn new(route: Route) -> Self {
        let mut history = Self {
            routes: VecDeque::new(),
            current: 0,
            next_visit_id: 0,
            previous_destination: None,
            recent: VecDeque::new(),
            retained_pages: HashMap::new(),
            live_tab: None,
            anime_tab: None,
            film_tab: None,
            dynamics_tab: None,
        };
        history.push(route);
        history
    }

    pub fn current(&self) -> &Route {
        &self.routes[self.current].route
    }

    pub(crate) fn current_visit_id(&self) -> u64 {
        self.routes[self.current].id
    }

    pub(crate) fn contains_visit(&self, id: u64) -> bool {
        self.routes.binary_search_by_key(&id, |visit| visit.id).is_ok()
    }

    pub(crate) fn replace_current(&mut self, route: Route) {
        let route = self.retain_page(route);
        self.routes[self.current].route = route;
    }

    pub(crate) fn archive(&mut self, id: u64, route: ArchivedRoute) {
        if let Ok(index) = self.routes.binary_search_by_key(&id, |visit| visit.id) {
            self.routes[index].route = Route::Archived(route);
        }
    }

    pub(crate) fn leave_browse(&mut self, route: &Route, cx: &App) {
        match route {
            Route::List(Page::Home(_) | Page::Mine(MineTab::Media | MineTab::Profile), _) => return,
            Route::List(Page::Messages(_) | Page::Settings(_), _) => {
                self.archive_inactive(route, cx);
                return;
            }
            _ => {}
        }
        if ui_core::services::CachePolicy::constrained(cx) {
            self.archive_inactive(route, cx);
            return;
        }
        self.recent.retain(|entry| !entry.same_view(route));
        self.recent.push_back(route.clone());
        if self.recent.len() > RECENT_VIEWS
            && let Some(old) = self.recent.pop_front()
        {
            self.archive_inactive(&old, cx);
        }
    }

    pub(crate) fn discard_recent(&mut self, cx: &App) {
        while let Some(old) = self.recent.pop_front() {
            if !old.same_view(self.current()) {
                self.archive_inactive(&old, cx);
            }
        }
    }

    pub(crate) fn recent_page(&self, target: Page) -> Option<Rc<crate::PageState>> {
        if !matches!(
            target,
            Page::Mine(MineTab::Library(_))
                | Page::Section(Destination::Anime | Destination::Film | Destination::Live)
        ) {
            return None;
        }
        self.recent.iter().rev().find_map(|route| match route {
            Route::List(page, state) if *page == target => Some(state.clone()),
            _ => None,
        })
    }

    pub(crate) fn recent_feed(&self, cx: &App) -> Option<Route> {
        self.recent.iter().rev().find(|route| {
            matches!(route, Route::Dynamics { view, .. } if view.read(cx).feed_tab().is_some())
        }).cloned()
    }

    fn archive_inactive(&mut self, current: &Route, cx: &App) {
        for visit in &mut self.routes {
            if visit.route.same_view(current)
                && let Some(route) = InactiveRoute::capture(&visit.route, cx)
            {
                visit.route = Route::Archived(ArchivedRoute::Inactive(Rc::new(route)));
            }
        }
    }

    pub(crate) fn subpage(&self) -> Option<Subpage> {
        self.routes[self.current].subpage.clone()
    }

    pub(crate) fn remember_subpage(&mut self, subpage: Subpage) {
        debug_assert!(subpage.belongs_to(self.current()));
        self.routes[self.current].subpage.get_or_insert(subpage);
    }

    pub(crate) fn entry_subpage(&self, prefs: &NavigationPrefs) -> Option<Subpage> {
        self.subpage().or_else(|| match self.current() {
            Route::Dynamics { .. } => prefs.dynamics_start.or(self.dynamics_tab).map(Subpage::Dynamics),
            Route::List(Page::Section(destination), _) => {
                let tab = match destination {
                    Destination::Live => BrowseSubpage::Live(prefs.live_start.or(self.live_tab)?),
                    Destination::Anime => BrowseSubpage::Anime(prefs.anime_start.or(self.anime_tab)?),
                    Destination::Film => BrowseSubpage::Film(prefs.film_start.or(self.film_tab)?),
                    _ => return None,
                };
                Some(Subpage::Browse(tab))
            }
            _ => None,
        })
    }

    pub(crate) fn home_page(&self, tab: HomeTab) -> Option<&Rc<crate::PageState>> {
        self.retained_page(Page::Home(tab))
    }

    pub(crate) fn home_depth(&self) -> Option<usize> {
        self.routes
            .range(..=self.current)
            .rev()
            .position(|visit| matches!(visit.route.list_page(), Some(Page::Home(_))))
    }

    pub(crate) fn retained_page(&self, page: Page) -> Option<&Rc<crate::PageState>> {
        self.retained_pages.get(&page)
    }

    pub(crate) fn pages(&self) -> impl Iterator<Item = (Page, &crate::PageState)> {
        let mut seen = HashSet::new();
        self.routes
            .iter()
            .filter_map(move |visit| match &visit.route {
                Route::List(page, state)
                    if self.retained_page(*page).is_none_or(|home| !Rc::ptr_eq(home, state))
                        && seen.insert(Rc::as_ptr(state)) =>
                {
                    Some((*page, state.as_ref()))
                }
                _ => None,
            })
            .chain(self.retained_pages.iter().map(|(page, state)| (*page, state.as_ref())))
    }

    pub fn route_at_offset(&self, direction: isize) -> Option<&Route> {
        self.routes
            .get(self.current.checked_add_signed(direction)?)
            .map(|visit| &visit.route)
    }

    pub fn travel(&mut self, direction: isize) -> bool {
        if self.route_at_offset(direction).is_none() {
            return false;
        }
        self.remember_last_tab();
        self.current = self.current.saturating_add_signed(direction);
        true
    }

    pub fn destination(&self) -> Option<Destination> {
        self.routes
            .range(..=self.current)
            .rev()
            .find_map(|visit| visit.route.destination())
            .or(self.previous_destination)
    }

    pub fn push(&mut self, route: Route) {
        self.push_at(route, None);
    }

    #[expect(
        clippy::expect_used,
        reason = "exhausting visit IDs requires 2⁶⁴ navigations; reusing an ID breaks history and cache identity"
    )]
    pub(crate) fn push_at(&mut self, route: Route, subpage: Option<Subpage>) {
        debug_assert!(subpage.as_ref().is_none_or(|tab| tab.belongs_to(&route)));
        if !self.routes.is_empty() {
            self.remember_last_tab();
        }
        let route = self.retain_page(route);
        self.routes.truncate(self.current + 1);
        if self.routes.len() == MAX_VISITS
            && let Some(oldest) = self.routes.pop_front()
        {
            self.previous_destination = oldest.route.destination().or(self.previous_destination);
        }
        self.current = self.routes.len();
        let id = self.next_visit_id;
        self.next_visit_id = id.checked_add(1).expect("visit ID exhausted");
        self.routes.push_back(Visit { id, route, subpage });
    }

    fn remember_last_tab(&mut self) {
        match self
            .subpage()
            .or_else(|| self.current().browse_subpage().map(Subpage::Browse))
        {
            Some(Subpage::Browse(BrowseSubpage::Live(tab))) => self.live_tab = Some(tab),
            Some(Subpage::Browse(BrowseSubpage::Anime(tab))) => self.anime_tab = Some(tab),
            Some(Subpage::Browse(BrowseSubpage::Film(tab))) => self.film_tab = Some(tab),
            Some(Subpage::Dynamics(tab)) => self.dynamics_tab = Some(tab),
            _ => {}
        }
    }

    fn retain_page(&mut self, route: Route) -> Route {
        let Route::List(page @ (Page::Home(_) | Page::Mine(MineTab::Media | MineTab::Profile)), state) =
            route
        else {
            return route;
        };
        let state = self.retained_pages.entry(page).or_insert(state).clone();
        Route::List(page, state)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{ScrollHandle, point, px};

    use crate::{
        PageContent, PageState,
        browse_nav::{BrowseSubpage, LiveTab},
    };

    use super::*;

    #[test]
    fn opening_and_travelling_leave_the_outgoing_visit_before_entering_the_target() {
        let home = Page::Home(HomeTab::Recommend);
        let live = Page::Section(Destination::Live);
        let route = |page| PageState::list(page, ScrollHandle::new(), PageContent::Plain);
        let mut state = (History::new(route(home)), Vec::new());
        let leave = |(history, left): &mut (History, Vec<_>), departure, entry| {
            left.push((history.current().list_page().unwrap(), departure, entry));
        };
        let enter = |(history, left): &mut (History, Vec<(Page, Departure, RouteEntry)>), _| {
            assert_ne!(history.current().list_page(), Some(left.last().unwrap().0));
        };

        RouteTransition::open(Departure::Other).run(
            &mut state,
            leave,
            |(history, left)| {
                assert_eq!(left.len(), 1);
                history.push(route(live));
            },
            enter,
        );
        for (index, (direction, expected)) in [(-1, home), (1, live)].into_iter().enumerate() {
            RouteTransition::travel(&state.0, direction, true).unwrap().run(
                &mut state,
                leave,
                |(history, left)| {
                    assert_eq!(left.len(), index + 2);
                    assert!(history.travel(direction));
                },
                enter,
            );
            assert_eq!(state.0.current().list_page(), Some(expected));
        }
        assert!(RouteTransition::travel(&state.0, 1, true).is_none());
        assert_eq!(
            state.1,
            [
                (home, Departure::Other, RouteEntry::Open),
                (live, Departure::HomeMiniPlayer, RouteEntry::History),
                (home, Departure::Other, RouteEntry::History),
            ],
        );
    }

    #[test]
    fn scrolling_browse_pages_claim_images_per_frame() {
        let route = |page| PageState::list(page, ScrollHandle::new(), PageContent::Plain);
        for destination in [Destination::Live, Destination::Anime, Destination::Film] {
            let browse = route(Page::Section(destination));
            assert!(matches!(browse.image_claim_scope(), ImageClaimScope::Frame));
        }
        let home = route(Page::Home(HomeTab::Recommend));
        assert!(matches!(home.image_claim_scope(), ImageClaimScope::Visit));
    }

    #[test]
    fn archived_visit_materializes_in_place_without_replacing_forward_history() {
        let page = |destination| {
            PageState::list(Page::Section(destination), ScrollHandle::new(), PageContent::Plain)
        };
        let mut history = History::new(page(Destination::Search));
        history.push(page(Destination::Anime));
        let archived_id = history.current_visit_id();
        history.push(page(Destination::Live));
        let forward_id = history.current_visit_id();

        let visit = Rc::new(CommentsVisit {
            source: CommentSource::Dynamic(std::num::NonZeroU64::MIN),
            url: url::Url::parse("https://t.bilibili.com/1").unwrap(),
        });
        history.archive(archived_id, ArchivedRoute::Comments(visit.clone()));
        assert!(history.travel(-1));
        assert!(
            matches!(history.current(), Route::Archived(ArchivedRoute::Comments(saved)) if Rc::ptr_eq(saved, &visit))
        );
        assert_eq!(history.destination(), Some(Destination::Search));

        history.replace_current(page(Destination::Anime));
        assert_eq!(history.current_visit_id(), archived_id);
        assert!(history.travel(1));
        assert_eq!(history.current_visit_id(), forward_id);

        assert!(history.travel(-1));
        history.push(page(Destination::Dynamics));
        assert!(history.current_visit_id() > forward_id);
        history.archive(forward_id, ArchivedRoute::Comments(visit));
        assert!(matches!(
            history.current(),
            Route::List(Page::Section(Destination::Dynamics), _)
        ));
        assert!(history.route_at_offset(1).is_none());
    }

    #[test]
    fn home_cover_depth_follows_the_current_branch_without_replacing_home_state() {
        let home =
            || PageState::list(Page::Home(HomeTab::Recommend), ScrollHandle::new(), PageContent::Plain);
        let search = || {
            PageState::list(Page::Section(Destination::Search), ScrollHandle::new(), PageContent::Plain)
        };
        let mut history = History::new(search());
        assert_eq!(history.home_depth(), None);
        history.push(home());
        let state = history.home_page(HomeTab::Recommend).unwrap().clone();
        assert_eq!(history.home_depth(), Some(0));

        history.push(search());
        assert_eq!(history.home_depth(), Some(1));
        history.push(search());
        assert_eq!(history.home_depth(), Some(2));
        assert!(history.travel(-1));
        assert_eq!(history.home_depth(), Some(1));
        assert!(history.travel(-1));
        assert_eq!(history.home_depth(), Some(0));

        history.push(search());
        assert!(history.route_at_offset(1).is_none());
        assert!(Rc::ptr_eq(&state, history.home_page(HomeTab::Recommend).unwrap()));
    }

    #[test]
    fn history_releases_old_views_and_keeps_recent_back_and_forward() {
        let page = |destination| {
            PageState::list(Page::Section(destination), ScrollHandle::new(), PageContent::Plain)
        };
        let first = page(Destination::Search);
        let Route::List(_, first_state) = &first else {
            unreachable!();
        };
        let first_state = Rc::downgrade(first_state);
        let mut history = History::new(first);
        for _ in 0..MAX_VISITS {
            history.push(page(Destination::Anime));
        }
        assert!(first_state.upgrade().is_none(), "oldest page is still retained");
        let current = history.current().clone();
        assert!(history.travel(-((MAX_VISITS - 1) as isize)));
        assert!(!history.travel(-1));
        assert!(history.travel((MAX_VISITS - 1) as isize));
        assert!(matches!((history.current(), current),
            (Route::List(_, a), Route::List(_, b)) if Rc::ptr_eq(a, &b)
        ));
    }

    #[test]
    fn reopening_live_preserves_the_selected_tab_after_replacing_its_visit() {
        let home =
            || PageState::list(Page::Home(HomeTab::Recommend), ScrollHandle::new(), PageContent::Plain);
        let live = || {
            PageState::list(
                Page::Section(Destination::Live),
                ScrollHandle::new(),
                PageContent::Live(Default::default()),
            )
        };
        let mut history = History::new(home());
        history.push(live());
        let Route::List(_, state) = history.current() else {
            panic!("expected the live browse page");
        };
        let PageContent::Live(state) = &state.content else {
            panic!("expected live browse state");
        };
        state.borrow_mut().select_tab(LiveTab::Following);

        assert!(history.travel(-1));
        history.push(home());
        assert!(history.route_at_offset(1).is_none());
        history.push(live());

        let mut prefs = NavigationPrefs::default();
        assert!(
            history.entry_subpage(&prefs) == Some(Subpage::Browse(BrowseSubpage::Live(LiveTab::Area)))
        );
        prefs.live_start = None;
        assert!(
            history.entry_subpage(&prefs)
                == Some(Subpage::Browse(BrowseSubpage::Live(LiveTab::Following)))
        );
        prefs.live_start = Some(LiveTab::Hot);
        assert!(
            history.entry_subpage(&prefs) == Some(Subpage::Browse(BrowseSubpage::Live(LiveTab::Hot)))
        );
    }

    #[test]
    fn fixed_browse_tabs_apply_to_new_visits_without_overwriting_history() {
        let prefs = NavigationPrefs::default();
        let remember = NavigationPrefs {
            anime_start: None,
            film_start: None,
            ..Default::default()
        };
        for (start, selected) in [
            (
                BrowseSubpage::Anime(PgcMode::default()),
                BrowseSubpage::Anime(PgcMode::Schedule),
            ),
            (
                BrowseSubpage::Film(FilmTab::Featured),
                BrowseSubpage::Film(FilmTab::Following),
            ),
        ] {
            let route =
                PageState::list(start.page(), ScrollHandle::new(), PageContent::Pgc(Default::default()));
            let mut history = History::new(route.clone());
            assert!(history.entry_subpage(&prefs) == Some(Subpage::Browse(start)));
            history.remember_subpage(Subpage::Browse(start));
            history.push_at(route.clone(), Some(Subpage::Browse(selected)));
            history.push(route);
            assert!(history.entry_subpage(&prefs) == Some(Subpage::Browse(start)));
            assert!(history.entry_subpage(&remember) == Some(Subpage::Browse(selected)));
            assert!(history.travel(-1));
            assert!(history.entry_subpage(&prefs) == Some(Subpage::Browse(selected)));
            assert!(history.travel(1));
            assert!(history.entry_subpage(&prefs) == Some(Subpage::Browse(start)));
        }
    }

    #[test]
    fn home_tabs_keep_independent_state_through_history_and_revisits() {
        let home = |tab| PageState::list(Page::Home(tab), ScrollHandle::new(), PageContent::Plain);
        let mut history = History::new(home(HomeTab::Recommend));
        for tab in HomeTab::ALL.into_iter().skip(1) {
            history.push(home(tab));
        }
        let snapshots = HomeTab::ALL.map(|tab| history.home_page(tab).unwrap().clone());
        let offsets: [_; HomeTab::ALL.len()] =
            std::array::from_fn(|index| point(px(0.), px(-100. * (index + 1) as f32)));
        for (state, offset) in snapshots.iter().zip(offsets) {
            state.scroll.set_offset(offset);
        }
        let assert_tab = |history: &History, index: usize| {
            assert!(matches!(
                history.current(),
                Route::List(Page::Home(tab), state)
                    if *tab == HomeTab::ALL[index] && Rc::ptr_eq(state, &snapshots[index])
            ));
            assert_eq!(snapshots[index].scroll.offset(), offsets[index]);
            assert!(history.subpage().is_none());
        };

        history.push(PageState::list(
            Page::Section(Destination::Live),
            ScrollHandle::new(),
            PageContent::Plain,
        ));
        for index in (0..HomeTab::ALL.len()).rev() {
            assert!(history.travel(-1));
            assert_tab(&history, index);
        }
        for index in 1..HomeTab::ALL.len() {
            assert!(history.travel(1));
            assert_tab(&history, index);
        }
        assert!(history.travel(1));
        assert_eq!(history.destination(), Some(Destination::Live));

        for (index, tab) in HomeTab::ALL.into_iter().enumerate() {
            history.push(home(tab));
            assert_tab(&history, index);
        }
        assert!(history.travel(-1));
        history.push(home(HomeTab::Recommend));
        assert_tab(&history, 0);
        assert!(history.route_at_offset(1).is_none());
    }

    #[test]
    fn mine_retains_the_dashboard_and_profile_but_not_full_lists() {
        for profile in [Page::Mine(MineTab::Profile), Page::Mine(MineTab::Media)] {
            let library = Page::Mine(MineTab::Library(Library::History));
            let route = |page| PageState::list(page, ScrollHandle::new(), PageContent::Plain);
            let first = route(profile);
            let mut history = History::new(first.clone());
            history.push(route(library));
            history.push(route(profile));
            assert!(history.current().same_view(&first));
            assert!(history.retained_page(library).is_none());
            assert_eq!(history.pages().filter(|(page, _)| *page == profile).count(), 1);
        }
    }

    #[test]
    fn switching_browse_destinations_keeps_the_existing_view_until_reclamation() {
        let app = gpui_kit::TestAppContext::build(gpui_kit::TestDispatcher::new(0), None);
        app.update(|cx| {
            for destination in [Destination::Anime, Destination::Film, Destination::Live] {
                let page = Page::Section(destination);
                let route = PageState::list(page, ScrollHandle::new(), PageContent::Plain);
                let mut history = History::new(route.clone());
                history.leave_browse(&route, cx);
                history.push(PageState::list(
                    Page::Home(HomeTab::Recommend),
                    ScrollHandle::new(),
                    PageContent::Plain,
                ));
                assert!(route.same_view(&Route::List(page, history.recent_page(page).unwrap())));
                history.discard_recent(cx);
                assert!(history.recent_page(page).is_none());
            }
        });
    }

    #[test]
    fn a_recent_library_keeps_its_exact_position_until_eviction_or_account_change() {
        let app = gpui_kit::TestAppContext::build(gpui_kit::TestDispatcher::new(0), None);
        app.update(|cx| {
            let page = Page::Mine(MineTab::Library(Library::History));
            let scroll = ScrollHandle::new();
            let position = point(px(0.), px(-745.5));
            scroll.set_offset(position);
            let route = PageState::list(page, scroll, PageContent::Plain);
            let mut history = History::new(route.clone());
            history.leave_browse(&route, cx);
            let favorites = Page::Mine(MineTab::Library(Library::Favorites));
            let folder = PageState::list(favorites, ScrollHandle::new(), PageContent::Plain);
            history.push(folder.clone());
            assert_eq!(history.recent_page(page).unwrap().scroll.offset(), position);
            assert!(history.travel(-1));
            assert!(history.current().same_view(&route));
            assert!(history.travel(1));
            for _ in 0..RECENT_VIEWS {
                let next = PageState::list(
                    Page::Section(Destination::Search),
                    ScrollHandle::new(),
                    PageContent::Plain,
                );
                history.leave_browse(&history.current().clone(), cx);
                history.push(next);
            }
            assert!(history.recent_page(page).is_none());
            assert!(history.recent_page(favorites).is_some());
            history.discard_recent(cx);
            assert!(history.recent_page(favorites).is_none());
            assert!(history.travel(-(RECENT_VIEWS as isize)));
            assert_eq!(history.current().list_page(), Some(favorites));
            assert!(!history.current().same_view(&folder));
        });
    }

    #[test]
    fn settings_details_share_the_parent_view_and_follow_history() {
        let page = Page::Settings(ui_core::navigation::SettingsSection::Playback);
        let root = PageState::list(page, ScrollHandle::new(), PageContent::Plain);
        let mut history = History::new(root.clone());
        let detail = Subpage::Settings(ui_settings::SettingsDetail::Engine);
        assert!(detail.belongs_to(&root));
        assert!(!detail.belongs_to(&PageState::list(
            Page::Mine(MineTab::Blacklist),
            ScrollHandle::new(),
            PageContent::Plain
        )));
        history.push_at(root.clone(), Some(detail.clone()));
        assert!(history.travel(-1));
        assert!(history.subpage().is_none());
        assert!(history.current().same_view(&root));
        assert!(history.travel(1));
        assert!(history.subpage() == Some(detail));
        assert!(history.current().same_view(&root));
    }

    #[test]
    fn search_category_subpages_support_back_and_forward_before_leaving_search() {
        use app_core::search::Category;

        let anime =
            PageState::list(Page::Section(Destination::Anime), ScrollHandle::new(), PageContent::Plain);
        let search =
            PageState::list(Page::Section(Destination::Search), ScrollHandle::new(), PageContent::Plain);
        let mut history = History::new(anime);
        history.push(search.clone());
        history.remember_subpage(Subpage::Search(Category::All));
        history.push_at(search.clone(), Some(Subpage::Search(Category::Bangumi)));
        history.push_at(search, Some(Subpage::Search(Category::Film)));

        assert!(history.travel(-1));
        assert!(history.subpage() == Some(Subpage::Search(Category::Bangumi)));
        assert!(history.travel(-1));
        assert!(history.subpage() == Some(Subpage::Search(Category::All)));
        assert!(history.travel(-1));
        assert!(matches!(history.current(), Route::List(Page::Section(Destination::Anime), _)));

        assert!(history.travel(1));
        assert!(history.subpage() == Some(Subpage::Search(Category::All)));
        assert!(history.travel(1));
        assert!(history.subpage() == Some(Subpage::Search(Category::Bangumi)));
        assert!(history.travel(1));
        assert!(history.subpage() == Some(Subpage::Search(Category::Film)));
    }
}
