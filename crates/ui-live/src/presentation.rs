use std::{ops::RangeInclusive, time::Duration};

use gpui_kit::{
    Context, Div, ElementId, FocusHandle, HoverListenerMode, Stateful, Task, Window,
    base::motion::{Transition, transition},
    component::{Selectable, button::Button},
    div,
    prelude::*,
    px, rgb,
};

use ui_core::playback::PlaybackSurface;

use ui_core::preferences::media::PlayerSidebarWidth;
use ui_core::shortcuts::Shortcut;
use ui_kit::ui::{
    Palette,
    player::{
        self,
        overlay::{ExpandedSidebar, Visibility, bottom_scrim},
    },
    split::{HandleEdge, horizontal_split_handle, resize_rail_available},
    theme::PlayerTheme,
};

use super::{LiveView, Phase, State};

pub(super) const CONTROLS_HEIGHT: f32 = player::vod::CONTROL_SIZE + 12.;
const CONTROLS_SCRIM_HEIGHT: f32 = 80.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomStatus {
    Live,
    Offline,
    Connecting,
    Failed,
}

impl RoomStatus {
    fn for_playback(state: &State) -> Self {
        match state {
            State::Active(_) => Self::Live,
            State::Offline => Self::Offline,
            State::Failed(_) => Self::Failed,
            State::Dismissed(status) => *status,
            State::Idle | State::Loading { .. } => Self::Connecting,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Live => "直播中",
            Self::Offline => "未开播",
            Self::Connecting => "连接中",
            Self::Failed => "连接失败",
        }
    }

    fn ink(self, palette: Palette) -> u32 {
        match self {
            Self::Live | Self::Failed => palette.danger.ink,
            Self::Connecting => palette.warning.ink,
            Self::Offline => palette.muted,
        }
    }

    pub fn badge_width(scale: f32) -> f32 {
        64. * scale
    }

    pub fn badge(self, palette: Palette, scale: f32) -> Div {
        div()
            .flex()
            .flex_none()
            .w(px(Self::badge_width(scale)))
            .h(px(21. * scale))
            .items_center()
            .justify_center()
            .gap(px(4. * scale))
            .rounded(px(4. * scale))
            .bg(rgb(match self {
                Self::Live | Self::Failed => palette.danger.tint,
                Self::Connecting => palette.warning.tint,
                Self::Offline => palette.hover,
            })
            .opacity(palette.interface_alpha()))
            .text_size(px(11. * scale))
            .text_color(rgb(self.ink(palette)))
            .child(self.dot(palette, scale))
            .child(self.label())
    }

    fn dot(self, palette: Palette, scale: f32) -> Div {
        div()
            .flex_none()
            .size(px(6. * scale))
            .rounded_full()
            .bg(rgb(self.ink(palette)))
    }
}

#[derive(Default)]
pub(super) struct ControlsOverlay {
    visibility: Visibility,
    pub(super) brightness: player::frame::Brightness,
    pub(super) touch_pan: player::input::TouchPan,
    wake: Option<Task<()>>,
    pub(super) cursor: player::overlay::PlayerCursor,
    pub(super) strip_hovered: bool,
    header_hovered: bool,
}

impl ControlsOverlay {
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

pub(super) struct ExpandedChat {
    open: bool,
    preferred_width: Option<f32>,
    origin: Option<FocusHandle>,
    toggle: FocusHandle,
}

impl ExpandedChat {
    pub(super) fn new(cx: &Context<LiveView>) -> Self {
        Self {
            open: false,
            preferred_width: None,
            origin: None,
            toggle: cx.focus_handle().tab_stop(true),
        }
    }

    pub(super) fn clear(&mut self) {
        self.open = false;
        self.origin = None;
    }

    fn width_range(viewport: f32) -> RangeInclusive<f32> {
        let max = (viewport * 0.5).min(f32::from(PlayerSidebarWidth::MAX));
        let min = 220_f32.min(max);
        min..=max
    }
}

impl LiveView {
    pub fn playback_title(&self) -> (String, Option<RoomStatus>) {
        (self.title(), Some(self.room_status()))
    }

    pub(super) fn room_status(&self) -> RoomStatus {
        RoomStatus::for_playback(&self.state)
    }

    pub(super) fn theater_available(&self, window: &Window) -> bool {
        (self.surface == PlaybackSurface::Page || self.waiting_for_activation())
            && !self.is_player_fullscreen(window)
            && !window.is_fullscreen_transitioning()
            && !self.player_window.in_pip()
            && !self.audio_only
    }

    pub(super) fn theater_shortcut_available(&self, window: &Window) -> bool {
        self.theater_available(window) && !self.controls_locked
    }

    pub fn is_theater(&self, window: &Window) -> bool {
        self.theater && self.theater_available(window)
    }

    pub(super) fn toggle_theater(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.theater_available(window) {
            return;
        }
        self.close_control_panel();
        self.details_open = false;
        self.theater = !self.theater;
        player::overlay::restore_after_shortcut(window, cx);
        self.controls_locked = false;
        self.expanded_chat.clear();
        self.overlay.suspend(cx);
        self.scroll.set_offset(Default::default());
        if !window.last_input_was_keyboard() || self.chat_region().contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        self.sync_menu_controls(window, cx);
        self.show_controls(window, cx);
        cx.notify();
    }

    pub fn player_pinned(&self) -> bool {
        self.player_window.is_pinned()
    }

    pub fn toggle_player_pin(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.player_window.toggle_parent_pin(window, cx);
        #[cfg(target_os = "macos")]
        if let Some(active) = self.active() {
            active
                .media_track
                .update_menu_controls(|controls| controls.pinned = self.player_pinned());
        }
        cx.notify();
    }

    pub(super) fn expanded(&self, window: &Window) -> bool {
        self.is_theater(window) || self.is_player_fullscreen(window)
    }

    pub(super) fn expanded_chat_open(&self) -> bool {
        self.expanded_chat.open
    }

    pub fn expanded_chat_state(&self, window: &Window) -> Option<bool> {
        self.expanded_chat_available(window)
            .then_some(self.expanded_chat_open())
    }

    pub(super) fn expanded_chat_available(&self, window: &Window) -> bool {
        self.expanded(window) && !self.controls_locked && !window.is_fullscreen_transitioning()
    }

    pub fn toggle_expanded_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.expanded_chat_available(window) && !self.close_expanded_chat(window, cx) {
            self.open_expanded_chat(window, cx);
        }
    }

    pub(super) fn open_expanded_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.expanded_chat_available(window) {
            return;
        }
        self.close_control_panel();
        if !self.expanded_chat.open {
            self.expanded_chat.origin = window.focused(cx);
            self.expanded_chat.open = true;
        }
        window.focus(self.chat_region(), cx);
        self.show_controls(window, cx);
        cx.notify();
    }

    pub(super) fn close_expanded_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.expanded_chat.open {
            return false;
        }
        let origin = self
            .expanded_chat
            .origin
            .take()
            .filter(|focus| focus.is_rendered(window));
        self.expanded_chat.clear();
        window.focus(origin.as_ref().unwrap_or(&self.expanded_chat.toggle), cx);
        self.show_controls(window, cx);
        cx.notify();
        true
    }

    pub(super) fn expanded_chat_button(&self, cx: &Context<Self>) -> Button {
        let open = self.expanded_chat_open();
        let label = if open {
            "收起直播聊天"
        } else {
            "显示直播聊天"
        };
        self.live_icon("live-chat-toggle", "panel-right", label, Some(Shortcut::PlayerSidebar), cx)
            .selected(open)
            .aria_expanded(open)
            .track_focus(&self.expanded_chat.toggle)
            .on_click(cx.listener(|view, _, window, cx| view.toggle_expanded_chat(window, cx)))
    }

    pub(super) fn expanded_chat_layout(
        &self,
        width: f32,
        theater: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<ExpandedSidebar> {
        let available = self.expanded_chat_available(window);
        let open = available && self.expanded_chat_open();
        let reveal = transition(
            (ElementId::View(cx.entity_id()), "live-chat-slide"),
            if open { 1. } else { 0. },
            Transition::new(if available {
                ui_kit::ui::motion::SIDEBAR
            } else {
                Duration::ZERO
            }),
            window,
            cx,
        );
        (open || reveal > 0.).then(|| {
            let default = cx
                .global::<ui_core::services::CurrentSettings>()
                .0
                .media
                .player_sidebar_width;
            let preferred = self
                .expanded_chat
                .preferred_width
                .unwrap_or(f32::from(u16::from(default)));
            let (min, max) = ExpandedChat::width_range(width).into_inner();
            ExpandedSidebar::new(width, preferred.clamp(min, max), reveal, theater)
        })
    }

    pub(super) fn expanded_chat_drawer(
        &self,
        layout: ExpandedSidebar,
        viewport: f32,
        fullscreen: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let palette = self.palette;
        let (min, max) = ExpandedChat::width_range(viewport).into_inner();
        let resize = self.expanded_chat_open() && max > min && resize_rail_available(window, cx);
        PlayerTheme::sidebar_scope(
            div()
                .id("live-chat-drawer")
                .absolute()
                .right(layout.right())
                .top(px(if fullscreen {
                    player::FULLSCREEN_HEADER_HEIGHT
                } else {
                    0.
                }))
                .bottom(px(if layout.pushes_stage() {
                    0.
                } else {
                    CONTROLS_HEIGHT
                }))
                .w(px(layout.width))
                .flex()
                .flex_col()
                .min_h_0()
                .p_2()
                .border_l_1()
                .border_color(rgb(palette.border))
                .bg(rgb(palette.background))
                .text_color(rgb(palette.ink))
                .overflow_hidden()
                .occlude()
                .on_scroll(ui_kit::ui::stop_vertical_scroll_propagation)
                .child(self.keyboard_chat_region())
                .children(resize.then(|| {
                    horizontal_split_handle(
                        "live-chat-drawer-width",
                        px(layout.width),
                        HandleEdge::Leading,
                        palette,
                        window,
                        cx,
                        move |view, width, _, cx| {
                            let width = width.map(|width| f32::from(width).clamp(min, max));
                            if view.expanded_chat.preferred_width != width {
                                view.expanded_chat.preferred_width = width;
                                cx.notify();
                            }
                        },
                    )
                })),
            cx,
        )
    }

    pub(super) fn controls_shown(&self, window: &Window) -> bool {
        (self.overlay.visibility.shown() || !self.shortcut_hints.is_empty())
            && !self.controls_locked
            && !window.is_fullscreen_transitioning()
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

    pub(super) fn refresh_controls(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.sync_control_visibility(false, window, cx) {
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
            || self.controls_locked
        {
            self.overlay.suspend(cx);
            return false;
        }
        let playback = self.active().map(|active| (&active.status.phase, active.paused));
        let held = stream_holds_controls(self.audio_only, playback)
            || !window.last_input_was_touch()
                && window.is_window_active()
                && (self.overlay.strip_hovered || self.overlay.header_hovered)
            || self.control_menu.active().is_some()
            || self.editing_player_chat(window, cx)
            || self.controls_focus.contains_focused(window, cx)
            || window.last_input_was_keyboard()
                && self.focus.contains_focused(window, cx)
                && !self.focus.is_focused(window);
        let now = cx.background_executor().now();
        let previous = self.overlay.visibility;
        self.overlay.visibility = previous.update(held, reveal, now);
        let hide_cursor = self.expanded(window)
            && !self.expanded_chat_open()
            && !self.details_open
            && self.shortcut_hints.is_empty();
        self.overlay
            .cursor
            .sync(previous, self.overlay.visibility, hide_cursor, window, cx);
        if let Visibility::Grace(deadline) = self.overlay.visibility {
            if self.overlay.wake.is_none() {
                self.overlay.wake = Some(cx.spawn_in(window, async move |view, cx| {
                    cx.background_executor()
                        .timer(deadline.saturating_duration_since(now))
                        .await;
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

    pub(super) fn control_overlay(
        &self,
        available: [f32; 2],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let fullscreen = self.is_player_fullscreen(window);
        let scope = div()
            .id("live-controls-scope")
            .track_focus(&self.controls_focus)
            .absolute()
            .inset_0();
        let footer = div().absolute().bottom_0().left_0().right_0();
        if window.is_fullscreen_transitioning() {
            return scope;
        }
        if self.controls_locked {
            return scope.child(footer.child(
                div().flex().justify_end().p_2().child(
                    player::vod::text_button("live-unlock-controls", "解锁控件", cx).on_click(
                        cx.listener(|view, _, window, cx| view.toggle_control_lock(window, cx)),
                    ),
                ),
            ));
        }
        let immediate =
            window.last_input_was_keyboard() && self.controls_focus.contains_focused(window, cx);
        let presence = player::presence(
            (ElementId::View(cx.entity_id()), "live-controls"),
            self.controls_shown(window),
            immediate,
            window,
            cx,
        );
        if !presence.should_render() {
            return scope;
        }
        let controls = div()
            .id("live-overlay-controls")
            .block_mouse_except_scroll()
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|view, hovered, window, cx| {
                view.overlay.strip_hovered = *hovered;
                view.refresh_controls(window, cx);
            }))
            .child(self.controls(available, window, self.palette.player(), cx));
        scope
            .child(
                footer
                    .opacity(presence.progress)
                    .child(bottom_scrim(CONTROLS_SCRIM_HEIGHT))
                    .child(controls),
            )
            .children(fullscreen.then(|| {
                let back = self
                    .live_icon("live-fullscreen-back", "arrow-left", "退出全屏", None, cx)
                    .tooltip(player::EXIT_FULLSCREEN_TOOLTIP)
                    .on_click(cx.listener(|view, _, window, cx| view.toggle_fullscreen(window, cx)));
                player::FullscreenHeader {
                    title: self.title(),
                    owner: self.anchor_name(),
                    marker: Some(self.room_status().dot(self.palette.player(), 1.)),
                    back,
                    opacity: presence.progress,
                    inset: 16.,
                    right_inset: 0.,
                }
                .render(window, cx)
                .id("live-fullscreen-header")
                .block_mouse_except_scroll()
                .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
                .on_hover(cx.listener(|view, hovered, window, cx| {
                    view.overlay.header_hovered = *hovered;
                    view.refresh_controls(window, cx);
                }))
            }))
    }
}

fn stream_holds_controls(audio_only: bool, playback: Option<(&Phase, bool)>) -> bool {
    audio_only || !matches!(playback, Some((Phase::Playing, false)))
}

impl LiveView {
    pub(super) fn live_icon(
        &self,
        id: &'static str,
        icon: &'static str,
        label: &'static str,
        shortcut: Option<Shortcut>,
        cx: &gpui_kit::App,
    ) -> Button {
        let key = shortcut.and_then(|action| {
            cx.global::<ui_core::services::CurrentSettings>()
                .0
                .shortcuts
                .label(action, cx.platform_info().os)
        });
        player::vod::hinted_icon_control(
            id,
            icon,
            label,
            shortcut.and_then(|action| self.shortcut_hints.get(action)),
            cx,
        )
        .tooltip(key.map_or_else(|| label.to_owned(), |key| format!("{label}  [{key}]")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::RequestError;

    #[test]
    fn hiding_the_offline_or_error_notice_keeps_the_room_status() {
        assert_eq!(RoomStatus::for_playback(&State::Idle), RoomStatus::Connecting);
        for state in [State::Offline, State::Failed(RequestError::Unavailable("断开".into()))] {
            let status = RoomStatus::for_playback(&state);
            assert_eq!(RoomStatus::for_playback(&State::Dismissed(status)), status);
            assert!(matches!(status, RoomStatus::Offline | RoomStatus::Failed));
        }
    }

    #[test]
    fn only_unpaused_video_playback_can_hide_controls() {
        assert!(stream_holds_controls(false, None));
        for phase in [Phase::Loading, Phase::Buffering, Phase::Paused] {
            assert!(stream_holds_controls(false, Some((&phase, false))));
        }
        assert!(stream_holds_controls(false, Some((&Phase::Playing, true))));
        assert!(stream_holds_controls(true, Some((&Phase::Playing, false))));
        assert!(!stream_holds_controls(false, Some((&Phase::Playing, false))));
    }

    #[test]
    fn narrow_theater_drawer_remains_resizable_without_pushing_video() {
        let viewport = 560.;
        let (min, max) = ExpandedChat::width_range(viewport).into_inner();
        let default = f32::from(u16::from(PlayerSidebarWidth::default()));
        let open = ExpandedSidebar::new(viewport, default.clamp(min, max), 1., true);
        let dragged = ExpandedSidebar::new(viewport, 240_f32.clamp(min, max), 1., true);
        assert_eq!(open.width, 280.);
        assert_eq!(dragged.width, 240.);
        assert!(!open.pushes_stage());
        assert!(!dragged.pushes_stage());
    }
}
