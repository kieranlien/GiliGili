use gpui_kit::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Pixels, ScrollHandle, SharedString,
    WeakEntity, Window,
    base::{ElementExt, actions::Cancel},
    component::{
        Disableable, Icon, Selectable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
        popover::Popover,
    },
    div, linear_color_stop, linear_gradient, point,
    prelude::*,
    px, relative, rgb, white,
};
use media_core::playback::{Phase, Status};

use ui_core::services::CurrentSettings;
use ui_core::shortcuts::Shortcut;
use ui_kit::ui::{
    player::{
        self,
        input::focus_after_pointer,
        menu::{self, HoverScope, HoverTarget, MenuActivation, MenuEvent, MenuPanel},
        vod,
        volume::{MENU_WIDTH, VolumeMenu},
    },
    theme::player as player_color,
};

use super::{
    DetailView, Playback,
    progress::{ProgressViews, STRIP_INSET},
    video::ActionSite,
};

mod speed;
mod tools;

pub(super) use speed::SpeedWheel;

const CONTENT_INSET: Pixels = px(STRIP_INSET);
const CONTROL_ROW_INSET: Pixels = px(4.);
const DOCK_ROW_INSET: Pixels = px(8.);
const DANMAKU_POPOVER_WIDTH: Pixels = px(316.);
const DANMAKU_POPOVER_INSET: Pixels = px(12.);
const DANMAKU_POPOVER_GAP: Pixels = px(4.);
const DANMAKU_POPOVER_PADDING: Pixels = px(10.);
const INFO_POPOVER_OFFSET: Pixels = px(vod::TIMELINE_HEIGHT + 2.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ControlLayout {
    Wide,
    Medium,
    Compact,
    CompactQueue,
}

impl ControlLayout {
    fn compact(self) -> bool {
        matches!(self, Self::Compact | Self::CompactQueue)
    }

    fn for_strip(width: f32, docked: bool, next: bool, picker: bool) -> Self {
        let available =
            width - if next { vod::CONTROL_SIZE + 4. } else { 0. } - if picker { 46. } else { 0. };
        let layout = if docked {
            Self::dock(available)
        } else {
            Self::at_width(available)
        };
        if layout == Self::Compact && (next || picker) {
            Self::CompactQueue
        } else {
            layout
        }
    }

    fn at_width(width: f32) -> Self {
        if width >= 780. {
            Self::Wide
        } else if width >= 520. {
            Self::Medium
        } else {
            Self::Compact
        }
    }

    fn dock(width: f32) -> Self {
        if width >= 740. {
            Self::Wide
        } else if width >= 600. {
            Self::Medium
        } else {
            Self::Compact
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ControlPanel {
    Speed,
    Tools,
    Quality,
    Cdn,
    Subtitles,
    Timer,
    Queue,
    Translation,
    Volume,
    DanmakuStyle,
    DanmakuSettings,
    DanmakuOptions,
    OtherTools,
    Seek,
    Info,
    Segments,
    DanmakuList,
    Episodes,
}

pub(super) struct KeyboardPicker {
    pub(crate) index: usize,
    scroll: ScrollHandle,
}

impl KeyboardPicker {
    pub fn choice(
        &self,
        index: usize,
        selected: bool,
        content: Div,
        view: &DetailView,
        cx: &Context<DetailView>,
    ) -> Button {
        player::menu_choice(("keyboard-picker-choice", index), selected, view.palette.player(), content)
            .when(index == self.index, |row| {
                row.border_1().border_color(rgb(view.palette.player().accent))
            })
            .on_click(
                cx.listener(move |view, _, window, cx| view.confirm_keyboard_picker(index, window, cx)),
            )
    }

    pub fn rows(&self, rows: impl IntoIterator<Item = Button>, height: f32) -> Div {
        div().child(
            player::popover_scroll("player-keyboard-options", 280., height * 0.55)
                .w_full()
                .track_scroll(&self.scroll)
                .flex()
                .flex_col()
                .gap_1()
                .children(rows),
        )
    }
}

impl MenuPanel for ControlPanel {
    fn trigger(self) -> Self {
        match self {
            Self::Cdn => Self::Quality,
            Self::Seek
            | Self::Info
            | Self::Segments
            | Self::DanmakuOptions
            | Self::DanmakuList
            | Self::OtherTools
            | Self::Timer
            | Self::Queue
            | Self::Translation => Self::Tools,
            panel => panel,
        }
    }
}

impl ControlPanel {
    fn opens_on_hover(self) -> bool {
        matches!(
            self,
            Self::Quality | Self::Speed | Self::Subtitles | Self::Tools | Self::Volume
        )
    }
}

pub(super) struct ControlStrip {
    owner: WeakEntity<DetailView>,
    fullscreen: bool,
    pub(super) width: f32,
    stage_height: f32,
    pub(super) progress: ProgressViews,
}

impl ControlStrip {
    pub(super) fn new(
        owner: WeakEntity<DetailView>,
        slider: &gpui_kit::Entity<gpui_kit::base::slider::SliderState>,
        focus: &FocusHandle,
        cx: &mut App,
    ) -> Self {
        Self {
            owner,
            fullscreen: false,
            width: 0.,
            stage_height: 0.,
            progress: ProgressViews::new(slider, focus, cx),
        }
    }

    pub(super) fn layout(&mut self, width: f32, stage_height: f32, fullscreen: bool) {
        self.stage_height = stage_height;
        self.width = width;
        self.fullscreen = fullscreen;
    }
}

impl Render for ControlStrip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.owner
            .update(cx, |detail, cx| {
                let active = match &detail.playback {
                    Playback::Active { status, .. } => Some(status.as_ref()),
                    _ => None,
                };
                detail.controls(active, self, window, cx)
            })
            .unwrap_or_else(|_| div())
    }
}

impl DetailView {
    pub(super) fn control_strip(&self) -> impl IntoElement + use<> {
        self.controls.clone().cached(
            gpui_kit::StyleRefinement::default()
                .w_full()
                .h(px(player::VOD_STRIP))
                .flex_none(),
        )
    }

    pub(super) fn poster_play(&self, hint: Option<String>, cx: &Context<Self>) -> Div {
        let label = hint.as_deref().unwrap_or("播放视频").to_owned();
        let play = Button::new("poster-play")
            .custom(ButtonCustomVariant::new(cx).foreground(rgb(player_color::INK).into()))
            .size(px(72.))
            .px_0()
            .rounded(px(36.))
            .cursor_pointer()
            .group("poster-play")
            .accessibility_label(label)
            .on_click(cx.listener(|view, event, window, cx| {
                focus_after_pointer(event, &view.focus, window, cx);
                view.play(window, cx);
            }))
            .child(
                div()
                    .id("poster-play-surface")
                    .absolute()
                    .inset(px(5.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(player_color::INK).opacity(0.8))
                    .bg(linear_gradient(
                        180.,
                        linear_color_stop(rgb(player_color::HOVER).opacity(0.48), 0.),
                        linear_color_stop(rgb(player_color::CANVAS).opacity(0.78), 1.),
                    ))
                    .group_hover("poster-play", |circle| circle.inset_0()),
            )
            .child(Icon::empty().path("iconoir/play.svg").size(px(34.)));
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(play)
            .children(hint.map(|hint| {
                div()
                    .absolute()
                    .top(relative(0.5))
                    .mt(px(44.))
                    .max_w_full()
                    .rounded_md()
                    .px(px(8.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(rgb(player_color::INK))
                    .bg(rgb(player_color::CANVAS).opacity(0.64))
                    .child(hint)
            }))
    }

    fn has_danmaku_toolbar(&self) -> bool {
        !self.media.audio_only && self.playback_kind().supports_danmaku_controls()
    }

    pub(super) fn dismiss_episode_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.media.audio_only {
            window.dispatch_action(Box::new(Cancel), cx);
        } else {
            self.close_control_panel();
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn episode_picker_body(
        &self,
        tab: super::episodes::SidebarTab,
        height: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let scroll = window.use_keyed_state(("episode-picker-scroll", cx.entity_id()), cx, |_, _| {
            let handle = gpui_kit::UniformListScrollHandle::new();
            self.reveal_playing_episode(Some(&handle));
            handle
        });
        let layout = super::episodes::EpisodeListLayout::Popover(scroll.read(cx));
        div()
            .flex()
            .flex_col()
            .h(px(height))
            .children(self.audio_queue_controls(cx))
            .children(self.player_episode_list(tab, layout, cx))
    }

    pub fn audio_episode_picker(&self, window: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let (tab, _) = self.player_sidebar_episode_tab()?;
        let height = (f32::from(window.viewport_size().height) - 112.).clamp(100., 320.);
        Some(self.episode_picker_body(tab, height, window, cx))
    }

    fn episode_picker(
        &self,
        controls: &ControlStrip,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let expanded = self.expanded_player_mode(window).is_some();
        if self.player_episodes_visible() || (!expanded && self.has_sidebar_column(cx)) {
            return None;
        }
        let (tab, _) = self.player_sidebar_episode_tab()?;
        let trigger = vod::text_button("choose-episode", "选集", cx).w(px(42.)).px_0();
        if expanded {
            return Some(
                trigger
                    .on_click(cx.listener(|view, _, window, cx| {
                        view.open_player_episodes(window, cx);
                    }))
                    .into_any_element(),
            );
        }
        let content = (self.control_menu.active() == Some(ControlPanel::Episodes)).then(|| {
            self.episode_picker_body(
                tab,
                (controls.stage_height - player::VOD_STRIP - 32.).clamp(100., 320.),
                window,
                cx,
            )
        });
        Some(
            self.control_popover(
                "episode-picker",
                ControlPanel::Episodes,
                trigger,
                (controls.width - 40.).clamp(1., 340.),
                content,
                cx,
            )
            .into_any_element(),
        )
    }

    fn controls(
        &self,
        active: Option<&Status>,
        controls: &ControlStrip,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let progress = &controls.progress;
        let width = controls.width;
        let fullscreen = controls.fullscreen;
        let idle = Status::default();
        let status = active.unwrap_or(&idle);
        let (icon, label) = match active.map(|status| &status.phase) {
            Some(Phase::Loading | Phase::Playing | Phase::Buffering) => ("pause", "暂停"),
            Some(Phase::Ended) => ("play", "重播"),
            _ => ("play", "播放"),
        };
        let video = !self.media.audio_only;
        let docked = fullscreen && video;
        let theater_available = self.theater_available(window);
        let popup_width = (width - 40.).max(1.);
        let next = self.next_episode_preview();
        let picker = self.episode_picker(controls, window, cx);
        let navigation = next.is_some() || picker.is_some();
        let layout = ControlLayout::for_strip(width, docked, next.is_some(), picker.is_some());
        let compact = layout.compact();
        let compact_navigation = layout == ControlLayout::CompactQueue;
        progress.set_compact(compact, cx);
        let danmaku_open = self.control_menu.active() == Some(ControlPanel::DanmakuSettings);
        let strip_bounds = self
            .has_danmaku_toolbar()
            .then(|| window.use_keyed_state(("danmaku-strip", cx.entity_id()), cx, |_, _| None));
        let boundary =
            strip_bounds
                .as_ref()
                .and_then(|bounds| *bounds.read(cx))
                .map(|strip: Bounds<Pixels>| {
                    let top = (strip.bottom() - px(controls.stage_height)).max(px(0.));
                    Bounds::from_corners(
                        point(strip.left() + DANMAKU_POPOVER_INSET, top),
                        point(strip.right() - DANMAKU_POPOVER_INSET, strip.top() - DANMAKU_POPOVER_GAP),
                    )
                });
        let danmaku = self
            .has_danmaku_toolbar()
            .then(|| self.danmaku_toolbar(popup_width, layout, fullscreen, boundary, window, cx));
        let strip = if video {
            div()
                .w_full()
                .h(px(player::VOD_STRIP))
                .flex_none()
                .flex()
                .flex_col()
                .text_color(rgb(player_color::INK))
        } else {
            player::strip(player::VOD_STRIP, fullscreen)
        };
        strip
            .when_some(strip_bounds, |strip, measured| {
                strip.on_prepaint(move |bounds, window, cx| {
                    let changed = measured.update(cx, |value, _| value.replace(bounds) != Some(bounds));
                    if changed && danmaku_open {
                        window.request_animation_frame();
                    }
                })
            })
            .child(
                div()
                    .px(CONTENT_INSET)
                    .child(self.timeline(status, progress, window, cx)),
            )
            .child(
                player::control_row()
                    .h(px(vod::CONTROL_SIZE))
                    .flex_none()
                    .px(if docked { DOCK_ROW_INSET } else { CONTROL_ROW_INSET })
                    .when(docked || layout == ControlLayout::Medium || compact_navigation, |row| {
                        row.gap_1()
                    })
                    .child(
                        player::control_group()
                            .flex_shrink_1()
                            .min_w_0()
                            .child(vod::cached_control(
                                "playback-toggle",
                                window,
                                cx,
                                move |view, cx| {
                                    view.control_icon(
                                        "toggle",
                                        icon,
                                        label,
                                        Some(Shortcut::PlayPause),
                                        cx,
                                    )
                                    .disabled(matches!(view.playback, super::Playback::Resolving(_)))
                                    .on_click(cx.listener(
                                        |view, event, window, cx| {
                                            focus_after_pointer(event, &view.focus, window, cx);
                                            view.toggle(window, cx);
                                        },
                                    ))
                                },
                            ))
                            .children(next.map(|title| {
                                self.control_icon(
                                    "next-episode",
                                    "skip-next",
                                    format!("下一集 · {title}"),
                                    Some(Shortcut::NextEpisode),
                                    cx,
                                )
                                .on_click(cx.listener(
                                    |view, event, window, cx| {
                                        focus_after_pointer(event, &view.focus, window, cx);
                                        view.close_control_panel();
                                        view.step_episode(super::input::Direction::Forward, window, cx);
                                    },
                                ))
                            }))
                            .child(progress.time.clone())
                            .when(
                                docked
                                    && (!compact_navigation && self.options.show_interactions
                                        || self.reaction_popover_open(ActionSite::Fullscreen)),
                                |row| {
                                    row.children(self.reaction_buttons(ActionSite::Fullscreen, true, cx))
                                },
                            ),
                    )
                    .children(danmaku)
                    .child(
                        player::control_group()
                            .when(
                                docked || layout == ControlLayout::Medium || compact_navigation,
                                |row| row.gap(px(2.)),
                            )
                            .children(picker)
                            .when(layout != ControlLayout::Compact, |row| {
                                let quality_width = if layout == ControlLayout::Wide {
                                    92.
                                } else if navigation {
                                    72.
                                } else {
                                    64.
                                };
                                row.children(self.stream_menu(popup_width, quality_width, cx))
                                    .child(self.speed_menu(popup_width, cx))
                            })
                            .when(!compact, |row| {
                                row.when(video, |row| row.child(self.subtitle_menu(popup_width, cx)))
                                    .when(!docked, |row| {
                                        row.child(
                                            div()
                                                .w(px(1.))
                                                .h(px(14.))
                                                .mx(px(3.))
                                                .bg(white().opacity(0.12)),
                                        )
                                    })
                            })
                            .child(vod::cached_control("volume-control", window, cx, move |view, cx| {
                                view.volume_menu(popup_width, cx).into_any_element()
                            }))
                            .child(self.tools_menu(active, fullscreen, popup_width, layout, window, cx))
                            .when(!compact && video && !fullscreen, |row| {
                                row.child(
                                    self.control_icon(
                                        "enter-pip",
                                        "window-restore",
                                        "小窗",
                                        Some(Shortcut::Pip),
                                        cx,
                                    )
                                    .disabled(active.is_none())
                                    .on_click(cx.listener(
                                        |view, event, window, cx| {
                                            focus_after_pointer(event, &view.focus, window, cx);
                                            view.close_control_panel();
                                            view.enter_pip(window, cx);
                                            cx.notify();
                                        },
                                    )),
                                )
                            })
                            .when(!compact && theater_available, |row| {
                                let label = if self.layout.is_theater() {
                                    "退出影院模式"
                                } else {
                                    "影院模式"
                                };
                                row.child(
                                    self.control_icon(
                                        "theater",
                                        "media-video",
                                        label,
                                        Some(Shortcut::Theater),
                                        cx,
                                    )
                                    .selected(self.layout.is_theater())
                                    .toggled(self.layout.is_theater())
                                    .on_click(cx.listener(
                                        |view, event, window, cx| {
                                            focus_after_pointer(event, &view.focus, window, cx);
                                            view.toggle_theater(window, cx);
                                        },
                                    )),
                                )
                            })
                            .children(self.player_sidebar_button(window, cx))
                            .when(video, |row| row.child(self.fullscreen_button(fullscreen, cx))),
                    ),
            )
    }

    pub(super) fn toggle_stats(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self.control_menu.active() == Some(ControlPanel::Info) {
            self.close_control_panel();
            cx.notify();
        } else {
            self.open_control_panel(ControlPanel::Info, window, cx);
        }
    }

    pub(super) fn close_control_panel(&mut self) {
        self.keyboard_picker = None;
        let closed = self.control_menu.close();
        self.control_panel_closed(closed);
    }

    fn control_panel_closed(&mut self, panel: Option<ControlPanel>) {
        if panel == Some(ControlPanel::DanmakuStyle) {
            self.discard_color_editor();
        }
        if panel == Some(ControlPanel::Segments) {
            self.close_segment_panel();
        }
    }

    fn dismiss_control_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !ui_core::shortcuts::has_context(window, "Input") {
            window.focus(&self.focus, cx);
        }
        self.close_control_panel();
        self.show_controls(window, cx);
        cx.notify();
    }

    pub(crate) fn open_control_panel(
        &mut self,
        panel: ControlPanel,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.control_menu.active() != Some(panel) {
            self.keyboard_picker = None;
        }
        let previous = self.control_menu.open(panel);
        self.control_panel_closed(previous);
        if panel == ControlPanel::Cdn {
            self.start_cdn_probe(cx);
        }
        if panel == ControlPanel::Quality {
            self.refresh_playback_memberships(cx);
        }
        if panel == ControlPanel::Timer {
            self.timer
                .update(cx, |timer, cx| timer.set_layout(self.palette.player(), false, cx));
        }
        self.show_controls(window, cx);
        cx.notify();
    }

    pub(super) fn open_keyboard_picker(
        &mut self,
        panel: ControlPanel,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let already_open = self.control_menu.is_open_for(panel);
        self.close_control_panel();
        self.open_control_panel(panel, window, cx);
        let scroll = ScrollHandle::new();
        scroll.scroll_to_item(index);
        self.keyboard_picker = Some(KeyboardPicker { index, scroll });
        if already_open {
            window.focus(&self.control_picker_focus, cx);
        }
        cx.notify();
    }

    pub(crate) fn reveal_keyboard_controls(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        self.scroll.set_offset(Default::default());
    }

    fn keyboard_picker_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() || !self.control_picker_focus.is_focused(window) {
            return;
        }
        let Some(panel) = self.control_menu.active() else {
            return;
        };
        let len = match panel {
            ControlPanel::Quality => self.keyboard_quality_count(cx),
            ControlPanel::Speed => self.options.rates.len(),
            ControlPanel::DanmakuStyle => self.danmaku_style_choices(cx).count(),
            _ => return,
        };
        let Some(picker) = &mut self.keyboard_picker else {
            return;
        };
        let index = picker.index.min(len.saturating_sub(1));
        match event.keystroke.key.as_str() {
            "up" | "down" if len > 0 => {
                picker.index = if event.keystroke.key == "up" {
                    index.saturating_sub(1)
                } else {
                    (index + 1).min(len - 1)
                };
                picker.scroll.scroll_to_item(picker.index);
                cx.notify();
            }
            "enter" if !event.is_held => {
                self.confirm_keyboard_picker(index, window, cx);
            }
            _ => return,
        }
        cx.stop_propagation();
    }

    pub(super) fn confirm_keyboard_picker(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.keyboard_picker.is_none() {
            return;
        }
        match self.control_menu.active() {
            Some(ControlPanel::Quality) => {
                if !self.confirm_quality_row(index, window, cx) {
                    return;
                }
            }
            Some(ControlPanel::Speed) => {
                if let Some(&rate) = self.options.rates.get(index) {
                    self.set_shortcut_rate(rate, cx);
                }
            }
            Some(ControlPanel::DanmakuStyle) => self.select_danmaku_style(index, window, cx),
            _ => return,
        }
        self.dismiss_control_menu(window, cx);
    }

    fn cancel_keyboard_picker(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        if self.keyboard_picker.is_some() {
            self.dismiss_control_menu(window, cx);
        } else {
            cx.propagate();
        }
    }

    fn hover_control_menu(
        &mut self,
        panel: ControlPanel,
        event: MenuEvent,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if (panel != ControlPanel::Volume && !self.is_player_fullscreen(window))
            || self.keyboard_picker.is_some()
        {
            return;
        }
        let target = HoverTarget {
            panel,
            scope: HoverScope::Panel,
            locked: self.controls_locked(window),
        };
        if let Some(opened) =
            self.control_menu
                .hover(target, event, window, cx, Self::dismiss_control_menu)
        {
            self.control_panel_closed(opened.previous);
            self.show_controls(window, cx);
            cx.notify();
        }
    }

    pub(super) fn control_icon(
        &self,
        id: &'static str,
        icon: &'static str,
        label: impl Into<SharedString>,
        shortcut: Option<Shortcut>,
        cx: &Context<Self>,
    ) -> Button {
        let label = label.into();
        vod::hinted_icon_control(
            id,
            icon,
            label.clone(),
            shortcut.and_then(|action| self.shortcut_hints.get(action)),
            cx,
        )
        .when(self.control_menu.active().is_none(), |button| {
            if let Some(key) = shortcut.and_then(|shortcut| self.shortcut_label(shortcut, cx)) {
                button.tooltip(format!("{label}  [{key}]"))
            } else {
                button.tooltip(label)
            }
        })
    }

    pub(super) fn shortcut_label(&self, shortcut: Shortcut, cx: &Context<Self>) -> Option<String> {
        cx.global::<CurrentSettings>()
            .0
            .shortcuts
            .label(shortcut, cx.platform_info().os)
    }

    fn danmaku_popover(popover: Popover, width: Pixels) -> Popover {
        popover
            .w(DANMAKU_POPOVER_WIDTH.min(width))
            .p(DANMAKU_POPOVER_PADDING)
            .rounded(px(8.))
    }

    pub(super) fn control_popover(
        &self,
        id: &'static str,
        panel: ControlPanel,
        trigger: Button,
        width: f32,
        content: Option<Div>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let keyboard = self.keyboard_picker.is_some() && self.control_menu.active() == Some(panel);
        let track_focus = keyboard || panel == ControlPanel::DanmakuStyle;
        let popover = self
            .control_popup(id, panel, trigger, cx)
            .when(panel == ControlPanel::DanmakuStyle, |popover| {
                Self::danmaku_popover(popover, px(width))
            })
            .when(
                panel == ControlPanel::Tools && self.control_menu.active() == Some(ControlPanel::Info),
                |popover| popover.offset(INFO_POPOVER_OFFSET),
            )
            .when(track_focus, |popover| popover.track_focus(&self.control_picker_focus));
        let content = content.map(|content| {
            div()
                .id("control-popover-scroll")
                .when_else(
                    panel == ControlPanel::DanmakuStyle,
                    |scroll| scroll.w_full(),
                    |scroll| scroll.w(px(width)),
                )
                .max_w_full()
                .when(!keyboard, |content| {
                    content.max_h(px(self.content_height * 0.55)).overflow_y_scroll()
                })
                .when(track_focus, |content| content.track_focus(&self.control_picker_focus))
                .when(keyboard, |content| {
                    content
                        .on_key_down(cx.listener(Self::keyboard_picker_key))
                        .on_action(cx.listener(Self::cancel_keyboard_picker))
                })
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .child(content)
        });
        let activation = if panel.opens_on_hover() {
            MenuActivation::Hover(
                move |view: &mut Self,
                      event: &MenuEvent,
                      window: &mut Window,
                      cx: &mut Context<Self>| {
                    view.hover_control_menu(panel, *event, window, cx);
                },
            )
        } else {
            MenuActivation::Click
        };
        menu::render_popover(id, popover, content, activation, cx)
    }

    fn control_popup(
        &self,
        id: &'static str,
        panel: ControlPanel,
        trigger: Button,
        cx: &Context<Self>,
    ) -> Popover {
        self.control_menu
            .popover(id, panel, trigger)
            .on_open_change(cx.listener(move |view, opening: &bool, window, cx| {
                if *opening {
                    view.open_control_panel(panel, window, cx);
                    if panel == ControlPanel::DanmakuStyle {
                        view.load_danmaku_style_options(cx);
                    }
                } else if view.control_menu.is_open_for(panel) {
                    view.dismiss_control_menu(window, cx);
                }
            }))
    }

    pub(super) fn danmaku_settings_popover(
        &self,
        trigger: Button,
        content: Option<(Bounds<Pixels>, Div)>,
        cx: &Context<Self>,
    ) -> Popover {
        self.control_popup("danmaku-settings-popover", ControlPanel::DanmakuSettings, trigger, cx)
            .when_some(content, |popover, (boundary, content)| {
                let max_height =
                    boundary.size.height - 2. * DANMAKU_POPOVER_PADDING - DANMAKU_POPOVER_GAP;
                Self::danmaku_popover(popover, boundary.size.width)
                    .boundary(boundary)
                    .offset(px(0.))
                    .child(
                        div()
                            .id("danmaku-settings-scroll")
                            .w_full()
                            .max_h(max_height.max(px(0.)))
                            .overflow_y_scroll()
                            .on_scroll(|_, _, cx| cx.stop_propagation())
                            .child(content),
                    )
            })
    }

    pub fn volume_controls(
        &self,
        menu: VolumeMenu,
        trigger: impl FnOnce(&'static str, &'static str, String) -> Button,
        cx: &Context<Self>,
    ) -> (Button, Option<Div>) {
        self.volume
            .menu(self.media_prefs.volume, menu, trigger, Self::on_volume_action, cx)
    }

    fn volume_menu(&self, width: f32, cx: &Context<Self>) -> impl IntoElement {
        let (trigger, content) = self.volume_controls(
            VolumeMenu {
                open: self.control_menu.active() == Some(ControlPanel::Volume),
                palette: self.palette.player(),
            },
            |id, icon, label| self.control_icon(id, icon, label, Some(Shortcut::Mute), cx),
            cx,
        );
        self.control_popover(
            "player-volume",
            ControlPanel::Volume,
            trigger,
            width.min(MENU_WIDTH),
            content,
            cx,
        )
    }

    pub(super) fn menu_row(
        &self,
        button: Button,
        icon: &'static str,
        shortcut: Option<Shortcut>,
        cx: &Context<Self>,
    ) -> Button {
        player::menu_row(button, icon).children(shortcut.and_then(|key| player::menu_shortcut(key, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::ControlLayout;

    #[test]
    fn navigation_reserves_space_before_selecting_the_editor_layout() {
        use ControlLayout::*;
        assert_eq!(ControlLayout::for_strip(780., false, false, false), Wide);
        assert_eq!(ControlLayout::for_strip(780., false, true, false), Medium);
        assert_eq!(ControlLayout::for_strip(858., false, true, true), Wide);
        assert_eq!(ControlLayout::for_strip(560., false, true, true), CompactQueue);
        assert_eq!(ControlLayout::for_strip(560., false, false, true), CompactQueue);
        assert_eq!(ControlLayout::for_strip(600., true, true, true), CompactQueue);
        assert_eq!(ControlLayout::for_strip(500., false, false, false), Compact);
    }

    #[test]
    fn control_layout_switches_at_the_player_width_breakpoints() {
        assert_eq!(ControlLayout::at_width(519.9), ControlLayout::Compact);
        assert_eq!(ControlLayout::at_width(520.), ControlLayout::Medium);
        assert_eq!(ControlLayout::at_width(779.9), ControlLayout::Medium);
        assert_eq!(ControlLayout::at_width(780.), ControlLayout::Wide);
    }

    #[test]
    fn dock_disables_the_inline_editor_before_moving_controls_into_the_gear_menu() {
        assert_eq!(ControlLayout::dock(599.9), ControlLayout::Compact);
        assert_eq!(ControlLayout::dock(600.), ControlLayout::Medium);
        assert_eq!(ControlLayout::dock(739.9), ControlLayout::Medium);
        assert_eq!(ControlLayout::dock(740.), ControlLayout::Wide);
    }
}
