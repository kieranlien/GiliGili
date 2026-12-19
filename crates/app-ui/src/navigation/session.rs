use std::{num::NonZeroU64, rc::Rc};

use app_core::{
    Application,
    accounts::{Identity, Purpose},
    feed::{Page as CardPage, RankCategory, Source},
    snapshots,
};
use gpui_kit::{App, Context, Window};
use serde::{Deserialize, Serialize};
use ui_core::incognito::Incognito;
use ui_detail::SavedPlayback;
use ui_dynamics::FeedTab;
use ui_live::LiveVisit;
use ui_search::SavedSearch;

use super::{ArchivedRoute, Destination, InactiveRoute, Page, Route, Subpage};
use crate::{MainView, PageContent, Settings};

#[derive(Serialize, Deserialize)]
enum SavedRoute {
    Article(app_core::article::ArticleSource, Option<app_core::links::CommentAnchor>),
    Space(app_core::links::SpaceLink),
    Detail(Box<SavedPlayback>),
    Live(LiveVisit),
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Session {
    page: Page,
    pub(crate) home: Option<(Source, RankCategory, CardPage)>,
    pub(crate) offset: f32,
    pub(crate) folder: Option<NonZeroU64>,
    dynamics: Option<FeedTab>,
    anchor: Option<(app_core::dynamics::DynamicId, f32)>,
    search: Option<SavedSearch>,
    pub(crate) screen: Option<ui_dynamics::Screen>,
    browse: Option<ui_core::navigation::BrowseSubpage>,
    route: Option<SavedRoute>,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    accounts: [Identity; Purpose::ALL.len()],
    session: Session,
}

fn accounts(api: &Application) -> Option<[Identity; Purpose::ALL.len()]> {
    let store = api.accounts().ok()?;
    let mut selected = [Identity::Guest; Purpose::ALL.len()];
    for purpose in Purpose::ALL {
        selected[purpose.index()] = store.selected(purpose).ok()?;
    }
    Some(selected)
}

fn snapshot(selected: &[Identity; Purpose::ALL.len()]) -> snapshots::Snapshot<Stored> {
    snapshots::session(match selected[Purpose::Main.index()] {
        Identity::Guest => None,
        Identity::Saved(uid) => Some(uid),
    })
}

impl Session {
    pub(crate) fn read(
        store: &dyn snapshots::SnapshotStore,
        settings: &Settings,
        selected: [Identity; Purpose::ALL.len()],
        source: Source,
    ) -> Option<Self> {
        if settings.persistent_incognito {
            return None;
        }
        let stored = settings
            .navigation
            .resume_session
            .then(|| snapshot(&selected).read(store).into_value())
            .flatten()
            .filter(|stored| stored.accounts == selected);
        let mut session = match stored {
            Some(stored) => stored.session,
            None if settings.navigation.startup == Destination::Home => {
                Self::new(Page::Home(settings.navigation.first_home_tab()))
            }
            None => return None,
        };
        if matches!(&session.route, Some(SavedRoute::Detail(detail)) if !detail.available()) {
            session.route = None;
        }
        if let Page::Home(tab) = session.page
            && settings.navigation.available_home_tab(tab) != tab
        {
            session.page = Page::Home(settings.navigation.first_home_tab());
            session.home = None;
        }
        if let Page::Home(tab) = session.page
            && session.home.as_ref().is_none_or(|(saved, ..)| *saved != source)
        {
            let uid = match selected[Purpose::Recommendations.index()] {
                Identity::Guest => None,
                Identity::Saved(uid) => Some(uid),
            };
            session.offset = 0.;
            session.home = crate::content::HomeFeed::cached(store, tab, source, uid)
                .map(|cards| (source, RankCategory::All, cards));
        }
        Some(session)
    }

    fn new(page: Page) -> Self {
        Self {
            page,
            route: None,
            home: None,
            folder: None,
            offset: 0.,
            dynamics: None,
            anchor: None,
            search: None,
            screen: None,
            browse: None,
        }
    }

    pub(crate) fn page(&self) -> Page {
        self.page
    }

    pub(crate) fn save(self, api: Application, revision: u64) {
        if let Some(accounts) = accounts(&api) {
            snapshot(&accounts).write_at(api.snapshots(), revision, &Stored { accounts, session: self });
        }
    }
}

impl MainView {
    pub(crate) fn session(&self, cx: &App) -> Option<Session> {
        if !self.settings.navigation.resume_session || cx.global::<Incognito>().is_enabled() {
            return None;
        }
        let detail = match self.history.current() {
            Route::Detail { view, .. } => view
                .read(cx)
                .save_session(cx)
                .map(|detail| SavedRoute::Detail(Box::new(detail))),
            Route::Live { view, .. } => Some(SavedRoute::Live(view.read(cx).visit())),
            Route::Article { view, .. } => {
                let (source, anchor) = view.read(cx).location();
                Some(SavedRoute::Article(source, anchor))
            }
            Route::Space { view, .. } => Some(SavedRoute::Space(view.read(cx).link())),
            _ => None,
        };
        let route = self
            .history
            .routes
            .range(..=self.history.current)
            .rev()
            .map(|visit| &visit.route)
            .find(|route| route.list_page().is_some() || matches!(route, Route::Dynamics { .. }));
        let page = match route {
            Some(Route::Dynamics { .. }) => Page::Section(Destination::Dynamics),
            Some(route) => route.list_page()?,
            None => Page::Home(self.last_home_tab),
        };
        let mut saved = Session::new(page);
        saved.route = detail;
        saved.browse = route.and_then(Route::browse_subpage);
        match route {
            Some(Route::Dynamics { view, .. }) => {
                saved.dynamics = view.read(cx).feed_tab();
                saved.anchor = view.read(cx).feed_anchor();
                saved.screen = Some(view.read(cx).screen(cx));
            }
            Some(Route::List(_, state)) => match &state.content {
                PageContent::HomeFeed(feed) => {
                    if let Page::Home(tab) = page {
                        saved.home = feed.borrow().save(tab);
                        saved.offset = state.scroll.offset().y.into();
                    }
                }
                PageContent::Favorites { view, .. } => {
                    saved.folder = view.read(cx).current_folder();
                    saved.offset = view.read(cx).session_offset();
                }
                PageContent::Library { view, .. } => saved.offset = view.read(cx).session_offset(),
                PageContent::Search { view, .. } => saved.search = view.read(cx).save_session(cx),
                _ => {}
            },
            _ => {}
        }
        Some(saved)
    }

    pub(crate) fn resume(&mut self, session: Session, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(state) = self.current_page() {
            match &state.content {
                PageContent::Library { view, .. } => {
                    view.update(cx, |list, _| list.restore_offset(session.offset))
                }
                PageContent::Favorites { view, .. } => {
                    view.update(cx, |list, _| list.restore_offset(session.offset))
                }
                _ => {}
            }
        }
        if let Some(browse) = session.browse
            && browse.page() == session.page
        {
            self.history.remember_subpage(Subpage::Browse(browse));
        }
        if let Some(tab) = session.dynamics
            && let Route::Dynamics { view, .. } = self.history.current()
        {
            view.update(cx, |feed, _| feed.resume_tab(tab, session.anchor));
            self.history.remember_subpage(Subpage::Dynamics(tab));
        }
        if let Some(search) = session.search
            && let Some(view) = self.current_search()
        {
            view.update(cx, |view, cx| view.resume(search, window, cx));
        }
        if let Some(route) = session.route {
            let archived = match route {
                SavedRoute::Detail(detail) => ArchivedRoute::Detail(Rc::new(detail.into_visit(cx))),
                SavedRoute::Live(visit) => ArchivedRoute::Live(visit),
                SavedRoute::Space(link) => ArchivedRoute::Inactive(Rc::new(InactiveRoute::Space(link))),
                SavedRoute::Article(source, anchor) => {
                    ArchivedRoute::Inactive(Rc::new(InactiveRoute::Article(source, anchor)))
                }
            };
            self.history.push(Route::Archived(archived));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigation::HomeTab;
    use ui_core::snapshot::fixtures::Snapshots;

    #[test]
    fn startup_keeps_the_saved_position_only_for_the_same_session_and_reader() {
        let store = Snapshots::stale();
        let mut settings = Settings::default();
        settings.navigation.resume_session = true;
        let mut accounts = [Identity::Guest; Purpose::ALL.len()];
        let mut session = Session::new(Page::Home(HomeTab::Popular));
        session.offset = -384.;
        session.home = Some((Source::Web, RankCategory::All, CardPage { cards: vec![], next: Some(7) }));
        snapshot(&accounts).write(&store, &Stored { accounts, session });
        let restored = Session::read(&store, &settings, accounts, Source::Web).unwrap();
        assert_eq!(restored.page(), Page::Home(HomeTab::Popular));
        assert_eq!(restored.offset, -384.);
        assert_eq!(restored.home.unwrap().2.next, Some(7));

        let uid = NonZeroU64::MIN;
        accounts[Purpose::Recommendations.index()] = Identity::Saved(uid);
        let head = snapshots::home_feed(Some(Source::Web));
        head.for_reader(None)
            .write(&store, &CardPage { cards: vec![], next: Some(2) });
        head.for_reader(Some(uid))
            .write(&store, &CardPage { cards: vec![], next: Some(3) });
        let restored = Session::read(&store, &settings, accounts, Source::Web).unwrap();
        assert_eq!(restored.page(), Page::Home(HomeTab::Recommend));
        assert_eq!(restored.offset, 0.);
        assert_eq!(restored.home.unwrap().2.next, Some(3));
        settings.persistent_incognito = true;
        assert!(Session::read(&store, &settings, accounts, Source::Web).is_none());
    }

    #[test]
    fn restored_home_tab_precedes_the_preference_until_it_is_hidden() {
        let store = Snapshots::default();
        let accounts = [Identity::Guest; Purpose::ALL.len()];
        let mut settings = Settings::default();
        settings.navigation.home_start = Some(HomeTab::Ranking);
        let session = Session::new(Page::Home(HomeTab::Popular));
        snapshot(&accounts).write(&store, &Stored { accounts, session });
        let page =
            |settings: &Settings| Session::read(&store, settings, accounts, Source::Web).unwrap().page();
        assert_eq!(page(&settings), Page::Home(HomeTab::Ranking));
        settings.navigation.resume_session = true;
        assert_eq!(page(&settings), Page::Home(HomeTab::Popular));
        settings.navigation.toggle_home_tab(HomeTab::Popular);
        assert_eq!(page(&settings), Page::Home(HomeTab::Ranking));
    }

    #[test]
    fn fixed_startup_and_changed_source_never_restore_an_old_feed() {
        let store = Snapshots::default();
        let mut settings = Settings::default();
        let accounts = [Identity::Guest; Purpose::ALL.len()];
        settings.navigation.resume_session = true;
        let mut session = Session::new(Page::Home(HomeTab::Recommend));
        session.offset = -100.;
        session.home = Some((Source::App, RankCategory::All, CardPage { cards: vec![], next: Some(8) }));
        snapshot(&accounts).write(&store, &Stored { accounts, session });
        let restored = Session::read(&store, &settings, accounts, Source::Web).unwrap();
        assert_eq!(restored.offset, 0.);
        assert!(restored.home.is_none());

        settings.navigation.resume_session = false;
        settings.navigation.startup = Destination::Dynamics;
        assert!(Session::read(&store, &settings, accounts, Source::App).is_none());
    }
}
