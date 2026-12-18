use gpui_kit::{App, Context, Result, Task, Window, component::TitleBar, prelude::*};

use crate::MainView;

#[cfg(target_os = "macos")]
pub(crate) mod app_menu;
pub(crate) mod shell;

pub(crate) type Desktop = platform::desktop::Desktop<MainView>;

#[cfg(target_os = "linux")]
impl MainView {
    fn set_wayland_window(&self, window: Option<&Window>, cx: &mut Context<Self>) {
        match self.playback_route() {
            Some(crate::Route::Detail { view, .. }) => view.read(cx).set_video_window(window, cx),
            Some(crate::Route::Live { view, .. }) => view.read(cx).set_video_window(window, cx),
            _ => return,
        }
        self.visibility_changed(
            window.map_or(gpui_kit::WindowVisibility::Hidden, Window::visibility),
            cx,
        );
    }
}

impl platform::desktop::DesktopView for MainView {
    type TrayAction = shell::ShellAction;

    fn tray_content(main_frontmost: bool, cx: &App) -> platform::desktop::TrayContent<Self::TrayAction> {
        shell::tray_content(main_frontmost, cx)
    }

    #[cfg(windows)]
    fn tray_menu_is_dark(cx: &App) -> bool {
        use gpui_kit::component::ThemeMode;

        let theme = &cx.global::<crate::CurrentSettings>().0.theme;
        theme.effective_mode(cx.window_appearance()) == ThemeMode::Dark
    }

    fn on_tray_action(action: Self::TrayAction, cx: &mut App) {
        shell::dispatch(action, cx);
    }

    fn attach_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Self::attach_window(self, window, cx);
        #[cfg(target_os = "linux")]
        if ui_core::window::is_wayland(cx) {
            self.set_wayland_window(Some(window), cx);
        }
    }

    fn prepare_window_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        Self::prepare_window_close(self, window, cx);
    }

    fn in_pip(&self, cx: &App) -> bool {
        use ui_kit::ui::player::pip::PipSource;
        match self.playback_route() {
            Some(crate::Route::Detail { view, .. }) => view.read(cx).pip_window().in_pip(),
            Some(crate::Route::Live { view, .. }) => view.read(cx).pip_window().in_pip(),
            _ => false,
        }
    }

    fn window_hidden(&mut self, window: &Window, cx: &mut Context<Self>) {
        let id = window.window_handle().window_id();
        ui_core::playback::SuspendedPlayback::release_for_window(id, cx);
        #[cfg(target_os = "linux")]
        if ui_core::window::is_wayland(cx) {
            self.set_wayland_window(None, cx);
            crate::navigation::PageSnapshotCache::retain_for_window(id, |_| false, cx);
        }
    }

    fn all_windows_hidden(cx: &mut App) {
        cx.set_global(ui_core::services::ReclaimCaches);
    }

    fn open_target(
        &mut self,
        target: platform::desktop::links::Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use platform::desktop::links::Target;

        match target {
            Target::Link(target) => {
                self.open_link_target(&target, window, cx);
            }
            Target::LocalVideo(path) => self.open_local_video(path, window, cx),
        }
    }
}

pub(crate) fn open_browser(cx: &mut App) -> Task<Result<()>> {
    open_browser_with_link(None, cx)
}

pub(crate) fn open_browser_with_link(
    target: Option<app_core::links::LinkTarget>,
    cx: &mut App,
) -> Task<Result<()>> {
    let accounts = crate::application(cx)
        .accounts()
        .and_then(|store| ui_account::SavedAccounts::read(store.as_ref()));
    let startup = MainView::prepare(None, accounts, cx);
    Desktop::open_browser(cx, move |window, cx| {
        cx.new(|cx| {
            let view = MainView::new(startup, None, false, window, cx);
            if let Some(target) = target {
                cx.defer_in(window, move |view, window, cx| {
                    view.open_link_target(&target, window, cx);
                });
            }
            view
        })
    })
}

pub(crate) fn titlebar(window: &Window, cx: &App) -> Option<TitleBar> {
    if window.is_fullscreen() || !Desktop::draws_custom_titlebar(window, cx) {
        return None;
    }
    let bar = cx.global::<crate::CurrentSettings>().0.window.titlebar();
    #[cfg(target_os = "linux")]
    let bar = bar.on_minimize_window(Desktop::minimize_window);
    Some(bar.on_close_window(|_, window, cx| Desktop::close_window(window, cx)))
}
