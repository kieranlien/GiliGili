mod resize;
mod audio;
mod audio_rail;
pub(crate) use audio::{AudioPanel, AUDIO_HEIGHT};

use gpui_kit::{
    App, Context,
    component::{WindowExt},
    Div, FocusHandle, Stateful, Window,
    base::Button,
    div,
    prelude::*,
    px, rgb, rgba,
};

use crate::{
    Dismiss, MainView,
    navigation::Route,
    ui::{player, theme::player as color},
};

use resize::{INSET, Resize, Size};
use ui_core::playback::Presentation;
use ui_kit::ui::player::{BackgroundAudio, MiniPlayerContent, MiniPlayerToggle};

enum BackgroundSurface {
    External,
    Embedded { focus: FocusHandle, resize: Resize },
}

pub(crate) struct BackgroundPlayback {
    pub(crate) visit_id: u64,
    pub(crate) route: Route,
    surface: BackgroundSurface,
}

impl BackgroundPlayback {
    pub(crate) fn new(
        visit_id: u64,
        route: Route,
        presentation: Presentation,
        window: &mut Window,
        cx: &mut Context<MainView>,
    ) -> Self {
        let surface = match presentation {
            Presentation::External => BackgroundSurface::External,
            Presentation::Embedded => BackgroundSurface::Embedded {
                focus: cx.focus_handle(),
                resize: Resize::new(window, cx),
            },
        };
        Self { visit_id, route, surface }
    }

    pub(crate) fn is_external(&self) -> bool {
        matches!(self.surface, BackgroundSurface::External)
    }

    fn embedded_focus(&self) -> Option<&FocusHandle> {
        match &self.surface {
            BackgroundSurface::Embedded { focus, .. } => Some(focus),
            BackgroundSurface::External => None,
        }
    }
}

impl MainView {
    pub(crate) fn background_audio(&self, cx: &App) -> Option<BackgroundAudio> {
        match self.playback_route()? {
            Route::Live { view, .. } => view.read(cx).background_audio(),
            Route::Detail { view, .. } => view.read(cx).background_audio(),
            _ => None,
        }
    }

    pub(crate) fn embedded_player(&self) -> Option<&BackgroundPlayback> {
        self.background_playback
            .as_ref()
            .filter(|playback| playback.embedded_focus().is_some())
    }

    pub(crate) fn close_embedded_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focus) = self.embedded_player().and_then(BackgroundPlayback::embedded_focus) else {
            return;
        };
        let was_focused = focus.contains_focused(window, cx);
        self.stop_background_playback(Some(window), cx);
        if was_focused {
            self.restore_page_focus(window, cx);
        }
        cx.notify();
    }

    fn restore_background_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((visit_id, route)) = self
            .background_playback
            .as_ref()
            .map(|playback| (playback.visit_id, playback.route.clone()))
        else {
            return;
        };
        self.leave_current(window, cx);
        if let Route::Detail { view, .. } = &route {
            self.archive_detail(visit_id, view, window, cx);
        }
        self.history.push(route);
        self.show_current(window, cx);
    }

    fn toggle_background_player(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(route) = self.playback_route() else {
            return;
        };
        match route {
            Route::Detail { view, .. } => {
                view.update(cx, |view, cx| view.toggle_mini_player(window, cx))
            }
            Route::Live { view, .. } => view.update(cx, |view, cx| view.toggle_mini_player(cx)),
            _ => unreachable!(),
        }
    }

    pub(crate) fn background_audio_key(
        &mut self,
        event: &gpui_kit::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use ui_core::shortcuts::{Shortcut, ShortcutBindings};
        let Some(audio) = self.background_audio(cx) else {
            return;
        };
        let contexts = window.context_stack();
        if !player::input::control_shortcuts_allowed(&contexts) || window.has_active_dialog(cx) {
            return;
        }
        let Some(shortcut) = ShortcutBindings::resolve(&event.keystroke, cx) else {
            return;
        };
        match shortcut {
            Shortcut::AudioOnly if audio.restore => {
                cx.stop_propagation();
                if !event.is_held {
                    self.restore_audio_video(window, cx);
                }
            }
            Shortcut::Stats => {
                cx.stop_propagation();
                if !event.is_held {
                    if self.audio_menu.active() == Some(AudioPanel::Stats) {
                        self.audio_menu.close();
                    } else {
                        self.audio_menu.open(AudioPanel::Stats);
                    }
                    cx.notify();
                }
            }
            Shortcut::RateDown | Shortcut::RateUp | Shortcut::RateNormal => {
                if let Some(Route::Detail { view, .. }) = self.playback_route() {
                    cx.stop_propagation();
                    view.update(cx, |view, cx| view.rate_shortcut(shortcut, cx));
                }
            }
            Shortcut::Repeat => {
                if let Some(Route::Detail { view, .. }) = self.playback_route() {
                    cx.stop_propagation();
                    if !event.is_held {
                        view.update(cx, |view, cx| view.toggle_repeat(cx));
                    }
                }
            }
            Shortcut::PlayPause
            | Shortcut::Mute
            | Shortcut::VolumeUp
            | Shortcut::VolumeDown
            | Shortcut::SeekBackward
            | Shortcut::SeekForward
            | Shortcut::PreviousEpisode
            | Shortcut::NextEpisode
                if !self.history.current().is_playback()
                    || self.audio_focus.contains_focused(window, cx)
                    || matches!(shortcut, Shortcut::PreviousEpisode | Shortcut::NextEpisode) =>
            {
                if matches!(shortcut, Shortcut::SeekBackward | Shortcut::SeekForward)
                    && audio.timeline.is_none()
                {
                    return;
                }
                if !event.keystroke.modifiers.modified()
                    && matches!(event.keystroke.key.as_str(), "up" | "down" | "left" | "right")
                    && (self.grid_focused(window, cx)
                        || !player::input::player_shortcuts_allowed(&contexts))
                {
                    return;
                }
                let handled = match self.playback_route() {
                    Some(Route::Detail { view, .. }) => {
                        view.update(cx, |view, cx| view.handle_playback_key(shortcut, event, window, cx))
                    }
                    Some(Route::Live { view, .. }) => {
                        view.update(cx, |view, cx| view.handle_playback_key(shortcut, event, window, cx))
                    }
                    _ => false,
                };
                if handled {
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }
            _ => {}
        }
    }

    pub(crate) fn background_audio_key_up(
        &mut self,
        event: &gpui_kit::KeyUpEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let handled = match self.playback_route() {
            Some(Route::Detail { view, .. }) => {
                view.update(cx, |view, cx| view.on_key_up(event, window, cx))
            }
            Some(Route::Live { view, .. }) => view.update(cx, |view, _| view.on_key_up(event)),
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }

    fn restore_audio_video(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.restore_background_player(window, cx);
        match self.history.current() {
            Route::Detail { view, .. } => view.update(cx, |view, cx| view.toggle_audio_only(window, cx)),
            Route::Live { view, .. } => {
                view.update(cx, |view, cx| view.set_audio_only(false, window, cx))
            }
            _ => {}
        }
    }

    pub(crate) fn mini_player(
        &self,
        available: [f32; 2],
        window: &mut Window,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let playback = self.embedded_player()?;
        let BackgroundSurface::Embedded { focus, resize } = &playback.surface else {
            return None;
        };
        let size = Size::new(available, self.settings.scale());
        let width = resize.width(size, self.settings.media.mini_player_width);
        let height = width / player::ASPECT_RATIO;
        let MiniPlayerContent { stage, notice, playback } = match &playback.route {
            Route::Detail { view, .. } => view.read(cx).mini_player([width, height], window, cx),
            Route::Live { view, .. } => view.read(cx).mini_player([width, height], window, cx),
            _ => unreachable!(),
        };
        let label = match playback {
            Some(MiniPlayerToggle::Pause) => "暂停",
            Some(MiniPlayerToggle::Resume) | None => "继续播放",
        };
        let accent = rgb(self.palette(window).accent);
        let button = |id, icon, label| {
            player::icon_button(id, icon, label, cx)
                .bg(rgb(color::STRIP).opacity(0.60))
                .text_color(rgb(color::INK).opacity(0.90))
        };
        Some(
            div()
                .id("embedded-player")
                .absolute()
                .right(px(INSET))
                .bottom(px(INSET))
                .w(px(width))
                .h(px(height))
                .flex()
                .flex_col()
                .rounded_md()
                .overflow_hidden()
                .border_1()
                .border_color(rgb(color::BORDER))
                .bg(rgb(color::CANVAS))
                .text_color(rgb(color::INK))
                .shadow_md()
                .occlude()
                .on_scroll(|_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .track_focus(focus)
                .on_action(cx.listener(|view, _: &Dismiss, window, cx| {
                    view.close_embedded_player(window, cx);
                }))
                .children(resize.events(size, cx))
                .child(
                    div()
                        .relative()
                        .size_full()
                        .overflow_hidden()
                        .child(stage)
                        .children(notice.map(|text| {
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .bg(rgba(color::OVERLAY))
                                .text_sm()
                                .child(text)
                        }))
                        .child(
                            Button::new("mini-player-picture")
                                .absolute()
                                .inset_0()
                                .accessibility_label(label)
                                .disabled(playback.is_none())
                                .when(playback.is_some(), |picture| picture.cursor_pointer())
                                .focus_visible(move |picture| picture.border_1().border_color(accent))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.toggle_background_player(window, cx);
                                })),
                        )
                        .child(
                            div()
                                .absolute()
                                .top_2()
                                .right_2()
                                .flex()
                                .gap_1()
                                .child(div().occlude().child(
                                    button("mini-player-restore", "expand", "返回播放页").on_click(
                                        cx.listener(|view, _, window, cx| {
                                            view.restore_background_player(window, cx);
                                        }),
                                    ),
                                ))
                                .child(div().occlude().child(
                                    button("mini-player-close", "xmark", "关闭小窗并停止播放").on_click(
                                        cx.listener(|view, _, window, cx| {
                                            view.close_embedded_player(window, cx);
                                        }),
                                    ),
                                )),
                        )
                        .child(resize.grip(size, width, accent, cx)),
                ),
        )
    }
}
