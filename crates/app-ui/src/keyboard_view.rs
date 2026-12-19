use ui_kit::ui::keycaps::{render_caps, shortcut_keycaps};
use app_core::links::LinkTarget;
use gpui_kit::{
    App, Context, Entity, FocusHandle, ScrollHandle, SharedString, WeakEntity, Window,
    component::{
        WindowExt,
        dialog::DialogEntrance,
        scroll::Scrollbar,
        command::{Command, CommandItem, CommandState},
    },
    div,
    prelude::*,
    px, rgb,
};

use crate::{
    MainView, PageContent, desktop,
    detail::VideoCommand,
    navigation::{Destination, Page, Route},
    preferences::{AppearanceMode, NavigationLayout},
    shortcuts::{
        self, COMMENT_REPLIES_CONTEXT, FIXED, FixedScope, Shortcut, TabCommand, application_shortcuts,
        PLAYER_GROUPS, ShortcutSpec,
    },
};

impl MainView {
    pub(crate) fn shortcut_context(&self, episodes: bool) -> gpui_kit::KeyContext {
        let mut context = gpui_kit::KeyContext::default();
        context.add("Global");
        match self.history.current() {
            Route::List(Page::Settings(_), _) => context.add("Settings"),
            Route::Detail { .. } | Route::Live { .. } => context.add("PlayerPage"),
            _ => {}
        }
        if episodes {
            context.add("EpisodeNavigation");
        }
        context
    }

    pub(crate) fn keyboard_grid_route(&self) -> bool {
        let route = self.history.current();
        route.pgc_kind().is_some()
            || matches!(
                route,
                Route::List(Page::Home(_) | Page::Section(Destination::Live | Destination::Search), _)
            )
    }

    pub(crate) fn page_focus(&self) -> &FocusHandle {
        if self.keyboard_grid_route() {
            &self.grid_focus
        } else {
            &self.focus
        }
    }

    pub(crate) fn grid_focused(&self, window: &Window, cx: &App) -> bool {
        self.grid_focus.contains_focused(window, cx)
    }

    pub(crate) fn grid_owns_focus(&self, window: &Window, cx: &App) -> bool {
        self.grid_focus.is_focused(window)
            || self
                .current_search()
                .is_some_and(|search| search.read(cx).results_focused(window))
    }

    pub(crate) fn restore_page_focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        match self.history.current() {
            Route::Detail { view, .. } => {
                view.update(cx, |view, cx| window.focus(view.keyboard_focus(), cx))
            }
            Route::Live { view, .. } => {
                view.update(cx, |view, cx| window.focus(view.keyboard_focus(), cx))
            }
            _ => window.focus(self.page_focus(), cx),
        }
    }

    pub(crate) fn focus_page_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_settings_search(window, cx) {
            return;
        }
        if let Route::Dynamics { view, .. } = self.history.current()
            && let Some(input) = view.read(cx).topic_query().cloned()
        {
            input.update(cx, |input, cx| input.focus(window, cx));
        } else {
            let entering_search = self.current_search().is_none();
            self.open_search(window, cx);
            if entering_search && let Some(search) = self.current_search() {
                search.update(cx, |search, _| search.enable_back_on_escape());
            }
        }
    }

    pub(crate) fn open_link_in_new_window(
        &mut self,
        target: LinkTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let opening = desktop::open_browser_with_link(Some(target), cx);
        cx.spawn_in(window, async move |view, cx| {
            if let Err(error) = opening.await {
                let _ = view.update_in(cx, |_, window, cx| {
                    window.push_notification(format!("无法打开新窗口。{error}"), cx);
                });
            }
        })
        .detach();
    }

    pub(crate) fn page_can_refresh(&self, cx: &App) -> bool {
        if self.history.current().pgc_kind().is_some() {
            return true;
        }
        match self.history.current() {
            Route::List(Page::Home(_) | Page::Section(Destination::Live), _) => true,
            Route::List(_, page) => match &page.content {
                PageContent::Search { .. } | PageContent::Messages { .. } | PageContent::Media(_) => {
                    true
                }
                PageContent::Library { view, .. } => view.read(cx).can_refresh(),
                PageContent::Favorites { view, .. } => view.read(cx).can_refresh(),
                PageContent::MineAccount(account) => {
                    account.borrow().as_ref().is_none_or(|page| page.can_refresh(cx))
                }
                _ => false,
            },
            Route::Favorites { view, .. } => view.read(cx).can_refresh(),
            Route::Dynamics { view, .. } => view.read(cx).can_refresh(),
            Route::Detail { .. }
            | Route::Live { .. }
            | Route::Comments { .. }
            | Route::PgcReviews(_) => true,
            _ => false,
        }
    }

    pub(crate) fn refresh_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(kind) = self.history.current().pgc_kind() {
            self.refresh_pgc(kind, cx);
            return;
        }
        if !self.page_can_refresh(cx) {
            cx.propagate();
            return;
        }
        match self.history.current().clone() {
            Route::List(Page::Home(tab), _) => self.refresh_home_tab(tab, cx),
            Route::List(Page::Section(Destination::Live), _) => self.refresh_live_browse(window, cx),
            Route::List(_, page) => match &page.content {
                PageContent::Search { view, .. } => view.update(cx, |view, cx| view.refresh(cx)),
                PageContent::Messages { view, .. } => view.update(cx, |view, cx| view.refresh(cx)),
                PageContent::Library { view, .. } => view.update(cx, |view, cx| view.refresh(cx)),
                PageContent::Favorites { view, .. } => view.update(cx, |view, cx| view.refresh(cx)),
                PageContent::MineAccount(_) | PageContent::Media(_) => {
                    self.reload_mine_account(window, cx)
                }
                _ => cx.propagate(),
            },
            Route::Favorites { view, .. } => view.update(cx, |view, cx| view.refresh(cx)),
            Route::Dynamics { view, .. } => view.update(cx, |view, cx| view.refresh(cx)),
            Route::Detail { view, .. } => view.update(cx, |view, cx| view.refresh_page(window, cx)),
            Route::Live { view, .. } => view.update(cx, |view, cx| view.refresh_page(window, cx)),
            Route::Comments { view, .. } => view.update(cx, |view, cx| view.refresh(cx)),
            Route::PgcReviews(view) => view.update(cx, |view, cx| view.refresh(cx)),
            _ => cx.propagate(),
        }
    }

    pub(crate) fn cycle_player_region(
        &self,
        backwards: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.history.current() {
            Route::Detail { view, .. } => {
                view.update(cx, |view, cx| view.cycle_keyboard_region(backwards, window, cx))
            }
            Route::Live { view, .. } => {
                view.update(cx, |view, cx| view.cycle_keyboard_region(backwards, window, cx))
            }
            _ => cx.propagate(),
        }
    }

    pub(crate) fn player_shortcut_available(&self, action: Shortcut, window: &Window, cx: &App) -> bool {
        if matches!(action, Shortcut::PreviousEpisode | Shortcut::NextEpisode)
            && shortcuts::has_context(window, "EpisodeNavigation")
        {
            return true;
        }
        match self.history.current() {
            Route::Detail { view, .. } => view.read(cx).shortcut_available(action, window, cx),
            Route::Live { view, .. } => view.read(cx).shortcut_available(action, window, cx),
            _ => false,
        }
    }

    pub(crate) fn application_shortcut_available(
        &self,
        action: Shortcut,
        window: &Window,
        cx: &Context<Self>,
    ) -> bool {
        if self.settings.shortcuts.history_yields_to_episodes(action)
            && shortcuts::has_context(window, "EpisodeNavigation")
        {
            return false;
        }
        if let Some(position) = action.primary_position() {
            return position.destination(&self.settings.navigation).is_some();
        }
        match action {
            Shortcut::Back => self.history.route_at_offset(-1).is_some(),
            Shortcut::Forward => self.history.route_at_offset(1).is_some(),
            Shortcut::ToggleSidebar | Shortcut::ToggleSidebarVisibility => {
                self.settings.navigation.layout == NavigationLayout::Sidebar
            }
            Shortcut::RefreshPage => self.page_can_refresh(cx),
            _ => true,
        }
    }

    pub(crate) fn open_shortcut_help(&self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let tabs = self.toolbar_tabs(cx).len();
        let os = cx.platform_info().os;
        let route = self.history.current();
        let comment_replies = shortcuts::has_context(window, COMMENT_REPLIES_CONTEXT);
        let in_player = |action| self.player_shortcut_available(action, window, cx);
        let fixed_available = |fixed: &shortcuts::FixedShortcut| match fixed.scope {
            FixedScope::System => false,
            FixedScope::Settings => shortcuts::has_context(window, "Settings"),
            FixedScope::Tabs(TabCommand::Position(index)) => index < tabs,
            FixedScope::Tabs(TabCommand::Cycle { .. }) => tabs > 1,
            FixedScope::Grid(command) => {
                self.grid_focused(window, cx) && self.browse_grid_available(command, cx)
            }
            FixedScope::PlayerPage => match route {
                Route::Detail { view, .. } => view.read(cx).can_cycle_keyboard_pane(window, cx),
                Route::Live { view, .. } => !view.read(cx).is_player_fullscreen(window),
                _ => false,
            },
            FixedScope::Playback => in_player(Shortcut::SeekForward),
            FixedScope::PlayerPanes(_)
            | FixedScope::PanePlayback
            | FixedScope::SidebarSections(_)
            | FixedScope::Sidebar => match route {
                Route::Detail { view, .. } => {
                    view.read(cx).list_shortcut_available(fixed.action, window, cx)
                }
                _ => false,
            },
            FixedScope::DanmakuInput => {
                matches!(route, Route::Detail { .. }) && in_player(Shortcut::ComposeDanmaku)
            }
            FixedScope::Comments | FixedScope::CommentReplies => match route {
                Route::Detail { view, .. } => {
                    view.read(cx).list_shortcut_available(fixed.action, window, cx)
                }
                _ if matches!(fixed.scope, FixedScope::CommentReplies) => comment_replies,
                _ => shortcuts::has_context(window, "CommentList"),
            },
            FixedScope::CommentInput => shortcuts::has_context(window, "CommentList"),
        };
        let bindings = &self.settings.shortcuts;
        let configured = |(action, label, defaults): ShortcutSpec| {
            (label, bindings.keys(action, defaults).collect::<Vec<_>>())
        };
        let mut groups = Vec::new();
        let mut add_group = |heading: &'static str, rows: Vec<(&'static str, Vec<&str>)>| {
            let mut merged: Vec<(&str, Vec<&str>)> = Vec::new();
            for (label, keys) in rows.into_iter().filter(|(_, keys)| !keys.is_empty()) {
                if let Some((_, row)) = merged.iter_mut().find(|(name, _)| *name == label) {
                    row.extend(keys);
                } else {
                    merged.push((label, keys));
                }
            }
            if !merged.is_empty() {
                let rows = merged
                    .into_iter()
                    .map(|(label, keys)| (label, shortcut_keycaps(&keys, os)))
                    .collect::<Vec<_>>();
                groups.push((heading, rows));
            }
        };
        for &(heading, specs) in PLAYER_GROUPS {
            add_group(
                heading,
                specs
                    .iter()
                    .copied()
                    .filter(|(action, _, _)| in_player(*action))
                    .map(configured)
                    .collect(),
            );
        }
        let mut panes = Vec::new();
        let mut page = Vec::new();
        for fixed in FIXED.iter().filter(|fixed| fixed_available(fixed)) {
            let rows = match fixed.scope {
                FixedScope::PlayerPage
                | FixedScope::PlayerPanes(_)
                | FixedScope::Playback
                | FixedScope::PanePlayback
                | FixedScope::DanmakuInput
                | FixedScope::SidebarSections(_)
                | FixedScope::Sidebar => &mut panes,
                _ => &mut page,
            };
            rows.push((fixed.label, bindings.fixed_keys(fixed).collect()));
        }
        add_group("播放区与侧栏", panes);
        add_group("当前页面", page);
        add_group(
            "应用与导航",
            application_shortcuts()
                .filter(|(action, _, _)| self.application_shortcut_available(*action, window, cx))
                .map(configured)
                .collect(),
        );

        let guide_tip = bindings
            .label(Shortcut::Help, os)
            .map(|key| format!("按住修饰键查看对应组合键，长按 {key} 查看按钮快捷键。"))
            .unwrap_or_else(|| "按住修饰键查看对应组合键。".to_owned());
        let palette = self.palette(window);
        let scroll = ScrollHandle::new();
        window.open_dialog(cx, move |dialog, window, cx| {
            let viewport = window.viewport_size();
            let width = (viewport.width - px(32.)).clamp(px(1.), px(736.));
            let columns = if width >= px(680.) { 2 } else { 1 };
            let list = div()
                .id("shortcut-help-list")
                .flex()
                .flex_col()
                .gap_4()
                .pr_3()
                .max_h((viewport.height - px(156.)).clamp(px(108.), px(570.)))
                .overflow_y_scroll()
                .track_scroll(&scroll)
                .child(div().text_sm().text_color(rgb(palette.muted)).child(guide_tip.clone()))
                .children(groups.iter().map(|(heading, rows)| {
                    div()
                        .flex()
                        .flex_col()
                        .flex_none()
                        .gap_1()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                .text_color(rgb(palette.muted))
                                .pb_1()
                                .border_b_1()
                                .border_color(rgb(palette.border))
                                .child(*heading),
                        )
                        .child(div().grid().grid_cols(columns).gap_x_6().gap_y_1().children(
                            rows.iter().map(|(label, keys)| {
                                div()
                                    .min_w_0()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .min_h(px(26.))
                                    .child(div().min_w_0().text_sm().child(*label))
                                    .child(render_caps(keys, cx))
                            }),
                        ))
                }));
            dialog
                .entrance(DialogEntrance::Fade)
                .title("快捷键速查")
                .centered()
                .width(width)
                .child(
                    div()
                        .relative()
                        .child(list)
                        .child(Scrollbar::vertical(&scroll).id("shortcut-help-scrollbar")),
                )
        });
    }

    pub(crate) fn open_command_palette(&self, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let (video, quality) = match self.history.current() {
            Route::Detail { view, .. } => {
                let view = view.read(cx);
                (view.video_commands(window), view.keyboard_quality_choices())
            }
            Route::Live { view, .. } => (Vec::new(), view.read(cx).keyboard_quality_choices()),
            _ => (Vec::new(), Vec::new()),
        };
        let owner = cx.weak_entity();
        let state = cx.new(|cx| CommandState::new(window, cx));
        let palette = cx.new(|_| CommandPalette { state, owner, video, quality });
        window.open_dialog(cx, move |dialog, _, _| {
            dialog
                .entrance(DialogEntrance::Fade)
                .title("命令面板")
                .width(px(520.))
                .child(palette.clone())
        });
    }
}

#[derive(Clone)]
enum PaletteCommand {
    Video(VideoCommand),
    Theme(AppearanceMode),
    Quality(Option<u32>),
    Open(LinkTarget),
    Search(SharedString),
}

impl PaletteCommand {
    fn run(&self, view: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
        match self {
            Self::Video(command) => {
                if let Route::Detail { view, .. } = view.history.current() {
                    view.update(cx, |view, cx| view.run_video_command(*command, window, cx));
                }
            }
            Self::Theme(mode) => {
                view.edit_settings(window, cx, |settings| settings.theme.set_mode(*mode))
            }
            Self::Open(target) => view.open_link_target(target, window, cx),
            Self::Search(query) => {
                view.open_search(window, cx);
                if !query.is_empty()
                    && let Some(search) = view.current_search()
                {
                    search.update(cx, |search, cx| search.search_text(query, window, cx));
                }
            }
            Self::Quality(quality) => match view.history.current() {
                Route::Detail { view, .. } => {
                    view.update(cx, |view, cx| view.select_keyboard_quality(*quality, window, cx))
                }
                Route::Live { view, .. } => {
                    view.update(cx, |view, cx| view.select_keyboard_quality(*quality, window, cx))
                }
                _ => {}
            },
        }
    }
}

struct CommandPalette {
    state: Entity<CommandState>,
    owner: WeakEntity<MainView>,
    video: Vec<VideoCommand>,
    quality: Vec<(Option<u32>, String)>,
}

impl Render for CommandPalette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let query = self.state.read(cx).query(cx);
        let term = query.trim();
        let target = LinkTarget::parse(term);
        let mut entries: Vec<_> = self
            .video
            .iter()
            .map(|&action| (CommandItem::new().label(action.label()), PaletteCommand::Video(action)))
            .collect();
        if term.is_empty() {
            entries.push((CommandItem::new().label("搜索视频"), PaletteCommand::Search("".into())));
        } else if let Some(target) = target {
            entries.push((
                CommandItem::new().label("打开链接或视频").keywords([query.clone()]),
                PaletteCommand::Open(target),
            ));
        }
        entries.extend(AppearanceMode::ALL.map(|(mode, label)| {
            (
                CommandItem::new().label(format!("主题 · {label}")),
                PaletteCommand::Theme(mode),
            )
        }));
        entries.extend(self.quality.iter().map(|(quality, label)| {
            (
                CommandItem::new().label(format!("画质 · {label}")),
                PaletteCommand::Quality(*quality),
            )
        }));
        if !term.is_empty() {
            entries.push((
                CommandItem::new()
                    .label(format!("搜索「{term}」"))
                    .keywords([query.clone()]),
                PaletteCommand::Search(term.to_owned().into()),
            ));
        }
        let (items, commands): (Vec<_>, Vec<_>) = entries.into_iter().unzip();
        let palette = cx.weak_entity();
        let owner = self.owner.clone();
        Command::new(&self.state)
            .placeholder("搜索视频、粘贴 BV 号或输入命令")
            .max_h(px(332.))
            .items(items)
            .on_query(move |_, _, cx| {
                let _ = palette.update(cx, |_, cx| cx.notify());
            })
            .on_confirm(move |index, window, cx| {
                if let Some(command) = commands.get(index.row) {
                    window.close_dialog(cx);
                    let _ = owner.update(cx, |view, cx| command.run(view, window, cx));
                }
            })
    }
}
