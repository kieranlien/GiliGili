use gpui_kit::{
    Action, App, ClickEvent, Context, Div, FontWeight, Stateful, Window,
    assets::IconName,
    base::{LayoutDirection, LogicalStyledExt, Tabs},
    component::{Disableable, Icon, TitleBar, button::ButtonVariants, input::Input},
    div,
    prelude::*,
    px, rgb,
};

use ui_core::playback::PlaybackTitlePlacement;
use ui_core::shortcuts::Shortcut;
use ui_core::{
    actions::{FocusSettingsSearch, OpenSettings},
    navigation::{SettingsCategory, SettingsSection as Section},
};

use crate::{
    Back, Forward, MainView, Search,
    incognito::Incognito,
    live_view::RoomStatus,
    navigation::{Destination, HomeTab, MineTab, Page, Route},
    ui::{self, Palette},
};

use super::{TheaterView, theater};
use ui_kit::ui::toolbar::{
    TOOLBAR_BUTTON, ToolbarButton, ToolbarTab, hinted_icon_button, icon_button, toolbar_tabs_menu,
};

const TOOLBAR_INSET: f32 = 8.;
const TOOLBAR_GAP: f32 = 4.;
fn history_width(restore_sidebar: bool) -> f32 {
    let count = if restore_sidebar { 3. } else { 2. };
    count * (TOOLBAR_BUTTON + TOOLBAR_GAP) - TOOLBAR_GAP
}
const PAGE_ACTIONS: [TitleBarAction; 3] = [
    TitleBarAction::Search,
    TitleBarAction::Refresh,
    TitleBarAction::Incognito,
];
const GLOBAL_ACTION_COUNT: usize = PAGE_ACTIONS.len();
const GLOBAL_ACTIONS_WIDTH: f32 =
    GLOBAL_ACTION_COUNT as f32 * TOOLBAR_BUTTON + (GLOBAL_ACTION_COUNT - 1) as f32 * TOOLBAR_GAP;
const COMPOSER_TITLE_MIN_WIDTH: f32 = 72.;
const TITLEBAR_START_INSET: f32 = if cfg!(target_os = "macos") { 80. } else { 12. };
const SEGMENT_INSET: f32 = 3.;
const COLLAPSED_TABS: f32 = 96.;
const SEARCH_MIN_WIDTH: f32 = 168.;
const SEARCH_MAX_WIDTH: f32 = 560.;
const SETTINGS_SEARCH_WIDTH: f32 = 212.;

fn tabs_width(tabs: &[ToolbarTab]) -> f32 {
    tabs.iter().map(ToolbarTab::width).sum::<f32>() + SEGMENT_INSET * (tabs.len() + 1) as f32
}

fn settings_search_width(available: f32, tabs: f32) -> f32 {
    let reserved = if available >= tabs + SEARCH_MIN_WIDTH {
        tabs
    } else {
        COLLAPSED_TABS
    };
    (available - reserved).clamp(SEARCH_MIN_WIDTH, SETTINGS_SEARCH_WIDTH)
}

fn scroll_reselected_home_tab(route: &Route, tab: HomeTab, click_count: usize) -> bool {
    let Route::List(Page::Home(active), state) = route else {
        return false;
    };
    ui::browse::scroll_reselected_tab(*active == tab, click_count, || state.reset_scroll())
}

fn toolbar_center_bounds(width: f32, left: f32, right: f32, scale: f32) -> (f32, f32) {
    let inset = (TOOLBAR_INSET + TOOLBAR_GAP) * scale;
    (inset + left * scale, width - inset - right * scale)
}

fn composer_title_span(
    scale: f32,
    restore_sidebar: bool,
    window: &Window,
    cx: &App,
) -> Option<(f32, f32)> {
    if window.is_fullscreen() || !crate::desktop::Desktop::draws_custom_titlebar(window, cx) {
        return None;
    }
    let (start, end) = titlebar_insets(window, cx);
    let viewport = f32::from(gpui_kit::component::window_content_size(window).width);
    let (left, right) = toolbar_center_bounds(
        viewport - start - end,
        history_width(restore_sidebar),
        GLOBAL_ACTIONS_WIDTH,
        scale,
    );
    theater::title_span(viewport / 2. - start, left, right)
        .filter(|&(_, width)| width >= COMPOSER_TITLE_MIN_WIDTH * scale)
}

fn titlebar_insets(window: &Window, cx: &App) -> (f32, f32) {
    if cfg!(target_os = "macos") {
        return (TITLEBAR_START_INSET, 0.);
    }
    let (left, right) = cx
        .global::<crate::CurrentSettings>()
        .0
        .window
        .titlebar()
        .control_widths(window, cx);
    let insets = (TITLEBAR_START_INSET + left, right);
    if cfg!(target_os = "linux") || !LayoutDirection::global(cx).is_rtl() {
        insets
    } else {
        (insets.1, insets.0)
    }
}

impl MainView {
    pub(crate) fn toolbar_tabs(&self, cx: &Context<Self>) -> Vec<ToolbarTab> {
        match self.title_bar_page(cx).center {
            TitleBarCenter::Tabs(tabs) | TitleBarCenter::Settings { tabs, .. } => tabs,
            _ => Vec::new(),
        }
    }

    fn settings_toolbar_tabs(&self, active: Section, cx: &Context<Self>) -> Vec<ToolbarTab> {
        SettingsCategory::ALL
            .into_iter()
            .map(|category| {
                ToolbarTab::new(
                    category.label(),
                    active.category() == category,
                    cx.listener(move |view, _, window, cx| {
                        view.select_settings_section(category.target(active), window, cx);
                    }),
                )
            })
            .collect()
    }

    fn home_toolbar_tabs(&self, tab: HomeTab, cx: &Context<Self>) -> Vec<ToolbarTab> {
        self.settings
            .navigation
            .home_views
            .iter()
            .filter(|entry| entry.visible)
            .map(|entry| {
                let item = entry.item;
                ToolbarTab::new(
                    item.label(),
                    item == tab,
                    cx.listener(move |view, event: &ClickEvent, window, cx| {
                        if scroll_reselected_home_tab(view.history.current(), item, event.click_count())
                        {
                            cx.stop_propagation();
                            cx.notify();
                        } else {
                            view.open_page(Page::Home(item), window, cx);
                        }
                    }),
                )
            })
            .collect()
    }

    pub(crate) fn navigate_toolbar(
        &mut self,
        command: crate::shortcuts::TabCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::shortcuts::TabCommand;
        let tabs = self.toolbar_tabs(cx);
        let index = match command {
            TabCommand::Position(index) => index,
            TabCommand::Cycle { backwards } if tabs.len() > 1 => {
                let count = tabs.len();
                match (tabs.iter().position(ToolbarTab::is_selected), backwards) {
                    (Some(index), true) => (index + count - 1) % count,
                    (Some(index), false) => (index + 1) % count,
                    (None, true) => count - 1,
                    (None, false) => 0,
                }
            }
            TabCommand::Cycle { .. } => {
                cx.propagate();
                return;
            }
        };
        let Some(tab) = tabs.get(index) else {
            cx.propagate();
            return;
        };
        tab.defer_select(window, cx);
    }

    pub(crate) fn style_toolbar_titlebar(
        &self,
        titlebar: TitleBar,
        palette: Palette,
        window: &Window,
        cx: &App,
    ) -> TitleBar {
        let inset = px(TITLEBAR_START_INSET);
        let grain = ui::wallpaper::navigation_grain(palette).map(|grain| {
            let (left, right) = titlebar_insets(window, cx);
            grain.left(px(-left)).right(px(-right))
        });
        let titlebar = titlebar
            .h(px(self.toolbar_height()))
            .bg(palette.navigation_material(gpui_kit::Axis::Horizontal))
            .border_b_1()
            .border_color(palette.navigation_divider())
            .window_controls_divider(palette.panel_border())
            .children(grain);
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            titlebar.pl(inset)
        } else {
            titlebar.ps(inset, cx)
        }
    }

    pub(crate) fn composer_title_span(&self, window: &Window, cx: &App) -> Option<(f32, f32)> {
        composer_title_span(self.settings.scale(), self.show_sidebar_restore(), window, cx)
    }

    fn show_sidebar_restore(&self) -> bool {
        self.settings.navigation.layout == crate::preferences::NavigationLayout::Sidebar
            && self.settings.window.sidebar.hidden
            && self.theater_view.is_none()
    }

    fn title_bar_page(&self, cx: &Context<Self>) -> TitleBarSpec {
        let mut spec = TitleBarSpec {
            center: TitleBarCenter::Plain,
            actions: Vec::new(),
            refresh: RefreshState {
                can_refresh: self.page_can_refresh(cx),
                ..RefreshState::default()
            },
            can_back: self.history.route_at_offset(-1).is_some(),
            can_forward: self.history.route_at_offset(1).is_some(),
        };
        spec.center =
            match self.history.current() {
                Route::List(page, state) => {
                    if let Some(account) = state.content.mine_account() {
                        spec.refresh.refreshing =
                            account.borrow().as_ref().is_some_and(|page| page.refreshing(cx));
                    }
                    if let (Page::Settings(active), crate::PageContent::Settings(visit)) =
                        (*page, &state.content)
                    {
                        let search = visit.search_input().cloned().map(|input| {
                            Box::new(move |scale, palette: Palette, _: &Window, _: &App| {
                                ui::page::titlebar_search_input(&input, scale, palette)
                                    .cleanable(false)
                                    .prefix(
                                        Icon::new(IconName::Search)
                                            .size(px(14. * scale))
                                            .text_color(rgb(palette.muted)),
                                    )
                                    .accessibility_id("settings-search")
                            }) as TitleBarSearch
                        });
                        TitleBarCenter::Settings {
                            tabs: self.settings_toolbar_tabs(
                                self.settings_detail().map_or(active, |detail| detail.section()),
                                cx,
                            ),
                            search,
                        }
                    } else if let Some(browse) = BrowseTitleBar::for_page(*page) {
                        let tabs = match browse {
                            BrowseTitleBar::Home(tab) => {
                                spec.refresh.refreshed = Self::home_refresh_unchanged(state, tab, cx);
                                self.home_toolbar_tabs(tab, cx)
                            }
                            BrowseTitleBar::Anime => self.anime_shortcut_tabs(cx),
                            BrowseTitleBar::Film => self.film_shortcut_tabs(cx),
                            BrowseTitleBar::Live => self.live_toolbar_tabs(cx),
                        };
                        browse.configure(&mut spec.actions, tabs, || {
                            ToolbarButton::icon(
                                icon_button(
                                    "live-room-entry-trigger",
                                    IconName::LogIn,
                                    "打开直播间",
                                    TOOLBAR_BUTTON,
                                )
                                .accessibility_id("live-room-entry-trigger")
                                .on_click(cx.listener(
                                    |view, _, window, cx| view.open_live_room_dialog(window, cx),
                                )),
                            )
                        })
                    } else if let crate::PageContent::Search { view, .. } = &state.content {
                        let search = view.clone();
                        TitleBarCenter::SearchInput(Box::new(move |scale, _, window, cx| {
                            search.read(cx).toolbar_input(&search, scale, window)
                        }))
                    } else {
                        TitleBarCenter::Plain
                    }
                }
                Route::Dynamics { view, .. } => {
                    let dynamics = view.read(cx);
                    spec.can_back |= dynamics.has_overlay(cx);
                    (spec.refresh.refreshed, spec.refresh.refreshing) = dynamics.refresh_feedback(cx);
                    spec.actions
                        .extend(dynamics.toolbar_actions(view).into_iter().flatten());
                    let topic_search = dynamics.topic_query().map(|input| {
                        let input = input.clone();
                        Box::new(move |scale, palette: Palette, _: &Window, _: &App| {
                            crate::ui::page::titlebar_search_input(&input, scale, palette)
                                .prefix(
                                    Icon::new(IconName::Hash)
                                        .size(px(16. * scale))
                                        .text_color(rgb(palette.muted)),
                                )
                                .accessibility_id("dynamic-topic-query")
                        }) as TitleBarSearch
                    });
                    TitleBarCenter::dynamics(dynamics.composer_title(cx), topic_search, || {
                        dynamics.toolbar_tabs(view)
                    })
                }
                Route::Article { view, .. } => TitleBarCenter::Article(view.read(cx).title()),
                Route::Detail { view, .. } => {
                    TitleBarCenter::PlaybackTitle(PlaybackTitle::Video(view.read(cx).playback_title()))
                }
                Route::Live { view, .. } => {
                    let (title, status) = view.read(cx).playback_title();
                    TitleBarCenter::PlaybackTitle(PlaybackTitle::Live(title, status))
                }
                _ => TitleBarCenter::Plain,
            };
        if let Some(active) = self
            .history
            .current()
            .mine_tab()
            .filter(|tab| *tab != MineTab::Blacklist)
        {
            spec.center = TitleBarCenter::Tabs(
                MineTab::all()
                    .map(|tab| {
                        ToolbarTab::new(
                            tab.label(),
                            tab == active.primary(),
                            cx.listener(move |view, _, window, cx| {
                                view.open_page(Page::Mine(tab), window, cx);
                            }),
                        )
                    })
                    .collect(),
            );
        }
        spec
    }

    fn title_bar_spec(&self, palette: Palette, window: &Window, cx: &Context<Self>) -> TitleBarSpec {
        let mut spec = self.title_bar_page(cx);
        let refresh = spec.refresh;
        let button = |action| self.title_bar_button(action, refresh, palette, cx);
        if let Some(view) = &self.theater_view {
            let live_chat = match view {
                TheaterView::Live(live) => Some(theater::live_chat_button(
                    live,
                    self.guide.player_sidebar.clone(),
                    palette,
                    window,
                    cx,
                )),
                TheaterView::Detail(_) => None,
            };
            let pin = theater::pin_button(view, self.guide.hints.get(Shortcut::PinWindow), palette, cx);
            spec.theater_actions(button(TitleBarAction::Incognito), live_chat, pin);
        } else {
            spec.page_actions(button);
        }
        spec
    }

    fn title_bar_button(
        &self,
        action: TitleBarAction,
        refresh: RefreshState,
        palette: Palette,
        cx: &Context<Self>,
    ) -> ToolbarButton {
        let id = action.id();
        let button = match action {
            TitleBarAction::FindSettings | TitleBarAction::CloseSettingsSearch => {
                let expanded = action == TitleBarAction::CloseSettingsSearch;
                let (icon, label) = if expanded {
                    (IconName::X, "关闭设置搜索")
                } else {
                    (IconName::Search, "搜索设置")
                };
                hinted_icon_button(
                    id,
                    icon,
                    label,
                    self.guide.settings_search.clone().filter(|_| !expanded),
                    cx,
                )
                .when_some(self.current_settings_visit(), |button, visit| {
                    button.track_focus(visit.search_trigger())
                })
                .when(!expanded, |button| {
                    button.tooltip_with_action(label, &FocusSettingsSearch, Some("Settings"))
                })
                .on_click(cx.listener(move |view, _, window, cx| {
                    if expanded {
                        view.close_settings_search(window, cx);
                    } else {
                        view.focus_settings_search(window, cx);
                    }
                }))
            }
            TitleBarAction::SearchSettings => {
                icon_button(id, IconName::Settings, "搜索设置", TOOLBAR_BUTTON)
                    .custom(
                        ui::browse::ghost_colors(palette.muted, palette, cx)
                            .hover(ui::browse::filter_fill(palette).into()),
                    )
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.open_settings(OpenSettings::Section(Section::Content), window, cx);
                    }))
            }
            TitleBarAction::Search => hinted_icon_button(
                id,
                IconName::Search,
                "搜索",
                self.guide.hints.get(Shortcut::Search),
                cx,
            )
            .tooltip_with_action("搜索", &Search, Some("Global"))
            .on_click(cx.listener(|view, _, window, cx| view.open_search(window, cx))),
            TitleBarAction::Refresh => {
                let label = if refresh.can_refresh {
                    "刷新当前页面"
                } else {
                    "当前页面无需刷新"
                };
                hinted_icon_button(
                    id,
                    if refresh.refreshed {
                        IconName::Check
                    } else {
                        IconName::RefreshCw
                    },
                    label,
                    self.guide
                        .hints
                        .get(Shortcut::RefreshPage)
                        .filter(|_| refresh.can_refresh && !refresh.refreshing),
                    cx,
                )
                .when(refresh.can_refresh, |button| {
                    button.tooltip_with_action(label, &crate::RefreshPage, Some("Global"))
                })
                .disabled(!refresh.can_refresh)
                .loading(refresh.refreshing)
                .on_click(cx.listener(|view, _, window, cx| view.refresh_page(window, cx)))
            }
            TitleBarAction::Incognito => {
                let incognito = *cx.global::<Incognito>();
                let enabled = incognito.is_enabled();
                icon_button(
                    id,
                    if enabled { IconName::EyeOff } else { IconName::Eye },
                    if enabled {
                        incognito.label()
                    } else {
                        "开启无痕模式"
                    },
                    TOOLBAR_BUTTON,
                )
                .custom(ui::browse::ghost_colors(
                    if enabled {
                        palette.chrome_accent()
                    } else {
                        palette.muted
                    },
                    palette,
                    cx,
                ))
                .when(enabled, |button| button.bg(palette.soft_fill(0.14)))
                .toggled(enabled)
                .on_click(cx.listener(move |view, _, window, cx| {
                    let mode = cx.global::<Incognito>().toggled();
                    view.set_incognito(mode, window, cx);
                }))
            }
        };
        ToolbarButton::icon(button)
    }

    pub(crate) fn toolbar(
        &self,
        sidebar: Option<f32>,
        titlebar: bool,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> (Stateful<Div>, PlaybackTitlePlacement) {
        self.title_bar_spec(palette, window, cx)
            .render(sidebar, titlebar, self, palette, window, cx)
    }
}

struct TitleBarSpec {
    center: TitleBarCenter,
    actions: Vec<ToolbarButton>,
    refresh: RefreshState,
    can_back: bool,
    can_forward: bool,
}

type TitleBarSearch = Box<dyn FnOnce(f32, Palette, &Window, &App) -> Input>;

enum TitleBarCenter {
    Tabs(Vec<ToolbarTab>),
    Settings {
        tabs: Vec<ToolbarTab>,
        search: Option<TitleBarSearch>,
    },
    SearchInput(TitleBarSearch),
    TopicSearch(TitleBarSearch),
    Article(String),
    PlaybackTitle(PlaybackTitle),
    ComposerTitle(&'static str),
    Plain,
}

impl TitleBarCenter {
    fn dynamics(
        composer_title: Option<&'static str>,
        topic_search: Option<TitleBarSearch>,
        tabs: impl FnOnce() -> Vec<ToolbarTab>,
    ) -> Self {
        if let Some(title) = composer_title {
            Self::ComposerTitle(title)
        } else if let Some(search) = topic_search {
            Self::TopicSearch(search)
        } else {
            Self::Tabs(tabs())
        }
    }

    fn is_search(&self) -> bool {
        matches!(self, Self::SearchInput(_) | Self::TopicSearch(_))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowseTitleBar {
    Home(HomeTab),
    Anime,
    Film,
    Live,
}

impl BrowseTitleBar {
    fn for_page(page: Page) -> Option<Self> {
        Some(match page {
            Page::Home(tab) => Self::Home(tab),
            Page::Section(Destination::Anime) => Self::Anime,
            Page::Section(Destination::Film) => Self::Film,
            Page::Section(Destination::Live) => Self::Live,
            _ => return None,
        })
    }

    fn configure(
        self,
        actions: &mut Vec<ToolbarButton>,
        tabs: Vec<ToolbarTab>,
        live_room: impl FnOnce() -> ToolbarButton,
    ) -> TitleBarCenter {
        actions.extend(matches!(self, Self::Live).then(live_room));
        TitleBarCenter::Tabs(tabs)
    }
}

enum PlaybackTitle {
    Video(String),
    Live(String, Option<RoomStatus>),
}

#[derive(Clone, Copy, Default)]
struct RefreshState {
    can_refresh: bool,
    refreshed: bool,
    refreshing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TitleBarAction {
    Search,
    SearchSettings,
    FindSettings,
    CloseSettingsSearch,
    Refresh,
    Incognito,
}

impl TitleBarAction {
    fn id(self) -> &'static str {
        match self {
            Self::Search => "global-search",
            Self::SearchSettings => "search-settings",
            Self::FindSettings => "find-settings",
            Self::CloseSettingsSearch => "close-settings-search",
            Self::Refresh => "global-refresh",
            Self::Incognito => "global-incognito",
        }
    }
}

impl TitleBarSpec {
    fn page_actions(&mut self, mut button: impl FnMut(TitleBarAction) -> ToolbarButton) {
        let search = match &self.center {
            TitleBarCenter::SearchInput(_) => TitleBarAction::SearchSettings,
            TitleBarCenter::Settings { search: None, .. } => TitleBarAction::FindSettings,
            TitleBarCenter::Settings { search: Some(_), .. } => TitleBarAction::CloseSettingsSearch,
            _ => TitleBarAction::Search,
        };
        self.actions.extend(PAGE_ACTIONS.map(|action| {
            button(if action == TitleBarAction::Search {
                search
            } else {
                action
            })
        }));
    }

    fn theater_actions(
        &mut self,
        incognito: ToolbarButton,
        live_chat: Option<ToolbarButton>,
        pin: ToolbarButton,
    ) {
        self.actions.clear();
        self.actions.push(incognito);
        self.actions.extend(live_chat);
        self.actions.push(pin);
    }

    fn render(
        self,
        sidebar: Option<f32>,
        titlebar: bool,
        main: &MainView,
        palette: Palette,
        window: &Window,
        cx: &Context<MainView>,
    ) -> (Stateful<Div>, PlaybackTitlePlacement) {
        let Self { mut center, actions, can_back, can_forward, .. } = self;
        let settings = &main.settings;
        let requested_scale = settings.scale();
        let title_search = center.is_search();
        let titlebar_controls = titlebar && cfg!(target_os = "windows");
        let viewport = f32::from(gpui_kit::component::window_content_size(window).width);
        let (start, end) = if titlebar {
            titlebar_insets(window, cx)
        } else {
            (0., 0.)
        };
        let width = viewport - start - end;
        let content_center = (viewport + sidebar.unwrap_or_default()) / 2. - start;
        let restore_sidebar = main.show_sidebar_restore();
        let left = history_width(restore_sidebar);
        let action_width = actions.iter().map(ToolbarButton::width).sum::<f32>()
            + actions.len().saturating_sub(1) as f32 * TOOLBAR_GAP;
        let settings_page = matches!(center, TitleBarCenter::Settings { .. });
        let center_inset = TOOLBAR_INSET + TOOLBAR_GAP;
        let settings_input = match &mut center {
            TitleBarCenter::Settings { tabs, search } => search.take().map(|input| {
                let available =
                    width / requested_scale - left - action_width - 2. * center_inset - TOOLBAR_GAP;
                (input, settings_search_width(available, tabs_width(tabs)))
            }),
            _ => None,
        };
        let right = action_width + settings_input.as_ref().map_or(0., |(_, width)| width + TOOLBAR_GAP);
        let window_center = viewport / 2. - start;
        let scale_limit = if title_search {
            let reserve = center_inset + SEARCH_MIN_WIDTH / 2.;
            (window_center / (left + reserve))
                .min((width - window_center) / (right + reserve))
                .max(0.)
        } else {
            let minimum_center = match &center {
                TitleBarCenter::Tabs(tabs) | TitleBarCenter::Settings { tabs, .. }
                    if !tabs.is_empty() =>
                {
                    COLLAPSED_TABS
                }
                _ => 0.,
            };
            width / (2. * center_inset + left + right + minimum_center)
        };
        let scale = requested_scale.min(scale_limit);
        let inset = TOOLBAR_INSET * scale;
        let gap = TOOLBAR_GAP * scale;
        let (center_left, center_right) = toolbar_center_bounds(width, left, right, scale);
        let mut title_placement = PlaybackTitlePlacement::Page;
        let center = match center {
            TitleBarCenter::ComposerTitle(title) => {
                main.composer_title_span(window, cx).map(|(start, width)| {
                    div()
                        .absolute()
                        .top_0()
                        .left(px(start))
                        .w(px(width))
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            div()
                                .id("dynamic-composer-title")
                                .role(gpui_kit::Role::Label)
                                .text_size(px(14. * scale))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(palette.ink))
                                .when(titlebar_controls, |label| label.occlude())
                                .child(title),
                        )
                })
            }
            TitleBarCenter::Article(title) => {
                let span = theater::title_span(window_center, center_left, center_right)
                    .unwrap_or((center_left, (center_right - center_left).max(0.)));
                let font_family = cx.global::<ui_kit::ui::theme::InterfaceFonts>().resolve(settings);
                Some(theater::title(
                    (title, None),
                    span,
                    scale,
                    palette,
                    titlebar_controls,
                    font_family.to_owned().into(),
                    window,
                ))
            }
            TitleBarCenter::PlaybackTitle(title) => {
                theater::title_span(window_center, center_left, center_right).and_then(|span| {
                    let title = match title {
                        PlaybackTitle::Video(title) => (title, None),
                        PlaybackTitle::Live(title, status)
                            if theater::live_title_fits(span.1, scale) =>
                        {
                            (title, status)
                        }
                        PlaybackTitle::Live(..) => return None,
                    };
                    let font_family = cx.global::<ui_kit::ui::theme::InterfaceFonts>().resolve(settings);
                    title_placement = PlaybackTitlePlacement::TitleBar;
                    Some(theater::title(
                        title,
                        span,
                        scale,
                        palette,
                        titlebar_controls,
                        font_family.to_owned().into(),
                        window,
                    ))
                })
            }
            TitleBarCenter::SearchInput(search) | TitleBarCenter::TopicSearch(search) => {
                let search = search(scale, palette, window, cx);
                let available = 2. * (window_center - center_left).min(center_right - window_center);
                let input_width = available.clamp(0., SEARCH_MAX_WIDTH * scale);
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(window_center - input_width / 2.))
                        .w(px(input_width))
                        .h_full()
                        .flex()
                        .items_center()
                        .child(div().w_full().when(titlebar, |input| input.occlude()).child(search)),
                )
            }
            TitleBarCenter::Tabs(tabs) | TitleBarCenter::Settings { tabs, .. } if !tabs.is_empty() => {
                let tabs_width = tabs_width(&tabs) * scale;
                let available = if settings_page {
                    center_right - center_left
                } else {
                    2. * (content_center - center_left).min(center_right - content_center)
                };
                let collapsed = tabs_width > available;
                let center_width = if collapsed {
                    COLLAPSED_TABS * scale
                } else {
                    tabs_width
                };
                let half = center_width / 2.;
                let start = (content_center - half)
                    .clamp(center_left, (center_right - center_width).max(center_left));
                Some(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(start))
                        .w(px(center_width))
                        .h_full()
                        .flex()
                        .items_center()
                        .when(titlebar_controls, |tabs| tabs.occlude())
                        .child(if collapsed {
                            toolbar_tabs_menu("toolbar-tabs-menu", tabs, "切换视图", COLLAPSED_TABS)
                                .render(scale)
                        } else {
                            Tabs::new("toolbar-tabs")
                                .flex()
                                .flex_row_dir(cx)
                                .items_center()
                                .p(px(SEGMENT_INSET * scale))
                                .gap(px(SEGMENT_INSET * scale))
                                .children(tabs.into_iter().enumerate().map(|(index, tab)| {
                                    let hint = main.guide.tabs.get(&index);
                                    tab.segment(scale, palette).when_some(hint, |tab, key| {
                                        tab.gap(px(2. * scale))
                                            .text_size(px(12. * scale))
                                            .child(ui::keycaps::hint_cap(key.clone(), scale * 0.9, cx))
                                    })
                                }))
                                .into_any_element()
                        }),
                )
            }
            TitleBarCenter::Tabs(_) | TitleBarCenter::Settings { .. } | TitleBarCenter::Plain => None,
        };
        let history_button = |id, icon, label, direction, action: &dyn Action| {
            ToolbarButton::icon(
                hinted_icon_button(
                    id,
                    icon,
                    label,
                    main.guide.hints.get(if direction < 0 {
                        Shortcut::Back
                    } else {
                        Shortcut::Forward
                    }),
                    cx,
                )
                .tooltip_with_action(label, action, Some("Global"))
                .disabled(if direction < 0 { !can_back } else { !can_forward })
                .on_click(cx.listener(move |view, _, window, cx| view.travel(direction, window, cx))),
            )
            .render(scale)
        };
        let toolbar = div()
            .id("page-toolbar")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(main.toolbar_height()))
            .px(px(inset))
            .when(!titlebar, |row| {
                row.bg(palette.navigation_material(gpui_kit::Axis::Horizontal))
                    .children(ui::wallpaper::navigation_grain(palette))
                    .border_b_1()
                    .border_color(palette.navigation_divider())
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(gap))
                    .when(titlebar_controls, |history| history.occlude())
                    .when(restore_sidebar, |row| {
                        let label = "显示侧边栏";
                        row.child(
                            ToolbarButton::icon(
                                icon_button(
                                    "sidebar-visibility",
                                    IconName::PanelLeft,
                                    label,
                                    TOOLBAR_BUTTON,
                                )
                                .tooltip_with_action(
                                    label,
                                    &crate::ToggleSidebarVisibility,
                                    Some("Global"),
                                )
                                .on_click(cx.listener(
                                    |view, _, window, cx| view.toggle_sidebar_visibility(window, cx),
                                )),
                            )
                            .render(scale),
                        )
                    })
                    .child(history_button("history-back", IconName::ChevronLeft, "后退", -1, &Back))
                    .child(history_button(
                        "history-forward",
                        IconName::ChevronRight,
                        "前进",
                        1,
                        &Forward,
                    )),
            )
            .children(center)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(gap))
                    .when(
                        titlebar_controls || (titlebar && (title_search || settings_input.is_some())),
                        |actions| actions.occlude(),
                    )
                    .children(settings_input.map(|(input, search_width)| {
                        div()
                            .flex_none()
                            .w(px(search_width * scale))
                            .child(input(scale, palette, window, cx))
                    }))
                    .children(actions.into_iter().map(|action| action.render(scale))),
            );
        (toolbar, title_placement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PageContent, PageState};
    use gpui_kit::{ScrollHandle, component::button::Button, point};

    fn spec(center: TitleBarCenter, leading: Vec<ToolbarButton>) -> TitleBarSpec {
        TitleBarSpec {
            center,
            actions: leading,
            refresh: RefreshState::default(),
            can_back: false,
            can_forward: false,
        }
    }

    fn test_button(label: &'static str) -> ToolbarButton {
        ToolbarButton::labeled(Button::new(label), label, TOOLBAR_BUTTON)
    }

    fn page_actions(spec: &mut TitleBarSpec) -> Vec<&'static str> {
        spec.page_actions(|action| test_button(action.id()));
        labels(spec)
    }

    fn labels(spec: &TitleBarSpec) -> Vec<&'static str> {
        spec.actions.iter().map(|button| button.label().unwrap()).collect()
    }

    fn search_input() -> TitleBarSearch {
        Box::new(|_, _, _, _| panic!("the search control is only built during layout"))
    }

    #[test]
    fn browse_pages_select_their_tab_set_and_only_live_adds_a_room_entry() {
        for (page, source) in [
            (Page::Home(HomeTab::Recommend), BrowseTitleBar::Home(HomeTab::Recommend)),
            (Page::Section(Destination::Anime), BrowseTitleBar::Anime),
            (Page::Section(Destination::Film), BrowseTitleBar::Film),
            (Page::Section(Destination::Live), BrowseTitleBar::Live),
        ] {
            let browse = BrowseTitleBar::for_page(page).unwrap();
            assert_eq!(browse, source);
            let mut expected = vec!["global-search", "global-refresh", "global-incognito"];
            if page == Page::Section(Destination::Live) {
                expected.insert(0, "live-room-entry-trigger");
            }
            let mut spec = spec(TitleBarCenter::Plain, vec![]);
            spec.center = browse.configure(
                &mut spec.actions,
                vec![ToolbarTab::new("标签", true, |_, _, _| {})],
                || test_button("live-room-entry-trigger"),
            );
            assert!(matches!(&spec.center, TitleBarCenter::Tabs(tabs) if tabs[0].is_selected()));
            assert_eq!(page_actions(&mut spec), expected);
        }
    }

    #[test]
    fn settings_search_uses_the_right_action_slot_and_keeps_the_other_actions() {
        for (search, expected) in
            [(None, "find-settings"), (Some(search_input()), "close-settings-search")]
        {
            let mut settings = spec(TitleBarCenter::Settings { tabs: Vec::new(), search }, Vec::new());
            assert_eq!(page_actions(&mut settings), [expected, "global-refresh", "global-incognito"]);
        }
    }

    #[test]
    fn settings_search_reserves_the_categories_before_collapsing_to_the_menu() {
        let tabs =
            SettingsCategory::ALL.map(|category| ToolbarTab::new(category.label(), false, |_, _, _| {}));
        let width = tabs_width(&tabs);
        assert_eq!(settings_search_width(width + SEARCH_MIN_WIDTH, width), SEARCH_MIN_WIDTH);
        assert_eq!(
            settings_search_width(width + SETTINGS_SEARCH_WIDTH * 2., width),
            SETTINGS_SEARCH_WIDTH
        );
        assert_eq!(
            settings_search_width(COLLAPSED_TABS + SEARCH_MIN_WIDTH, width),
            SEARCH_MIN_WIDTH
        );
    }

    #[test]
    fn search_settings_replace_global_search_only_for_the_search_page() {
        let mut search = spec(TitleBarCenter::SearchInput(search_input()), vec![]);
        assert!(search.center.is_search());
        assert_eq!(
            page_actions(&mut search),
            ["search-settings", "global-refresh", "global-incognito"],
        );
        let mut topics = spec(TitleBarCenter::dynamics(None, Some(search_input()), Vec::new), vec![]);
        assert!(matches!(topics.center, TitleBarCenter::TopicSearch(_)));
        assert!(topics.center.is_search());
        assert_eq!(
            page_actions(&mut topics),
            ["global-search", "global-refresh", "global-incognito"],
        );
    }

    #[test]
    fn dynamics_feed_and_editor_have_distinct_centers() {
        let feed = TitleBarCenter::dynamics(None, None, || {
            vec![
                ToolbarTab::new("全部", true, |_, _, _| {}),
                ToolbarTab::new("投稿", false, |_, _, _| {}),
            ]
        });
        let mut feed = spec(feed, ["dynamic-topics", "dynamic-compose"].map(test_button).into());
        assert!(matches!(&feed.center, TitleBarCenter::Tabs(tabs) if tabs.len() == 2));
        assert_eq!(
            page_actions(&mut feed),
            [
                "dynamic-topics",
                "dynamic-compose",
                "global-search",
                "global-refresh",
                "global-incognito"
            ],
        );
        let editor = TitleBarCenter::dynamics(Some("发布动态"), None, Vec::new);
        assert!(matches!(editor, TitleBarCenter::ComposerTitle("发布动态")));
    }

    #[test]
    fn theater_keeps_the_playback_title_and_replaces_page_actions_in_order() {
        for (title, live_chat, theater_actions) in [
            (
                PlaybackTitle::Video("视频".into()),
                None,
                vec!["global-incognito", "theater-pin"],
            ),
            (
                PlaybackTitle::Live("直播".into(), None),
                Some(test_button("theater-live-chat")),
                vec!["global-incognito", "theater-live-chat", "theater-pin"],
            ),
        ] {
            let mut spec = spec(TitleBarCenter::PlaybackTitle(title), vec![]);
            assert_eq!(
                page_actions(&mut spec),
                ["global-search", "global-refresh", "global-incognito"],
            );
            spec.theater_actions(
                test_button(TitleBarAction::Incognito.id()),
                live_chat,
                test_button("theater-pin"),
            );
            assert_eq!(labels(&spec), theater_actions);
            assert!(matches!(spec.center, TitleBarCenter::PlaybackTitle(_)));
        }
    }

    #[test]
    fn only_double_clicking_the_current_home_tab_resets_its_scroll() {
        for active in HomeTab::ALL {
            let scroll = ScrollHandle::new();
            let below_top = point(px(0.), px(-400.));
            scroll.set_offset(below_top);
            let route = PageState::list(Page::Home(active), scroll.clone(), PageContent::Plain);
            assert!(!scroll_reselected_home_tab(&route, active, 1));
            for other in HomeTab::ALL.into_iter().filter(|&tab| tab != active) {
                assert!(!scroll_reselected_home_tab(&route, other, 2));
            }
            assert_eq!(scroll.offset(), below_top);
            assert!(scroll_reselected_home_tab(&route, active, 2));
            assert_eq!(scroll.offset(), Default::default());
        }
    }
}
