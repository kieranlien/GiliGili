use std::time::Duration;

use gpui_kit::{
    Context, Div, ElementId, HoverListenerMode, Pixels, Size, Task, Window,
    base::motion::{Transition, transition},
    deferred, div,
    prelude::*,
    px, rgb, rgba, white,
};
use media_core::playback::{Phase, ProgressStyle};

use ui_core::preferences::media::PlayerSidebarWidth;
use ui_kit::ui::player::{
    self,
    overlay::{ExpandedSidebar, Visibility, bottom_scrim},
};

use super::{DetailView, Playback, PlaybackSurface, Progress, video::ActionSite};

const SCRIM_HEIGHT: f32 = 96.;
const DOCK_MAX_WIDTH: f32 = 960.;
const DOCK_RADIUS: Pixels = px(6.);
pub(super) const FULLSCREEN_SURFACE: u32 = 0x16181deb;
pub(super) const DOCK_SIDE_INSET: f32 = 24.;
pub(super) const DOCK_BOTTOM: f32 = 8.;
pub(super) const DOCK_HEIGHT: f32 = player::VOD_STRIP;
pub(super) const DOCK_FOOTPRINT: f32 = DOCK_BOTTOM + DOCK_HEIGHT;

#[derive(Clone, Copy)]
pub(super) enum PlayerLayout {
    Inline([f32; 2]),
    Expanded(ExpandedLayout),
}

impl PlayerLayout {
    pub(super) fn stage(self) -> [f32; 2] {
        match self {
            Self::Inline(stage) => stage,
            Self::Expanded(layout) => layout.stage,
        }
    }

    pub(super) fn fullscreen(self) -> Option<ExpandedLayout> {
        match self {
            Self::Expanded(layout) if layout.mode == ExpandedPlayerMode::Fullscreen => Some(layout),
            _ => None,
        }
    }

    pub(super) fn overlay_inset(self) -> f32 {
        match self {
            Self::Expanded(layout) => layout.overlay_inset(),
            Self::Inline(_) => 0.,
        }
    }

    fn sidebar_overlays_stage(self) -> bool {
        match self {
            Self::Expanded(layout) => layout.sidebar.is_some_and(|sidebar| !sidebar.pushes_stage()),
            Self::Inline(_) => false,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ExpandedPlayerMode {
    Fullscreen,
    Theater,
}

#[derive(Clone, Copy)]
pub(super) struct ExpandedLayout {
    mode: ExpandedPlayerMode,
    pub(super) stage: [f32; 2],
    pub(super) sidebar: Option<SidebarLayout>,
}

#[derive(Clone, Copy)]
pub(super) struct SidebarLayout {
    pub(super) width: f32,
    geometry: ExpandedSidebar,
    bottom_inset: f32,
}

impl SidebarLayout {
    pub(super) fn pushes_stage(self) -> bool {
        self.geometry.pushes_stage()
    }

    pub(super) fn right(self) -> Pixels {
        self.geometry.right()
    }

    pub(super) fn bottom_inset(self) -> f32 {
        self.bottom_inset
    }
}

impl ExpandedLayout {
    fn new(
        mode: ExpandedPlayerMode,
        viewport: Size<Pixels>,
        sidebar: Option<(PlayerSidebarWidth, f32)>,
    ) -> Self {
        let width = f32::from(viewport.width).max(1.);
        let theater = mode == ExpandedPlayerMode::Theater;
        let sidebar = sidebar.map(|(preferred, reveal)| {
            let geometry = ExpandedSidebar::new(width, preferred.fits(width), reveal, theater);
            SidebarLayout {
                width: geometry.width,
                geometry,
                bottom_inset: if theater && !geometry.pushes_stage() {
                    player::VOD_STRIP
                } else {
                    0.
                },
            }
        });
        let reserved = sidebar
            .filter(|sidebar| sidebar.pushes_stage())
            .map_or(0., |sidebar| sidebar.geometry.visible_width);
        Self {
            mode,
            stage: [width - reserved, f32::from(viewport.height).max(1.)],
            sidebar,
        }
    }

    pub(super) fn overlay_inset(self) -> f32 {
        self.sidebar
            .filter(|sidebar| !sidebar.pushes_stage())
            .map_or(0., |sidebar| sidebar.geometry.visible_width)
    }

    pub(super) fn dock_width(self) -> f32 {
        let width = self.stage[0];
        (width * 0.72)
            .min(width - 2. * DOCK_SIDE_INSET)
            .clamp(1., DOCK_MAX_WIDTH)
    }
}

#[derive(Default)]
pub(super) struct VodOverlay {
    visibility: Visibility,
    pub(super) brightness: player::frame::Brightness,
    pub(super) touch_pan: player::input::TouchPan,
    wake: Option<Task<()>>,
    pub(super) cursor: player::overlay::PlayerCursor,
    strip_hovered: bool,
}

impl VodOverlay {
    pub(super) fn reset(&mut self, cx: &gpui_kit::App) {
        self.cursor.restore(cx);
        *self = Self::default();
    }

    pub(super) fn suspend(&mut self, cx: &gpui_kit::App) {
        self.cursor.restore(cx);
        self.wake.take();
        self.touch_pan = Default::default();
        self.visibility = Visibility::Held;
    }
}

impl DetailView {
    pub(super) fn expanded_player_mode(&self, window: &Window) -> Option<ExpandedPlayerMode> {
        if self.is_player_fullscreen(window) {
            Some(ExpandedPlayerMode::Fullscreen)
        } else {
            self.is_theater(window).then_some(ExpandedPlayerMode::Theater)
        }
    }

    pub(super) fn player_sidebar_viewport_width(&self, window: &Window) -> f32 {
        if self.is_player_fullscreen(window) {
            f32::from(gpui_kit::component::window_content_size(window).width)
        } else {
            self.content_width
        }
    }

    pub(super) fn expanded_layout(
        &self,
        mode: ExpandedPlayerMode,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> ExpandedLayout {
        let suspended = window.is_fullscreen_transitioning() || self.controls_locked(window);
        let open = !suspended && self.player_sidebar_open();
        let reveal = transition(
            (ElementId::View(cx.entity_id()), "player-sidebar-slide"),
            if open { 1. } else { 0. },
            Transition::new(if suspended {
                Duration::ZERO
            } else {
                ui_kit::ui::motion::SIDEBAR
            }),
            window,
            cx,
        );
        let viewport = match mode {
            ExpandedPlayerMode::Fullscreen => gpui_kit::component::window_content_size(window),
            ExpandedPlayerMode::Theater => {
                gpui_kit::size(px(self.player_sidebar_viewport_width(window)), px(self.content_height))
            }
        };
        ExpandedLayout::new(
            mode,
            viewport,
            (open || reveal > 0.).then(|| (self.player_sidebar_width(cx), reveal)),
        )
    }

    pub(super) fn controls_shown(&self, window: &Window) -> bool {
        (self.overlay.visibility.shown() || !self.shortcut_hints.is_empty())
            && !self.controls_locked(window)
            && !window.is_fullscreen_transitioning()
    }

    pub(super) fn refresh_controls(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.sync_control_visibility(false, window, cx) {
            cx.notify();
        }
    }

    pub(super) fn tap_controls(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.overlay.visibility.shown() {
            self.overlay.visibility = Visibility::Hidden;
            self.overlay.wake.take();
            cx.notify();
        } else {
            self.show_controls(window, cx);
        }
    }

    pub(super) fn show_controls(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.sync_control_visibility(true, window, cx) {
            cx.notify();
        }
    }

    pub(super) fn sync_control_visibility(
        &mut self,
        reveal: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.surface != PlaybackSurface::Page
            || self.player_window.shows_placeholder()
            || !window.visibility().is_visible()
            || window.is_fullscreen_transitioning()
            || self.controls_locked(window)
        {
            self.overlay.suspend(cx);
            return false;
        }
        let playing = matches!(
            &self.playback,
            Playback::Active { status, progress: Progress::Following | Progress::Seeking { .. }, .. }
                if status.phase == Phase::Playing
        );
        let fullscreen = self.is_player_fullscreen(window);
        let hovered =
            !window.last_input_was_touch() && window.is_window_active() && self.overlay.strip_hovered;
        let held = !playing
            || self.media.audio_only
            || hovered
            || self.controls_focus.contains_focused(window, cx)
            || self.player_sidebar_open()
            || fullscreen && !self.focus.is_focused(window) && self.focus.contains_focused(window, cx)
            || self.control_menu.active().is_some()
            || self.tools.panel_open()
            || self.subtitles.dragging();
        let now = cx.background_executor().now();
        let previous = self.overlay.visibility;
        self.overlay.visibility = previous.update(held, reveal, now);
        let hide_cursor = (fullscreen || self.is_theater(window)) && self.shortcut_hints.is_empty();
        self.overlay
            .cursor
            .sync(previous, self.overlay.visibility, hide_cursor, window, cx);
        if let Visibility::Grace(deadline) = self.overlay.visibility {
            if self.overlay.wake.is_none() {
                let remaining = deadline.saturating_duration_since(now);
                self.overlay.wake = Some(cx.spawn_in(window, async move |view, cx| {
                    cx.background_executor().timer(remaining).await;
                    let _ = view.update_in(cx, |view, window, cx| {
                        view.overlay.wake.take();
                        view.refresh_controls(window, cx);
                    });
                }));
            }
        } else {
            self.overlay.wake.take();
        }
        previous.shown() != self.overlay.visibility.shown()
    }

    pub(super) fn vod_overlay(
        &self,
        layout: PlayerLayout,
        foreground_clear: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let transitioning = window.is_fullscreen_transitioning();
        let locked = self.controls_locked(window);
        let active = match &self.playback {
            Playback::Active { status, .. } => Some(status),
            _ => None,
        };
        let immediate = locked
            || transitioning
            || (window.last_input_was_keyboard() && self.controls_focus.contains_focused(window, cx));
        let presence = player::presence(
            ElementId::View(cx.entity_id()),
            self.controls_shown(window),
            immediate,
            window,
            cx,
        );
        let footer = div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .children(active.and_then(|status| self.subtitle_overlay(status, window, cx)));
        if transitioning {
            return footer;
        }
        if presence.should_render() {
            let controls = div()
                .id(("vod-controls", usize::from(layout.fullscreen().is_some())))
                .track_focus(&self.controls_focus)
                .block_mouse_except_scroll()
                .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
                .on_hover(cx.listener(|view, hovered, window, cx| {
                    view.overlay.strip_hovered = *hovered;
                    view.refresh_controls(window, cx);
                }))
                .child(self.control_strip());
            if let Some(layout) = layout.fullscreen() {
                let width = self.controls.read(cx).width;
                let dock = controls
                    .relative()
                    .w(px(width))
                    .h(px(DOCK_HEIGHT))
                    .rounded(DOCK_RADIUS)
                    .bg(rgba(FULLSCREEN_SURFACE))
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .rounded(DOCK_RADIUS)
                            .border_1()
                            .border_color(white().opacity(0.16)),
                    )
                    .children(self.fullscreen_action_panel(window, cx));
                let dock = div()
                    .absolute()
                    .bottom(px(DOCK_BOTTOM))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .opacity(presence.progress)
                    .child(dock);
                let dock = if foreground_clear && layout.sidebar.is_some() {
                    deferred(dock).into_any_element()
                } else {
                    dock.into_any_element()
                };
                let footer = footer.pb(px(DOCK_FOOTPRINT)).child(dock);
                return div().absolute().inset_0().child(footer).child(self.fullscreen_header(
                    layout,
                    presence.progress,
                    window,
                    cx,
                ));
            }
            let strip = div()
                .relative()
                .opacity(presence.progress)
                .child(bottom_scrim(SCRIM_HEIGHT))
                .child(controls);
            return if foreground_clear && layout.sidebar_overlays_stage() {
                footer.child(deferred(strip))
            } else {
                footer.child(strip)
            };
        }
        footer
            .when(locked, |footer| {
                footer.child(div().flex().justify_end().p_2().child(
                    player::text_button("unlock-controls", "解锁控件", cx).on_click(
                        cx.listener(|view, _, window, cx| view.toggle_control_lock(window, cx)),
                    ),
                ))
            })
            .children(
                (self.options.progress_style != ProgressStyle::Hidden
                    && active.is_some_and(|status| status.duration > 0.))
                .then(|| self.progress_meter.clone()),
            )
    }

    fn fullscreen_action_panel(&self, window: &Window, cx: &Context<Self>) -> Option<impl IntoElement> {
        let feedback = self.video_feedback();
        let relation = self
            .options
            .show_interactions
            .then(|| self.reaction_load_feedback(cx))
            .flatten();
        let panel = self.video_panel(ActionSite::Fullscreen, cx);
        (feedback.is_some() || relation.is_some() || panel.is_some()).then(|| {
            div()
                .id("fullscreen-options")
                .absolute()
                .bottom_full()
                .left_0()
                .mb_2()
                .w_full()
                .max_w(px(520.))
                .max_h(gpui_kit::component::window_content_size(window).height * 0.55)
                .overflow_y_scroll()
                .block_mouse_except_scroll()
                .children((feedback.is_some() || relation.is_some()).then(|| {
                    div()
                        .rounded_md()
                        .bg(rgb(self.palette.player().surface))
                        .p_2()
                        .children(feedback)
                        .children(relation)
                }))
                .children(panel)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    fn fullscreen(viewport: Size<Pixels>, sidebar: Option<(PlayerSidebarWidth, f32)>) -> ExpandedLayout {
        ExpandedLayout::new(ExpandedPlayerMode::Fullscreen, viewport, sidebar)
    }

    #[test]
    fn theater_reserves_side_space_only_in_wide_viewports() {
        let wide = gpui_kit::size(px(1440.), px(800.));
        let narrow = gpui_kit::size(px(1000.), px(800.));
        let closed = ExpandedLayout::new(ExpandedPlayerMode::Theater, wide, None);
        assert_eq!(closed.stage, [1440., 800.]);
        let opening = ExpandedLayout::new(ExpandedPlayerMode::Theater, wide, Some((420.into(), 0.5)));
        assert_eq!(opening.stage, [1230., 800.]);
        assert_eq!(opening.sidebar.unwrap().right(), px(-210.));
        let wide_open = ExpandedLayout::new(ExpandedPlayerMode::Theater, wide, Some((420.into(), 1.)));
        assert_eq!(wide_open.stage, [1020., 800.]);
        assert_eq!(wide_open.overlay_inset(), 0.);
        let narrow_open =
            ExpandedLayout::new(ExpandedPlayerMode::Theater, narrow, Some((420.into(), 1.)));
        assert_eq!(narrow_open.stage, [1000., 800.]);
        assert_eq!(narrow_open.overlay_inset(), 420.);
        assert_eq!(narrow_open.sidebar.unwrap().bottom_inset(), player::VOD_STRIP);
    }

    #[test]
    fn theater_placement_does_not_switch_while_dragging_the_sidebar() {
        for width in [320, 520] {
            let wide = ExpandedLayout::new(
                ExpandedPlayerMode::Theater,
                gpui_kit::size(px(1240.), px(800.)),
                Some((width.into(), 1.)),
            );
            let narrow = ExpandedLayout::new(
                ExpandedPlayerMode::Theater,
                gpui_kit::size(px(1239.), px(800.)),
                Some((width.into(), 1.)),
            );
            assert_eq!(wide.stage[0], 1240. - f32::from(width));
            assert_eq!(narrow.stage[0], 1239.);
        }
    }

    #[test]
    fn fullscreen_sidebar_does_not_change_the_video_stage() {
        let viewport = gpui_kit::size(px(1280.), px(800.));
        let closed = fullscreen(viewport, None);
        assert_eq!(closed.stage, [1280., 800.]);
        for reveal in [0., 0.5, 1.] {
            let open = fullscreen(viewport, Some((520.into(), reveal)));
            assert_eq!(open.stage, closed.stage);
            assert_eq!(open.dock_width(), closed.dock_width());
        }
    }

    #[test]
    fn fullscreen_clock_tracks_the_sidebar_without_resizing_the_dock() {
        let viewport = gpui_kit::size(px(1280.), px(800.));
        let closed = fullscreen(viewport, None);
        let sliding = fullscreen(viewport, Some((420.into(), 0.5)));
        assert_eq!(sliding.sidebar.unwrap().right(), px(-210.));
        assert_eq!(sliding.overlay_inset(), 210.);
        assert_eq!(sliding.dock_width(), closed.dock_width());
        let open = fullscreen(viewport, Some((420.into(), 1.)));
        assert_eq!(open.sidebar.unwrap().right(), px(0.));
        assert_eq!(open.overlay_inset(), 420.);
        assert_eq!(open.dock_width(), closed.dock_width());

        let wide = gpui_kit::size(px(2560.), px(1440.));
        let closed = fullscreen(wide, None);
        let open = fullscreen(wide, Some((520.into(), 1.)));
        assert_eq!(closed.dock_width(), 960.);
        assert_eq!(open.dock_width(), closed.dock_width());
    }

    #[test]
    fn narrow_fullscreen_keeps_room_for_the_stage_and_dock_margins() {
        let open = fullscreen(gpui_kit::size(px(640.), px(500.)), Some((520.into(), 1.)));
        assert_eq!(open.overlay_inset(), 320.);
        assert!(open.stage[0] - open.dock_width() >= 2. * DOCK_SIDE_INSET);
    }

    #[test]
    fn controls_hide_only_after_the_latest_grace_period() {
        let now = Instant::now();
        let delay = Duration::from_secs(2);
        let grace = Visibility::Held.update(false, false, now);
        let moved = grace.update(false, true, now + Duration::from_secs(1));
        assert!(moved.update(false, false, now + delay).shown());
        assert!(!moved.update(false, false, now + delay + Duration::from_secs(1)).shown());
    }

    #[test]
    fn releasing_a_hold_starts_a_fresh_grace_period() {
        let now = Instant::now();
        let delay = Duration::from_secs(2);
        let held = Visibility::Hidden.update(true, false, now);
        let release = now + delay;
        let grace = held.update(false, false, release);
        assert!(grace.update(false, false, release + Duration::from_secs(1)).shown());
        assert!(!grace.update(false, false, release + delay).shown());
    }
}
