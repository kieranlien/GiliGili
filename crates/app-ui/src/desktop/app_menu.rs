use std::num::NonZeroU64;

use app_core::links::LinkTarget;
use gpui_kit::{
    App, AppContext, KeymapVersion, Menu, MenuItem, NoAction, OsAction, PathPromptOptions,
    SystemMenuType, Window,
    base::input::{InputEvent, InputState},
    component::{
        WindowExt,
        input::{Copy, Cut, Input, Paste, Redo, SelectAll, Undo},
    },
    prelude::*,
};

use ui_core::{actions::OpenSettings, navigation::SettingsSection as Section};

use crate::{
    APP_NAME, Back, CurrentSettings, Forward, NavigatePrimary, NewWindow, OpenCommandPalette,
    RefreshPage, Search, ShortcutHelp, ToggleSidebar, ToggleSidebarVisibility,
    media_session::{self, MenuAction, MenuItemState, MenuPlayback, Playback},
    navigation::{Destination, Library, PrimaryNavigationPosition},
    preferences::AppearanceMode,
    shortcuts::AdjustInterfaceScale,
    ui::{self, DialogSize},
};
use platform::desktop::Quit;
use ui_core::actions::Command;

use super::{
    Desktop,
    shell::{self, AccountsMenu, ShellAction},
};

#[derive(PartialEq, Eq)]
struct Snapshot {
    keys: KeymapVersion,
    appearance: AppearanceMode,
    navigation: Vec<(Destination, PrimaryNavigationPosition)>,
    account: AccountsMenu,
    playback: Option<MenuPlayback>,
}

enum MenuState {
    WaitingForWindow,
    Ready(Option<Snapshot>),
}

impl gpui_kit::Global for MenuState {}

pub(crate) fn init(cx: &mut App) {
    cx.set_global(MenuState::WaitingForWindow);
    cx.on_action(|command: &Command, cx| {
        let command = *command;
        cx.defer(move |cx| run_command(command, cx));
    });
    cx.on_action(|action: &MenuAction, cx| {
        let action = *action;
        cx.defer(move |cx| {
            if let Some(playback) = media_session::menu_playback(cx) {
                media_session::run_menu_action(playback.id, action, cx);
            }
        });
    });
}

fn run_command(command: Command, cx: &mut App) {
    match command {
        Command::ShowMain => Desktop::show(cx),
        Command::Hide => cx.hide(),
        Command::HideOthers => cx.hide_other_apps(),
        Command::ShowAll => cx.unhide_other_apps(),
        Command::OpenLink => Desktop::present(cx, |_, window, cx| open_link(window, cx)),
        Command::OpenFile => open_file(cx),
        Command::CloseWindow => Desktop::request_close(cx),
        Command::Pin => {
            if let Some(state) = media_session::menu_playback(cx) {
                media_session::run_menu_action(state.id, MenuAction::Pin, cx);
            }
        }
        Command::Minimize | Command::Zoom | Command::Fullscreen => {
            if let Some(handle) = cx.active_window() {
                let _ = handle.update(cx, |_, window, cx| match command {
                    Command::Minimize => Desktop::minimize_window(window, cx),
                    Command::Zoom => window.zoom_window(),
                    _ => window.toggle_fullscreen(),
                });
            }
        }
        Command::Appearance(mode) => Desktop::present(cx, move |view, window, cx| {
            view.edit_settings(window, cx, |settings| settings.theme.set_mode(mode));
        }),
        Command::CheckUpdates => Desktop::present(cx, |view, window, cx| {
            view.open_settings(OpenSettings::Section(Section::General), window, cx);
            ui_settings::check_for_updates(cx);
        }),
        Command::ErrorLog => Desktop::present(cx, |view, window, cx| {
            view.open_settings(OpenSettings::Section(Section::General), window, cx);
            view.open_subpage(
                crate::Subpage::Settings(ui_settings::SettingsDetail::ErrorLog),
                window,
                cx,
            );
        }),
        Command::Repository => cx.open_url(platform::REPOSITORY_URL),
    }
}

pub(crate) fn install(cx: &mut App) {
    cx.set_global(MenuState::Ready(None));
    refresh(cx);
}

pub(crate) fn refresh(cx: &mut App) {
    let MenuState::Ready(previous) = cx.global::<MenuState>() else {
        return;
    };
    let settings = &cx.global::<CurrentSettings>().0;
    let state = Snapshot {
        keys: cx.key_bindings().borrow().version(),
        appearance: settings.theme.mode(),
        navigation: settings
            .navigation
            .primary_destinations()
            .zip(PrimaryNavigationPosition::ALL)
            .collect(),
        account: shell::accounts(cx),
        playback: media_session::menu_playback(cx),
    };
    if previous.as_ref() == Some(&state) {
        return;
    }
    cx.set_menus(menus(&state));
    *cx.global_mut::<MenuState>() = MenuState::Ready(Some(state));
}

fn menus(state: &Snapshot) -> [Menu; 8] {
    let sep = MenuItem::separator;
    let account = MenuItem::submenu(
        Menu::new("账号与会话").items([
            MenuItem::action(
                state
                    .account
                    .main
                    .as_ref()
                    .map_or_else(|| "无法读取主账号".into(), |name| format!("主账号 · {name}")),
                NoAction,
            )
            .disabled(true),
            MenuItem::action(shell::GUEST_RECOMMENDATIONS, ShellAction::RecommendAnonymous)
                .checked(state.account.guest == Some(true))
                .disabled(state.account.guest.is_none()),
            MenuItem::action("管理账号", OpenSettings::Section(Section::Accounts)),
        ]),
    );
    let appearance = MenuItem::submenu(Menu::new("外观").items(AppearanceMode::ALL.into_iter().map(
        |(mode, title)| {
            MenuItem::action(title, Command::Appearance(mode)).checked(state.appearance == mode)
        },
    )));
    let mut go = vec![MenuItem::action("后退", Back), MenuItem::action("前进", Forward), sep()];
    go.extend(state.navigation.iter().map(|(destination, position)| {
        MenuItem::action(destination.label(), NavigatePrimary(*position))
    }));
    go.extend([
        MenuItem::action("搜索", Search),
        MenuItem::action("命令面板", OpenCommandPalette),
        sep(),
    ]);
    go.extend(
        [
            Library::WatchLater,
            Library::History,
            Library::Favorites,
            Library::Offline,
        ]
        .map(|page| MenuItem::action(page.label(), ShellAction::Library(page))),
    );
    go.push(MenuItem::action("消息通知", ShellAction::Go(Destination::Messages)));

    [
        Menu::new(APP_NAME).items([
            MenuItem::os_action("关于 GiliGili", NoAction, OsAction::About),
            MenuItem::action("检查更新", Command::CheckUpdates),
            sep(),
            MenuItem::action("设置…", OpenSettings::Page),
            account,
            sep(),
            MenuItem::os_submenu("服务", SystemMenuType::Services),
            sep(),
            MenuItem::action("隐藏 GiliGili", Command::Hide),
            MenuItem::action("隐藏其他", Command::HideOthers),
            MenuItem::action("显示全部", Command::ShowAll),
            sep(),
            MenuItem::action("退出 GiliGili", Quit),
        ]),
        Menu::new("文件").items([
            MenuItem::action("新窗口", NewWindow),
            MenuItem::action("打开链接或 BV 号…", Command::OpenLink),
            MenuItem::action("打开本地视频…", Command::OpenFile),
            sep(),
            MenuItem::action("关闭窗口", Command::CloseWindow),
        ]),
        Menu::new("编辑").items([
            MenuItem::os_action("撤销", Undo, OsAction::Undo),
            MenuItem::os_action("重做", Redo, OsAction::Redo),
            sep(),
            MenuItem::os_action("剪切", Cut, OsAction::Cut),
            MenuItem::os_action("拷贝", Copy, OsAction::Copy),
            MenuItem::os_action("粘贴", Paste, OsAction::Paste),
            MenuItem::os_action("全选", SelectAll, OsAction::SelectAll),
            sep(),
            MenuItem::os_action("开始听写…", NoAction, OsAction::StartDictation),
            MenuItem::os_action("表情符号与符号", NoAction, OsAction::ShowCharacterPalette),
        ]),
        Menu::new("显示").items([
            MenuItem::action("刷新", RefreshPage),
            MenuItem::action("显示／隐藏侧边栏", ToggleSidebarVisibility),
            MenuItem::action("展开／收起侧边栏", ToggleSidebar),
            appearance,
            sep(),
            MenuItem::action("实际大小", AdjustInterfaceScale::Reset),
            MenuItem::action("放大", AdjustInterfaceScale::Increase),
            MenuItem::action("缩小", AdjustInterfaceScale::Decrease),
        ]),
        Menu::new("前往").items(go),
        Menu::new("播放").items(playback(state.playback.as_ref())),
        Menu::new("窗口").window_menu().items([
            MenuItem::action("最小化", Command::Minimize),
            MenuItem::action("缩放", Command::Zoom),
            MenuItem::action("窗口置顶", Command::Pin)
                .checked(state.playback.as_ref().is_some_and(|state| state.controls.pinned))
                .disabled(state.playback.is_none()),
            sep(),
            MenuItem::action("显示主窗口", Command::ShowMain),
            MenuItem::os_action("前置全部窗口", NoAction, OsAction::BringAllToFront),
        ]),
        Menu::new("帮助").items([
            MenuItem::action("快捷键一览", ShortcutHelp),
            MenuItem::action("运行与错误日志", Command::ErrorLog),
            sep(),
            MenuItem::action("GitHub 仓库", Command::Repository),
        ]),
    ]
}

fn playback(state: Option<&MenuPlayback>) -> [MenuItem; 15] {
    let item = |title, action| playback_item(state, title, action);
    let toggle = match state.map(|state| state.playback) {
        None => "播放／暂停",
        Some(Playback::Playing) => "暂停播放",
        Some(Playback::Paused) => "继续播放",
        Some(Playback::Ended) => "重新播放",
    };
    let pip = if state.is_some_and(|state| state.controls.pip == Some(true)) {
        "退出画中画"
    } else {
        "画中画"
    };
    let rates =
        Menu::new("播放倍速")
            .disabled(state.is_none_or(|state| state.controls.rate.is_none()))
            .items([50, 75, 100, 125, 150, 175, 200].map(|rate| {
                playback_item(state, crate::detail::rate_label(rate), MenuAction::Rate(rate))
            }));
    [
        item(toggle, MenuAction::PlayPause),
        item("静音", MenuAction::Mute),
        item("单集循环", MenuAction::Repeat),
        MenuItem::separator(),
        item("影院模式", MenuAction::Theater),
        item(pip, MenuAction::PictureInPicture),
        item("截图", MenuAction::Screenshot),
        item("顺时针旋转画面", MenuAction::Rotate),
        MenuItem::separator(),
        item("弹幕显示", MenuAction::Danmaku),
        item("字幕显示", MenuAction::Captions),
        MenuItem::submenu(rates),
        MenuItem::separator(),
        item("复制当前时间点链接", MenuAction::CopyTimeLink),
        item("视频统计信息", MenuAction::Stats),
    ]
}

fn playback_item(
    state: Option<&MenuPlayback>,
    title: impl Into<gpui_kit::SharedString>,
    action: MenuAction,
) -> MenuItem {
    let menu = MenuItem::action(title, action);
    match state.map(|state| state.controls.item(action)) {
        Some(MenuItemState::Command) => menu,
        Some(MenuItemState::Toggle(checked)) => menu.checked(checked),
        None | Some(MenuItemState::Unavailable) => menu.disabled(true),
    }
}

fn open_link(window: &mut Window, cx: &mut gpui_kit::Context<crate::MainView>) {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder("粘贴链接、BV、av 或直播间号"));
    cx.subscribe_in(&input, window, |view, input, event, window, cx| {
        if matches!(event, InputEvent::PressEnter { .. }) {
            let value = input.read(cx).value();
            open_address(view, &value, window, cx);
        }
    })
    .detach();
    let open = cx.weak_entity();
    window.open_dialog(cx, move |dialog, window, _| {
        let submit = input.clone();
        let open = open.clone();
        ui::dialog(dialog, window, DialogSize::Small)
            .title("打开链接")
            .child(Input::new(&input).accessibility_id("open-link"))
            .on_ok(|_, _, _| false)
            .footer(ui::button("confirm-open-link", "打开", true).on_click(move |_, window, cx| {
                let input = submit.read(cx).value();
                let _ = open.update(cx, |view, cx| open_address(view, &input, window, cx));
            }))
    });
}

fn open_address(
    view: &mut crate::MainView,
    input: &str,
    window: &mut Window,
    cx: &mut gpui_kit::Context<crate::MainView>,
) {
    if let Some(link) = LinkTarget::parse(input) {
        window.close_dialog(cx);
        view.open_link_target(&link, window, cx);
    } else if let Ok(room) = input.trim().parse::<NonZeroU64>() {
        window.close_dialog(cx);
        view.open_live(room, window, cx);
    } else {
        window.push_notification("请输入有效的 B 站链接或直播间号。", cx);
    }
}

fn open_file(cx: &mut App) {
    let paths = cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("打开本地视频".into()),
    });
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = paths.await
            && let Some(path) = paths.into_iter().next()
        {
            cx.update(move |cx| {
                Desktop::present(cx, move |view, window, cx| {
                    view.open_local_video(path, window, cx);
                })
            });
        }
    })
    .detach();
}
