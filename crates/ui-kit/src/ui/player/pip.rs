mod controls;
mod geometry;

use std::time::Duration;
#[cfg(any(target_os = "linux", windows))]
use std::time::Instant;

use gpui_kit::{
    AnyWindowHandle, App, Bounds, Context, DispatchPhase, DisplayId, Div, Entity, FocusHandle, Global,
    KeyDownEvent, KeyUpEvent, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, Size, Subscription, Task, TitlebarOptions, WeakEntity, Window, WindowBounds,
    WindowDecorations, WindowHandle, WindowOptions,
    base::{
        motion::{Presence, Transition},
        slider::{SliderEvent, SliderState, SliderValue},
    },
    canvas, div,
    prelude::*,
    px, rgb,
};
#[cfg(any(target_os = "linux", windows))]
use gpui_kit::{WindowBackgroundAppearance, base::animation::ease_out_cubic};

use platform::desktop::{PipZoom, pip_bounds, pip_work_area, set_pip_bounds, set_topmost};
#[cfg(target_os = "macos")]
use platform::desktop::{
    WindowTransition, activate_for_transition, hide_after_transition, restore_window_opacity,
    transition_window,
};

use ui_core::{
    playback::{FrameOutput, PlaybackSurface},
    shortcuts::{Shortcut, ShortcutBindings, dismiss_key},
    window::is_wayland,
};

use crate::ui::{self, Palette};

use self::geometry::{Aspect, ResizeGrip, keep_inside, snap};
use super::input::{PressedKeys, ScrollAction, focus_revealed_controls};

const DRAG_THRESHOLD: Pixels = px(4.);
#[cfg(target_os = "macos")]
const HANDOFF_DURATION: Duration = ui::motion::DIALOG;
#[cfg(any(target_os = "linux", windows))]
const ENTER_DURATION: Duration = ui::motion::DIALOG;
#[cfg(any(target_os = "linux", windows))]
const RETURN_DURATION: Duration = ui::motion::MENU;
#[cfg(any(target_os = "linux", windows))]
const RETURN_TIMEOUT: Duration = Duration::from_millis(500);

pub trait PipSource: Sized + 'static {
    fn pip_window(&self) -> &PlayerWindow<Self>;
    fn pip_window_mut(&mut self) -> &mut PlayerWindow<Self>;
    fn playback_page_visible(&self) -> bool;
    fn pip_focus(&self) -> &FocusHandle;
    fn pip_activated(&self, window: &Window, cx: &mut Context<Self>);
    fn pip_changed(&mut self, window: &Window, cx: &App);
    fn pip_display_size(&self, cx: &App) -> Option<[u32; 2]>;
    fn pip_content(&self, available: [f32; 2], window: &mut Window, cx: &App) -> PipContent;
    fn pip_action(&mut self, action: PipAction, window: &mut Window, cx: &mut Context<Self>);
    fn pip_fullscreen(&self, window: &Window) -> bool;
    fn pip_key_down(
        &mut self,
        shortcut: Shortcut,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PipKeyResult;
    fn pip_keys(&mut self) -> &mut PressedKeys;
    fn pip_key_up(&mut self, event: &KeyUpEvent, _: &mut Window, _: &mut Context<Self>) -> bool {
        self.pip_keys().release(event)
    }
    fn pip_cancel_input(&mut self, _: &mut Context<Self>) {}
}

pub enum PipKeyResult {
    Ignored,
    Handled,
    RestoreParent,
}

#[derive(Clone, Copy)]
pub enum PipAction {
    PlayPause,
    Pause,
    Skip(f64),
    Seek(f32),
    VolumeStep(f32),
    ToggleMute,
    Refresh,
    ToggleDanmaku,
    Dismiss,
}

#[derive(Clone, Copy)]
pub enum PipPlayback {
    Playing,
    Paused,
    Retry,
    Notice,
}

pub struct PipTimeline {
    fraction: f32,
}

impl PipTimeline {
    pub fn new(position: f64, duration: f64) -> Self {
        Self {
            fraction: (position / duration).clamp(0., 1.) as f32,
        }
    }
}

pub struct PipContent {
    pub stage: Div,
    pub playback: Option<PipPlayback>,
    pub danmaku: Option<bool>,
    pub volume: Option<u16>,
    pub timeline: Option<PipTimeline>,
    pub can_refresh: bool,
}

pub struct PlayerWindow<T: PipSource> {
    pip: Option<PipSession<T>>,
    opening: bool,
    pinned: bool,
    notice: Option<String>,
}

impl<T: PipSource> Default for PlayerWindow<T> {
    fn default() -> Self {
        Self {
            pip: None,
            opening: false,
            pinned: false,
            notice: None,
        }
    }
}

struct PipSession<T: PipSource> {
    window: WindowHandle<MiniPlayer<T>>,
    phase: PipPhase,
}

impl<T: PipSource> PipSession<T> {
    fn is_opening_in(&self, window: AnyWindowHandle) -> bool {
        matches!(self.phase, PipPhase::Opening(_)) && AnyWindowHandle::from(self.window) == window
    }
}

enum PipExit {
    Close,
    Return,
}

enum PipOpen {
    Enter,
    Repin { pinned: bool },
}

#[derive(Clone, Copy)]
enum PipPhase {
    Opening(Placement),
    Detached,
}

impl<T: PipSource> PlayerWindow<T> {
    pub fn in_pip(&self) -> bool {
        self.pip.is_some()
    }

    pub fn allows_auto_fullscreen(&self, surface: PlaybackSurface, window: &Window) -> bool {
        surface == PlaybackSurface::Page
            && !self.in_pip()
            && !window.is_fullscreen_transitioning()
            && window.visibility().is_visible()
    }

    fn detached_window(&self) -> Option<AnyWindowHandle> {
        self.pip
            .as_ref()
            .filter(|pip| matches!(pip.phase, PipPhase::Detached))
            .map(|pip| pip.window.into())
    }

    pub fn shows_placeholder(&self) -> bool {
        self.detached_window().is_some()
    }

    pub fn video_window(&self, parent: &Window, surface: PlaybackSurface) -> Option<AnyWindowHandle> {
        self.detached_window()
            .or_else(|| (surface != PlaybackSurface::Hidden).then(|| parent.window_handle()))
    }

    pub fn pip_output<'a>(&self, window: &'a Window) -> FrameOutput<'a> {
        if self.detached_window() == Some(window.window_handle()) {
            FrameOutput::Window(window)
        } else {
            FrameOutput::Preserve(window)
        }
    }

    pub fn menu_state(&self, can_enter: bool) -> Option<bool> {
        let in_pip = self.in_pip();
        (in_pip || can_enter).then_some(in_pip)
    }

    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    pub fn refresh(&self, cx: &mut Context<T>) {
        if let Some(pip) = &self.pip {
            let window = pip.window;
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, _, cx| cx.notify());
            });
        }
    }

    pub fn leave(&self, cx: &mut Context<T>) {
        if let Some(handle) = self.pip.as_ref().map(|pip| pip.window) {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |view, window, cx| view.exit(PipExit::Return, window, cx));
            });
        }
    }

    pub fn enter(&self, window: &Window, cx: &mut Context<T>) {
        if self.in_pip() || window.is_fullscreen() {
            return;
        }
        let source = cx.weak_entity();
        let parent = window.window_handle();
        cx.defer(move |cx| {
            let _ = parent.update(cx, |_, window, cx| {
                let Some(source) = source.upgrade() else {
                    return;
                };
                let view = source.read(cx);
                if view.pip_window().in_pip() || view.pip_window().opening || view.pip_fullscreen(window)
                {
                    return;
                }
                let opening = view
                    .pip_display_size(cx)
                    .and_then(Aspect::new)
                    .ok_or_else(|| "画面尚未就绪，无法进入画中画。".into())
                    .and_then(|aspect| MiniPlayer::open(&source, window, aspect, PipOpen::Enter, cx));
                let opening = match opening {
                    Ok(opening) => opening,
                    Err(error) => {
                        source.update(cx, |view, cx| {
                            view.pip_window_mut().notice = Some(error);
                            view.pip_changed(window, cx);
                            cx.notify();
                        });
                        return;
                    }
                };
                source.update(cx, |view, _| view.pip_window_mut().opening = true);
                let source = source.downgrade();
                cx.spawn(async move |cx| {
                    let result = opening.await;
                    cx.update(|cx| {
                        let handle = result.as_ref().ok().map(|pip| pip.window);
                        let attached = parent.update(cx, |_, window, cx| {
                            source.update(cx, |view, cx| {
                                let player = view.pip_window_mut();
                                player.opening = false;
                                player.notice = match result {
                                    Ok(pip) => {
                                        let detached = matches!(pip.phase, PipPhase::Detached);
                                        player.pip = Some(pip);
                                        if detached {
                                            MiniPlayer::<T>::hide_parent(window, cx);
                                        }
                                        None
                                    }
                                    Err(error) => Some(format!("无法打开画中画。{error}")),
                                };
                                view.pip_changed(window, cx);
                                cx.notify();
                            })
                        });
                        if let Some(handle) = handle {
                            if !matches!(attached, Ok(Ok(()))) {
                                let _ = handle.update(cx, |_, window, _| window.remove_window());
                            } else {
                                #[cfg(target_os = "macos")]
                                let _ = handle.update(cx, |view, window, cx| view.appear(window, cx));
                            }
                        }
                        if attached.is_err() {
                            let _ = source.update(cx, |view, _| view.pip_window_mut().opening = false);
                        }
                    });
                })
                .detach();
            });
        });
    }

    pub fn placeholder(&self, cx: &Context<T>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .p_4()
            .text_color(rgb(ui::theme::player::INK))
            .child("正在画中画播放")
            .child(
                ui::button("leave-pip", "退出画中画", false)
                    .on_click(cx.listener(|view, _, _, cx| view.pip_window().leave(cx))),
            )
    }

    pub fn notice(&self, palette: Palette) -> Option<Div> {
        self.notice.clone().map(|notice| {
            div()
                .px_4()
                .pb_2()
                .text_sm()
                .text_color(rgb(palette.accent))
                .child(notice)
        })
    }

    pub fn parent_pin_label(&self, cx: &App) -> Option<&'static str> {
        (!is_wayland(cx)).then_some(if self.pinned {
            "取消置顶"
        } else {
            "窗口置顶"
        })
    }

    pub fn toggle_parent_pin(&mut self, window: &Window, cx: &App) {
        let pinned = !self.pinned;
        self.notice = match set_topmost(window, pinned, cx) {
            Ok(()) => {
                self.pinned = pinned;
                None
            }
            Err(error) => Some(error),
        };
    }

    pub fn reset(&mut self, window: Option<&Window>, cx: &mut Context<T>) {
        self.remove(cx);
        if self.pinned
            && let Some(window) = window
        {
            let _ = set_topmost(window, false, cx);
        }
        *self = Self::default();
    }

    pub fn remove(&mut self, cx: &mut Context<T>) {
        if let Some(pip) = self.pip.take() {
            let _ = pip.window.update(cx, |view, window, cx| {
                #[cfg(target_os = "macos")]
                if matches!(pip.phase, PipPhase::Opening(_)) {
                    let parent = view.parent;
                    cx.defer(move |cx| {
                        let _ = parent.update(cx, |_, window, cx| restore_window_opacity(window, cx));
                    });
                }
                view.finish_drag(cx);
                view.remember(pip.phase, window, cx);
                window.remove_window();
            });
        }
    }
}

#[derive(Clone, Copy)]
struct Placement {
    display: DisplayId,
    rect: Bounds<Pixels>,
}

struct PipWindowState {
    placement: Option<Placement>,
    zoom: PipZoom,
}

impl Default for PipWindowState {
    fn default() -> Self {
        Self { placement: None, zoom: PipZoom::load() }
    }
}

impl Global for PipWindowState {}

#[derive(Clone, Copy)]
enum Gesture {
    Press,
    Move,
    Resize(ResizeGrip),
}

struct Drag {
    gesture: Gesture,
    start: Point<Pixels>,
    rect: Bounds<Pixels>,
    initial_zoom: PipZoom,
}

struct Overlay {
    rect: Bounds<Pixels>,
    input_region: Option<Bounds<Pixels>>,
}

#[cfg(any(target_os = "linux", windows))]
enum PipFade {
    Entering(Option<Instant>),
    Visible,
    WaitingForParent(f32),
    Returning { from: f32, started: Instant },
}

#[cfg(any(target_os = "linux", windows))]
impl PipFade {
    fn opacity(&self, now: Instant) -> f32 {
        let progress = |started: Option<Instant>, duration: Duration| {
            started.map_or(0., |started| {
                (now.saturating_duration_since(started).as_secs_f32() / duration.as_secs_f32()).min(1.)
            })
        };
        match *self {
            Self::Entering(started) => ease_out_cubic(progress(started, ENTER_DURATION)),
            Self::Visible => 1.,
            Self::WaitingForParent(opacity) => opacity,
            Self::Returning { from, started } => {
                from * (1. - progress(Some(started), RETURN_DURATION)).powi(2)
            }
        }
    }
}

struct MiniPlayer<T: PipSource> {
    source: WeakEntity<T>,
    parent: AnyWindowHandle,
    display: DisplayId,
    aspect: Aspect,
    zoom: PipZoom,
    overlay: Option<Overlay>,
    drag: Option<Drag>,
    pinned: bool,
    repinning: bool,
    locked: bool,
    #[cfg(any(target_os = "linux", windows))]
    transparent: bool,
    #[cfg(any(target_os = "linux", windows))]
    fade: PipFade,
    hovered: bool,
    keyboard_reveal: bool,
    timeline_hovered: bool,
    scrubbing: bool,
    timeline: Entity<SliderState>,
    timeline_focus: FocusHandle,
    focus: FocusHandle,
    notice: Option<String>,
    _source: Subscription,
    _input: [Subscription; 3],
}

impl<T: PipSource> MiniPlayer<T> {
    fn open(
        source: &Entity<T>,
        window: &Window,
        aspect: Aspect,
        opening: PipOpen,
        cx: &mut App,
    ) -> Result<Task<Result<PipSession<T>, String>>, String> {
        let state = cx.default_global::<PipWindowState>();
        let saved = state.placement;
        let zoom = state.zoom;
        let wayland = is_wayland(cx);
        let pinned = match opening {
            PipOpen::Enter => true,
            PipOpen::Repin { pinned } => pinned,
        };
        #[cfg(target_os = "linux")]
        let transparent = wayland || platform::desktop::x11_has_compositor(cx);
        #[cfg(windows)]
        let transparent = platform::desktop::supports_window_transparency(window);
        #[cfg(any(target_os = "linux", windows))]
        let animate = transparent && !cx.reduce_motion() && matches!(opening, PipOpen::Enter);
        #[cfg(not(any(target_os = "linux", windows)))]
        let animate = cfg!(target_os = "macos");
        let display = saved
            .filter(|_| !wayland)
            .and_then(|saved| cx.displays().into_iter().find(|display| display.id() == saved.display))
            .or_else(|| window.display(cx))
            .or_else(|| cx.primary_display())
            .ok_or("找不到显示器。")?;
        let overlay = wayland && pinned && Self::can_pin(cx);
        let area = if wayland {
            let scale = window.scale_factor();
            Bounds::new(
                Point::default(),
                display.bounds().size.map(|side| side * (scale.ceil() / scale)),
            )
        } else {
            display.visible_bounds()
        };
        let previous = saved
            .filter(|saved| saved.display == display.id())
            .map(|saved| saved.rect);
        let rect = aspect.place(previous, area, zoom);
        let parent = window.window_handle();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(rect)),
            display_id: Some(display.id()),
            app_id: Some("giligili-pip".into()),
            inactive_frame_interval: None,
            titlebar: Some(TitlebarOptions {
                title: Some("画中画 · GiliGili".into()),
                appears_transparent: true,
                ..Default::default()
            }),
            window_decorations: Some(WindowDecorations::Client),
            #[cfg(any(target_os = "linux", windows))]
            window_background: if transparent {
                WindowBackgroundAppearance::Transparent
            } else {
                WindowBackgroundAppearance::Opaque
            },
            is_minimizable: false,
            is_resizable: false,
            app_owns_titlebar_drag: true,
            show: !cfg!(target_os = "macos"),
            ..Default::default()
        };
        #[cfg(target_os = "linux")]
        let options = if overlay {
            use gpui_kit::{
                WindowKind,
                layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions},
            };
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(area)),
                window_min_size: None,
                kind: WindowKind::LayerShell(LayerShellOptions {
                    namespace: "giligili-pip".into(),
                    layer: Layer::Overlay,
                    anchor: Anchor::all(),
                    exclusive_zone: Some(px(-1.)),
                    keyboard_interactivity: KeyboardInteractivity::OnDemand,
                    ..Default::default()
                }),
                focus: false,
                titlebar: None,
                window_decorations: Some(WindowDecorations::Client),
                ..options
            }
        } else {
            options
        };
        let display = display.id();
        let source = source.clone();
        let opening = cx.open_window(options, move |window, cx| {
            #[cfg(target_os = "macos")]
            window.set_native_titlebar_visibility(false);
            let view = cx.new(|cx: &mut Context<Self>| {
                let watch = cx.observe(&source, |_, _, cx| cx.notify());
                let focus = cx.focus_handle().tab_stop(true);
                window.focus(&focus, cx);
                let timeline = cx.new(|_| SliderState::new().max(1.).step(0.01));
                let timeline_focus = cx.focus_handle().tab_stop(true);
                let input = [
                    cx.subscribe_in(&timeline, window, |view, _, event: &SliderEvent, window, cx| {
                        match event {
                            SliderEvent::Change(_) => view.scrubbing = true,
                            SliderEvent::Release(SliderValue::Single(value)) => {
                                if view.scrubbing || !window.last_input_was_touch() {
                                    view.scrubbing = false;
                                    view.action(PipAction::Seek(*value), cx);
                                }
                            }
                            _ => {}
                        }
                        cx.notify();
                    }),
                    cx.on_focus_out(&focus, window, |view, _, _, cx| view.player_focus_lost(cx)),
                    cx.observe_window_activation(window, |view, window, cx| {
                        if !view.accepts_input() {
                            return;
                        }
                        if window.is_window_active() {
                            #[cfg(any(target_os = "macos", windows))]
                            gpui_kit::base::apply_system_reduce_motion(cx);
                            let _ =
                                view.source.update(cx, |source, cx| source.pip_activated(window, cx));
                        } else {
                            view.player_focus_lost(cx);
                        }
                    }),
                ];
                Self {
                    source: source.downgrade(),
                    parent,
                    display,
                    aspect,
                    zoom,
                    overlay: overlay.then_some(Overlay { rect, input_region: None }),
                    drag: None,
                    pinned: overlay,
                    repinning: false,
                    locked: false,
                    #[cfg(any(target_os = "linux", windows))]
                    transparent,
                    #[cfg(any(target_os = "linux", windows))]
                    fade: if animate {
                        PipFade::Entering(None)
                    } else {
                        PipFade::Visible
                    },
                    hovered: false,
                    keyboard_reveal: false,
                    timeline_hovered: false,
                    scrubbing: false,
                    timeline,
                    timeline_focus,
                    focus,
                    notice: None,
                    _source: watch,
                    _input: input,
                }
            });
            let close = view.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                close
                    .update(cx, |view, cx| view.exit(PipExit::Close, window, cx))
                    .is_err()
            });
            if !wayland {
                let view = view.downgrade();
                window.defer(cx, move |window, cx| {
                    #[cfg(target_os = "linux")]
                    let _ = platform::desktop::place_x11(window, rect.origin, cx);
                    if pinned {
                        let _ = view.update(cx, |view, cx| view.toggle_pin(window, cx));
                    }
                });
            }
            view
        });
        Ok(cx.spawn(async move |_| {
            let window = opening.await.map_err(|error| error.to_string())?;
            Ok(PipSession {
                window,
                phase: if animate {
                    PipPhase::Opening(Placement { display, rect })
                } else {
                    PipPhase::Detached
                },
            })
        }))
    }

    fn remember(&self, phase: PipPhase, window: &Window, cx: &mut App) {
        let placement = match phase {
            PipPhase::Opening(placement) if cfg!(target_os = "macos") => placement,
            _ => {
                let mut rect = self
                    .overlay
                    .as_ref()
                    .map_or_else(|| window.inner_window_bounds().get_bounds(), |overlay| overlay.rect);
                let display = window.display(cx).map_or(self.display, |display| display.id());
                if self.overlay.is_none()
                    && is_wayland(cx)
                    && let Some(saved) = cx.global::<PipWindowState>().placement
                {
                    rect.origin = saved.rect.origin;
                }
                Placement { display, rect }
            }
        };
        cx.global_mut::<PipWindowState>().placement = Some(placement);
    }

    fn can_pin(_cx: &App) -> bool {
        #[cfg(target_os = "linux")]
        if is_wayland(_cx) {
            return platform::desktop::WaylandCapabilities::get(_cx).layer_shell_on_demand;
        }
        true
    }

    fn hide_parent(window: &mut Window, _cx: &App) {
        #[cfg(target_os = "macos")]
        hide_after_transition(window, _cx);
        #[cfg(target_os = "linux")]
        if !is_wayland(_cx) || platform::desktop::WaylandCapabilities::get(_cx).activation {
            window.minimize_window();
        }
        #[cfg(windows)]
        platform::desktop::minimize_without_activation(window);
    }

    fn detach(parent: AnyWindowHandle, handle: AnyWindowHandle, source: &WeakEntity<T>, cx: &mut App) {
        let _ = parent.update(cx, |_, window, cx| {
            let _ = source.update(cx, |view, cx| {
                if let Some(pip) = view
                    .pip_window_mut()
                    .pip
                    .as_mut()
                    .filter(|pip| pip.is_opening_in(handle))
                {
                    pip.phase = PipPhase::Detached;
                    Self::hide_parent(window, cx);
                    view.pip_changed(window, cx);
                    cx.notify();
                }
            });
        });
    }

    #[cfg(target_os = "macos")]
    fn appear(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = window.window_handle();
        let source = self.source.clone();
        if !source
            .read_with(cx, |view, _| {
                view.pip_window()
                    .pip
                    .as_ref()
                    .is_some_and(|pip| pip.is_opening_in(handle))
            })
            .unwrap_or(false)
        {
            return;
        }
        let parent = self.parent;
        let transition = parent
            .update(cx, |_, parent, cx| {
                transition_window(window, Some(parent), WindowTransition::In, HANDOFF_DURATION, cx)
            })
            .unwrap_or_else(|_| {
                transition_window(window, None, WindowTransition::In, HANDOFF_DURATION, cx)
            });
        cx.spawn(async move |_, cx| {
            transition.await;
            cx.update(|cx| Self::detach(parent, handle, &source, cx));
        })
        .detach();
    }

    fn accepts_input(&self) -> bool {
        #[cfg(any(target_os = "linux", windows))]
        {
            !matches!(self.fade, PipFade::WaitingForParent(_) | PipFade::Returning { .. })
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            true
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    fn handoff_opacity(&mut self, player: &PlayerWindow<T>, window: &Window, cx: &App) -> Option<f32> {
        if matches!(self.fade, PipFade::Visible) {
            return Some(1.);
        }
        let animate = self.transparent && !cx.reduce_motion();
        let now = cx.background_executor().now();
        match &mut self.fade {
            PipFade::Entering(started @ None) => {
                if !player
                    .pip
                    .as_ref()
                    .is_some_and(|pip| pip.is_opening_in(window.window_handle()))
                {
                    return Some(0.);
                }
                *started = Some(now);
            }
            PipFade::WaitingForParent(_) | PipFade::Returning { .. } if !animate || player.in_pip() => {
                return None;
            }
            _ => {}
        }
        let opacity = self.fade.opacity(now);
        match self.fade {
            PipFade::Entering(_) if !animate || opacity >= 1. => {
                self.fade = PipFade::Visible;
                let parent = self.parent;
                let source = self.source.clone();
                window.on_next_frame(move |window, cx| {
                    Self::detach(parent, window.window_handle(), &source, cx);
                });
                Some(1.)
            }
            PipFade::Returning { .. } if opacity <= 0. => None,
            PipFade::WaitingForParent(_) => Some(opacity),
            _ => {
                window.request_animation_frame_while_inactive();
                Some(opacity)
            }
        }
    }

    #[cfg(any(target_os = "linux", windows))]
    fn fade_out(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        if !self.transparent || cx.reduce_motion() {
            return false;
        }
        let from = self.fade.opacity(cx.background_executor().now());
        if from <= 0. {
            return false;
        }
        self.fade = PipFade::WaitingForParent(from);
        if is_wayland(cx) {
            window.set_input_region(Some(&[]));
        }
        cx.notify();
        let handle = window.window_handle();
        let deadline = cx.background_executor().timer(RETURN_TIMEOUT);
        cx.spawn(async move |_, cx| {
            deadline.await;
            cx.update(|cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        })
        .detach();
        true
    }

    #[cfg(any(target_os = "linux", windows))]
    fn start_return(weak: &WeakEntity<Self>, cx: &mut App) {
        let _ = weak.update(cx, |view, cx| {
            if let PipFade::WaitingForParent(from) = view.fade {
                view.fade = PipFade::Returning { from, started: cx.background_executor().now() };
                cx.notify();
            }
        });
    }

    fn exit(&mut self, exit: PipExit, window: &mut Window, cx: &mut Context<Self>) {
        let closing = window.window_handle();
        let Ok(Some(phase)) = self.source.update(cx, |view, cx| {
            let player = view.pip_window_mut();
            let phase = player
                .pip
                .as_ref()
                .filter(|pip| AnyWindowHandle::from(pip.window) == closing)?
                .phase;
            player.pip = None;
            view.pip_cancel_input(cx);
            cx.notify();
            Some(phase)
        }) else {
            window.remove_window();
            return;
        };
        self.finish_drag(cx);
        self.remember(phase, window, cx);
        if matches!(exit, PipExit::Close) {
            self.action(PipAction::Pause, cx);
        }
        #[cfg(any(target_os = "linux", windows))]
        let fading_out = matches!(exit, PipExit::Return) && self.fade_out(window, cx);
        #[cfg(any(target_os = "linux", windows))]
        let retiring = cx.weak_entity();
        let parent = self.parent;
        let source = self.source.clone();
        cx.defer(move |cx| {
            let transitioning = parent
                .update(cx, |_, window, cx| {
                    if let Some(entity) = source.upgrade() {
                        entity.update(cx, |view, cx| view.pip_changed(window, cx));
                        let view = entity.read(cx);
                        if view.pip_window().in_pip() {
                            return false;
                        }
                        if matches!(exit, PipExit::Close) {
                            #[cfg(target_os = "macos")]
                            if matches!(phase, PipPhase::Opening(_)) {
                                hide_after_transition(window, cx);
                            }
                            return false;
                        }
                        if view.playback_page_visible() {
                            let focus = view.pip_focus().clone();
                            #[cfg(not(any(target_os = "macos", windows)))]
                            window.activate_window();
                            #[cfg(windows)]
                            if fading_out {
                                platform::desktop::activate_without_restore_animation(window, cx);
                            } else {
                                window.activate_window();
                            }
                            window.focus(&focus, cx);
                            #[cfg(any(target_os = "linux", windows))]
                            if fading_out {
                                ui::after_next_draw(window, move |_, cx| {
                                    Self::start_return(&retiring, cx);
                                });
                                return true;
                            }
                            #[cfg(target_os = "macos")]
                            {
                                activate_for_transition(window, HANDOFF_DURATION, cx);
                                ui::after_next_draw(window, move |parent, cx| {
                                    Self::retire(closing, parent, &source, cx);
                                });
                                return true;
                            }
                        }
                        #[cfg(any(target_os = "linux", windows))]
                        if fading_out {
                            Self::start_return(&retiring, cx);
                            return true;
                        }
                    }
                    #[cfg(target_os = "macos")]
                    if matches!(phase, PipPhase::Opening(_)) {
                        restore_window_opacity(window, cx);
                    }
                    false
                })
                .unwrap_or(false);
            if !transitioning {
                let _ = closing.update(cx, |_, window, _| window.remove_window());
            }
        });
    }

    #[cfg(target_os = "macos")]
    fn retire(closing: AnyWindowHandle, parent: &Window, source: &WeakEntity<T>, cx: &mut App) {
        if source
            .read_with(cx, |view, _| view.pip_window().in_pip())
            .unwrap_or(false)
        {
            let _ = closing.update(cx, |_, window, _| window.remove_window());
            return;
        }
        let Ok(transition) = closing.update(cx, |_, window, cx| {
            transition_window(window, Some(parent), WindowTransition::Out, HANDOFF_DURATION, cx)
        }) else {
            restore_window_opacity(parent, cx);
            return;
        };
        cx.spawn(async move |cx| {
            transition.await;
            cx.update(|cx| {
                let _ = closing.update(cx, |_, window, _| window.remove_window());
            });
        })
        .detach();
    }

    fn player_focus_lost(&mut self, cx: &mut Context<Self>) {
        if !self.accepts_input() {
            return;
        }
        self.finish_drag(cx);
        self.scrubbing = false;
        self.keyboard_reveal = false;
        cx.notify();
        let _ = self.source.update(cx, |source, cx| {
            if source.pip_window().in_pip() {
                source.pip_keys().clear();
            }
            source.pip_cancel_input(cx);
        });
    }

    fn cancel_player_input(&mut self, cx: &mut Context<Self>) {
        let _ = self.source.update(cx, T::pip_cancel_input);
    }

    fn toggle_control_lock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.accepts_input() {
            return;
        }
        self.locked = !self.locked;
        if self.locked {
            self.scrubbing = false;
            self.cancel_player_input(cx);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.accepts_input() {
            return;
        }
        if dismiss_key(&event.keystroke) {
            self.exit(PipExit::Return, window, cx);
            cx.stop_propagation();
            return;
        }
        let key = &event.keystroke;
        if key.key == "tab"
            && !self.hovered
            && self.focus.is_focused(window)
            && !self.keyboard_reveal
            && !key.modifiers.control
            && !key.modifiers.alt
            && !key.modifiers.platform
        {
            self.keyboard_reveal = true;
            focus_revealed_controls(key.modifiers.shift, window, cx);
            window.prevent_default();
            cx.stop_propagation();
            cx.notify();
            return;
        }
        let Some(shortcut) = ShortcutBindings::resolve(key, cx) else {
            return;
        };
        let accepted = self.source.update(cx, |view, cx| {
            shortcut == Shortcut::Like || view.pip_keys().accept(event, shortcut, cx)
        });
        if !matches!(accepted, Ok(true)) {
            cx.stop_propagation();
            return;
        }
        match shortcut {
            Shortcut::Pip => {
                self.exit(PipExit::Return, window, cx);
            }
            Shortcut::Lock => self.toggle_control_lock(window, cx),
            _ if self.locked => return,
            _ => {
                let Ok(Ok(result)) = self.parent.update(cx, |_, window, cx| {
                    self.source
                        .update(cx, |view, cx| view.pip_key_down(shortcut, event, window, cx))
                }) else {
                    return;
                };
                match result {
                    PipKeyResult::Ignored => return,
                    PipKeyResult::Handled => {}
                    PipKeyResult::RestoreParent => {
                        if !self
                            .source
                            .read_with(cx, |view, _| view.playback_page_visible())
                            .unwrap_or(false)
                        {
                            return;
                        }
                        self.exit(PipExit::Return, window, cx);
                        let parent = self.parent;
                        let source = self.source.clone();
                        let event = event.clone();
                        cx.defer(move |cx| {
                            let _ = parent.update(cx, |_, window, cx| {
                                let _ = source.update(cx, |view, cx| {
                                    if view.playback_page_visible() {
                                        view.pip_key_down(shortcut, &event, window, cx);
                                    }
                                });
                            });
                        });
                    }
                }
            }
        }
        cx.stop_propagation();
    }

    fn toggle_pin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.accepts_input() {
            return;
        }
        let pinned = !self.pinned;
        if is_wayland(cx) {
            if self.repinning {
                return;
            }
            self.finish_drag(cx);
            self.remember(PipPhase::Detached, window, cx);
            let parent = self.parent;
            let source = self.source.clone();
            let opening = parent.update(cx, |_, parent, cx| {
                let source = source.upgrade().ok_or("播放器已关闭。")?;
                Self::open(&source, parent, self.aspect, PipOpen::Repin { pinned }, cx)
            });
            match opening {
                Ok(Ok(opening)) => {
                    let previous = window.window_handle();
                    self.repinning = true;
                    cx.spawn(async move |view, cx| {
                        let pip = match opening.await {
                            Ok(pip) => pip,
                            Err(error) => {
                                let _ = view.update(cx, |view, cx| {
                                    view.repinning = false;
                                    view.notice = Some(error);
                                    cx.notify();
                                });
                                return;
                            }
                        };
                        let opened = pip.window;
                        cx.update(|cx| {
                            let replaced =
                                parent.update(cx, |_, parent, cx| {
                                    source.update(cx, |view, cx| {
                                        let player = view.pip_window_mut();
                                        if !player.pip.as_ref().is_some_and(|pip| {
                                            AnyWindowHandle::from(pip.window) == previous
                                        }) {
                                            return false;
                                        }
                                        player.pip = Some(pip);
                                        view.pip_changed(parent, cx);
                                        cx.notify();
                                        true
                                    })
                                });
                            if matches!(replaced, Ok(Ok(true))) {
                                let _ = previous.update(cx, |_, window, _| window.remove_window());
                            } else {
                                let _ = opened.update(cx, |_, window, _| window.remove_window());
                                let _ = view.update(cx, |view, cx| {
                                    view.repinning = false;
                                    cx.notify();
                                });
                            }
                        });
                    })
                    .detach();
                }
                Ok(Err(error)) => self.notice = Some(error),
                Err(error) => self.notice = Some(error.to_string()),
            }
            cx.notify();
            return;
        }
        self.notice = match set_topmost(window, pinned, cx) {
            Ok(()) => {
                self.pinned = pinned;
                None
            }
            Err(error) => Some(error),
        };
        cx.notify();
    }

    fn action(&self, action: PipAction, cx: &mut Context<Self>) {
        if !self.accepts_input() {
            return;
        }
        let _ = self.parent.update(cx, |_, window, cx| {
            let _ = self
                .source
                .update(cx, |source, cx| source.pip_action(action, window, cx));
        });
    }

    fn start_drag(
        &mut self,
        position: Point<Pixels>,
        gesture: Gesture,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.accepts_input() {
            return;
        }
        window.focus(&self.focus, cx);
        self.finish_drag(cx);
        let rect = self.drag_bounds(window, cx);
        self.drag = Some(Drag {
            gesture,
            start: self.drag_position(position, rect, cx),
            rect,
            initial_zoom: self.zoom,
        });
        cx.stop_propagation();
    }

    fn drag_bounds(&self, window: &Window, cx: &App) -> Bounds<Pixels> {
        if let Some(overlay) = &self.overlay {
            overlay.rect
        } else if is_wayland(cx) {
            Bounds::new(Point::default(), window.viewport_size())
        } else {
            pip_bounds(window)
        }
    }

    fn drag_position(&self, position: Point<Pixels>, rect: Bounds<Pixels>, cx: &App) -> Point<Pixels> {
        if is_wayland(cx) {
            position
        } else {
            position + rect.origin
        }
    }

    fn work_area(&self, window: &Window, cx: &App) -> Option<Bounds<Pixels>> {
        if self.overlay.is_some() {
            Some(Bounds::new(Point::default(), window.viewport_size()))
        } else if is_wayland(cx) {
            window
                .display(cx)
                .map(|display| Bounds::new(Point::default(), display.visible_bounds().size))
        } else {
            pip_work_area(window, cx)
        }
    }

    fn apply_bounds(&mut self, rect: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(overlay) = &mut self.overlay {
            overlay.rect = rect;
            cx.notify();
        } else {
            set_pip_bounds(window, rect, cx);
        }
    }

    fn drag(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !event.dragging() {
            self.finish_drag(cx);
            return;
        }
        let bounds = self.drag_bounds(window, cx);
        let position = self.drag_position(event.position, bounds, cx);
        let Some(drag) = &mut self.drag else { return };
        let delta = position - drag.start;
        if matches!(drag.gesture, Gesture::Press) {
            if delta.x.abs().max(delta.y.abs()) < DRAG_THRESHOLD {
                return;
            }
            if is_wayland(cx) && self.overlay.is_none() {
                self.drag = None;
                window.start_window_move();
                return;
            }
            drag.gesture = Gesture::Move;
        }
        let gesture = drag.gesture;
        let mut target = drag.rect;
        let Some(area) = self.work_area(window, cx) else {
            return;
        };
        match gesture {
            Gesture::Press => return,
            Gesture::Move => {
                target.origin += delta;
                target = snap(target, area);
                if self.overlay.is_some() {
                    target = keep_inside(target, area);
                }
            }
            Gesture::Resize(grip) => {
                target = grip.resize(target, delta, area, self.aspect);
                if target.size != bounds.size {
                    self.zoom = self.aspect.zoom_for(target.size.width, area.size);
                }
            }
        }
        if target != bounds {
            self.apply_bounds(target, window, cx);
        }
    }

    fn finish_drag(&mut self, cx: &mut App) -> Option<Drag> {
        let drag = self.drag.take()?;
        if matches!(drag.gesture, Gesture::Resize(_)) && self.zoom != drag.initial_zoom {
            cx.global_mut::<PipWindowState>().zoom = self.zoom;
            if let Err(error) = self.zoom.save() {
                eprintln!("无法保存画中画窗口尺寸（{:?}）。", error.kind());
            }
        }
        Some(drag)
    }

    fn end_drag(&mut self, event: &MouseUpEvent, window: &Window, cx: &mut Context<Self>) {
        let Some(drag) = self.finish_drag(cx) else {
            return;
        };
        let bounds = self.drag_bounds(window, cx);
        let position = self.drag_position(event.position, bounds, cx);
        let delta = position - drag.start;
        if !self.locked
            && matches!(drag.gesture, Gesture::Press)
            && delta.x.abs().max(delta.y.abs()) < DRAG_THRESHOLD
        {
            self.action(PipAction::PlayPause, cx);
        }
    }

    fn resize_grip(grip: ResizeGrip, viewport: Size<Pixels>, cx: &Context<Self>) -> Div {
        let bounds = grip.hitbox(viewport);
        div()
            .absolute()
            .left(bounds.origin.x)
            .top(bounds.origin.y)
            .w(bounds.size.width)
            .h(bounds.size.height)
            .cursor(grip.cursor())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    view.start_drag(event.position, Gesture::Resize(grip), window, cx);
                }),
            )
    }
}

fn track_picture_hover(
    window: &mut Window,
    rect: Bounds<Pixels>,
    update: impl Fn(bool, &mut App) + Clone + 'static,
) {
    let moved = update.clone();
    window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            moved(rect.contains(&event.position), cx);
        }
    });
    let pressed = update.clone();
    window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            pressed(rect.contains(&event.position), cx);
        }
    });
    window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            update(false, cx);
        }
    });
}

impl<T: PipSource> Render for MiniPlayer<T> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        if viewport.width <= Pixels::ZERO || viewport.height <= Pixels::ZERO {
            return div().into_any_element();
        }
        let Some(source) = self.source.upgrade() else {
            window.remove_window();
            return div().into_any_element();
        };
        let interactive = self.accepts_input();
        #[cfg(any(target_os = "linux", windows))]
        let Some(opacity) = self.handoff_opacity(source.read(cx).pip_window(), window, cx) else {
            window.remove_window();
            return div().into_any_element();
        };
        if interactive
            && let Some(aspect) = source.read(cx).pip_display_size(cx).and_then(Aspect::new)
            && aspect != self.aspect
            && let Some(area) = self.work_area(window, cx)
        {
            self.finish_drag(cx);
            self.aspect = aspect;
            let current = self.drag_bounds(window, cx);
            let resized = aspect.place(Some(current), area, self.zoom);
            self.apply_bounds(resized, window, cx);
        }
        let rect = if let Some(overlay) = &mut self.overlay {
            let area = Bounds::new(Point::default(), viewport);
            let rect = if overlay.rect.size.width > viewport.width
                || overlay.rect.size.height > viewport.height
            {
                self.aspect.place(Some(overlay.rect), area, self.zoom)
            } else {
                keep_inside(overlay.rect, area)
            };
            overlay.rect = rect;
            if interactive && overlay.input_region != Some(rect) {
                window.set_input_region(Some(&[rect]));
                overlay.input_region = Some(rect);
            }
            rect
        } else {
            Bounds::new(Point::default(), viewport)
        };
        let palette = Palette::current(window, cx).player();
        let available = [f32::from(rect.size.width), f32::from(rect.size.height)];
        let picture = self.aspect.picture_size(rect.size, window.scale_factor());
        let mut content = source.read(cx).pip_content(
            [f32::from(picture.width), f32::from(picture.height)],
            window,
            cx,
        );
        let picture_canvas = div()
            .absolute()
            .left(rect.origin.x)
            .top(rect.origin.y)
            .w(rect.size.width)
            .h(rect.size.height)
            .overflow_hidden()
            .bg(rgb(ui::theme::player::CANVAS))
            .text_color(rgb(palette.ink));
        #[cfg(any(target_os = "linux", windows))]
        let picture_canvas = picture_canvas.when(opacity < 1., |canvas| canvas.opacity(opacity));
        let stage = |content| {
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .child(div().flex_none().w(picture.width).h(picture.height).child(content))
        };
        if !interactive {
            let content = div()
                .size_full()
                .relative()
                .child(picture_canvas.child(stage(content.stage)));
            return ui::theme::PlayerTheme::scope(content, cx);
        }
        let descendant_focused =
            self.focus.contains_focused(window, cx) && !self.focus.is_focused(window);
        if descendant_focused {
            self.keyboard_reveal = false;
        }
        let show_tools = window.last_input_was_touch()
            || self.hovered
            || self.scrubbing && !self.locked
            || window.is_window_active()
                && (self.keyboard_reveal || window.last_input_was_keyboard() && descendant_focused);
        let presence = Presence::new("pip-tools", show_tools)
            .transition(Transition::new(if show_tools {
                Duration::ZERO
            } else {
                ui::motion::MENU
            }))
            .sample(window, cx);
        if presence.should_render() && !show_tools && !window.is_window_active() {
            window.request_animation_frame_while_inactive();
        }
        let controls = presence
            .should_render()
            .then(|| self.controls(&content, presence.progress, show_tools, cx));
        let timeline = content.timeline.take().filter(|_| !self.locked).map(|timeline| {
            self.timeline(
                timeline,
                palette.accent,
                show_tools,
                0.54 + 0.46 * presence.progress,
                window,
                cx,
            )
        });
        let view = cx.weak_entity();
        let input = canvas(
            |_, _, _| (),
            move |_, (), window, _| {
                let picture = view.clone();
                track_picture_hover(window, rect, move |hovered, cx| {
                    let _ = picture.update(cx, |view, cx| {
                        if view.hovered != hovered {
                            view.hovered = hovered;
                            if !hovered {
                                view.timeline_hovered = false;
                            }
                            cx.notify();
                        }
                    });
                });
                let cancel = view.clone();
                super::input::on_touch_drag_cancel(window, move |_, cx| {
                    let _ = cancel.update(cx, |view, cx| {
                        if std::mem::take(&mut view.scrubbing) {
                            cx.notify();
                        }
                    });
                });
                let moving = view.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = moving.update(cx, |view, cx| view.drag(event, window, cx));
                    }
                });
                window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        let _ = view.update(cx, |view, cx| view.end_drag(event, window, cx));
                    }
                });
            },
        )
        .absolute()
        .size_full();
        let canvas = picture_canvas
            .id("pip-canvas")
            .on_scroll(cx.listener(move |view, event, _, cx| {
                if !view.locked
                    && let Some(ScrollAction::Volume(delta)) = ScrollAction::from_event(event, available)
                {
                    view.action(PipAction::VolumeStep(delta), cx);
                    cx.stop_propagation();
                }
            }))
            .child(stage(content.stage).on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    view.start_drag(event.position, Gesture::Press, window, cx);
                }),
            ))
            .children(
                ResizeGrip::CORNERS
                    .into_iter()
                    .chain(ResizeGrip::EDGES)
                    .map(|grip| Self::resize_grip(grip, rect.size, cx)),
            )
            .children(controls)
            .children(timeline)
            .children(self.notice.clone().map(|notice| {
                div()
                    .absolute()
                    .top(px(43.))
                    .left_2()
                    .px_2()
                    .text_sm()
                    .bg(rgb(palette.surface))
                    .child(notice)
            }));
        let content = div()
            .size_full()
            .relative()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|view, event, window, cx| view.key_down(event, window, cx)))
            .on_key_up(cx.listener(|view, event, window, cx| {
                if view.accepts_input()
                    && view
                        .source
                        .update(cx, |source, cx| source.pip_key_up(event, window, cx))
                        .unwrap_or(false)
                {
                    cx.stop_propagation();
                }
            }))
            .child(canvas)
            .child(input);
        ui::theme::PlayerTheme::scope(content, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, TestDispatcher, point};

    struct Picture {
        hovered: bool,
        clicked: bool,
    }

    impl Render for Picture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let picture = cx.weak_entity();
            div()
                .size_full()
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            track_picture_hover(window, bounds, move |hovered, cx| {
                                let _ = picture.update(cx, |view, cx| {
                                    view.hovered = hovered;
                                    cx.notify();
                                });
                            });
                        },
                    )
                    .absolute()
                    .size_full(),
                )
                .child(
                    gpui_kit::component::button::Button::new("pip-play")
                        .on_click(cx.listener(|view, _, _, _| view.clicked = true))
                        .w(px(40.))
                        .h(px(40.)),
                )
        }
    }

    #[test]
    fn pip_exit_survives_redraw_after_button_click() {
        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (picture, cx) = app.add_window_view(|_, _| Picture { hovered: false, clicked: false });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let inside = point(px(10.), px(10.));
        cx.simulate_mouse_move(inside, None, Default::default());
        cx.simulate_click(inside, Default::default());
        assert!(cx.update(|_, cx| picture.read(cx).hovered));
        assert!(cx.update(|_, cx| picture.read(cx).clicked));
        cx.simulate_event(MouseExitEvent {
            position: point(px(-1.), px(10.)),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(!cx.update(|_, cx| picture.read(cx).hovered));
        cx.simulate_mouse_move(inside, None, Default::default());
        assert!(cx.update(|_, cx| picture.read(cx).hovered));
    }
}
