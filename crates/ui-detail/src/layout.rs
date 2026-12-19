use ui_kit::ui::player::overlay::PlayerControls;
use app_core::{RequestError, accounts::Purpose};
use gpui_kit::{
    AnyElement, App, Context, Div, ElementId, ScrollAnchor, ScrollHandle, Stateful, Window, div,
    prelude::*, px, rgb,
};

use ui_core::playback::PlaybackTitlePlacement;

use ui_core::snapshot::Load;
use ui_kit::ui::{
    self,
    player::{
        self,
        shell::{ColumnWidths, ExpandedSurface, InlineSidebar, PlaybackShell, footer_section},
    },
    scroll_latch::ScrollFrame,
    width::{WidthHost, WidthPane, WidthRails, WidthResize, HIT_WIDTH, MIN_READING_WIDTH},
};

use super::{
    ContentAccess, DetailView, PlaybackKind, SidebarTab,
    overlay::{ExpandedLayout, ExpandedPlayerMode, PlayerLayout},
};

const INLINE_STAGE_HEIGHT_SHARE: f32 = 0.75;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum NarrowContentTab {
    #[default]
    Comments,
    Related,
}

impl NarrowContentTab {
    pub(super) fn recommendations(self, has_comments: bool) -> Option<ContentAccess> {
        match (has_comments, self) {
            (false, _) => Some(ContentAccess::Automatic),
            (true, Self::Related) => Some(ContentAccess::Requested),
            (true, Self::Comments) => None,
        }
    }

    pub(super) fn visible(
        self,
        narrow_page: bool,
        has_comments: bool,
        has_related: bool,
    ) -> Option<Self> {
        (narrow_page && has_comments && has_related).then_some(self)
    }
}

#[derive(Clone, Copy)]
struct PageLayout {
    player: PlayerLayout,
    sidebar_width: Option<f32>,
    shell: PlaybackShell,
}

impl PageLayout {
    fn theater(self) -> Option<ExpandedLayout> {
        match self.player {
            PlayerLayout::Expanded(layout) => Some(layout),
            PlayerLayout::Inline(_) => None,
        }
    }

    fn is_theater(self) -> bool {
        self.theater().is_some()
    }

    fn comment_width(self) -> f32 {
        let [width, _] = self.player.stage();
        if self.is_theater() {
            (width - 2. * self.shell.inset()).max(1.)
        } else {
            width
        }
    }
}

impl WidthHost for DetailView {
    type Target = ();

    fn resize_state(&mut self) -> &mut WidthResize<()> {
        &mut self.comment_resize
    }

    fn commit_width(
        &mut self,
        _pane: WidthPane<()>,
        value: Option<(f32, bool)>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let next = self.comment_width.resized(value);
        if next != self.comment_width {
            cx.emit(super::CommentWidthChanged(next));
        }
        cx.notify();
    }
}

impl Render for DetailView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare_inline_danmaku(window, cx);
        let mode = self.expanded_player_mode(window);
        if self.control_menu.active() == Some(super::chrome::ControlPanel::Episodes)
            && (mode.is_some()
                || self.has_sidebar_column(cx)
                || self.media.audio_only
                || self.player_sidebar_episode_tab().is_none())
        {
            self.close_control_panel();
            window.focus(&self.focus, cx);
        }
        self.sync_player_sidebar(mode.is_some(), window, cx);
        self.sync_control_visibility(false, window, cx);
        if !self.history_pending {
            if !self.tools.load_secondary_content && matches!(self.detail, Load::Ready(_)) {
                self.tools.load_secondary_content = !self.starting_video(cx);
            }
            if self.player_sidebar_related_visible() {
                self.ensure_recommendations(ContentAccess::Requested, cx);
            }
            self.warm_finished_recommendations(cx);
            self.sync_online_viewers(window.is_visible() && window.is_window_active(), cx);
        }
        let root = self.detail_root(mode, cx).relative();
        #[cfg(feature = "memory-soak")]
        let root = root.children(self.on_detail_paint.take().map(|paint| {
            gpui_kit::canvas(|_, _, _| (), move |_, _, _, _| paint())
                .absolute()
                .size_full()
        }));
        match mode {
            Some(ExpandedPlayerMode::Fullscreen) => {
                self.comment_resize.cancel();
                let layout = self.expanded_layout(ExpandedPlayerMode::Fullscreen, window, cx);
                let guide = self.list_guide(layout.sidebar.map(|sidebar| sidebar.width), window, cx);
                self.fullscreen_content(root.children(guide.map(gpui_kit::deferred)), layout, window, cx)
            }
            mode => {
                let theater = mode.map(|mode| self.expanded_layout(mode, window, cx));
                let layout = self.page_layout(theater, cx);
                let sidebar = theater
                    .and_then(|layout| layout.sidebar)
                    .map(|sidebar| sidebar.width)
                    .or(layout.sidebar_width);
                let guide = self.list_guide(sidebar, window, cx);
                self.page_content(root.children(guide.map(gpui_kit::deferred)), layout, window, cx)
            }
        }
    }
}

impl DetailView {
    fn ensure_recommendations(&mut self, access: ContentAccess, cx: &mut Context<Self>) {
        if self.history_pending
            || access == ContentAccess::Automatic && !self.tools.load_secondary_content
        {
            return;
        }
        match self.playback_kind() {
            PlaybackKind::Season(_) => self.ensure_season_recommendations(cx),
            PlaybackKind::Vod => self.ensure_related_videos(cx),
            _ => {}
        }
    }

    fn detail_root(&self, mode: Option<ExpandedPlayerMode>, cx: &Context<Self>) -> Stateful<Div> {
        let root = div()
            .id("video-detail")
            .key_context("VideoPage")
            .on_action(cx.listener(Self::move_keyboard_pane))
            .on_action(cx.listener(Self::seek_from_list))
            .on_action(cx.listener(Self::show_keyboard_danmaku_style))
            .capture_key_down(cx.listener(Self::capture_space_down))
            .capture_key_up(cx.listener(Self::capture_space_up))
            .on_key_down(cx.listener(|view, event, window, cx| view.on_key_down(event, window, cx)))
            .on_key_up(cx.listener(|view, event, window, cx| {
                if view.on_key_up(event, window, cx) {
                    cx.stop_propagation();
                }
            }));

        root.when(
            !self.playback_kind().is_online() && mode != Some(ExpandedPlayerMode::Fullscreen),
            |root| {
                root.on_action(cx.listener(|view, _: &ui_core::actions::Dismiss, window, cx| {
                    if !view.dismiss_local_panel(window, cx) {
                        cx.propagate();
                    }
                }))
            },
        )
    }

    fn fullscreen_content(
        &mut self,
        root: Stateful<Div>,
        layout: ExpandedLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let player = self.player(PlayerLayout::Expanded(layout), window, cx);
        let pane = self.player_pane(window, cx).size_full().child(player);
        PlaybackShell::expanded(
            root.size_full(),
            ExpandedSurface::Page,
            self.expanded_stage(layout, pane, window, cx),
            None::<Div>,
        )
        .into_any_element()
    }

    fn page_layout(&self, theater: Option<ExpandedLayout>, cx: &App) -> PageLayout {
        let shell = PlaybackShell::new(cx.global::<ui_core::services::CurrentSettings>().0.scale());
        let (player, sidebar_width) = if let Some(layout) = theater {
            (PlayerLayout::Expanded(layout), None)
        } else {
            let ColumnWidths { main: width, sidebar } = self.video_columns(shell);
            let height = if self.media.audio_only {
                player::AUDIO_HEIGHT
            } else {
                (width / player::ASPECT_RATIO).min(self.inline_stage_height_limit())
            };
            (PlayerLayout::Inline([width, height]), sidebar)
        };
        PageLayout { player, sidebar_width, shell }
    }

    fn page_content(
        &mut self,
        root: Stateful<Div>,
        layout: PageLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let [stage_width, _] = layout.player.stage();
        let inset = px(layout.shell.inset());
        let root = root
            .size_full()
            .min_h_0()
            .min_w_0()
            .when(!layout.is_theater(), |root| root.px(inset).py(inset));
        if let Some(path) = self.mode.file_path() {
            let summary = self
                .summary_column(layout)
                .children(self.page_playback_title())
                .children(self.file_information(path, cx));
            return self.local_page(root, summary, layout, window, cx);
        }

        let has_related = self.has_page_related();
        if layout.sidebar_width.is_some() && has_related {
            let access = if self.sidebar_tab == Some(SidebarTab::Recommendations) {
                ContentAccess::Requested
            } else {
                ContentAccess::Automatic
            };
            self.ensure_recommendations(access, cx);
        }
        let page_scroll_frame = self.page_scroll_latch.frame();
        let stage = self.page_stage(layout, window, cx);
        let (lower_content, show_scroll_mini_player, width_hud) =
            self.page_lower_content(layout, has_related, &page_scroll_frame, window, cx);
        let (below_player, beside_player) = if let Some(width) = layout.sidebar_width {
            (None, Some(self.page_side_column(width, layout.shell, window, cx)))
        } else if layout.is_theater() {
            (None, None)
        } else {
            (
                self.page_episode_rail(false, has_related, &page_scroll_frame, window, cx),
                None,
            )
        };
        let summary = self.page_summary(layout, cx);
        let main = PlaybackShell::stacked_sections()
            .w(px(stage_width))
            .flex_none()
            .min_w_0()
            .child(
                self.player_pane(window, cx)
                    .flex()
                    .flex_col()
                    .gap_3()
                    .child(stage)
                    .child(summary),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when(layout.is_theater(), |details| details.px(inset).pb(inset))
                    .children(below_player)
                    .children(lower_content),
            );
        let pushed_sidebar = layout
            .theater()
            .and_then(|layout| layout.sidebar)
            .filter(|sidebar| sidebar.pushes_stage());
        let columns_width = if layout.is_theater() {
            self.content_width
        } else {
            stage_width + layout.sidebar_width.map_or(0., |width| width + layout.shell.inset())
        };
        let left = page_scroll_frame
            .scroll_area(&self.scroll, div().id("video-main-scroll").child(main), false)
            .id("video-main-viewport")
            .children(width_hud)
            .when(pushed_sidebar.is_some(), |left| left.flex_none().w(px(stage_width)))
            .children(
                show_scroll_mini_player
                    .then(|| {
                        self.render_scroll_mini_player(stage_width, layout.shell.scale(), window, cx)
                    })
                    .flatten(),
            );
        let columns = layout.shell.columns(
            div().w(px(columns_width)).max_w_full().h_full().mx_auto(),
            left,
            beside_player,
        );
        if let Some(sidebar) = pushed_sidebar {
            PlaybackShell::expanded(
                root,
                ExpandedSurface::Page,
                columns,
                Some(self.render_player_sidebar(sidebar, window, cx)),
            )
        } else {
            root.child(columns)
        }
        .into_any_element()
    }

    fn detail_error(&self, palette: ui::Palette, error: &RequestError, cx: &Context<Self>) -> Div {
        if error.needs_sign_in() {
            return ui::status(
                palette,
                ui::Notice::SignIn,
                "登录后播放",
                Some(super::PLAYBACK_ACCOUNT_HINT),
            )
            .child(ui_account::login_button(
                "login-detail",
                Purpose::Playback,
                cx,
                |view, window, cx| view.fetch_detail(window, cx),
            ));
        }
        if let RequestError::Unavailable(message) = error
            && self.playback_kind().is_offline()
        {
            return ui::notice(palette, "缓存不可用", Some(message));
        }
        ui::request_notice(
            palette,
            "详情加载失败",
            error,
            ui::button("retry-detail", "重试", true)
                .on_click(cx.listener(|this, _, window, cx| this.fetch_detail(window, cx))),
        )
    }

    pub(super) fn opening_stage(
        &self,
        layout: PlayerLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let fullscreen = layout.fullscreen();
        let palette = self.palette.player();
        let error = match &self.detail {
            Load::Loading => None,
            Load::Failed(error) => Some(self.detail_error(palette, error, cx)),
            Load::Ready(video) => video.start.as_ref().err().map(|reason| {
                ui::notice(palette, "无法播放", Some(reason)).children(self.official_episode_button())
            }),
        };
        let stage = player::stage(layout.stage()[1], matches!(layout, PlayerLayout::Inline(_)))
            .child(self.player_poster(self.player_cover(), fullscreen.is_some()));
        let stage = match error {
            Some(error) => stage.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(gpui_kit::rgba(ui::theme::player::OVERLAY))
                    .flex()
                    .items_center()
                    .justify_center()
                    .p_4()
                    .child(error),
            ),
            None => stage.child(player::Waiting::loading()),
        };
        stage.children(fullscreen.map(|layout| self.fullscreen_header(layout, 1., window, cx)))
    }

    fn page_stage(
        &mut self,
        layout: PageLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let player = self.player(layout.player, window, cx);
        let player = if let Some(layout) = layout.theater() {
            self.expanded_stage(layout, player, window, cx).into_any_element()
        } else {
            player
        };
        if let Load::Ready(video) = &self.detail
            && let Err(notice) = &video.saved
        {
            return div()
                .flex()
                .flex_col()
                .gap_5()
                .child(player)
                .child(
                    div()
                        .text_sm()
                        .text_color(rgb(self.palette.muted))
                        .child(notice.clone()),
                )
                .into_any_element();
        }
        player
    }

    fn local_page(
        &mut self,
        root: Stateful<Div>,
        summary: Div,
        layout: PageLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let [stage_width, _] = layout.player.stage();
        let player = self.player(layout.player, window, cx);
        let player = if let Some(layout) = layout.theater() {
            self.expanded_stage(layout, player, window, cx).into_any_element()
        } else {
            player
        };
        root.child(
            self.player_pane(window, cx)
                .w(px(stage_width))
                .max_w_full()
                .mx_auto()
                .flex()
                .flex_col()
                .gap_3()
                .child(player)
                .child(summary),
        )
        .map(|content| ui::scroll_area(&self.scroll, content))
        .into_any_element()
    }

    fn summary_column(&self, layout: PageLayout) -> Div {
        footer_section().gap_2().when(layout.is_theater(), |details| {
            let inset = px(layout.shell.inset());
            details.px(inset).pb(inset)
        })
    }

    fn page_summary(&self, layout: PageLayout, cx: &Context<Self>) -> Div {
        let logical_width = layout.comment_width() / layout.shell.scale();
        let actions = self.video_actions(logical_width, cx).map(|actions| {
            div()
                .id("video-interaction-region")
                .anchor_scroll(Some(self.interaction_anchor.clone()))
                .child(actions)
        });
        self.summary_column(layout)
            .children(self.page_playback_title())
            .children(self.video_preview_byline(logical_width, cx))
            .children(actions)
            .children(self.cached_information(cx))
            .children(self.download_panel.clone().map(|panel| {
                div()
                    .id("video-download-options")
                    .track_focus(&self.download_focus)
                    .child(panel)
            }))
            .children(self.course_description(cx))
    }

    fn page_lower_content(
        &mut self,
        layout: PageLayout,
        has_related: bool,
        frame: &ScrollFrame<ElementId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Option<AnyElement>, bool, Option<Div>) {
        let [stage_width, _] = layout.player.stage();

        let sidebar_has_comments = layout.theater().is_some_and(|layout| layout.sidebar.is_some())
            && self.player_sidebar_shows_comments();
        let narrow_page = !layout.is_theater() && layout.sidebar_width.is_none();
        if narrow_page
            && has_related
            && let Some(access) = self
                .narrow_content_tab
                .recommendations(self.video_comment_target().is_some())
        {
            self.ensure_recommendations(access, cx);
            let show_tabs = access == ContentAccess::Requested;
            let related =
                self.narrow_related(stage_width / layout.shell.scale(), !show_tabs, window, cx);
            let content = related.map(|related| {
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .children(show_tabs.then(|| {
                        self.narrow_content_tabs(self.video_comment_count(cx), cx.weak_entity())
                    }))
                    .child(related)
                    .into_any_element()
            });
            self.comment_resize.cancel();
            return (content, true, None);
        }
        let viewport = layout.comment_width();
        let minimum = MIN_READING_WIDTH * layout.shell.scale();
        let maximum = (viewport - 2. * HIT_WIDTH).max(minimum).min(viewport);
        let pane = WidthPane {
            target: (),
            viewport,
            minimum: minimum.min(maximum),
            maximum,
        };
        let available = self.prepare_resize(pane, window, cx);
        let preview = self.comment_resize.preview(pane);
        let saved = self.comment_width;
        let (width, fill) = preview.unwrap_or_else(|| (pane.fit(saved), saved.is_auto()));
        let Some(comments) = (!sidebar_has_comments)
            .then(|| self.comments_for_video(width, frame, window, cx))
            .flatten()
        else {
            self.comment_resize.cancel();
            return (None, false, None);
        };
        let mut section = div()
            .relative()
            .w_full()
            .child(div().w(px(width)).max_w_full().mx_auto().child(comments));
        let hud = if available {
            let offset = (pane.gutter(width) - HIT_WIDTH * 1.5).max(0.);
            let scroll = self.scroll.clone();
            section = section.child(self.width_overlay(
                pane,
                WidthRails { width, offset, scroll: Some(&scroll) },
                self.palette,
                window,
                cx,
            ));
            self.comment_resize
                .hud(preview.is_some(), fill, || format!("{width:.0} px"), window, cx)
        } else {
            None
        };
        (Some(section.into_any_element()), !layout.is_theater(), hud)
    }

    fn page_episode_rail(
        &mut self,
        in_column: bool,
        has_related: bool,
        frame: &ScrollFrame<ElementId>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let mut rail = div().flex().flex_col().gap_4().min_w_0();
        if self.playback_kind().is_offline() {
            rail = rail.child(self.cached_lists(frame, cx)?);
        } else if let Some(episodes) = self.episode_lists(in_column, frame, window, cx) {
            rail = rail.child(episodes);
        } else if !in_column {
            return None;
        }
        if in_column && has_related {
            rail = rail.children(self.sidebar_related(window, cx));
        }
        Some(if self.sidebar_available(window) {
            self.keyboard_sidebar(rail, cx).into_any_element()
        } else {
            rail.into_any_element()
        })
    }

    pub(super) fn page_sidebar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let frame = self.sidebar_scroll_latch.frame();
        let rail = self.page_episode_rail(true, self.has_page_related(), &frame, window, cx);
        div().size_full().flex().flex_col().child(frame.scroll_area(
            &self.sidebar_scroll,
            div().id("video-sidebar-scroll").pr_2().children(rail),
            true,
        ))
    }

    fn page_side_column(
        &self,
        width: f32,
        shell: PlaybackShell,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        PlaybackShell::split_sidebar(
            div().h_full().child(self.sidebar_panel.element()),
            "video-sidebar-split",
            width,
            self.palette,
            window,
            cx,
            move |view, width, _, cx| {
                let width = shell.resized_sidebar(
                    view.content_width,
                    InlineSidebar::Video,
                    width.map(f32::from),
                );
                if std::mem::replace(&mut view.sidebar_width, width) != width {
                    cx.notify();
                }
            },
        )
    }

    fn page_playback_title(&self) -> Option<Div> {
        (self.title_placement == PlaybackTitlePlacement::Page).then(|| {
            let title = self
                .mode
                .season()
                .map(|season| season.work.title.trim())
                .filter(|title| !title.is_empty())
                .map_or_else(|| self.playback_title(), str::to_owned);
            player::title(title, self.palette)
        })
    }

    fn expanded_stage(
        &mut self,
        layout: ExpandedLayout,
        player: impl IntoElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let [width, height] = layout.stage;
        PlaybackShell::expanded(
            div().w_full().h(px(height)),
            ExpandedSurface::Canvas,
            div().w(px(width)).h_full().child(player),
            layout
                .sidebar
                .filter(|sidebar| !sidebar.pushes_stage())
                .map(|sidebar| self.render_player_sidebar(sidebar, window, cx)),
        )
    }

    fn inline_stage_height_limit(&self) -> f32 {
        self.content_height * INLINE_STAGE_HEIGHT_SHARE
    }

    fn video_columns(&self, shell: PlaybackShell) -> ColumnWidths {
        let stacked = self.playback_kind().is_local_file()
            || self.media.audio_only
            || self.playback_kind().is_offline() && !self.cached_has_lists();
        let sidebar = (!stacked).then_some(InlineSidebar::Video);
        if self.media.audio_only {
            shell.column_widths(self.content_width, sidebar, self.sidebar_width)
        } else {
            let stage_limit = self.inline_stage_height_limit() * player::ASPECT_RATIO;
            shell.fitted_column_widths(self.content_width, sidebar, self.sidebar_width, stage_limit)
        }
    }

    pub(super) fn has_sidebar_column(&self, cx: &App) -> bool {
        let shell = PlaybackShell::new(cx.global::<ui_core::services::CurrentSettings>().0.scale());
        self.video_columns(shell).sidebar.is_some()
    }

    pub(super) fn narrow_page(&self, window: &Window, cx: &App) -> bool {
        self.expanded_player_mode(window).is_none() && !self.has_sidebar_column(cx)
    }

    pub(super) fn narrow_content_tabs(
        &self,
        count: Option<u64>,
        owner: gpui_kit::WeakEntity<Self>,
    ) -> gpui_kit::base::Tabs {
        let labels = [
            (
                NarrowContentTab::Comments,
                "video-content-comments",
                count
                    .map_or_else(|| "评论".into(), |count| format!("评论 {}", ui::grouped_count(count))),
            ),
            (NarrowContentTab::Related, "video-content-related", Self::RELATED_TITLE.into()),
        ];
        ui::page::underline_tabs("video-content-tabs")
            .track_focus(&self.narrow_tabs_focus)
            .font_features(ui::tabular_numbers())
            .children(labels.map(|(tab, id, label)| {
                let owner = owner.clone();
                ui::page::underline_tab(id, label, self.narrow_content_tab == tab, self.palette)
                    .px_0()
                    .mr_3()
                    .on_click(move |_, window, cx| {
                        let _ = owner.update(cx, |view, cx| {
                            if view.narrow_content_tab != tab {
                                view.narrow_content_tab = tab;
                                window.focus(&view.narrow_tabs_focus, cx);
                                cx.notify();
                            }
                        });
                    })
            }))
    }

    pub(super) fn rail_scroll(&self, cx: &App) -> (&ScrollHandle, &ScrollAnchor) {
        if self.has_sidebar_column(cx) {
            (&self.sidebar_scroll, &self.sidebar_anchor)
        } else {
            (&self.scroll, &self.episodes_anchor)
        }
    }

    fn player_pane(&self, window: &Window, cx: &Context<Self>) -> Stateful<Div> {
        use ui_kit::ui::player::input::{FullscreenTab, HIDDEN_CONTROLS, focus_revealed_controls};

        div()
            .id("player-controls-pane")
            .key_context("PlayerControls")
            .when(!self.player_window.in_pip(), |pane| pane.track_focus(&self.focus))
            .when(
                self.focus.is_focused(window)
                    && !self.controls_shown(window)
                    && !self.controls_locked(window)
                    && !self.player_window.shows_placeholder(),
                |pane| {
                    let mut context = gpui_kit::KeyContext::default();
                    context.add("PlayerControls");
                    context.add(HIDDEN_CONTROLS);
                    pane.key_context(context).on_action(cx.listener(
                        |view, action: &FullscreenTab, window, cx| {
                            view.show_controls(window, cx);
                            focus_revealed_controls(action.0, window, cx);
                        },
                    ))
                },
            )
    }
}
