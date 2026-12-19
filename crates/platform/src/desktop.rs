#[cfg(target_os = "linux")]
mod entry;
mod geometry;
pub mod links;
mod native_window;
#[cfg(windows)]
pub mod shortcut;
mod topmost;
mod tray;
pub mod video;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(target_os = "linux")]
pub use wayland::{WaylandCapabilities, WaylandOwner};

use std::{collections::HashMap, time::Duration};

use gpui_kit::{
    AnyWindowHandle, App, Context, Decorations, Entity, Global, Result, Subscription, Task, WeakEntity,
    Window, WindowDecorations, WindowOptions, component::TitleBar, prelude::*,
};
use serde::{Deserialize, Serialize};

use crate::{APP_NAME, desktop_id};
#[cfg(target_os = "linux")]
use entry::{desktop_entry_path, write_desktop_entry};
pub use geometry::{PipZoom, Placement};
use geometry::Screen;
#[cfg(target_os = "linux")]
pub use geometry::{place_x11, x11_has_compositor};
#[cfg(target_os = "macos")]
pub use native_window::{
    WindowTransition, activate_for_transition, hide_after_transition, present_in_background,
    restore_window_opacity, transition_window,
};
#[cfg(windows)]
pub use native_window::{
    activate_without_restore_animation, minimize_without_activation, supports_window_transparency,
};
pub use native_window::{pip_bounds, pip_work_area, set_pip_bounds};
pub use topmost::set_topmost;
pub use tray::{TrayCommand, TrayContent, TrayItem};

gpui_kit::actions!(giligili, [Quit]);

pub fn trackpad_alignment_feedback() {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{
            NSHapticFeedbackManager, NSHapticFeedbackPattern, NSHapticFeedbackPerformanceTime,
            NSHapticFeedbackPerformer as _,
        };

        NSHapticFeedbackManager::defaultPerformer().performFeedbackPattern_performanceTime(
            NSHapticFeedbackPattern::Alignment,
            NSHapticFeedbackPerformanceTime::Now,
        );
    }
}

const TRAY_START_TIMEOUT: Duration = Duration::from_secs(3);
const GEOMETRY_SETTLE: Duration = Duration::from_millis(120);
#[cfg(target_os = "linux")]
static MIME_ASSOCIATIONS: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(default)]
pub struct WindowPrefs {
    pub system_titlebar: bool,
    pub toolbar_height: u8,
    pub controls: WindowControls,
    pub sidebar: SidebarPrefs,
    pub tray: bool,
    pub minimize: MinimizeTarget,
    #[serde(rename = "minimize_on_close")]
    pub close: CloseBehavior,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowControls {
    #[serde(alias = "show")]
    Auto,
    Hide,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct SidebarPrefs {
    pub hidden: bool,
    pub expanded: bool,
    pub width: u16,
}

impl SidebarPrefs {
    pub const MIN_WIDTH: u16 = 104;
    pub const MAX_WIDTH: u16 = 144;
}

impl Default for SidebarPrefs {
    fn default() -> Self {
        Self { hidden: false, expanded: false, width: 110 }
    }
}

impl Default for WindowPrefs {
    fn default() -> Self {
        Self {
            system_titlebar: false,
            toolbar_height: Self::DEFAULT_TOOLBAR_HEIGHT,
            controls: WindowControls::Auto,
            sidebar: SidebarPrefs::default(),
            tray: false,
            minimize: MinimizeTarget::Taskbar,
            close: if cfg!(target_os = "macos") {
                CloseBehavior::KeepRunning
            } else {
                CloseBehavior::Quit
            },
        }
    }
}

pub fn system_titlebar_available(cx: &App) -> bool {
    #[cfg(target_os = "linux")]
    {
        cx.compositor_name() != "Wayland" || !wayland::border_only()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cx;
        cfg!(windows)
    }
}

impl WindowPrefs {
    pub const DEFAULT_TOOLBAR_HEIGHT: u8 = 42;
    pub const TOOLBAR_RANGE: std::ops::RangeInclusive<u8> = 36..=56;

    pub fn titlebar(self) -> TitleBar {
        TitleBar::new().window_controls(self.controls == WindowControls::Auto)
    }

    fn uses_system_titlebar(self, cx: &App) -> bool {
        self.system_titlebar && system_titlebar_available(cx)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MinimizeTarget {
    Taskbar,
    Tray,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(from = "bool", into = "bool")]
pub enum CloseBehavior {
    KeepRunning,
    Quit,
}

impl From<bool> for CloseBehavior {
    fn from(keep_running: bool) -> Self {
        if keep_running {
            Self::KeepRunning
        } else {
            Self::Quit
        }
    }
}

impl From<CloseBehavior> for bool {
    fn from(behavior: CloseBehavior) -> Self {
        behavior == CloseBehavior::KeepRunning
    }
}

#[derive(Clone, Copy)]
enum MainWindow {
    Closed(Option<AnyWindowHandle>),
    Shown(AnyWindowHandle),
    Hidden(Option<AnyWindowHandle>),
}

impl MainWindow {
    fn needs_tray(self, pinned: bool, pending: bool) -> bool {
        pinned || pending || self.keeps_running()
    }

    fn keeps_running(self) -> bool {
        matches!(self, Self::Hidden(_))
    }

    fn handle(self) -> Option<AnyWindowHandle> {
        match self {
            Self::Shown(handle) => Some(handle),
            Self::Closed(handle) | Self::Hidden(handle) => handle,
        }
    }

    fn shown(self) -> Option<AnyWindowHandle> {
        match self {
            Self::Shown(handle) => Some(handle),
            Self::Closed(_) | Self::Hidden(_) => None,
        }
    }
}

type WindowRequest = Box<dyn FnOnce(&mut Window, &mut App)>;

pub struct Desktop<T: DesktopView> {
    prefs: WindowPrefs,
    placement: Option<Placement>,
    screens: Vec<Screen>,
    view: Option<Entity<T>>,
    main: MainWindow,
    reopening: Option<Vec<WindowRequest>>,
    browsers: HashMap<AnyWindowHandle, WeakEntity<T>>,
    _main_observers: Option<[Subscription; 4]>,
    _capture: Option<Task<()>>,
    _displays: Option<Subscription>,
    _quit: Option<Subscription>,
    tray: tray::Tray<T::TrayAction>,
    pending_hide: Option<Task<()>>,
}

impl<T: DesktopView> Global for Desktop<T> {}

pub trait DesktopView: Render {
    type TrayAction: Clone + Eq + Send + 'static;

    fn tray_content(main_frontmost: bool, cx: &App) -> TrayContent<Self::TrayAction>;
    #[cfg(windows)]
    fn tray_menu_is_dark(cx: &App) -> bool;
    fn on_tray_action(action: Self::TrayAction, cx: &mut App);
    fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn prepare_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>);
    fn in_pip(&self, cx: &App) -> bool;
    fn window_hidden(&mut self, window: &Window, cx: &mut Context<Self>);
    fn all_windows_hidden(cx: &mut App);
    fn open_target(&mut self, target: links::Target, window: &mut Window, cx: &mut Context<Self>);
}

#[cfg(unix)]
fn listen_for_terminal_exit(cx: &mut App) {
    use std::io::{self, IsTerminal};
    use async_signal::{Signal, Signals};
    use futures_util::StreamExt;

    if !io::stdin().is_terminal() && !io::stdout().is_terminal() && !io::stderr().is_terminal() {
        return;
    }
    let mut signals = match Signals::new([Signal::Int, Signal::Hup]) {
        Ok(signals) => signals,
        Err(error) => {
            eprintln!("无法监听终端退出信号：{error}");
            return;
        }
    };
    cx.spawn(async move |cx| {
        if let Some(Ok(_)) = signals.next().await {
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

impl<T: DesktopView> Desktop<T> {
    pub fn open(
        cx: &mut App,
        prefs: WindowPrefs,
        placement: Option<Placement>,
        background: bool,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<T> + 'static,
    ) -> Task<Result<()>> {
        #[cfg(target_os = "linux")]
        WaylandCapabilities::init(cx);
        cx.set_global(Self {
            prefs,
            placement,
            screens: Screen::all(cx),
            view: None,
            main: MainWindow::Closed(None),
            reopening: None,
            browsers: HashMap::new(),
            _main_observers: None,
            _capture: None,
            _displays: Some(cx.observe_displays(|_, cx| {
                cx.global_mut::<Self>().screens = Screen::all(cx);
            })),
            _quit: Some(cx.on_app_quit(|cx| {
                if let Some(handle) = cx.global::<Self>().main.shown() {
                    let _ = handle.update(cx, |_, window, cx| Self::remember(window, cx));
                }
                Self::save(cx);
                async {}
            })),
            pending_hide: None,
            tray: tray::start(
                cx,
                Self::on_tray_command,
                |session, cx| {
                    let desktop = cx.global::<Self>();
                    if !desktop.tray.current_session(session) {
                        return;
                    }
                    if desktop.pending_hide.is_some() {
                        Self::finish_hide(cx);
                    } else if !desktop.tray.is_online() {
                        Self::recover_main(cx);
                    }
                },
                #[cfg(windows)]
                T::tray_menu_is_dark,
            ),
        });
        cx.on_action(|_: &Quit, cx| cx.quit());
        #[cfg(unix)]
        listen_for_terminal_exit(cx);
        Self::attach(cx, background, build)
    }

    fn attach(
        cx: &mut App,
        background: bool,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<T> + 'static,
    ) -> Task<Result<()>> {
        let desktop = cx.global::<Self>();
        let mut options = Self::window_options(desktop, desktop.placement.as_ref(), cx);
        #[cfg(target_os = "linux")]
        let position = match options.window_bounds {
            Some(gpui_kit::WindowBounds::Windowed(bounds))
                if cx.compositor_name() == "X11" && desktop.placement.is_some() =>
            {
                Some(bounds.origin)
            }
            _ => None,
        };
        options.inactive_frame_interval = None;
        if background {
            options.focus = false;
            options.show = false;
        }
        #[cfg(target_os = "macos")]
        {
            options.show = false;
        }
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            #[cfg(target_os = "macos")]
            if !background {
                native_window::present_after_draw(window, cx);
            }
            #[cfg(target_os = "linux")]
            if cx.compositor_name() == "Wayland" {
                wayland::attach_main(window, Self::show, cx);
            }
            let view = build(window, cx);
            let observers = view.update(cx, |view, cx| {
                view.attach_window(window, cx);
                [
                    cx.observe_window_bounds(window, |_, window, cx| {
                        Self::capture_after_resize(window, cx)
                    }),
                    window.observe_window_display(|window, cx| window.defer(cx, fit_window)),
                    cx.observe_window_activation(window, |_, window, cx| {
                        if cfg!(target_os = "macos") && window.is_window_active() {
                            let handle = window.window_handle();
                            let main = cx.global::<Self>().main;
                            if main.handle() == Some(handle) && main.shown().is_none() {
                                Self::leaving_tray(cx);
                                cx.global_mut::<Self>().main = MainWindow::Shown(handle);
                            }
                        }
                        Self::refresh_tray(cx);
                    }),
                    window.observe_window_visibility(|visibility, window, cx| {
                        if visibility.is_visible() {
                            cx.global_mut::<Self>().pending_hide = None;
                        } else if Self::minimize_to_tray(window, cx)
                            && native_window::is_minimized(window, cx)
                        {
                            Self::request_hide(window, cx);
                        }
                        Self::refresh_tray(cx);
                    }),
                ]
            });
            let desktop = cx.global_mut::<Self>();
            desktop.main = MainWindow::Shown(window.window_handle());
            desktop.view = Some(view.clone());
            desktop._main_observers = Some(observers);
            window.on_window_should_close(cx, Self::should_close);
            #[cfg(target_os = "linux")]
            if let Some(origin) = position {
                let _ = geometry::place_x11(window, origin, cx);
            }
            view
        });
        cx.spawn(async move |cx| {
            opening.await?;
            cx.update(Self::refresh_tray);
            Ok(())
        })
    }

    fn window_options(desktop: &Self, placement: Option<&Placement>, cx: &App) -> WindowOptions {
        let (bounds, display_id, min_size) = geometry::restore(&desktop.screens, placement);
        let wayland = cfg!(target_os = "linux") && cx.compositor_name() == "Wayland";
        let system = desktop.prefs.uses_system_titlebar(cx);
        let (defaults, decorations) = if system {
            (WindowOptions::default(), WindowDecorations::Server)
        } else if wayland {
            (TitleBar::window_options(), WindowDecorations::Client)
        } else {
            (TitleBar::window_options(), WindowDecorations::Automatic)
        };
        let mut options = WindowOptions {
            window_bounds: Some(bounds),
            display_id,
            window_min_size: Some(min_size),
            window_decorations: Some(decorations),
            app_id: Some(desktop_id()),
            ..defaults
        };
        options.titlebar.get_or_insert_default().title = Some(APP_NAME.into());
        options
    }

    pub fn open_browser(
        cx: &mut App,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<T> + 'static,
    ) -> Task<Result<()>> {
        let options = Self::window_options(cx.global::<Self>(), None, cx);
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            Self::leaving_tray(cx);
            let view = build(window, cx);
            view.update(cx, |view, cx| view.attach_window(window, cx));
            cx.global_mut::<Self>()
                .browsers
                .insert(window.window_handle(), view.downgrade());
            window.on_window_should_close(cx, Self::should_close);
            view
        });
        cx.spawn(async move |cx| {
            let (handle, _) = opening.await?;
            cx.update(|cx| {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            });
            Ok(())
        })
    }

    pub fn draws_custom_titlebar(window: &Window, cx: &App) -> bool {
        if cfg!(target_os = "linux") {
            matches!(window.window_decorations(), Decorations::Client { .. })
        } else {
            !cx.global::<Self>().prefs.uses_system_titlebar(cx)
        }
    }

    #[cfg(windows)]
    pub fn set_system_titlebar(enabled: bool, cx: &mut App) {
        cx.global_mut::<Self>().prefs.system_titlebar = enabled;
        cx.defer(|cx| {
            let desktop = cx.global::<Self>();
            let decorations = if desktop.prefs.uses_system_titlebar(cx) {
                WindowDecorations::Server
            } else {
                WindowDecorations::Automatic
            };
            let windows: Vec<_> = desktop
                .main
                .handle()
                .into_iter()
                .chain(desktop.browsers.keys().copied())
                .collect();
            for handle in windows {
                let _ = handle.update(cx, |_, window, _| window.request_decorations(decorations));
            }
            cx.refresh_windows();
        });
    }

    pub fn set_window_behavior(prefs: WindowPrefs, cx: &mut App) {
        let desktop = cx.global_mut::<Self>();
        desktop.prefs.close = prefs.close;
        desktop.prefs.minimize = prefs.minimize;
        if desktop.prefs.tray != prefs.tray {
            desktop.prefs.tray = prefs.tray;
            Self::refresh_tray(cx);
        }
    }

    pub fn show(cx: &mut App) {
        cx.spawn(async move |cx| cx.update(Self::activate_main)).detach();
    }

    pub fn present(cx: &mut App, f: impl FnOnce(&mut T, &mut Window, &mut Context<T>) + 'static) {
        Self::show_window(cx, move |window, cx| {
            window.activate_window();
            Self::update_view(window, cx, f);
        });
    }

    fn update_view(
        window: &mut Window,
        cx: &mut App,
        f: impl FnOnce(&mut T, &mut Window, &mut Context<T>),
    ) {
        if let Some(view) = cx.global::<Self>().view.clone() {
            view.update(cx, |view, cx| f(view, window, cx));
        }
    }

    fn show_window(cx: &mut App, open: impl FnOnce(&mut Window, &mut App) + 'static) {
        if cx.try_global::<Self>().is_none() {
            return;
        }
        let desktop = cx.global_mut::<Self>();
        desktop.pending_hide = None;
        if let Some(requests) = &mut desktop.reopening {
            requests.push(Box::new(open));
            return;
        }
        if desktop.main.handle().is_none() {
            let Some(view) = desktop.view.clone() else {
                return;
            };
            let screens = Screen::all(cx);
            let desktop = cx.global_mut::<Self>();
            desktop.screens = screens;
            desktop.reopening = Some(vec![Box::new(open)]);
            let opening = Self::attach(cx, false, move |_, _| view);
            cx.spawn(async move |cx| {
                let result = opening.await;
                cx.update(|cx| {
                    let requests = cx.global_mut::<Self>().reopening.take();
                    match result {
                        Ok(()) => {
                            for request in requests.into_iter().flatten() {
                                Self::restore_window(cx, request);
                            }
                        }
                        Err(error) => eprintln!("无法显示主窗口：{error:#}"),
                    }
                });
            })
            .detach();
        } else {
            Self::restore_window(cx, open);
        }
    }

    fn restore_window(cx: &mut App, open: impl FnOnce(&mut Window, &mut App)) {
        let main = cx.global::<Self>().main;
        let was_hidden = main.shown().is_none();
        if let Some(handle) = main.handle()
            && handle
                .update(cx, |_, window, cx| {
                    Self::leaving_tray(cx);
                    if !native_window::restore(window, was_hidden, cx) {
                        eprintln!("无法恢复主窗口");
                        return;
                    }
                    if was_hidden {
                        cx.global_mut::<Self>().main = MainWindow::Shown(handle);
                    }
                    open(window, cx);
                })
                .is_ok()
        {
            cx.activate(true);
            Self::refresh_tray(cx);
        }
    }

    fn activate_main(cx: &mut App) {
        Self::show_window(cx, |window, _| window.activate_window());
    }

    pub fn listen(receiver: async_channel::Receiver<links::Activation>, cx: &mut App) {
        cx.spawn(async move |cx| {
            while let Ok(activation) = receiver.recv().await {
                cx.update(|cx| Self::open_activation(activation, cx));
            }
        })
        .detach();
    }

    fn open_activation(mut activation: links::Activation, cx: &mut App) {
        Self::show_window(cx, move |window, cx| {
            activation.focus(window);
            if let Some(target) = activation.target {
                Self::update_view(window, cx, |view, window, cx| view.open_target(target, window, cx));
            }
        });
    }

    fn needs_tray(&self) -> bool {
        self.main.needs_tray(self.prefs.tray, self.pending_hide.is_some())
    }

    pub fn refresh_tray(cx: &mut App) {
        if cx
            .try_global::<Self>()
            .is_some_and(|desktop| desktop.needs_tray() || desktop.tray.is_requested())
        {
            cx.defer(|cx| {
                let content = cx
                    .global::<Self>()
                    .needs_tray()
                    .then(|| T::tray_content(Self::main_frontmost(cx), cx));
                cx.global_mut::<Self>().tray.update(content);
            });
        }
    }

    fn main_frontmost(cx: &mut App) -> bool {
        cx.global::<Self>().main.shown().is_some_and(|handle| {
            handle
                .update(cx, |_, window, _| native_window::is_frontmost(window))
                .unwrap_or(false)
        })
    }

    fn on_tray_command(command: TrayCommand<T::TrayAction>, cx: &mut App) {
        if !cx.global::<Self>().tray.is_online() {
            return;
        }
        match command {
            TrayCommand::ToggleWindow if Self::main_frontmost(cx) => Self::hide(cx),
            TrayCommand::ToggleWindow | TrayCommand::ShowWindow => Self::activate_main(cx),
            TrayCommand::HideWindow => Self::hide(cx),
            TrayCommand::Quit => cx.quit(),
            TrayCommand::Run(action) => T::on_tray_action(action, cx),
        }
    }

    fn hide(cx: &mut App) {
        if let Some(handle) = cx.global::<Self>().main.shown() {
            let _ = handle
                .update(cx, |_, window, cx| Self::hide_main(window, CloseBehavior::KeepRunning, cx));
        }
    }

    fn recover_main(cx: &mut App) {
        if cx.global::<Self>().main.shown().is_none() {
            Self::activate_main(cx);
        }
    }

    pub fn request_close(cx: &mut App) {
        let Some(handle) = cx.active_window() else {
            return;
        };
        if !cx.try_global::<Self>().is_some_and(|desktop| {
            desktop.main.shown() == Some(handle) || desktop.browsers.contains_key(&handle)
        }) {
            return;
        }
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, cx| {
                if native_window::is_frontmost(window) {
                    Self::close_managed(window, cx);
                }
            });
        });
    }

    pub fn close_window(window: &Window, cx: &mut App) {
        window.defer(cx, Self::close_managed);
    }

    pub fn should_close(window: &mut Window, cx: &mut App) -> bool {
        Self::close_window(window, cx);
        false
    }

    fn minimize_to_tray(window: &Window, cx: &App) -> bool {
        let desktop = cx.global::<Self>();
        desktop.prefs.minimize == MinimizeTarget::Tray
            && desktop.main.shown() == Some(window.window_handle())
            && desktop.view.as_ref().is_some_and(|view| !view.read(cx).in_pip(cx))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn minimize_window(window: &mut Window, cx: &mut App) {
        if Self::minimize_to_tray(window, cx) {
            Self::request_hide(window, cx);
        } else {
            window.minimize_window();
        }
    }

    fn request_hide(window: &mut Window, cx: &mut App) {
        let desktop = cx.global::<Self>();
        if desktop.pending_hide.is_some() {
            return;
        }
        if desktop.tray.is_online() {
            Self::hide_main(window, CloseBehavior::KeepRunning, cx);
            return;
        }
        let timeout = cx.background_executor().timer(TRAY_START_TIMEOUT);
        cx.global_mut::<Self>().pending_hide = Some(cx.spawn(async move |cx| {
            timeout.await;
            cx.update(Self::finish_hide);
        }));
        Self::refresh_tray(cx);
    }

    fn finish_hide(cx: &mut App) {
        let desktop = cx.global_mut::<Self>();
        if desktop.pending_hide.take().is_none() {
            return;
        }
        if let Some(handle) = desktop.main.shown() {
            let _ = handle.update(cx, |_, window, cx| {
                if cx.global::<Self>().tray.is_online() {
                    Self::hide_main(window, CloseBehavior::KeepRunning, cx);
                } else if window.is_visible() {
                    window.minimize_window();
                }
            });
        }
        Self::refresh_tray(cx);
    }

    fn close_managed(window: &mut Window, cx: &mut App) {
        let handle = window.window_handle();
        let Some(desktop) = cx.try_global::<Self>() else {
            return;
        };
        if desktop.main.handle() == Some(handle) {
            if desktop.prefs.close == CloseBehavior::KeepRunning {
                Self::request_hide(window, cx);
            } else if !desktop.browsers.is_empty() {
                Self::hide_main(window, CloseBehavior::Quit, cx);
            } else {
                Self::remember(window, cx);
                cx.defer(|cx| cx.quit());
            }
        } else if let Some(view) = cx.global_mut::<Self>().browsers.remove(&handle) {
            let _ = view.update(cx, |view, cx| view.prepare_window_close(window, cx));
            window.remove_window();
            let desktop = cx.global::<Self>();
            if desktop.main.shown().is_none() && desktop.browsers.is_empty() {
                if desktop.main.keeps_running() {
                    Self::all_windows_hidden(cx);
                } else {
                    cx.defer(|cx| cx.quit());
                }
            }
        }
    }

    fn leaving_tray(cx: &mut App) {
        let desktop = cx.global::<Self>();
        if cfg!(target_os = "macos") && desktop.main.keeps_running() && desktop.browsers.is_empty() {
            cx.set_activation_policy(gpui_kit::ActivationPolicy::Regular);
        }
    }

    fn all_windows_hidden(cx: &mut App) {
        #[cfg(target_os = "macos")]
        cx.set_activation_policy(gpui_kit::ActivationPolicy::Accessory);
        T::all_windows_hidden(cx);
    }

    fn hide_main(window: &mut Window, behavior: CloseBehavior, cx: &mut App) {
        Self::remember(window, cx);
        Self::save(cx);
        let handle = if cfg!(target_os = "linux") && cx.compositor_name() == "Wayland" {
            cx.global_mut::<Self>()._main_observers = None;
            #[cfg(target_os = "linux")]
            wayland::detach_main(cx);
            window.remove_window();
            None
        } else {
            if !native_window::hide(window, cx) {
                eprintln!("无法隐藏主窗口");
                return;
            }
            Some(window.window_handle())
        };
        cx.global_mut::<Self>().main = match behavior {
            CloseBehavior::KeepRunning => MainWindow::Hidden(handle),
            CloseBehavior::Quit => MainWindow::Closed(handle),
        };
        Self::update_view(window, cx, |view, window, cx| view.window_hidden(window, cx));
        cx.global_mut::<Self>()._capture = None;
        if cx.global::<Self>().browsers.is_empty() {
            Self::all_windows_hidden(cx);
        }
        Self::refresh_tray(cx);
    }

    fn capture_after_resize(window: &Window, cx: &mut App) {
        let handle = window.window_handle();
        let timer = cx.background_executor().timer(GEOMETRY_SETTLE);
        let capture = cx.spawn(async move |cx| {
            timer.await;
            cx.update(|cx| {
                let _ = handle.update(cx, |_, window, cx| {
                    if Self::remember(window, cx) {
                        Self::save(cx);
                    }
                });
            });
        });
        cx.global_mut::<Self>()._capture = Some(capture);
    }

    fn remember(window: &Window, cx: &mut App) -> bool {
        let desktop = cx.global::<Self>();
        if desktop.placement.is_none() || window.visibility().is_visible() {
            let placement = Placement::capture(window, cx, &desktop.screens, desktop.placement.as_ref());
            if desktop.placement.as_ref() != Some(&placement) {
                cx.global_mut::<Self>().placement = Some(placement);
                return true;
            }
        }
        false
    }

    fn save(cx: &App) {
        if let Some(placement) = &cx.global::<Self>().placement
            && let Err(error) = placement.save()
        {
            eprintln!("无法保存窗口位置：{error}");
        }
    }
}

fn fit_window(window: &mut Window, cx: &mut App) {
    if !window.is_maximized()
        && !window.is_fullscreen()
        && let Some(display) = window.display(cx)
    {
        let current = window.viewport_size();
        let fitted = current.min(&display.visible_bounds().size);
        if fitted != current {
            window.resize(fitted);
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn remove_appimage_associations(
    image: &std::path::Path,
    launch_path: &std::path::Path,
) -> std::io::Result<()> {
    let _write = MIME_ASSOCIATIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let images = [image, launch_path];
    let links = links::remove_appimage_entry(&images);
    let videos = video::remove_appimage_entry(&images);
    links.and(videos)
}

#[cfg(test)]
mod tests {
    use serde_json::{from_value, json, to_value};

    use super::{CloseBehavior, WindowPrefs};

    #[test]
    fn explicit_window_controls_migrate_to_desktop_layout() {
        let prefs: WindowPrefs = from_value(json!({ "controls": "show" })).unwrap();
        assert_eq!(prefs.controls, super::WindowControls::Auto);
        assert_eq!(to_value(prefs).unwrap()["controls"], "auto");
    }

    #[test]
    fn preserves_legacy_close_setting() {
        for (value, expected) in [(true, CloseBehavior::KeepRunning), (false, CloseBehavior::Quit)] {
            let prefs: WindowPrefs = from_value(json!({ "minimize_on_close": value })).unwrap();
            assert_eq!(prefs.close, expected);
            assert_eq!(to_value(prefs).unwrap()["minimize_on_close"], value);
        }
    }

    #[test]
    fn tray_follows_window_lifetime_unless_pinned() {
        use super::MainWindow;
        let hidden = MainWindow::Hidden(None);
        let closed = MainWindow::Closed(None);
        for pinned in [false, true] {
            assert_eq!(closed.needs_tray(pinned, false), pinned);
            assert!(closed.needs_tray(pinned, true));
            assert!(hidden.needs_tray(pinned, false));
        }
        assert!(!closed.keeps_running());
        assert!(hidden.keeps_running());
    }

    #[test]
    fn minimize_destination_is_independent_of_close_and_tray_preferences() {
        use super::MinimizeTarget;
        let mut prefs: WindowPrefs = from_value(json!({ "minimize_on_close": true })).unwrap();
        assert_eq!(prefs.minimize, MinimizeTarget::Taskbar);
        prefs.minimize = MinimizeTarget::Tray;
        prefs.close = CloseBehavior::Quit;
        let saved: WindowPrefs = from_value(to_value(prefs).unwrap()).unwrap();
        assert_eq!(saved.minimize, MinimizeTarget::Tray);
        assert_eq!(saved.close, CloseBehavior::Quit);
        assert!(!saved.tray);
    }

    #[test]
    fn defaults_close_behavior_without_enabling_tray() {
        let prefs: WindowPrefs = from_value(json!({})).unwrap();
        let expected = if cfg!(target_os = "macos") {
            CloseBehavior::KeepRunning
        } else {
            CloseBehavior::Quit
        };
        assert_eq!(prefs.close, expected);
        assert!(!prefs.tray);
    }
}
