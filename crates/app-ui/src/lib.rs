use media_core::playlist::Playlist;
mod article_view;
mod background_playback;
mod browse_nav;
mod content;
mod desktop;
mod keyboard_view;
mod shortcut_guide;
mod live_browse;
mod mine;
mod navigation;
mod offline_view;
mod pgc_browse;
mod playback;
mod space_view;
mod startup;
#[cfg(feature = "memory-soak")]
pub mod soak;
#[cfg(feature = "playback-test")]
pub mod playback_test;

use std::{
    cell::{Cell, RefCell},
    num::NonZeroU64,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use gpui_kit::{
    AnyWindowHandle, Context, DispatchPhase, Entity, ExternalPaths, FocusHandle, ModifiersChangedEvent,
    MouseButton, MouseDownEvent, NavigationDirection, PinchEvent, QuitMode, ScrollEvent, ScrollHandle,
    Subscription, Task, Window, WindowVisibility,
    base::input::{Escape as InputEscape, InputEvent, InputState},
    canvas,
    component::WindowExt,
    div,
    prelude::*,
    px, rgb,
};

use app_core::{
    Application,
    article::ArticleSource,
    comments::Source as CommentSource,
    dynamics::{DetailTarget, DynamicId},
    favorites::SubscriptionId,
    links::{CommentAnchor, LinkTarget, SpaceLink, VideoId, VideoLink},
    messages::ShareCard,
    offline::{Key, MediaAvailability},
    pgc::Season,
};
use article_view::{ArticleEvent, ArticleView};
use background_playback::BackgroundPlayback;
use content::HomeFeeds;
use detail::{DanmakuPreferences, DetailView, OpenRelated, PlayerContinuation, RelatedAction, SeasonEvent};
use dynamics_view::{DynamicsEvent, DynamicsView, Screen as DynamicsScreen};
use favorites_view::FavoritesView;
use gallery::{CloseGallery, CoverActivation, CoverPress, Gallery, Lightbox, OpenLightbox};
use incognito::Incognito;
use library_view::LibraryView;
use live_view::LiveView;
use messages_view::{MessageEvent, MessagesView};
use navigation::{
    ArchivedRoute, CommentsVisit, Destination, History, HomeTab, Library, MessageTab, MineTab, Page,
    Route, RouteEntry, RouteTransition, Subpage,
    chrome::{Sidebar, TheaterView},
    swipe::{HistorySwipe, SwipeCue},
};
use offline_view::CachePage;
use pgc_browse::PgcBrowse;
use pgc_reviews::PgcReviews;
use playback::SuspendedDetail;
use preferences::AppearanceMode;
pub use ui_core::preferences::Settings;
use preferences::media::MediaChange;
use search_view::{OpenContent, SearchView};
use space_view::{SpaceEvent, SpaceView};
use ui::Palette;
use ui_core::{
    accounts::AccountChanges,
    actions::{
        Back, Dismiss, FocusSettingsSearch, Forward, MessageUser, NavigatePrimary, NewWindow,
        OpenCommandPalette, OpenContentLink, OpenSettings, OpenSpace, RefreshPage, Search, SearchText,
        ShareMessage, ShortcutHelp, ShowOffline, ToggleSidebar, ToggleSidebarVisibility,
    },
    browser, diagnostics, incognito, media_session, preferences, shortcuts, sponsor,
    content_links::{LinkPlayback, PlaybackLink, SeasonOpen},
    navigation::SettingsSection,
    playback::{Departure, PlaybackTitlePlacement, SuspendedPlayback, VideoOpen},
    snapshot::FollowSnapshotChanged,
    watch_sync,
    services::{
        CurrentSettings, DataWork, LocalHistory, ReclaimCaches, Services, application, local_data,
        playback_backend,
    },
};
pub use ui_core::playback::ListPlayback;
use ui_dynamics as dynamics_view;
use ui_library::{favorites_view, library_view, pgc_reviews, relations_view};
use ui_messages as messages_view;
use ui_search as search_view;
use ui_settings::SettingsVisit;
use ui_account as account_view;
use ui_comments::{self as comments, CommentsView};
use ui_detail as detail;
use ui_downloads as downloads;
use ui_kit::{gallery, ui};
use ui_kit::ui::player::shutdown;
use ui_live as live_view;

use app_core::backup::LocalData;
use ui_kit::ui::theme::InterfaceFonts;
use media_core::playback::Backend;
use platform::APP_NAME;

fn composer_chrome<'a>(
    owner: NonZeroU64,
    window: &Window,
    cx: &'a gpui_kit::App,
) -> dynamics_view::compose::ComposerChrome<'a> {
    let main = window
        .root::<gpui_kit::base::Root>()
        .flatten()
        .and_then(|root| root.read(cx).view().clone().downcast::<MainView>().ok())
        .map(|main| main.read(cx));
    dynamics_view::compose::ComposerChrome {
        title_in_chrome: main.is_some_and(|main| main.composer_title_span(window, cx).is_some()),
        avatar: main
            .and_then(|main| {
                main.account_view
                    .read(cx)
                    .summary(app_core::accounts::Identity::Saved(owner))
            })
            .and_then(|profile| profile.avatar.as_ref()),
    }
}

fn bind_application_keys(cx: &mut gpui_kit::App) {
    ui_core::shortcuts::bind_application_keys(cx);
    #[cfg(target_os = "macos")]
    crate::desktop::app_menu::refresh(cx);
}

pub(crate) struct PageState {
    scroll: ScrollHandle,
    chrome_hidden: Cell<bool>,
    resume_focus: RefCell<Option<FocusHandle>>,
    content: PageContent,
}

enum PageContent {
    HomeFeed(RefCell<content::HomeFeed>),
    Pgc(Box<RefCell<PgcBrowse>>),
    Live(RefCell<live_browse::LiveBrowse>),
    Search {
        view: Entity<SearchView>,
        _events: Subscription,
    },
    Messages {
        view: Entity<MessagesView>,
        _events: Subscription,
    },
    Offline(Rc<RefCell<CachePage>>),
    Library {
        view: Entity<LibraryView>,
        _events: Subscription,
    },
    Favorites {
        view: Entity<FavoritesView>,
        _events: Subscription,
    },
    MineAccount(RefCell<Option<mine::AccountPage>>),
    Media(Box<mine::MediaPage>),
    MineBlacklist,
    Settings(Rc<SettingsVisit>),
    Plain,
}

impl PageState {
    fn list(page: Page, scroll: ScrollHandle, content: PageContent) -> Route {
        Route::List(
            page,
            Rc::new(Self {
                scroll,
                chrome_hidden: Cell::default(),
                resume_focus: RefCell::default(),
                content,
            }),
        )
    }

    fn reset_scroll(&self) {
        self.scroll.set_offset(Default::default());
        self.chrome_hidden.set(false);
    }
}

enum StartupRoute {
    Prepared(Route),
    Page(Page),
}

struct WindowStartup {
    session: Option<navigation::Session>,
    home_tab: HomeTab,
    home_feeds: HomeFeeds,
    route: StartupRoute,
    accounts: Result<account_view::SavedAccounts, String>,
    wallpaper: Option<startup::WallpaperJob>,
}

struct MainView {
    guide: shortcut_guide::ShortcutGuide,
    focus: FocusHandle,
    grid_focus: FocusHandle,
    gallery: Option<Entity<Gallery>>,
    lightbox: Option<Entity<Lightbox>>,
    cover_press: Option<CoverPress>,
    account_view: Entity<account_view::AccountView>,
    bottom_navigation_focus: FocusHandle,
    history: History,
    opening_external_target: bool,
    page_fade: navigation::chrome::PageFade,
    theater_view: Option<TheaterView>,
    playback_return: navigation::PlaybackReturn,
    history_swipe: HistorySwipe,
    swipe_cue: Entity<SwipeCue>,
    scale_feedback: Entity<ui::feedback::Feedback>,
    background_playback: Option<BackgroundPlayback>,
    audio_focus: FocusHandle,
    audio_menu: ui::player::menu::ControlMenu<background_playback::AudioPanel>,
    last_home_tab: HomeTab,
    home_feeds: HomeFeeds,
    live_preview: Option<live_browse::LivePreview>,
    pgc_library: pgc_browse::PgcLibrary,
    browse_resize: content::BrowseResize,
    messages: Entity<MessagesView>,
    settings_panel: navigation::SettingsPanel,
    live_input: Entity<InputState>,
    live_input_invalid: bool,
    link_request: Option<Task<()>>,
    link_status: Option<String>,
    blacklist: mine::Blacklist,
    timer: Entity<shutdown::Timer>,
    settings: Settings,
    sidebar: Sidebar,
    toolbar_preview: Option<u8>,
    appearance_observer: (AnyWindowHandle, Subscription),
    window_events: Option<[Subscription; 6]>,
    _shared_settings: Subscription,
    _follow_snapshot_changes: Subscription,
    _incognito: Subscription,
    _message_events: Subscription,
    _account_view_events: Subscription,
    _account_events: Subscription,
    _live_input_events: Subscription,
    _shutdown_events: Subscription,
    _quit: Subscription,
}

impl MainView {
    fn prepare(
        mut session: Option<navigation::Session>,
        accounts: Result<account_view::SavedAccounts, String>,
        cx: &gpui_kit::App,
    ) -> WindowStartup {
        let settings = &cx.global::<CurrentSettings>().0;
        let home_tab = settings.navigation.first_home_tab();
        let home_feeds = HomeFeeds::new(accounts.as_ref().ok(), cx);
        let page = session
            .as_ref()
            .map(navigation::Session::page)
            .unwrap_or_else(|| Self::root_page(settings.navigation.startup, home_tab, settings));
        let home_tab = if let Page::Home(tab) = page { tab } else { home_tab };
        let route = match page {
            Page::Home(tab) => {
                let source = home_feeds.recommendation_source(&settings.feed);
                let scroll = ScrollHandle::new();
                let feed = match session.as_mut().and_then(|session| session.home.take()) {
                    Some((saved, region, cards)) if source == saved => {
                        let offset = session.as_ref().map_or(0., |session| session.offset.min(0.));
                        scroll.set_offset(gpui_kit::point(px(0.), px(offset)));
                        content::HomeFeed::resume(tab, source, region, cards)
                    }
                    _ => content::HomeFeed::new(source),
                };
                StartupRoute::Prepared(PageState::list(
                    page,
                    scroll,
                    PageContent::HomeFeed(RefCell::new(feed)),
                ))
            }
            _ => StartupRoute::Page(page),
        };
        WindowStartup {
            home_tab,
            home_feeds,
            route,
            session,
            accounts,
            wallpaper: None,
        }
    }

    fn new(
        startup: WindowStartup,
        settings_error: Option<String>,
        primary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = cx.global::<CurrentSettings>().0.clone();
        let shared_settings = cx.observe_global_in::<CurrentSettings>(window, |view, window, cx| {
            let settings = &cx.global::<CurrentSettings>().0;
            let reposition = view.settings.window.toolbar_height != settings.window.toolbar_height
                || view.settings.scale != settings.scale;
            view.settings = settings.clone();
            if reposition {
                view.position_window_buttons(window);
            }
            if view.settings.wallpaper.path.is_some() {
                view.settings_view(window, cx);
            }
            if !view.settings.media.home_mini_player {
                view.close_embedded_player(window, cx);
            }
            match view.playback_route() {
                Some(Route::Detail { view: detail, .. }) => detail.update(cx, |detail, cx| {
                    detail.sync_danmaku_preferences(&view.settings.danmaku, cx);
                    detail.sync_picture_preferences(&view.settings.media, cx);
                }),
                Some(Route::Live { view: live, .. }) => live.update(cx, |live, _| {
                    live.sync_picture_preferences(&view.settings.media);
                }),
                _ => {}
            }
            view.sync_recommendations(false, cx);
            view.messages
                .update(cx, |messages, cx| messages.set_preferences(view.settings.messages, cx));
            cx.notify();
        });
        let focus = cx.focus_handle();
        let live_input = cx.new(|cx| InputState::new(window, cx).placeholder("直播间号或直播链接"));
        let live_input_events = cx.subscribe_in(&live_input, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.submit_live_room(window, cx);
            }
        });
        let timer = shutdown::init(window, cx);
        cx.observe(&timer, |view, _, cx| {
            if view.background_playback.is_some() {
                cx.notify();
            }
        })
        .detach();
        let shutdown_events = cx.subscribe(&timer, |view, timer, event: &shutdown::Expired, cx| {
            view.on_shutdown(timer, event, cx);
        });
        let blacklist = mine::Blacklist::new(window, cx);
        let account_view = cx.new(|cx| account_view::AccountView::new(startup.accounts, window, cx));
        let messages =
            cx.new(|cx| MessagesView::monitor(settings.messages, primary, account_view.clone(), cx));
        let message_events = cx.subscribe(&messages, |_, _, event: &MessageEvent, cx| {
            if matches!(event, MessageEvent::UnreadChanged) {
                cx.notify();
            }
        });
        let account_view_events = cx.observe(&account_view, |_, _, cx| cx.notify());
        let account_events = cx.observe_global_in::<AccountChanges>(window, |view, window, cx| {
            SuspendedPlayback::release_for_account_change(cx);
            navigation::PageSnapshotCache::clear(cx);
            ui_core::feed::VideoIntent::clear(cx);
            view.history.discard_recent(cx);
            view.invalidate_quiet_playback(window, cx);
            view.stop_card_previews(Some(window), cx);
            view.home_accounts_changed(cx);
            view.refresh_blacklist_account(window, cx);
            view.refresh_pgc_account(cx);
            view.refresh_live_browse_account(cx);
            view.messages
                .update(cx, |messages, cx| messages.account_changed(false, window, cx));
            for (_, state) in view.history.pages() {
                if let PageContent::Messages { view: messages, .. } = &state.content {
                    let active = view.current_messages() == Some(messages);
                    messages.update(cx, |messages, cx| messages.account_changed(active, window, cx));
                }
            }
            if let Some(search) = view.current_search() {
                search.update(cx, SearchView::refresh_account);
            }
            view.refresh_mine_account(false, window, cx);
            if let Some(PageContent::Library { view: list, .. }) =
                view.current_page().map(|page| &page.content)
            {
                list.update(cx, |list, cx| list.refresh_account(cx));
            }
            if let Some(favorites) = view.current_favorites() {
                favorites.update(cx, |favorites, cx| favorites.refresh_account(cx));
            }
            let quiet = view.history_activation_pending(cx);
            match view.history.current() {
                Route::Comments { view, .. } => view.update(cx, |comments, cx| comments.activate(cx)),
                Route::Detail { view, .. } if !quiet => {
                    view.update(cx, |detail, cx| detail.video_account_changed(window, cx))
                }
                Route::Live { view, .. } if !quiet => {
                    view.update(cx, |live, cx| live.accounts_changed(window, cx))
                }
                Route::PgcReviews(view) => view.update(cx, |reviews, cx| reviews.activate(cx)),
                Route::Dynamics { view, .. } => {
                    view.update(cx, |dynamics, cx| dynamics.account_changed(true, cx))
                }
                Route::Space { view, .. } => view.update(cx, |space, cx| space.activate(window, cx)),
                Route::Article { view, .. } => {
                    view.update(cx, |article, cx| article.account_changed(cx))
                }
                _ => {}
            }
            if let Some(Subpage::Space(subpage)) = view.history.subpage() {
                view.restore_space_subpage(subpage, window, cx);
            }
        });
        let quit = cx.on_app_quit(move |view, cx| {
            let session = primary.then(|| view.session(cx)).flatten().map(|session| {
                let api = application(cx);
                let revision = api.snapshots().revision();
                (session, api, revision)
            });
            view.stop_card_previews(None, cx);
            SuspendedPlayback::release(cx);
            view.close_gallery(None, cx);
            view.stop_background_playback(None, cx);
            match view.history.current() {
                Route::Detail { view, .. } => view.update(cx, |view, cx| view.stop(None, cx)),
                Route::Live { view, .. } => view.update(cx, |view, cx| view.stop(None, cx)),
                _ => {}
            }
            let backend = playback_backend(cx);
            cx.background_executor().spawn(async move {
                if let Some((session, api, revision)) = session {
                    session.save(api, revision);
                }
                backend.wait_for_stopped_players();
            })
        });
        let folder = startup.session.as_ref().and_then(|session| session.folder);
        let initial_route = match (startup.route, folder) {
            (StartupRoute::Prepared(route), _) => route,
            (StartupRoute::Page(Page::Section(Destination::Dynamics)), _) => {
                let screen = startup
                    .session
                    .as_ref()
                    .and_then(|session| session.screen.clone())
                    .unwrap_or(DynamicsScreen::Feed);
                Self::dynamics_route(screen, window, cx)
            }
            (
                StartupRoute::Page(
                    page @ Page::Mine(MineTab::Library(Library::Favorites | Library::Subscriptions)),
                ),
                Some(folder),
            ) => {
                let favorites = cx.new(|cx| FavoritesView::resume_folder(folder, window, cx));
                let (view, events) = Self::subscribe_favorites(favorites, window, cx);
                PageState::list(
                    page,
                    ScrollHandle::new(),
                    PageContent::Favorites { view, _events: events },
                )
            }
            (StartupRoute::Page(page), _) => Self::list_route(
                page,
                &settings,
                startup.home_feeds.recommendation_source(&settings.feed),
                &account_view,
                window,
                cx,
            ),
        };
        let mut view = Self {
            focus,
            guide: Default::default(),
            grid_focus: cx.focus_handle().tab_stop(true),
            gallery: None,
            lightbox: None,
            cover_press: None,
            account_view,
            bottom_navigation_focus: cx.focus_handle(),
            history: History::new(initial_route),
            opening_external_target: false,
            page_fade: Default::default(),
            theater_view: None,
            playback_return: navigation::PlaybackReturn::default(),
            history_swipe: HistorySwipe::default(),
            swipe_cue: cx.new(|_| SwipeCue::default()),
            scale_feedback: cx.new(|_| ui::feedback::Feedback::default()),
            background_playback: None,
            audio_focus: cx.focus_handle().tab_stop(true),
            audio_menu: Default::default(),
            last_home_tab: startup.home_tab,
            home_feeds: startup.home_feeds,
            live_preview: None,
            pgc_library: pgc_browse::PgcLibrary::default(),
            browse_resize: content::BrowseResize::default(),
            messages,
            settings_panel: navigation::SettingsPanel::Deferred {
                error: settings_error,
                sample: None,
                wallpaper: startup.wallpaper,
            },
            live_input,
            live_input_invalid: false,
            link_request: None,
            link_status: None,
            blacklist,
            timer,
            sidebar: Sidebar::default(),
            toolbar_preview: None,
            settings,
            appearance_observer: Self::observe_appearance(window, cx),
            window_events: None,
            _shared_settings: shared_settings,
            _follow_snapshot_changes: cx
                .observe_global::<FollowSnapshotChanged>(Self::follow_snapshot_changed),
            _incognito: cx.observe_global::<Incognito>(|view, cx| {
                ui_core::feed::VideoIntent::clear(cx);
                view.history.discard_recent(cx);
                view.stop_card_previews(None, cx);
                view.home_accounts_changed(cx);
                view.refresh_live_browse_account(cx);
                view.refresh_pgc_privacy(cx);
                cx.notify();
            }),
            _message_events: message_events,
            _account_view_events: account_view_events,
            _account_events: account_events,
            _live_input_events: live_input_events,
            _shutdown_events: shutdown_events,
            _quit: quit,
        };
        cx.observe_global::<ui_core::card_follow::CardFollows>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<ui_core::feed::WatchLater>(|_, cx| cx.notify())
            .detach();
        cx.observe_global::<ReclaimCaches>(|view, cx| view.history.discard_recent(cx))
            .detach();
        cx.observe_global::<ui_core::feed::PlatformBlocksChanged>(Self::reload_platform_blocks)
            .detach();
        view.apply_theme(window, cx);
        if view.settings.wallpaper.path.is_some() {
            view.settings_view(window, cx);
        }
        if let Some(session) = startup.session {
            view.resume(session, window, cx);
            view.show_current_on_entry(true, window, cx);
        } else {
            view.show_current(window, cx);
        }
        view
    }

    fn observe_appearance(window: &mut Window, cx: &Context<Self>) -> (AnyWindowHandle, Subscription) {
        let observer = cx.observe_window_appearance(window, |view, window, cx| {
            if view.settings.theme.mode() == AppearanceMode::System {
                view.apply_theme(window, cx);
            }
        });
        (window.window_handle(), observer)
    }

    fn apply_theme(&self, window: &Window, cx: &mut Context<Self>) {
        let family = cx.global::<InterfaceFonts>().resolve(&self.settings).to_owned();
        ui::theme::apply(&self.settings.theme, window, &family, cx);
        self.position_window_buttons(window);
    }

    fn toolbar_height(&self) -> f32 {
        let height = self.toolbar_preview.unwrap_or(self.settings.window.toolbar_height);
        let minimum = f32::from(*platform::desktop::WindowPrefs::TOOLBAR_RANGE.start());
        f32::from(height) * self.settings.scale().max(ui::toolbar::TOOLBAR_BUTTON / minimum)
    }

    fn position_window_buttons(&self, _window: &Window) {
        #[cfg(target_os = "macos")]
        {
            use gpui_kit::component::{TITLE_BAR_HEIGHT, TitleBar};

            if let Some(mut position) = TitleBar::title_bar_options().traffic_light_position {
                let height = px(self.toolbar_height());
                position.y += (height - TITLE_BAR_HEIGHT) / 2.;
                _window.set_traffic_light_position(position);
            }
        }
    }

    fn palette(&self, window: &Window) -> Palette {
        Palette::for_theme(&self.settings.theme, window)
    }

    fn edit_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        edit: impl FnOnce(&mut Settings),
    ) {
        let mut next = cx.global::<CurrentSettings>().0.clone();
        edit(&mut next);
        let error = self.save_settings(next, window, cx).err();
        match &mut self.settings_panel {
            navigation::SettingsPanel::Deferred { error: pending, .. } => *pending = error,
            navigation::SettingsPanel::Ready { view, .. } => {
                view.update(cx, |settings, cx| settings.set_error(error, cx));
            }
        }
        cx.notify();
    }

    fn save_settings(
        &mut self,
        mut next: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<Settings, String> {
        if DataWork::busy(cx) {
            return Err("应用数据操作正在进行，请稍候。".into());
        }
        next.normalize();
        match local_data(cx).save_settings(&next) {
            Ok(()) => {
                let window_style_changed = self.settings.theme != next.theme
                    || self.settings.window.toolbar_height != next.window.toolbar_height
                    || self.settings.scale != next.scale
                    || self.settings.font_family != next.font_family;
                Self::publish_settings(next.clone(), cx);
                self.settings = next.clone();
                if window_style_changed {
                    self.apply_theme(window, cx);
                }
                Ok(next)
            }
            Err(error) => {
                local_data(cx).record_error("无法保存设置", &error.kind().to_string());
                Err(format!("无法保存设置：{error}"))
            }
        }
    }

    fn publish_settings(next: Settings, cx: &mut gpui_kit::App) {
        let current = &cx.global::<CurrentSettings>().0;
        let cache_path_changed = current.offline_cache_path != next.offline_cache_path;
        let system_media_changed = current.media.system_media != next.media.system_media;
        let network_changed = current.network != next.network;
        let cache_limit_changed = current.network.cache_max_bytes != next.network.cache_max_bytes;
        let shortcuts_changed = next.shortcuts != current.shortcuts;
        #[cfg(windows)]
        let system_titlebar_changed = current.window.system_titlebar != next.window.system_titlebar;
        let sponsor_changed = next.segments.enabled != current.segments.enabled
            || next.segments.server != current.segments.server;
        desktop::Desktop::set_window_behavior(next.window, cx);
        #[cfg(windows)]
        if system_titlebar_changed {
            desktop::Desktop::set_system_titlebar(next.window.system_titlebar, cx);
        }
        if cache_path_changed {
            let root = downloads::cache_path(next.offline_cache_path.as_ref(), cx);
            downloads::global(cx).update(cx, |queue, cx| queue.set_root(root, cx));
        }
        if system_media_changed {
            media_session::set_preferences(next.media.system_media, cx);
        }
        if network_changed {
            application(cx).set_network(&next.network);
        }
        if cache_limit_changed {
            crate::application(cx)
                .catalog()
                .set_cache_max_bytes(next.network.cache_max_bytes);
        }
        if sponsor_changed {
            sponsor::set_preferences(&next.segments, cx);
        }
        CurrentSettings::publish(next, cx);
        if shortcuts_changed {
            bind_application_keys(cx);
        }
    }

    fn reload_restored_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings = cx.global::<CurrentSettings>().0.clone();
        let settings = &self.settings;
        let incognito = match (Incognito::from_settings(settings), *cx.global::<Incognito>()) {
            (Incognito::Off, Incognito::Temporary) => Incognito::Temporary,
            (mode, _) => mode,
        };
        self.set_incognito(incognito, window, cx);
        self.apply_theme(window, cx);
    }

    fn open_window(&mut self, cx: &mut Context<Self>) {
        let opening = desktop::open_browser(cx);
        cx.spawn(async move |view, cx| {
            if let Err(error) = opening.await {
                let _ = view.update(cx, |view, cx| {
                    view.link_status = Some(format!("无法打开新窗口。{error}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn navigate_sidebar(
        &mut self,
        destination: Destination,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if destination == Destination::Dynamics
            && let Route::Dynamics { view, .. } = self.history.current()
            && view.read(cx).feed_tab().is_some()
        {
            view.update(cx, |feed, cx| feed.reselect_feed(cx));
            return;
        }
        self.navigate(destination, window, cx);
    }

    fn navigate(&mut self, destination: Destination, window: &mut Window, cx: &mut Context<Self>) {
        match destination {
            Destination::Home if matches!(self.history.current(), Route::List(Page::Home(_), _)) => {
                return;
            }
            Destination::Me if self.history.current().mine_tab().is_some() => return,
            Destination::Messages if self.current_messages().is_some() => return,
            Destination::Settings
                if matches!(self.history.current(), Route::List(Page::Settings(_), _)) =>
            {
                return;
            }
            _ => {}
        }
        self.open_page(Self::root_page(destination, self.last_home_tab, &self.settings), window, cx);
    }

    fn root_page(destination: Destination, home_tab: HomeTab, settings: &Settings) -> Page {
        let navigation = &settings.navigation;
        match destination {
            Destination::Home => {
                Page::Home(navigation.available_home_tab(navigation.home_start.unwrap_or(home_tab)))
            }
            Destination::Me => Page::Mine(navigation.mine_start),
            Destination::Messages => Page::Messages(MessageTab::Inbox),
            Destination::Settings => Page::Settings(SettingsSection::default()),
            _ => Page::Section(destination),
        }
    }

    fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visit = self.history.current_visit_id();
        self.navigate(Destination::Search, window, cx);
        if self.history.current_visit_id() == visit {
            self.cancel_pending_link(cx);
        }
        if let Some(search) = self.current_search() {
            search.update(cx, |search, cx| search.focus(window, cx));
        }
    }

    fn open_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if page == Page::Section(Destination::Dynamics) {
            self.open_dynamics(DynamicsScreen::Feed, window, cx);
            return;
        }
        self.open_page_at(page, None, window, cx);
    }

    fn open_page_with_subpage(
        &mut self,
        page: Page,
        subpage: Subpage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_page_at(page, Some(subpage), window, cx);
    }

    fn open_page_at(
        &mut self,
        page: Page,
        subpage: Option<Subpage>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(self.history.current(), Route::List(current, _) if *current == page) {
            if page == Page::Mine(MineTab::Media) && subpage.is_none() {
                self.open_subpage(Subpage::Space(space_view::SpaceSubpage::Home), window, cx);
            } else if let Some(subpage) = subpage {
                self.open_subpage(subpage, window, cx);
            }
            return;
        }
        let subpage = subpage.or_else(|| match page {
            Page::Mine(MineTab::Media) => Some(Subpage::Space(space_view::SpaceSubpage::Home)),
            Page::Mine(MineTab::Profile) => Some(Subpage::Space(space_view::SpaceSubpage::dynamics())),
            Page::Mine(tab) => mine::MineSubpage::default_for(tab).map(Subpage::Mine),
            _ => None,
        });
        let departure = Departure::to_page(page, self.settings.media.home_mini_player);
        let cached = match (page, self.history.current()) {
            (Page::Settings(_), Route::List(Page::Settings(_), state)) => Some(state.clone()),
            _ => self
                .history
                .retained_page(page)
                .cloned()
                .or_else(|| self.history.recent_page(page)),
        };
        if cached.is_some() {
            self.page_fade = Default::default();
        }
        let departure = if matches!((self.history.current(), &cached),
            (Route::List(_, active), Some(state)) if Rc::ptr_eq(active, state))
        {
            Departure::SameView
        } else {
            departure
        };
        self.push_route(departure, window, cx, |view, window, cx| {
            let route = match cached {
                Some(state) => Route::List(page, state),
                None => Self::list_route(
                    page,
                    &view.settings,
                    view.home_feeds.recommendation_source(&view.settings.feed),
                    &view.account_view,
                    window,
                    cx,
                ),
            };
            (route, subpage)
        });
    }

    fn list_route(
        page: Page,
        settings: &Settings,
        recommendation_source: app_core::feed::Source,
        account_view: &Entity<account_view::AccountView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Route {
        let scroll = ScrollHandle::new();
        let content = match page {
            Page::Home(_) => {
                PageContent::HomeFeed(RefCell::new(content::HomeFeed::new(recommendation_source)))
            }
            Page::Section(Destination::Anime | Destination::Film) => PageContent::Pgc(Box::default()),
            Page::Section(Destination::Live) => {
                PageContent::Live(RefCell::new(live_browse::LiveBrowse::new(cx)))
            }
            Page::Section(Destination::Search) => {
                let search = cx.new(|cx| SearchView::new(window, settings, cx));
                let events =
                    cx.subscribe_in(&search, window, |view, search, event: &OpenContent, window, cx| {
                        if view.current_search() != Some(search) {
                            return;
                        }
                        match event {
                            OpenContent::Video(link, open) => {
                                view.open_detail(link.clone(), open.clone(), window, cx);
                            }
                            OpenContent::Link { target, play_now } => {
                                view.open_link_target_with_playback(
                                    target,
                                    LinkPlayback { play_now: *play_now, ..Default::default() },
                                    window,
                                    cx,
                                );
                            }
                            OpenContent::NewWindow(target) => {
                                view.cancel_pending_link(cx);
                                view.open_link_in_new_window(target.clone(), window, cx);
                            }
                            OpenContent::Category(category) => {
                                view.open_subpage(Subpage::Search(*category), window, cx);
                            }
                            OpenContent::CancelPendingLink => view.cancel_pending_link(cx),
                        }
                    });
                PageContent::Search { view: search, _events: events }
            }
            Page::Messages(_) => {
                let messages =
                    cx.new(|cx| MessagesView::new(settings.messages, false, account_view.clone(), cx));
                let events = cx.subscribe_in(
                    &messages,
                    window,
                    |view, messages, event: &MessageEvent, window, cx| match event {
                        MessageEvent::UnreadChanged => {
                            if let Some(counts) = messages.read(cx).unread_counts() {
                                view.messages.update(cx, |monitor, cx| monitor.set_unread(counts, cx));
                            }
                        }
                        _ if view.current_messages() != Some(messages) => {}
                        MessageEvent::Open(url) => view.open_content_url(url, window, cx),
                        MessageEvent::OpenContent(target) => view.open_link_target(target, window, cx),
                        MessageEvent::SelectTab(tab) => {
                            view.open_message_tab(*tab, messages, window, cx)
                        }
                    },
                );
                PageContent::Messages { view: messages, _events: events }
            }
            Page::Settings(section) => {
                PageContent::Settings(SettingsVisit::new(section, scroll.clone(), window, cx))
            }
            Page::Mine(tab) => Self::mine_content(tab, window, cx),
            _ => PageContent::Plain,
        };
        PageState::list(page, scroll, content)
    }

    fn current_page(&self) -> Option<&Rc<PageState>> {
        match self.history.current() {
            Route::List(_, state) => Some(state),
            _ => None,
        }
    }

    fn current_search(&self) -> Option<&Entity<SearchView>> {
        match &self.current_page()?.content {
            PageContent::Search { view: search, .. } => Some(search),
            _ => None,
        }
    }

    fn current_messages(&self) -> Option<&Entity<MessagesView>> {
        match &self.current_page()?.content {
            PageContent::Messages { view: messages, .. } => Some(messages),
            _ => None,
        }
    }

    fn open_message_tab(
        &mut self,
        tab: MessageTab,
        messages: &Entity<MessagesView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Route::List(Page::Messages(current), state) = self.history.current() else {
            return;
        };
        if *current == tab {
            messages.update(cx, |messages, cx| messages.select_tab(tab, cx));
            return;
        }
        let route = Route::List(Page::Messages(tab), state.clone());
        self.push_route(Departure::SameView, window, cx, |_, _, _| (route, None));
    }

    fn open_article(
        &mut self,
        source: ArticleSource,
        anchor: Option<CommentAnchor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.push_route(Departure::Other, window, cx, |_, window, cx| {
            (Self::article_route(source, anchor, window, cx), None)
        });
    }

    fn article_route(
        source: ArticleSource,
        anchor: Option<CommentAnchor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Route {
        let article = cx.new(|cx| ArticleView::new(source, anchor, cx));
        let events = cx.subscribe_in(&article, window, |view, article, event: &ArticleEvent, window, cx| {
            if !matches!(view.history.current(), Route::Article { view: current, .. } if current == article) {
                return;
            }
            match event {
                ArticleEvent::Loaded => cx.notify(),
                ArticleEvent::Dynamic(id) => {
                    view.open_dynamics(DynamicsScreen::Post(DetailTarget::Dynamic(*id)), window, cx)
                }
                ArticleEvent::SignIn => {
                    view.open_settings(OpenSettings::Section(SettingsSection::Accounts), window, cx)
                }
            }
        });
        Route::Article { view: article, _events: Rc::new(events) }
    }

    fn open_comments(
        &mut self,
        source: CommentSource,
        url: url::Url,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let CommentSource::Dynamic(id) = source
            && CommentAnchor::parse(&url).is_none()
        {
            self.open_dynamics(DynamicsScreen::Post(DetailTarget::Dynamic(DynamicId(id))), window, cx);
            return;
        }
        self.push_route(Departure::Other, window, cx, |_, window, cx| {
            let route = Self::comments_route(Rc::new(CommentsVisit { source, url }), window, cx);
            (route, None)
        });
    }

    fn comments_route(visit: Rc<CommentsVisit>, window: &mut Window, cx: &mut Context<Self>) -> Route {
        let view = cx.new(|cx| CommentsView::page(visit.source, visit.url.clone(), window, cx));
        Route::Comments { view, visit }
    }

    fn open_dynamics(&mut self, screen: DynamicsScreen, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.history.current(), Route::Dynamics { view, .. } if view.read(cx).is_screen(&screen))
        {
            return;
        }
        let retained = matches!(screen, DynamicsScreen::Feed)
            .then(|| self.history.recent_feed(cx))
            .flatten();
        if retained.is_some() {
            self.page_fade = Default::default();
        }
        self.push_route(Departure::Other, window, cx, |_, window, cx| {
            (retained.unwrap_or_else(|| Self::dynamics_route(screen, window, cx)), None)
        });
    }

    fn dynamics_route(screen: DynamicsScreen, window: &mut Window, cx: &mut Context<Self>) -> Route {
        let dynamics = cx.new(|cx| DynamicsView::new(screen, composer_chrome, window, cx));
        let events = cx.subscribe_in(&dynamics, window, |view, dynamics, event: &DynamicsEvent, window, cx| {
            if !matches!(view.history.current(), Route::Dynamics { view: current, .. } if current == dynamics) {
                return;
            }
            match event {
                DynamicsEvent::SelectFeed(tab) => {
                    let subpage = Subpage::Dynamics(*tab);
                    if view.history.subpage().as_ref() == Some(&subpage) {
                        dynamics.update(cx, |view, cx| view.select_feed_tab(*tab, cx));
                    } else {
                        view.open_subpage(subpage, window, cx);
                    }
                }
                _ => view.handle_dynamic(event,window,cx),
            }
        });
        let toolbar = cx.observe_in(&dynamics, window, |view, dynamics, _, cx| {
            if matches!(view.history.current(), Route::Dynamics { view: current, .. } if *current == dynamics) {
                cx.notify();
            }
        });
        Route::Dynamics {
            view: dynamics,
            _subscriptions: Rc::new([events, toolbar]),
        }
    }

    fn handle_dynamic(&mut self, event: &DynamicsEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            DynamicsEvent::Open(screen) => self.open_dynamics(screen.clone(), window, cx),
            DynamicsEvent::SelectFeed(_) => {}
            DynamicsEvent::SignIn => {
                self.open_settings(OpenSettings::Section(SettingsSection::Accounts), window, cx)
            }
            DynamicsEvent::User(uid) => self.open_space(SpaceLink::home(*uid), window, cx),
            DynamicsEvent::Search(query) => {
                self.navigate(Destination::Search, window, cx);
                if let Some(search) = self.current_search() {
                    search.update(cx, |search, cx| search.search_text(query, window, cx));
                }
            }
            DynamicsEvent::Link(url) => self.open_content_url(url.as_str(), window, cx),
            DynamicsEvent::Share(card) => self.share_message(card.clone(), window, cx),
            DynamicsEvent::Playlist(playback) => self.open_list_playback(playback, window, cx),
        }
    }

    fn share_message(&mut self, card: ShareCard, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(Destination::Messages, window, cx);
        if let Some(messages) = self.current_messages() {
            messages.update(cx, |messages, cx| messages.share(card, window, cx));
        }
    }

    fn space_view(
        link: SpaceLink,
        mine: Option<Entity<account_view::AccountView>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<SpaceView>, Subscription) {
        let space = cx.new(|cx| {
            if let Some(accounts) = mine {
                SpaceView::for_mine(link, accounts, composer_chrome, window, cx)
            } else {
                SpaceView::new(link, composer_chrome, window, cx)
            }
        });
        let events = cx.subscribe_in(&space, window, |view, space, event: &SpaceEvent, window, cx| {
            let active = match view.history.current() {
                Route::Space { view, .. } => view == space,
                _ => view.mine_profile().as_ref() == Some(space),
            };
            if !active {
                return;
            }
            match event {
                SpaceEvent::Dynamic(event) => view.handle_dynamic(event, window, cx),
                SpaceEvent::Profile(uid) => view.open_space(SpaceLink::home(*uid), window, cx),
                SpaceEvent::Content(target) => view.open_link_target(target, window, cx),
                SpaceEvent::Playlist(playback) => view.open_list_playback(playback, window, cx),
                SpaceEvent::Favorites(location) => view.open_favorites(location.clone(), window, cx),
                SpaceEvent::Relations(tab) => view.open_mine_connections(*tab, window, cx),
                SpaceEvent::SelectSubpage(tab)
                    if view.history.current().mine_tab() == Some(MineTab::Media) && !tab.is_media() =>
                {
                    view.open_page_with_subpage(
                        Page::Mine(MineTab::Profile),
                        Subpage::Space(tab.clone()),
                        window,
                        cx,
                    );
                }
                SpaceEvent::SelectSubpage(tab) => {
                    view.open_subpage(Subpage::Space(tab.clone()), window, cx);
                }
            }
        });
        (space, events)
    }

    fn open_list_playback(
        &mut self,
        playback: &ListPlayback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_detail(
            playback.playlist().current().playback_link(playback.from_beginning()),
            VideoOpen {
                playlist: Some(playback.playlist().clone()),
                audio_only: playback.audio_only,
                play_now: true,
                ..Default::default()
            },
            window,
            cx,
        );
    }

    fn open_detail(
        &mut self,
        link: VideoLink,
        open: VideoOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_detail_with_presentation(link, open, None, window, cx);
    }

    fn open_detail_with_presentation(
        &mut self,
        link: VideoLink,
        open: VideoOpen,
        continuation: Option<PlayerContinuation>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let departure = if continuation.as_ref().is_some_and(PlayerContinuation::keeps_fullscreen) {
            Departure::FullscreenPlayback
        } else {
            Departure::Playback
        };
        let detail = self.push_detail(departure, window, cx, |view, window, cx| {
            cx.new(|cx| {
                let mut detail = DetailView::new(link, open, view.timer.clone(), window, cx);
                detail.set_danmaku_preferences(view.settings.danmaku.clone(), None, cx);
                detail
            })
        });
        if let Some(continuation) = continuation {
            detail.update(cx, |detail, cx| detail.continue_player(continuation, window, cx));
        }
    }

    fn open_season(
        &mut self,
        season: Season,
        start: Option<Duration>,
        open: SeasonOpen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = season.title.clone();
        let Some(playback) = detail::SeasonPlayback::new(season) else {
            self.link_status = Some(format!("{title} 暂无可播放分集。"));
            cx.notify();
            return;
        };
        self.push_detail(Departure::Playback, window, cx, |view, window, cx| {
            cx.new(|cx| {
                let mut detail =
                    DetailView::season(playback, start, open, view.timer.clone(), window, cx);
                detail.set_danmaku_preferences(view.settings.danmaku.clone(), None, cx);
                detail
            })
        });
    }

    fn open_pgc_url(&mut self, url: &url::Url, window: &mut Window, cx: &mut Context<Self>) {
        self.open_link_target(&LinkTarget::Page(url.clone()), window, cx);
    }

    fn open_live(&mut self, room: NonZeroU64, window: &mut Window, cx: &mut Context<Self>) {
        self.push_route_on_entry(RouteTransition::new_live(), window, cx, |view, window, cx| {
            (view.live_route(live_view::LiveVisit::Open(room), None, window, cx), None, ())
        });
    }

    fn live_route(
        &self,
        visit: live_view::LiveVisit,
        snapshot: Option<&live_view::LiveSnapshot>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Route {
        let live = cx.new(|cx| {
            LiveView::restore_with_snapshot(
                visit,
                snapshot,
                self.settings.media.clone(),
                self.timer.clone(),
                window,
                cx,
            )
        });
        let volume = cx.subscribe_in(&live, window, |view, live, change: &MediaChange, window, cx| {
            if matches!(view.playback_route(), Some(Route::Live { view: active, .. }) if active == live)
            {
                view.edit_settings(window, cx, |settings| change.apply(&mut settings.media));
                if matches!(change, MediaChange::PreferredCdn(..)) {
                    let error = view.settings_panel.error(cx).map(str::to_owned);
                    live.update(cx, |live, cx| match error {
                        Some(error) => live.player_hint(error, window, cx),
                        None => cx.notify(),
                    });
                }
            }
        });
        let mut last_audio = live.read(cx).background_audio();
        let mut last_title = live.read(cx).playback_title();
        let mut last_chat = live.read(cx).expanded_chat_state(window);
        let mut last_pinned = live.read(cx).player_pinned();
        let presentation = cx.observe_in(&live, window, move |owner, live, window, cx| {
            if matches!(owner.history.current(), Route::Live { view, .. } if *view == live) {
                let current = live.read(cx);
                let theater_changed = matches!(&owner.theater_view, Some(TheaterView::Live(view)) if *view == live)
                    != current.is_theater(window);
                let title = current.playback_title();
                let chat = current.expanded_chat_state(window);
                let pinned = current.player_pinned();
                if theater_changed || title != last_title || chat != last_chat || pinned != last_pinned {
                    last_title = title;
                    last_chat = chat;
                    last_pinned = pinned;
                    cx.notify();
                }
            }
            let audio = live.read(cx).background_audio();
            if audio != last_audio || audio.is_some() && owner.audio_menu.active().is_some() {
                last_audio = audio;
                cx.notify();
            }
        });
        Route::Live {
            view: live,
            _subscriptions: Rc::new([volume, presentation]),
        }
    }

    fn open_local_video(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = platform::desktop::video::validate_path(&path) {
            window.push_notification(format!("无法打开本地视频：{error}"), cx);
            return;
        }
        self.push_detail(Departure::Playback, window, cx, |view, window, cx| {
            cx.new(|cx| DetailView::local(path, view.timer.clone(), window, cx))
        });
    }

    fn open_cached(
        &mut self,
        key: Key,
        mut entries: Vec<Key>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let queue = downloads::global(cx);
        let queue = queue.read(cx);
        entries.retain(|key| {
            matches!(queue.media_availability(key), Some(MediaAvailability::Available { .. }))
        });
        let Some(index) = entries.iter().position(|entry| entry == &key) else {
            return;
        };
        let Some(playlist) = Playlist::new(entries, index, media_core::playlist::Order::Forward) else {
            return;
        };
        self.push_detail(Departure::Playback, window, cx, |view, window, cx| {
            cx.new(|cx| {
                let mut detail = DetailView::offline(playlist, view.timer.clone(), window, cx);
                detail.set_danmaku_preferences(view.settings.danmaku.clone(), None, cx);
                detail
            })
        });
    }

    fn push_detail(
        &mut self,
        departure: Departure,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(&Self, &mut Window, &mut Context<Self>) -> Entity<DetailView>,
    ) -> Entity<DetailView> {
        self.push_route_on_entry(
            RouteTransition::new_detail(departure),
            window,
            cx,
            |view, window, cx| {
                let detail = build(view, window, cx);
                let route = view.detail_route(detail.clone(), window, cx);
                (route, None, detail)
            },
        )
    }

    fn detail_route(
        &mut self,
        detail: Entity<DetailView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Route {
        detail.update(cx, |detail, cx| {
            detail.set_accounts(self.account_view.clone(), cx);
            detail.set_related_filters(&self.settings.feed.filters);
            detail.set_segment_preferences(&self.settings.segments, cx);
        });
        let comment_width = cx.subscribe_in(
            &detail,
            window,
            |view, detail, change: &ui_detail::CommentWidthChanged, window, cx| {
                if matches!(view.history.current(), Route::Detail { view: current, .. } if current == detail) {
                    view.edit_settings(window, cx, |settings| settings.player_comment_width = change.0);
                }
            },
        );
        let media = cx.subscribe_in(&detail, window, |view, detail, change: &MediaChange, window, cx| {
            if matches!(view.playback_route(), Some(Route::Detail { view: active, .. }) if active == detail) {
                view.edit_settings(window, cx, |settings| change.apply(&mut settings.media));
                if matches!(
                    change,
                    MediaChange::PreferredCdn(..)
                        | MediaChange::PlayerSidebarWidth(_)
                        | MediaChange::PlaylistCovers(_)
                ) {
                    let error = view.settings_panel.error(cx).map(str::to_owned);
                    detail.update(cx, |detail, cx| match error {
                        Some(error) => detail.player_hint(error, window, cx),
                        None => cx.notify(),
                    });
                }
            }
        });
        let search_text = cx.subscribe_in(
            &detail,
            window,
            |view, detail, event: &SearchText, window, cx| {
                if matches!(view.history.current(), Route::Detail { view: current, .. } if current == detail)
                {
                    view.navigate(Destination::Search, window, cx);
                    if let Some(search) = view.current_search() {
                        search.update(cx, |search, cx| search.search_text(&event.0, window, cx));
                    }
                }
            },
        );
        let danmaku_preferences = cx.subscribe_in(
            &detail,
            window,
            |view, detail, event: &DanmakuPreferences, window, cx| {
                if matches!(event, DanmakuPreferences::SaveDefaults(_)) {
                    if matches!(view.playback_route(), Some(Route::Detail { view: active, .. }) if active == detail) {
                        let mut next = cx.global::<CurrentSettings>().0.clone();
                        event.apply(&mut next.danmaku);
                        let result = view.save_settings(next, window, cx).map(|settings| settings.danmaku);
                        detail.update(cx, |detail, cx| {
                            detail.finish_saving_danmaku_defaults(result, cx);
                        });
                    }
                    return;
                }
                if matches!(view.history.current(), Route::Detail { view: current, .. } if current == detail) {
                    let already_blocked = if let DanmakuPreferences::AddKeyword(keyword) = event {
                        cx.global::<CurrentSettings>().0.danmaku.has_keyword(keyword)
                    } else {
                        false
                    };
                    view.edit_settings(window, cx, |settings| event.apply(&mut settings.danmaku));
                    let error = view.settings_panel.error(cx).map(str::to_owned);
                    detail.update(cx, |detail, cx| {
                        detail.set_danmaku_preferences(view.settings.danmaku.clone(), error.clone(), cx);
                        if matches!(event, DanmakuPreferences::ToggleWithHint)
                            && detail.is_player_fullscreen(window)
                        {
                            let message = error.as_deref().unwrap_or_else(|| {
                                ui::player::danmaku_hint(view.settings.danmaku.enabled)
                            });
                            detail.player_hint(message, window, cx);
                        }
                    });
                    if let DanmakuPreferences::AddKeyword(keyword) = event
                        && error.is_none()
                        && view.settings.danmaku.has_keyword(keyword)
                    {
                        let message = if already_blocked {
                            "该内容已在全局弹幕屏蔽词中。"
                        } else {
                            "已加入全局屏蔽词，将屏蔽包含该词的弹幕。"
                        };
                        window.push_notification(message, cx);
                    }
                }
            },
        );
        let related = cx.subscribe_in(
            &detail,
            window,
            |view, detail, event: &OpenRelated, window, cx| {
                if matches!(view.history.current(), Route::Detail { view: current, .. } if current == detail) {
                    let card = event.card.clone();
                    let link = VideoLink {
                        id: VideoId::Bv(card.bvid.clone()),
                        part: None,
                        start: None,
                    };
                    let continuation = match event.action {
                        RelatedAction::ContinueInPlayer => Some(detail.read(cx).player_continuation(window)),
                        _ => None,
                    };
                    let play_now = !matches!(event.action, RelatedAction::Open);
                    view.open_detail_with_presentation(
                        link, VideoOpen { card: Some(card), play_now, ..Default::default() }, continuation, window, cx,
                    );
                }
            },
        );
        let season_event = cx.subscribe_in(&detail, window, |view, detail, event: &SeasonEvent, window, cx| {
            if !matches!(view.history.current(), Route::Detail { view: current, .. } if current == detail) {
                return;
            }
            match event {
                SeasonEvent::Open(link) => view.open_playback_link(PlaybackLink::Season(*link, None), None, window, cx),
                SeasonEvent::Reviews { media, title, rating } => {
                    view.push_route(Departure::Other, window, cx, |_, window, cx| {
                        let reviews = cx.new(|cx| PgcReviews::new(*media, title.clone(), *rating, window, cx));
                        (Route::PgcReviews(reviews), None)
                    });
                }
                SeasonEvent::SignIn => {
                    view.open_settings(OpenSettings::Section(SettingsSection::Accounts), window, cx)
                }
                SeasonEvent::Collection { id, owner, title } => view.open_favorites(
                    favorites_view::Location::Detail {
                        id: SubscriptionId::Season(*id),
                        title: title.clone(),
                        origin: owner.map_or(favorites_view::DetailOrigin::Subscription, favorites_view::DetailOrigin::Member),
                    },
                    window, cx,
                ),
            }
        });
        let mut last_audio = detail.read(cx).background_audio();
        let mut last_title = detail.read(cx).playback_title();
        let presentation = cx.observe_in(&detail, window, move |owner, detail, window, cx| {
            if matches!(owner.history.current(), Route::Detail { view, .. } if *view == detail) {
                let current = detail.read(cx);
                let theater_changed =
                    matches!(&owner.theater_view, Some(TheaterView::Detail(view)) if *view == detail)
                        != current.is_theater(window);
                let title = current.playback_title();
                if theater_changed || title != last_title {
                    last_title = title;
                    cx.notify();
                }
            }
            if let Some(background) = &owner.background_playback
                && background.is_external()
                && matches!(&background.route, Route::Detail { view, .. } if *view == detail)
                && !detail.read(cx).has_external_presentation()
            {
                owner.stop_background_playback(Some(window), cx);
                cx.notify();
            }
            let audio = detail.read(cx).background_audio();
            if audio != last_audio || audio.is_some() && owner.audio_menu.active().is_some() {
                last_audio = audio;
                cx.notify();
            }
        });
        Route::Detail {
            view: detail,
            _subscriptions: Rc::new([
                search_text,
                comment_width,
                danmaku_preferences,
                related,
                media,
                season_event,
                presentation,
            ]),
        }
    }

    fn push_route(
        &mut self,
        departure: Departure,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(&Self, &mut Window, &mut Context<Self>) -> (Route, Option<Subpage>),
    ) {
        self.push_route_on_entry(RouteTransition::open(departure), window, cx, |view, window, cx| {
            let (route, subpage) = build(view, window, cx);
            (route, subpage, ())
        });
    }

    fn push_route_on_entry<R>(
        &mut self,
        transition: RouteTransition,
        window: &mut Window,
        cx: &mut Context<Self>,
        build: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> (Route, Option<Subpage>, R),
    ) -> R {
        self.transition_route(transition, window, cx, |view, window, cx| {
            let (route, subpage, value) = build(view, window, cx);
            if std::mem::take(&mut view.opening_external_target)
                && matches!(route, Route::Detail { .. })
                && subpage.is_none()
            {
                view.history.replace_current(route);
            } else {
                view.history.push_at(route, subpage);
            }
            value
        })
    }

    fn transition_route<R>(
        &mut self,
        transition: RouteTransition,
        window: &mut Window,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) -> R,
    ) -> R {
        self.clear_guide(cx);
        transition.run(
            &mut (self, window, cx),
            |(view, window, cx), departure, entry| {
                let new_playback = matches!(entry, RouteEntry::NewLive | RouteEntry::NewDetail);
                if new_playback {
                    SuspendedPlayback::release(cx);
                }
                view.prepare_route_transition(departure, window, cx);
                if new_playback {
                    view.stop_background_playback(Some(window), cx);
                }
            },
            |(view, window, cx)| change(view, window, cx),
            |(view, window, cx), entry| match entry {
                RouteEntry::Open | RouteEntry::NewLive => view.show_current(window, cx),
                RouteEntry::History => view.show_current_on_entry(true, window, cx),
                RouteEntry::NewDetail => {
                    view.prune_history_snapshots(window, cx);
                    view.enter_playback_history(window, cx);
                    cx.notify();
                }
            },
        )
    }

    fn leave_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_current_for(Departure::Other, window, cx);
    }

    fn leave_current_for(&mut self, departure: Departure, window: &mut Window, cx: &mut Context<Self>) {
        self.prepare_route_transition(departure, window, cx);
    }

    fn prepare_route_transition(
        &mut self,
        departure: Departure,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_theater_view(None, window, cx);
        self.playback_return.cancel();
        self.remember_current_subpage(cx);
        if let Some(view) = self.settings_panel.view() {
            view.update(cx, |settings, _| settings.deactivate());
        }
        self.settings.scale = cx.global::<CurrentSettings>().0.scale;
        self.cancel_browse_resize();
        self.cancel_mini_player_resize();
        self.clear_history_swipe_for_page_change(cx);
        self.cover_press.take();
        self.stop_card_previews(Some(window), cx);
        self.close_gallery(Some(window), cx);
        match self.history.current() {
            Route::Space { view, .. } => view.update(cx, |space, _| space.deactivate()),
            _ => {
                if let Some(view) = self.mine_profile() {
                    view.update(cx, |space, _| space.deactivate());
                }
            }
        }
        self.cancel_pending_link(cx);
        self.timer.update(cx, |timer, cx| timer.cancel_waiting(cx));
        let visit_id = self.history.current_visit_id();
        let route = self.history.current().clone();
        let exit_fullscreen = departure != Departure::FullscreenPlayback
            && window.is_fullscreen()
            && match &route {
                Route::Detail { view, .. } => view.read(cx).owns_native_fullscreen(),
                Route::Live { view, .. } => view.read(cx).owns_native_fullscreen(),
                _ => false,
            };
        let background = match &route {
            Route::Detail { view, _subscriptions } => {
                if let Some(sample) = view.read(cx).cdn_sample() {
                    match &mut self.settings_panel {
                        navigation::SettingsPanel::Deferred { sample: pending, .. } => {
                            *pending = Some(sample);
                        }
                        navigation::SettingsPanel::Ready { view, .. } => {
                            view.update(cx, |settings, _| settings.set_cdn_sample(sample));
                        }
                    }
                }
                self.archive_detail(visit_id, view, window, cx);
                let can_suspend = departure.allows_suspend() && SuspendedPlayback::can_retain(cx);
                match view.update(cx, |view, cx| view.deactivate(departure, can_suspend, window, cx)) {
                    detail::Deactivation::Continued(presentation) => Some(presentation),
                    detail::Deactivation::Suspended => {
                        SuspendedPlayback::retain(
                            navigation::VisitKey::new(window, visit_id),
                            SuspendedDetail {
                                view: view.clone(),
                                subscriptions: _subscriptions.clone(),
                            },
                            cx,
                        );
                        None
                    }
                    detail::Deactivation::Stopped => None,
                }
            }
            Route::Live { view, .. } => {
                self.archive_live(visit_id, view, window, cx);
                view.update(cx, |view, cx| view.deactivate(departure, window, cx))
            }
            Route::Comments { visit, .. } => {
                self.history.archive(visit_id, ArchivedRoute::Comments(visit.clone()));
                None
            }
            _ => {
                if departure != Departure::SameView {
                    self.leave_home_feed();
                    self.history.leave_browse(&route, cx);
                }
                None
            }
        };
        if let Some(presentation) = background {
            self.stop_background_playback(Some(window), cx);
            self.background_playback =
                Some(BackgroundPlayback::new(visit_id, route.clone(), presentation, window, cx));
        }
        if exit_fullscreen {
            window.toggle_fullscreen();
        }
    }

    fn playback_route(&self) -> Option<&Route> {
        match self.history.current() {
            route @ (Route::Detail { .. } | Route::Live { .. }) => Some(route),
            _ => self.background_playback.as_ref().map(|playback| &playback.route),
        }
    }

    fn stop_background_playback(&mut self, mut window: Option<&mut Window>, cx: &mut Context<Self>) {
        if let Some(playback) = self.background_playback.take() {
            match playback.route {
                Route::Detail { view, .. } => {
                    if let Some(window) = window.as_deref_mut() {
                        self.archive_detail(playback.visit_id, &view, window, cx);
                    }
                    view.update(cx, |view, cx| view.stop_background(window, cx));
                }
                Route::Live { view, .. } => {
                    if let Some(window) = window.as_deref_mut() {
                        self.archive_live(playback.visit_id, &view, window, cx);
                    }
                    view.update(cx, |view, cx| view.stop(window, cx));
                }
                _ => unreachable!(),
            }
        }
    }

    fn enter_playback_history(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.home_depth().is_some_and(|depth| depth >= 2) {
            ui::release_home_covers(window, cx);
        }
    }

    fn close_gallery(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) -> bool {
        if let Some(lightbox) = self.lightbox.take() {
            lightbox.update(cx, |lightbox, cx| lightbox.close(window, cx));
            cx.notify();
            return true;
        }
        let Some(gallery) = self.gallery.take() else {
            return false;
        };
        gallery.update(cx, |gallery, cx| gallery.close(window, cx));
        cx.notify();
        true
    }

    fn on_shutdown(
        &self,
        timer: Entity<shutdown::Timer>,
        event: &shutdown::Expired,
        cx: &mut Context<Self>,
    ) {
        if event.wait
            && let Some(Route::Detail { view, .. }) = self.playback_route()
            && view.read(cx).playing_vod()
        {
            timer.update(cx, |timer, cx| timer.wait_for_end(event.action, cx));
            return;
        }
        match event.action {
            shutdown::Action::Quit => cx.defer(|cx| cx.quit()),
            shutdown::Action::Pause => match self.playback_route() {
                Some(Route::Detail { view, .. }) => {
                    view.update(cx, |view, cx| view.pause_for_timer(cx));
                }
                Some(Route::Live { view, .. }) => {
                    view.update(cx, |view, cx| view.pause_for_timer(cx));
                }
                _ => {}
            },
        }
    }

    pub(crate) fn stop_card_previews(
        &mut self,
        mut window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        ui_core::feed::VideoIntent::cancel_pending(cx);
        self.clear_feed_preview(window.as_deref_mut(), cx);
        self.stop_live_preview(window, cx);
    }

    pub(crate) fn prepare_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_current_for(Departure::Closing, window, cx);
        self.stop_background_playback(Some(window), cx);
        let id = window.window_handle().window_id();
        SuspendedPlayback::release_for_window(id, cx);
        navigation::PageSnapshotCache::retain_for_window(id, |_| false, cx);
    }

    pub(crate) fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if window.focused(cx).is_none() {
            window.focus(self.page_focus(), cx);
        }
        self.window_events = Some([
            self.observe_guide(window, cx),
            cx.on_focus_lost(window, |view, window, cx| {
                if let Some(focus) = window.focus_lost_restore_target(cx) {
                    window.focus(&focus, cx);
                } else {
                    view.restore_page_focus(window, cx);
                }
            }),
            cx.on_focus_out(&self.focus, window, |view, _, _, cx| {
                view.clear_guide(cx);
                view.cancel_history_swipe(cx);
            }),
            cx.observe_global_in::<preferences::changes::DataRestored>(window, |view, window, cx| {
                let restored = *cx.global::<preferences::changes::DataRestored>();
                if restored.settings {
                    view.reload_restored_settings(window, cx);
                }
                view.refresh_local_blocks(cx);
                cx.notify();
            }),
            cx.observe_window_visibility(window, |view, visibility, window, cx| {
                if !visibility.is_visible() {
                    view.cancel_sidebar_drag(cx);
                    view.cancel_history_swipe(cx);
                    let mini_player_resize_cancelled = view.cancel_mini_player_resize();
                    if view.cancel_browse_resize() || mini_player_resize_cancelled {
                        cx.notify();
                    }
                    view.stop_card_previews(Some(window), cx);
                }
                view.visibility_changed(visibility, cx);
            }),
            cx.observe_window_activation(window, |view, window, cx| {
                cx.notify();
                if !window.is_window_active() {
                    view.clear_guide(cx);
                    view.cancel_sidebar_drag(cx);
                    view.cancel_history_swipe(cx);
                    view.cancel_browse_resize();
                    view.cancel_mini_player_resize();
                    view.stop_card_previews(Some(window), cx);
                    return;
                }
                #[cfg(any(target_os = "macos", windows))]
                gpui_kit::base::apply_system_reduce_motion(cx);
                if let Route::Dynamics { view, .. } = view.history.current()
                    && view.read(cx).feed_tab().is_some()
                {
                    view.update(cx, |feed, cx| feed.activate(cx));
                }
                match view.playback_route() {
                    Some(Route::Detail { view, .. }) => {
                        view.update(cx, |player, cx| player.focus_player(window, cx));
                    }
                    Some(Route::Live { view, .. }) => {
                        view.update(cx, |player, cx| player.focus_player(window, cx));
                    }
                    _ => {}
                }
            }),
        ]);
    }

    pub(crate) fn visibility_changed(&self, visibility: WindowVisibility, cx: &mut Context<Self>) {
        let route = self
            .embedded_player()
            .map_or_else(|| self.history.current(), |playback| &playback.route);
        match route {
            Route::Detail { view, .. } => {
                view.update(cx, |detail, cx| detail.visibility_changed(visibility, cx))
            }
            Route::Live { view, .. } => {
                view.update(cx, |live, cx| live.visibility_changed(visibility.is_visible(), cx))
            }
            _ => {}
        }
    }

    fn dismiss_route_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.history.current() {
            Route::Article { view, .. } => view.update(cx, |article, cx| article.dismiss(window, cx)),
            Route::Dynamics { view, .. } => view.update(cx, |dynamics, cx| dynamics.dismiss(window, cx)),
            _ => false,
        }
    }

    fn travel(&mut self, direction: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_history_swipe(cx);
        let dismissed = self.close_gallery(Some(window), cx)
            || (direction < 0 && self.dismiss_route_panel(window, cx));
        let transition = if dismissed {
            None
        } else {
            RouteTransition::travel(&self.history, direction, self.settings.media.home_mini_player)
        };
        let Some(transition) = transition else {
            self.cancel_pending_link(cx);
            return;
        };
        self.transition_route(transition, window, cx, |view, _, _| {
            view.page_fade = Default::default();
            view.history.travel(direction);
        });
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cover_press.take();
        if self.cancel_mini_player_resize() {
            cx.notify();
            return;
        }
        if self.browse_resize.pressed() {
            self.cancel_browse_resize();
            cx.notify();
            return;
        }
        if self.close_gallery(Some(window), cx) {
            return;
        }
        if !window.has_active_dialog(cx)
            && !shortcuts::has_context(window, "Input")
            && self.close_settings_search(window, cx)
        {
            return;
        }
        if self.settings_detail().is_some()
            && !window.has_active_dialog(cx)
            && !shortcuts::has_context(window, "Input")
        {
            self.travel(-1, window, cx);
            return;
        }
        let dismissed = match self.history.current() {
            Route::Detail { view, .. } => view.update(cx, |view, cx| view.dismiss_player(window, cx)),
            Route::Live { view, .. } => view.update(cx, |view, cx| view.dismiss_player(window, cx)),
            Route::Comments { view, .. } => view.update(cx, |view, cx| view.dismiss_panel(window, cx)),
            _ => self
                .current_favorites()
                .is_some_and(|view| view.update(cx, FavoritesView::dismiss_panel)),
        };
        if dismissed {
            return;
        }
        if self
            .current_search()
            .is_some_and(|search| search.read(cx).back_on_escape())
            && !window.has_active_dialog(cx)
        {
            self.travel(-1, window, cx);
        } else if self.focus.contains_focused(window, cx) && shortcuts::has_context(window, "Input") {
            self.restore_page_focus(window, cx);
        } else {
            self.cancel_history_swipe(cx);
            self.dismiss_route_panel(window, cx);
        }
    }

    fn show_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_current_on_entry(false, window, cx);
    }

    fn show_current_on_entry(
        &mut self,
        from_history: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prune_history_snapshots(window, cx);
        let key = navigation::VisitKey::new(window, self.history.current_visit_id());
        let mut delayed = false;
        if self.history.current().is_playback() {
            self.enter_playback_history(window, cx);
            if let Some(playback) = self.background_playback.take_if(|playback| {
                playback.visit_id == key.id || playback.route.same_player(self.history.current())
            }) {
                self.history.replace_current(playback.route);
            } else {
                self.stop_background_playback(Some(window), cx);
            }
            if let Route::Archived(ArchivedRoute::Detail(_)) = self.history.current() {
                if let Some(detail) = SuspendedPlayback::take::<SuspendedDetail>(key, cx) {
                    let snapshot = navigation::PageSnapshotCache::get(key, cx);
                    detail.view.update(cx, |view, cx| {
                        if let Some(navigation::PageSnapshot::Detail(snapshot)) = snapshot.as_deref() {
                            view.seed_history_poster(snapshot);
                        }
                        view.resume_suspended(window, cx);
                    });
                    self.history.replace_current(detail.into());
                }
            } else {
                SuspendedPlayback::release(cx);
            }
        }
        if let Route::Archived(route) = self.history.current().clone() {
            let snapshot = navigation::PageSnapshotCache::get(key, cx);
            let route = match route {
                ArchivedRoute::Detail(visit) => {
                    let snapshot = match snapshot.as_deref() {
                        Some(navigation::PageSnapshot::Detail(snapshot)) => Some(snapshot.as_ref()),
                        _ => None,
                    };
                    delayed = from_history;
                    let detail = cx.new(|cx| {
                        DetailView::restore_with_snapshot(
                            &visit,
                            snapshot,
                            self.timer.clone(),
                            window,
                            cx,
                        )
                    });
                    self.detail_route(detail, window, cx)
                }
                ArchivedRoute::Live(visit) => {
                    let snapshot = match snapshot.as_deref() {
                        Some(navigation::PageSnapshot::Live(snapshot)) => Some(snapshot.as_ref()),
                        _ => None,
                    };
                    delayed = from_history;
                    self.live_route(visit, snapshot, window, cx)
                }
                ArchivedRoute::Comments(visit) => Self::comments_route(visit, window, cx),
                ArchivedRoute::Inactive(visit) => {
                    if let Some(page) = visit.page()
                        && let Some(home) = self.history.retained_page(page)
                    {
                        Route::List(page, home.clone())
                    } else {
                        self.restore_inactive((*visit).clone(), window, cx)
                    }
                }
            };
            self.history.replace_current(route);
        }
        if delayed {
            if let Route::Detail { view, .. } = self.history.current() {
                let focus = view.read(cx).keyboard_focus().clone();
                window.focus(&focus, cx);
            } else {
                window.focus(&self.focus, cx);
            }
            self.schedule_history_activation(window, cx);
            cx.notify();
            return;
        }
        self.refresh_platform_blocks(cx);
        let subpage = self.history.entry_subpage(&self.settings.navigation);
        match self.history.current() {
            Route::List(page, _) => {
                let page = *page;
                if let Page::Home(tab) = page {
                    self.last_home_tab = tab;
                }
                self.enter_browse_subpage(
                    match &subpage {
                        Some(Subpage::Browse(tab)) => Some(*tab),
                        _ => None,
                    },
                    cx,
                );
                if let Some(Subpage::Search(category)) = subpage
                    && let Some(search) = self.current_search()
                {
                    search.update(cx, |search, cx| search.restore_category(category, cx));
                }
                match page {
                    Page::Home(tab) => self.enter_home_tab(tab, window, cx),
                    Page::Mine(MineTab::Library(Library::Offline)) => {
                        downloads::global(cx).update(cx, |queue, cx| queue.check_media(cx));
                    }
                    Page::Mine(MineTab::Blacklist) => self.refresh_local_blocks(cx),
                    Page::Mine(MineTab::Media | MineTab::Profile | MineTab::Connections) => {
                        self.refresh_mine_account(true, window, cx);
                    }
                    _ => {}
                }
                match self.current_page().map(|page| &page.content) {
                    Some(PageContent::Library { view, .. }) => {
                        view.update(cx, |list, cx| list.refresh_account(cx));
                    }
                    Some(PageContent::Favorites { view, .. }) => {
                        view.update(cx, |favorites, cx| favorites.activate(cx));
                    }
                    _ => {}
                }
                if let Page::Settings(section) = page {
                    if let Some(PageContent::Settings(visit)) =
                        self.current_page().map(|page| &page.content)
                    {
                        let visit = visit.clone();
                        let detail = self.settings_detail();
                        self.settings_view(window, cx).update(cx, |settings, cx| {
                            settings.activate(section, visit, detail, window, cx);
                        });
                    }
                    self.refresh_local_blocks(cx);
                }
                if let Page::Messages(tab) = page
                    && let Some(messages) = self.current_messages()
                {
                    messages.update(cx, |messages, cx| {
                        messages.activate_tab(tab, self.settings.messages, cx)
                    });
                }
                if let Some(focus) = self
                    .current_page()
                    .and_then(|state| state.resume_focus.borrow_mut().take())
                {
                    window.focus(&focus, cx);
                } else if let Some(search) = self.current_search() {
                    search.update(cx, |search, cx| search.focus(window, cx));
                } else {
                    window.focus(self.page_focus(), cx);
                }
                match subpage {
                    Some(Subpage::Mine(tab)) => self.restore_mine_subpage(tab, window, cx),
                    Some(Subpage::Space(tab)) => self.restore_space_subpage(tab, window, cx),
                    _ => {}
                }
            }
            Route::Detail { view: detail, .. } => detail.update(cx, |detail, cx| {
                detail.set_danmaku_preferences(self.settings.danmaku.clone(), None, cx);
                detail.set_related_filters(&self.settings.feed.filters);
                detail.set_media_preferences(self.settings.media.clone(), window, cx);
                detail.set_segment_preferences(&self.settings.segments, cx);
                detail.activate(window, cx);
            }),
            Route::Live { view, .. } => {
                view.update(cx, |live, cx| live.activate(self.settings.media.clone(), window, cx))
            }
            Route::Comments { view: comments, .. } => {
                window.focus(&self.focus, cx);
                comments.update(cx, |comments, cx| comments.activate(cx));
            }
            Route::Article { view, .. } => {
                window.focus(&self.focus, cx);
                view.update(cx, |article, cx| article.activate(cx));
            }
            Route::PgcReviews(view) => {
                window.focus(&self.focus, cx);
                view.update(cx, |reviews, cx| reviews.activate(cx));
            }
            Route::Dynamics { view, .. } => {
                window.focus(&self.focus, cx);
                let target = match subpage {
                    Some(Subpage::Dynamics(tab)) => Some(tab),
                    _ => None,
                };
                view.update(cx, |dynamics, cx| dynamics.enter(target, cx));
            }
            Route::Space { view, .. } => {
                window.focus(&self.focus, cx);
                view.update(cx, |space, cx| {
                    space.activate(window, cx);
                    if let Some(Subpage::Space(tab)) = subpage {
                        space.restore_subpage(tab, window, cx);
                    }
                });
            }
            Route::Favorites { view, .. } => {
                window.focus(&self.focus, cx);
                view.update(cx, |favorites, cx| favorites.activate(cx));
            }
            Route::Archived(_) => unreachable!(),
        }
        self.remember_current_subpage(cx);
        cx.notify();
    }
}

impl Render for MainView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui_core::services::CachePolicy::record_activity(cx);
        if let Some(error) = self.home_feeds.block_error.take() {
            window.defer(cx, move |window, cx| window.push_notification(error, cx));
        }
        if cx.reduce_motion() {
            self.reduce_live_preview_motion(window, cx);
            self.reduce_feed_preview_motion(window, cx);
        }
        let image_scope = self.history.current().image_claim_scope();
        ui::begin_image_cache_frame(window, self.history.current_visit_id(), image_scope, cx);
        let feed_cover_frame = match self.history.current() {
            Route::List(Page::Home(_), _) => ui::FeedCoverFrame::Home,
            Route::List(Page::Section(Destination::Search), _) => ui::FeedCoverFrame::Search,
            Route::Detail { .. } | Route::Live { .. }
                if matches!(
                    self.history.route_at_offset(-1).and_then(Route::list_page),
                    Some(Page::Home(_) | Page::Section(Destination::Search))
                ) =>
            {
                ui::FeedCoverFrame::AdjacentPlayback
            }
            _ => ui::FeedCoverFrame::Other,
        };
        ui::begin_feed_cover_frame(window, feed_cover_frame, cx);
        let (player_fullscreen, theater_view) = match self.history.current() {
            Route::Detail { view, .. } => {
                let detail = view.read(cx);
                (
                    detail.is_player_fullscreen(window),
                    detail.is_theater(window).then(|| TheaterView::Detail(view.clone())),
                )
            }
            Route::Live { view, .. } => {
                let live = view.read(cx);
                (
                    live.is_player_fullscreen(window),
                    live.is_theater(window).then(|| TheaterView::Live(view.clone())),
                )
            }
            _ => (false, None),
        };
        let theater = theater_view.is_some();
        self.set_theater_view(theater_view, window, cx);
        self.cancel_unavailable_history_swipe(window, cx);
        let scale = self.settings.scale();
        let [viewport, mut height] =
            navigation::chrome::workspace_size(window, self.toolbar_height(), player_fullscreen);
        let sidebar = self.sidebar_layout(!player_fullscreen && !theater, viewport, window, cx);
        let sidebar_width = sidebar.as_ref().map(|layout| layout.width);
        let width = viewport - sidebar.as_ref().map_or(0., |layout| layout.target);
        let offset = sidebar.as_ref().map_or(0., |layout| layout.content_offset());
        let bottom_navigation = !player_fullscreen
            && !theater
            && self.settings.navigation.layout == preferences::NavigationLayout::Bottom;
        if bottom_navigation {
            height = (height - navigation::chrome::BOTTOM_HEIGHT * scale).max(1.);
        }
        let audio = self.background_audio(cx);
        if let Some(audio) = &audio {
            use background_playback::AudioPanel;
            if (self.audio_menu.active() == Some(AudioPanel::Badge)
                && self.timer.read(cx).remaining_label().is_none())
                || (self.audio_menu.active() == Some(AudioPanel::Episodes)
                    && audio.episode_label.is_none())
            {
                self.audio_menu.close();
            }
            height = (height - background_playback::AUDIO_HEIGHT).max(1.);
        } else {
            self.audio_menu.close();
        }
        let mini_player = self.mini_player([width, height], window, cx);
        let preview = self
            .current_settings_visit()
            .and_then(|_| self.settings_panel.view()?.read(cx).theme_preview(window, cx));
        let wallpaper = if !player_fullscreen && self.settings.wallpaper.path.is_some() {
            self.settings_panel.view().and_then(|view| view.read(cx).wallpaper(cx))
        } else {
            None
        };
        let palette = preview.unwrap_or_else(|| self.palette(window));
        let (palette, background) = if let Some((image, adjustments)) = wallpaper {
            let playback = matches!(self.history.current(), Route::Detail { .. } | Route::Live { .. });
            let (palette, layer) = ui::wallpaper::layer(
                image,
                adjustments,
                palette,
                playback,
                gpui_kit::component::window_content_size(window),
            );
            (palette, Some(layer))
        } else {
            (palette, None)
        };
        window.set_rem_size(ui::BASE_REM_SIZE * scale);
        if self.appearance_observer.0 != window.window_handle() {
            self.appearance_observer = Self::observe_appearance(window, cx);
            cx.defer_in(window, |view, window, cx| view.apply_theme(window, cx));
        }

        let titlebar = (!player_fullscreen).then(|| desktop::titlebar(window, cx)).flatten();
        let (playback_toolbar, title_placement) = if !player_fullscreen
            && matches!(self.history.current(), Route::Detail { .. } | Route::Live { .. })
        {
            let (toolbar, title_placement) =
                self.toolbar(sidebar_width, titlebar.is_some(), palette, window, cx);
            (Some(toolbar), title_placement)
        } else {
            (None, PlaybackTitlePlacement::Page)
        };
        let content = match self.history.current().clone() {
            Route::List(Page::Section(Destination::Search), state) => {
                let PageContent::Search { view: search, .. } = &state.content else {
                    unreachable!()
                };
                let scroll = search.read(cx).results_scroll().cloned();
                let pane = scroll.as_ref().map(|scroll| self.grid_pane(width, scroll, window, cx));
                let grid = search.update(cx, |search, cx| {
                    search.set_embedded_player_visible(mini_player.is_some(), cx);
                    search.set_layout(width, pane.map(|pane| pane.width()), palette, &self.settings, cx)
                });
                if let Some(pane) = pane {
                    self.grid_surface(pane, grid, search.clone(), palette, window, cx)
                        .into_any_element()
                } else {
                    self.cancel_browse_resize();
                    search.clone().into_any_element()
                }
            }
            Route::List(Page::Messages(_), state) => {
                let PageContent::Messages { view: messages, .. } = &state.content else {
                    unreachable!()
                };
                messages.update(cx, |messages, cx| {
                    messages.set_layout(width, scale, palette, self.settings.messages, cx)
                });
                messages.clone().into_any_element()
            }
            Route::List(page, state) => self
                .page_view(page, &state, width, palette, window, cx)
                .into_any_element(),
            Route::Detail { view: detail, .. } => {
                detail.update(cx, |detail, cx| {
                    detail.set_layout(width, height, title_placement, palette, &self.settings, cx)
                });
                detail.into_any_element()
            }
            Route::Live { view, .. } => {
                view.update(cx, |live, cx| live.set_layout(width, height, title_placement, palette, cx));
                view.into_any_element()
            }
            Route::Comments { view: comments, .. } => {
                comments.update(cx, |comments, cx| {
                    comments.set_layout(
                        width,
                        palette,
                        &self.settings.comments,
                        self.settings.interactions,
                        cx,
                    )
                });
                comments.into_any_element()
            }
            Route::Article { view, .. } => {
                view.update(cx, |article, cx| {
                    article.set_layout(
                        width,
                        palette,
                        &self.settings.comments,
                        self.settings.interactions,
                        window,
                        cx,
                    )
                });
                view.into_any_element()
            }
            Route::PgcReviews(view) => {
                view.update(cx, |reviews, cx| reviews.set_palette(palette, cx));
                view.into_any_element()
            }
            Route::Dynamics { view, .. } => {
                let reading = view.read(cx).reading_resize();
                let (column_width, rails) = if let Some((page, scroll)) = reading {
                    let (width, rails) =
                        self.reading_width_and_rails(page, width, scroll.as_ref(), palette, window, cx);
                    (Some(width), Some(rails))
                } else {
                    self.cancel_browse_resize();
                    (None, None)
                };
                view.update(cx, |dynamics, cx| {
                    dynamics.set_layout(width, column_width, palette, &self.settings, cx)
                });
                match rails {
                    Some(rails) => div()
                        .relative()
                        .flex()
                        .flex_col()
                        .flex_1()
                        .min_h_0()
                        .size_full()
                        .child(view)
                        .child(rails)
                        .into_any_element(),
                    None => view.into_any_element(),
                }
            }
            Route::Space { view, .. } => {
                view.update(cx, |space, cx| space.set_layout(width, palette, &self.settings, cx));
                view.into_any_element()
            }
            Route::Favorites { view, .. } => self.favorites_surface(view, width, palette, cx),
            Route::Archived(_) => unreachable!(),
        };
        let active = self.history.destination();
        let hide_chrome = self.current_page().is_some_and(|state| state.chrome_hidden.get());
        let bar = (bottom_navigation
            && (!hide_chrome
                || !self.settings.hide_bottom_on_scroll
                || self.bottom_navigation_focus.contains_focused(window, cx)))
        .then(|| self.bottom_navigation_bar(active, palette, cx));
        let sidebar_bar =
            sidebar.map(|layout| self.sidebar_bar(active, layout, audio.is_some(), palette, cx));
        let toolbar = playback_toolbar.or_else(|| {
            (!player_fullscreen)
                .then(|| self.toolbar(sidebar_width, titlebar.is_some(), palette, window, cx).0)
        });
        let (titlebar, toolbar) = if let Some(titlebar) = titlebar {
            let titlebar = self
                .style_toolbar_titlebar(titlebar, palette, window, cx)
                .children(toolbar);
            (Some(titlebar), None)
        } else {
            (None, toolbar)
        };
        let view = cx.weak_entity();
        let pointer_navigation = canvas(
            |_, _, _| {},
            move |_, (), window, _| {
                let scroll_view = view.clone();
                window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture
                        && scroll_view
                            .update(cx, |view, cx| view.capture_history_swipe(event, window, cx))
                            .unwrap_or(false)
                    {
                        cx.stop_propagation();
                    }
                });
                let pinch_view = view.clone();
                window.on_mouse_event(move |_: &PinchEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = pinch_view.update(cx, |view, cx| view.cancel_history_swipe(cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture {
                        return;
                    }
                    let MouseButton::Navigate(direction) = event.button else {
                        let _ = view.update(cx, |view, cx| {
                            view.clear_guide(cx);
                            view.cancel_history_swipe(cx);
                        });
                        return;
                    };
                    let direction = match direction {
                        NavigationDirection::Back => -1,
                        NavigationDirection::Forward => 1,
                    };
                    cx.stop_propagation();
                    let _ = view.update(cx, |view, cx| view.travel(direction, window, cx));
                });
            },
        )
        .absolute()
        .inset_0();
        let content = div()
            .id("workspace-content")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .relative()
            .when(self.keyboard_grid_route(), |content| {
                content.key_context("Grid").track_focus(&self.grid_focus)
            })
            .on_scroll(cx.listener(Self::swipe_history))
            .child(content)
            .children(self.page_fade.layer(
                self.history.current_visit_id(),
                !self.history.current().is_playback(),
                palette,
                cx,
            ))
            .child(self.swipe_cue.clone())
            .children(self.history_swipe.pull_label().map(|label| {
                div()
                    .absolute()
                    .top_2()
                    .left_0()
                    .w_full()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .rounded_md()
                            .px_3()
                            .py_1()
                            .text_sm()
                            .bg(gpui_kit::rgb(palette.popover))
                            .child(label),
                    )
            }));
        let workspace =
            div()
                .size_full()
                .relative()
                .flex()
                .flex_col()
                .overflow_hidden()
                .bg(rgb(palette.background))
                .text_color(rgb(palette.ink))
                .text_base()
                .font_family(cx.global::<InterfaceFonts>().resolve(&self.settings).to_owned())
                .line_height(px(22. * self.settings.scale()))
                .key_context(self.shortcut_context(audio.as_ref().is_some_and(|a| a.episodes.is_some())))
                .track_focus(&self.focus)
                .on_drop(cx.listener(|view, paths: &ExternalPaths, window, cx| {
                    if let [path] = paths.paths() {
                        view.open_local_video(path.clone(), window, cx);
                    } else {
                        window.push_notification("请一次拖入一个本地视频文件", cx);
                    }
                }))
                .capture_any_mouse_up(cx.listener(|view, event: &gpui_kit::MouseUpEvent, window, cx| {
                    if event.button == gpui_kit::MouseButton::Left {
                        view.finish_sidebar_drag(event, window, cx);
                        view.cover_press.take();
                    }
                }))
                .on_mouse_up_out(
                    gpui_kit::MouseButton::Left,
                    cx.listener(|view, event, window, cx| {
                        view.finish_sidebar_drag(event, window, cx);
                        view.cover_press.take();
                    }),
                )
                .on_mouse_move(cx.listener(|view, event, _, _| view.move_cover_press(event)))
                .on_mouse_exit(cx.listener(|view, _, window, cx| {
                    view.cancel_history_swipe(cx);
                    view.cover_press.take();
                    view.stop_card_previews(Some(window), cx);
                }))
                .capture_key_down(cx.listener(|view, event: &gpui_kit::KeyDownEvent, window, cx| {
                    view.clear_guide(cx);
                    view.background_audio_key(event, window, cx);
                }))
                .capture_key_up(cx.listener(Self::guide_key_up))
                .when(audio.is_some(), |workspace| {
                    workspace.capture_key_up(cx.listener(Self::background_audio_key_up))
                })
                .on_modifiers_changed(cx.listener(|view, event: &ModifiersChangedEvent, window, cx| {
                    view.guide_modifiers(event.modifiers, window, cx);
                    if event.modifiers.modified() {
                        view.cancel_history_swipe(cx);
                    }
                }))
                .on_scroll(cx.listener(|view, _, window, cx| {
                    view.cover_press.take();
                    view.stop_card_previews(Some(window), cx);
                }))
                .on_action(cx.listener(|view, _: &Back, window, cx| view.travel(-1, window, cx)))
                .on_action(cx.listener(|view, _: &Forward, window, cx| view.travel(1, window, cx)))
                .on_action(cx.listener(|view, action: &NavigatePrimary, window, cx| {
                    if let Some(destination) = action.0.destination(&view.settings.navigation) {
                        view.navigate(destination, window, cx);
                    }
                }))
                .on_action(cx.listener(|view, _: &NewWindow, _, cx| view.open_window(cx)))
                .on_action(cx.listener(|view, action: &shortcuts::AdjustInterfaceScale, window, cx| {
                    let current = cx.global::<CurrentSettings>().0.scale;
                    let scale = action.value(current);
                    if scale != current {
                        view.edit_settings(window, cx, |settings| settings.scale = scale);
                    }
                    view.scale_feedback.update(cx, ui::feedback::Feedback::show);
                }))
                .on_action(
                    cx.listener(|view, _: &ToggleSidebar, window, cx| view.toggle_sidebar(window, cx)),
                )
                .on_action(cx.listener(|view, _: &ToggleSidebarVisibility, window, cx| {
                    view.toggle_sidebar_visibility(window, cx)
                }))
                .on_action(cx.listener(|view, _: &RefreshPage, window, cx| {
                    view.refresh_page(window, cx);
                }))
                .on_action(cx.listener(|view, _: &OpenCommandPalette, window, cx| {
                    view.open_command_palette(window, cx);
                }))
                .on_action(cx.listener(|view, _: &ShortcutHelp, window, cx| {
                    view.shortcut_help_action(window, cx);
                }))
                .on_action(cx.listener(|view, action: &shortcuts::CyclePlayerRegion, window, cx| {
                    view.cycle_player_region(action.0, window, cx);
                }))
                .on_action(cx.listener(|view, action: &shortcuts::NavigateToolbar, window, cx| {
                    view.navigate_toolbar(action.0, window, cx);
                }))
                .on_action(cx.listener(|view, action: &shortcuts::NavigateGrid, window, cx| {
                    let native_activation =
                        action.0 == shortcuts::GridCommand::Open && !view.grid_owns_focus(window, cx);
                    if native_activation
                        || !view.grid_focused(window, cx)
                        || !view.navigate_browse_grid(action.0, window, cx)
                    {
                        cx.propagate();
                    }
                }))
                .on_action(cx.listener(|view, action: &OpenContentLink, window, cx| {
                    view.open_content_url(action.0.as_str(), window, cx);
                }))
                .on_action(cx.listener(|view, action: &OpenSpace, window, cx| {
                    view.open_space(action.0, window, cx)
                }))
                .on_action(cx.listener(|view, action: &OpenLightbox, window, cx| {
                    if action.pictures.get(action.index).is_none() {
                        return;
                    }
                    view.close_gallery(Some(window), cx);
                    view.lightbox = Some(cx.new(|cx| Lightbox::new(action.clone(), window, cx)));
                    cx.notify();
                }))
                .on_action(cx.listener(|view, _: &CloseGallery, window, cx| {
                    view.close_gallery(Some(window), cx);
                }))
                .on_action(cx.listener(|view, activation: &CoverActivation, window, cx| {
                    view.activate_cover(activation, window, cx);
                }))
                .on_action(cx.listener(|view, action: &gallery::VideoCardAction, window, cx| {
                    view.run_video_card_action(action, window, cx);
                }))
                .on_action(cx.listener(|view, action: &ShareMessage, window, cx| {
                    view.share_message(action.0.clone(), window, cx);
                }))
                .on_action(cx.listener(|view, action: &MessageUser, window, cx| {
                    view.navigate(Destination::Messages, window, cx);
                    if let Some(messages) = view.current_messages() {
                        messages.update(cx, |messages, cx| {
                            messages.message_user(action.0, action.1.clone(), window, cx)
                        });
                    }
                }))
                .capture_action(cx.listener(|view, _: &InputEscape, window, cx| {
                    if view
                        .current_settings_visit()
                        .is_some_and(|visit| visit.escape_search_input(window, cx))
                    {
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    if let Some(search) = view.current_search()
                        && search.update(cx, |search, cx| search.dismiss_composition(window, cx))
                    {
                        cx.stop_propagation();
                    }
                }))
                .on_action(cx.listener(|view, _: &Dismiss, window, cx| view.dismiss(window, cx)))
                .on_action(cx.listener(|view, action: &OpenSettings, window, cx| {
                    view.open_settings(*action, window, cx);
                }))
                .on_action(cx.listener(|view, _: &FocusSettingsSearch, window, cx| {
                    view.focus_settings_search(window, cx);
                }))
                .on_action(cx.listener(|view, _: &Search, window, cx| {
                    view.focus_page_search(window, cx);
                }))
                .on_action(cx.listener(|view, _: &ShowOffline, window, cx| {
                    view.open_offline_queue(window, cx);
                }));
        let workspace = workspace
            .children(background)
            .child(pointer_navigation)
            .children(titlebar)
            .children(toolbar)
            .child(navigation::chrome::workspace_row(
                sidebar_bar,
                width,
                offset,
                div()
                    .min_h_0()
                    .relative()
                    .flex()
                    .flex_col()
                    .children(self.link_status.as_ref().map(|status| {
                        div()
                            .px_4()
                            .py_2()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child(status.clone())
                    }))
                    .child(content)
                    .children(audio.and_then(|audio| self.audio_bar(audio, width, palette, window, cx)))
                    .children(mini_player),
            ))
            .children(bar)
            .children(self.gallery.clone())
            .children(self.lightbox.clone())
            .children(self.scale_hud(player_fullscreen, window, cx));
        ui::theme::workspace(palette, preview.is_some(), workspace, cx)
    }
}

pub fn run<B: Backend + 'static>(
    local: impl LocalData<Settings> + 'static,
    playback_backend: impl FnOnce(Application) -> B + 'static,
    connect: impl FnOnce(&app_core::NetworkPrefs) -> Result<Application, String> + Send + 'static,
) {
    run_with(local, playback_backend, connect, false, |_, _| {});
}

fn run_with<B: Backend + 'static>(
    local: impl LocalData<Settings> + 'static,
    playback_backend: impl FnOnce(Application) -> B + 'static,
    connect: impl FnOnce(&app_core::NetworkPrefs) -> Result<Application, String> + Send + 'static,
    background: bool,
    started: impl FnOnce(&mut Window, &mut Context<MainView>) + 'static,
) {
    #[cfg(any(target_os = "linux", windows))]
    let (activations, restore_session) = if background {
        (async_channel::unbounded().1, false)
    } else {
        match platform::desktop::links::start() {
            Ok(platform::desktop::links::Startup::Primary { activations, restore_session }) => {
                (activations, restore_session)
            }
            Ok(platform::desktop::links::Startup::Forwarded) => return,
            Err(error) => {
                #[cfg(windows)]
                local.record_error("无法启动 GiliGili", &error.kind().to_string());
                eprintln!("无法启动 GiliGili：{error}");
                std::process::exit(1);
            }
        }
    };
    let local: Arc<dyn LocalData<Settings>> = Arc::new(local);
    diagnostics::install_panic_hook(local.clone());
    #[cfg(target_os = "macos")]
    let restore_session = true;
    let (app, startup) = startup::begin(local.clone(), connect, restore_session);
    let app = app.with_assets(ui::icons::Icons).with_quit_mode(QuitMode::Explicit);
    #[cfg(target_os = "macos")]
    let passive = !background
        && std::env::var_os("GILIGILI_PERF_WORKER").as_deref() == Some(std::ffi::OsStr::new("1"));
    #[cfg(target_os = "macos")]
    let background = background || passive;
    #[cfg(target_os = "macos")]
    let app = if background {
        app.with_windowing(gpui::WindowingRequest::Headless)
    } else {
        app
    };
    if !background {
        app.on_reopen(desktop::Desktop::show);
    }
    #[cfg(target_os = "macos")]
    let activations = {
        use platform::desktop::links::Activation;

        let (sender, receiver) = async_channel::unbounded();
        match Activation::from_args(std::env::args_os().skip(1)) {
            Ok(Some(activation)) => {
                let _ = sender.try_send(activation);
            }
            Ok(None) => {}
            Err(error) => eprintln!("无法处理启动参数：{error}"),
        }
        app.on_open_urls(move |urls| {
            for url in urls {
                match Activation::from_url(&url) {
                    Ok(activation) => {
                        let _ = sender.try_send(activation);
                    }
                    Err(error) => eprintln!("无法处理系统打开请求：{error}"),
                }
            }
        });
        receiver
    };
    app.run(move |cx| {
        #[cfg(not(target_os = "macos"))]
        if background {
            cx.set_activation_policy(gpui::ActivationPolicy::Accessory);
        }
        gpui_kit::init(cx);
        gpui_kit::component::set_locale("zh-CN");
        gpui_kit::component::tooltip::TooltipDefaults::new()
            .with_move_transition(false)
            .install(cx);
        ui::icons::install(cx);
        let (data, fonts) = startup.finish().unwrap_or_else(|error| {
            local.record_error("无法初始化网络", &error);
            eprintln!("无法初始化网络。{error}");
            std::process::exit(1);
        });
        let startup::Data {
            accounts,
            placement,
            session,
            mut settings,
            mut settings_error,
            wallpaper,
            api,
            history,
        } = data;
        if let Err(error) = InterfaceFonts::install(fonts, cx) {
            local.record_error("自定义字体加载失败", &error);
            settings_error.get_or_insert(error);
        }
        #[cfg(any(target_os = "linux", windows))]
        cx.global::<InterfaceFonts>().prewarm(&settings, cx);
        if background {
            if !cfg!(all(target_os = "macos", feature = "playback-test"))
                || std::env::var_os("GILIGILI_PLAYBACK_OUTPUT").is_none()
            {
                settings.media.volume.level = 0;
            }
            settings.media.system_media.enabled = false;
        }
        cx.set_global(history);
        let backend = playback_backend(api.clone());
        Services::install(api, local.clone(), Arc::new(backend), cx);
        AccountChanges::on_publish(watch_sync::reconcile, cx);
        media_session::init(settings.media.system_media, cx);
        let incognito = Incognito::from_settings(&settings);
        application(cx).catalog().set_persist_enabled(!incognito.is_enabled());
        application(cx).snapshots().set_persist_enabled(!incognito.is_enabled());
        cx.set_global(incognito);
        SuspendedPlayback::init(ui::release_visit_images, cx);
        cx.observe_global::<ReclaimCaches>(|cx| {
            navigation::PageSnapshotCache::clear(cx);
            ui_core::feed::VideoIntent::clear(cx);
        })
        .detach();
        let offline_root = downloads::cache_path(settings.offline_cache_path.as_ref(), cx);
        let window_prefs = settings.window;
        sponsor::init(&settings.segments, cx);
        cx.set_global(CurrentSettings(settings));
        watch_sync::init(cx);
        ui_core::danmaku::RuleSync::init(cx);
        downloads::init(offline_root, cx);
        cx.set_global(comments::Integrations {
            login_button: |id, purpose, cx, resume| {
                account_view::login_button(id, purpose, cx, resume).into_any_element()
            },
            offer_login: |target, window, cx, resume| {
                account_view::offer_login(target, window, cx, resume);
            },
            download_panel: |source, window, cx| {
                cx.new(|cx| {
                    downloads::DownloadPanel::new(source, downloads::Origin::Comments, window, cx)
                })
                .into()
            },
        });
        ui_settings::init_updates(cx);
        desktop::shell::init(accounts.as_ref().ok(), cx);
        #[cfg(target_os = "macos")]
        desktop::app_menu::init(cx);
        bind_application_keys(cx);
        ui::player::input::bind_fullscreen_tabs(cx);
        gallery::bind_keys(cx);
        #[cfg(target_os = "macos")]
        let session = session.filter(|_| activations.is_empty());
        let opening_external_target = !activations.is_empty();
        let mut startup = MainView::prepare(session, accounts, cx);
        startup.wallpaper = wallpaper;
        let (presented, first_draw) = async_channel::bounded(1);
        let opening =
            desktop::Desktop::open(cx, window_prefs, placement, background, move |window, cx| {
                #[cfg(target_os = "macos")]
                if passive {
                    platform::desktop::present_in_background(window, cx);
                }
                ui::after_next_draw(window, move |_, _cx| {
                    #[cfg(target_os = "macos")]
                    if !background {
                        desktop::app_menu::install(_cx);
                    }
                    let _ = presented.try_send(());
                });
                cx.new(|cx| {
                    let mut view = MainView::new(startup, settings_error, true, window, cx);
                    view.opening_external_target = opening_external_target;
                    started(window, cx);
                    view
                })
            });
        cx.spawn(async move |cx| {
            if let Err(error) = opening.await {
                local.record_error("无法打开主窗口", &error.to_string());
                eprintln!("Could not open the {APP_NAME} window: {error:#}");
                std::process::exit(1);
            }
            if background {
                return;
            }
            cx.update(|cx| {
                desktop::Desktop::listen(activations, cx);
                cx.activate(true);
            });
            let _ = first_draw.recv().await;
            cx.update(|cx| {
                downloads::start(cx);
                if watch_sync::scope(cx).is_some() {
                    watch_sync::refresh(false, cx);
                }
                ui_settings::check_on_startup(cx);
            });
        })
        .detach();
    });
}
