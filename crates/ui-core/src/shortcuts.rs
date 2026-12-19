use std::{
    collections::{BTreeMap, BTreeSet},
    mem,
};

use gpui_kit::{Action, App, KeyBinding, KeyBindingContextPredicate, Keystroke, OperatingSystem, Window};
use platform::desktop::Quit;
use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    actions::{
        Back, Dismiss, FocusSettingsSearch, Forward, NavigatePrimary, NewWindow, OpenCommandPalette,
        OpenSettings, RefreshPage, Search, ShortcutHelp, ToggleSidebar, ToggleSidebarVisibility,
    },
    navigation::PrimaryNavigationPosition,
    preferences::Settings,
    services::CurrentSettings,
};
#[cfg(target_os = "macos")]
use crate::actions::{Command as AppMenuCommand, MenuAction};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Shortcut {
    PlayPause,
    Fullscreen,
    #[serde(rename = "fullscreen_sidebar")]
    PlayerSidebar,
    Theater,
    VolumeUp,
    VolumeDown,
    SeekBackward,
    SeekForward,
    RateDown,
    RateUp,
    RateNormal,
    Danmaku,
    Mute,
    Pip,
    Screenshot,
    Quality,
    Rotate,
    Repeat,
    AudioOnly,
    Stats,
    CopyTimeLink,
    Lock,
    #[serde(alias = "skip_or_compose")]
    ComposeDanmaku,
    SkipSegment,
    Captions,
    Coin,
    Favorite,
    ToggleOwnerFollow,
    OwnerProfile,
    VideoDetails,
    WatchLater,
    PreviousEpisode,
    NextEpisode,
    #[serde(alias = "triple_or_refresh")]
    Like,
    Back,
    Forward,
    Search,
    #[serde(rename = "home")]
    FirstPrimary,
    #[serde(rename = "dynamics")]
    SecondPrimary,
    #[serde(rename = "live")]
    ThirdPrimary,
    #[serde(rename = "anime")]
    FourthPrimary,
    #[serde(rename = "film")]
    FifthPrimary,
    NewWindow,
    OpenLink,
    OpenLocalFile,
    CloseWindow,
    MinimizeWindow,
    PinWindow,
    ToggleWindowFullscreen,
    HideApp,
    HideOtherApps,
    ToggleSidebar,
    ToggleSidebarVisibility,
    Quit,
    #[serde(alias = "refresh_recommendations")]
    RefreshPage,
    CommandPalette,
    Help,
    PlayerSettings,
    ScaleUp,
    ScaleDown,
    ResetScale,
    #[serde(
        rename = "in_app_fullscreen",
        alias = "player_sidebar",
        alias = "toggle_right_sidebar",
        alias = "rate_double",
        alias = "follow",
        alias = "reload_video",
        skip_serializing
    )]
    Retired,
}

impl Shortcut {
    pub fn primary_position(self) -> Option<PrimaryNavigationPosition> {
        use PrimaryNavigationPosition as Position;

        match self {
            Self::FirstPrimary => Some(Position::First),
            Self::SecondPrimary => Some(Position::Second),
            Self::ThirdPrimary => Some(Position::Third),
            Self::FourthPrimary => Some(Position::Fourth),
            Self::FifthPrimary => Some(Position::Fifth),
            _ => None,
        }
    }
}

pub type ShortcutSpec = (Shortcut, &'static str, &'static [&'static str]);

pub const PERCENT_KEYS: &[&str] = &["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
pub const PLAYBACK_SPACE: &str = "space";

pub const PLAYER_GROUPS: &[(&str, &[ShortcutSpec])] = &[
    ("播放与进度", PLAYBACK),
    ("画面与窗口", PICTURE),
    ("弹幕与互动", INTERACTION),
    ("列表与高级", ADVANCED),
];

const PLAYBACK: &[ShortcutSpec] = &[
    (Shortcut::PlayPause, "播放／暂停", &[PLAYBACK_SPACE]),
    (Shortcut::VolumeUp, "提高音量（可长按）", &["up"]),
    (Shortcut::VolumeDown, "降低音量（可长按）", &["down"]),
    (Shortcut::Mute, "切换静音", &["m"]),
    (Shortcut::SeekBackward, "回退（可长按）", &["left"]),
    (Shortcut::SeekForward, "快进（长按临时加速）", &["right"]),
    (Shortcut::SkipSegment, "跳过提示中的片段", &["shift-right"]),
    (Shortcut::RateDown, "降低倍速", &[","]),
    (Shortcut::RateUp, "提高倍速", &["."]),
    (Shortcut::RateNormal, "恢复 1 倍速", &["z"]),
    (Shortcut::AudioOnly, "仅播放音频／恢复画面", &["a"]),
    (Shortcut::Repeat, "切换单集循环", &["shift-l"]),
];

const PICTURE: &[ShortcutSpec] = &[
    (Shortcut::Fullscreen, "切换全屏", &["f"]),
    (Shortcut::PlayerSidebar, "切换播放器侧栏", &["b"]),
    (Shortcut::Theater, "切换影院模式", &["t"]),
    (Shortcut::Pip, "切换画中画", &["p"]),
    (Shortcut::Screenshot, "截图", &["s"]),
    (Shortcut::Quality, "切换清晰度", &["shift-q"]),
    (Shortcut::Rotate, "顺时针旋转画面", &["shift-r"]),
    (Shortcut::Lock, "锁定或解锁全屏／画中画控件", &["l"]),
];

const INTERACTION: &[ShortcutSpec] = &[
    (Shortcut::Danmaku, "切换弹幕", &["d"]),
    (Shortcut::Captions, "切换字幕", &["c"]),
    (Shortcut::ComposeDanmaku, "编辑弹幕", &["enter", "/"]),
    (Shortcut::Like, "点赞（长按三连）", &["q"]),
    (Shortcut::Coin, "投币", &["w"]),
    (Shortcut::Favorite, "收藏", &["e"]),
    (Shortcut::ToggleOwnerFollow, "关注／取消关注 UP 主", &["g"]),
    (Shortcut::OwnerProfile, "打开 UP 主主页", &["u"]),
    (Shortcut::VideoDetails, "展开／收起视频详情", &["o"]),
    (Shortcut::WatchLater, "加入或移除稍后再看", &["v"]),
    (Shortcut::CopyTimeLink, "复制当前时间点链接", &["shift-c"]),
];

const PREVIOUS_EPISODE: &str = if cfg!(target_os = "macos") {
    "cmd-["
} else {
    "ctrl-["
};
const NEXT_EPISODE: &str = if cfg!(target_os = "macos") {
    "cmd-]"
} else {
    "ctrl-]"
};

const ADVANCED: &[ShortcutSpec] = &[
    (Shortcut::PreviousEpisode, "上一集", &[PREVIOUS_EPISODE, "["]),
    (Shortcut::NextEpisode, "下一集", &[NEXT_EPISODE, "]"]),
    (Shortcut::Stats, "视频统计信息", &["shift-i"]),
];

pub fn player_shortcuts() -> impl Iterator<Item = ShortcutSpec> {
    PLAYER_GROUPS.iter().flat_map(|(_, group)| group.iter().copied())
}

const BACK: &str = if cfg!(target_os = "macos") {
    PREVIOUS_EPISODE
} else {
    "alt-left"
};
const FORWARD: &str = if cfg!(target_os = "macos") {
    NEXT_EPISODE
} else {
    "alt-right"
};
const SEARCH: &str = "secondary-f";
const COPY: &str = "secondary-c";
pub const DISMISS: &str = "escape";

struct ApplicationShortcut {
    spec: ShortcutSpec,
    action: fn() -> Box<dyn Action>,
    context: &'static str,
}

#[derive(gpui_kit::Action, Clone, Copy, PartialEq)]
#[action(no_json)]
pub enum AdjustInterfaceScale {
    Increase,
    Decrease,
    Reset,
}

impl AdjustInterfaceScale {
    pub fn value(self, current: u16) -> u16 {
        match self {
            Self::Increase => current
                .saturating_add(Settings::SCALE_STEP)
                .min(*Settings::SCALE_RANGE.end()),
            Self::Decrease => current
                .saturating_sub(Settings::SCALE_STEP)
                .max(*Settings::SCALE_RANGE.start()),
            Self::Reset => Settings::DEFAULT_SCALE,
        }
    }
}

const APPLICATION: &[ApplicationShortcut] = &[
    ApplicationShortcut {
        spec: (Shortcut::Help, "打开快捷键速查", &["shift-/"]),
        action: || Box::new(ShortcutHelp),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::PlayerSettings, "打开设置", &["secondary-,"]),
        action: || Box::new(OpenSettings::Page),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::Back, "后退", &[BACK]),
        action: || Box::new(Back),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::Forward, "前进", &[FORWARD]),
        action: || Box::new(Forward),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::Search, "聚焦搜索", &[SEARCH]),
        action: || Box::new(Search),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::CommandPalette, "打开命令面板", &["secondary-k"]),
        action: || Box::new(OpenCommandPalette),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::FirstPrimary, "切换到第 1 个主入口", &["secondary-1"]),
        action: || Box::new(NavigatePrimary(PrimaryNavigationPosition::First)),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::SecondPrimary, "切换到第 2 个主入口", &["secondary-2"]),
        action: || Box::new(NavigatePrimary(PrimaryNavigationPosition::Second)),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::ThirdPrimary, "切换到第 3 个主入口", &["secondary-3"]),
        action: || Box::new(NavigatePrimary(PrimaryNavigationPosition::Third)),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::FourthPrimary, "切换到第 4 个主入口", &["secondary-4"]),
        action: || Box::new(NavigatePrimary(PrimaryNavigationPosition::Fourth)),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::FifthPrimary, "切换到第 5 个主入口", &["secondary-5"]),
        action: || Box::new(NavigatePrimary(PrimaryNavigationPosition::Fifth)),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::NewWindow, "新窗口", &["secondary-n"]),
        action: || Box::new(NewWindow),
        context: "Global",
    },
    #[cfg(target_os = "macos")]
    ApplicationShortcut {
        spec: (Shortcut::OpenLink, "打开链接或 BV 号", &["secondary-o"]),
        action: || Box::new(AppMenuCommand::OpenLink),
        context: "Global",
    },
    #[cfg(target_os = "macos")]
    ApplicationShortcut {
        spec: (Shortcut::OpenLocalFile, "打开本地视频", &["shift-secondary-o"]),
        action: || Box::new(AppMenuCommand::OpenFile),
        context: "Global",
    },
    #[cfg(target_os = "macos")]
    ApplicationShortcut {
        spec: (Shortcut::CloseWindow, "关闭窗口", &["secondary-w"]),
        action: || Box::new(AppMenuCommand::CloseWindow),
        context: "Global",
    },
    #[cfg(target_os = "macos")]
    ApplicationShortcut {
        spec: (Shortcut::MinimizeWindow, "最小化窗口", &["secondary-m"]),
        action: || Box::new(AppMenuCommand::Minimize),
        context: "Global",
    },
    #[cfg(target_os = "macos")]
    ApplicationShortcut {
        spec: (Shortcut::PinWindow, "窗口置顶", &["alt-secondary-t"]),
        action: || Box::new(AppMenuCommand::Pin),
        context: "PlayerPage",
    },
    #[cfg(target_os = "macos")]
    ApplicationShortcut {
        spec: (Shortcut::ToggleWindowFullscreen, "切换窗口全屏", &["ctrl-secondary-f"]),
        action: || Box::new(AppMenuCommand::Fullscreen),
        context: "Global",
    },
    #[cfg(target_os = "macos")]
    ApplicationShortcut {
        spec: (Shortcut::HideApp, "隐藏 GiliGili", &["secondary-h"]),
        action: || Box::new(AppMenuCommand::Hide),
        context: "Root",
    },
    #[cfg(target_os = "macos")]
    ApplicationShortcut {
        spec: (Shortcut::HideOtherApps, "隐藏其他应用", &["alt-secondary-h"]),
        action: || Box::new(AppMenuCommand::HideOthers),
        context: "Root",
    },
    ApplicationShortcut {
        spec: (Shortcut::ScaleUp, "放大界面", &["secondary-=", "secondary-+"]),
        action: || Box::new(AdjustInterfaceScale::Increase),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::ScaleDown, "缩小界面", &["secondary--"]),
        action: || Box::new(AdjustInterfaceScale::Decrease),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::ResetScale, "恢复界面缩放", &["secondary-0"]),
        action: || Box::new(AdjustInterfaceScale::Reset),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::ToggleSidebarVisibility, "显示／隐藏左侧导航栏", &["secondary-b"]),
        action: || Box::new(ToggleSidebarVisibility),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::ToggleSidebar, "展开／收起左侧导航栏", &["secondary-\\"]),
        action: || Box::new(ToggleSidebar),
        context: "Global",
    },
    ApplicationShortcut {
        spec: (Shortcut::Quit, "退出应用", &["secondary-q"]),
        action: || Box::new(Quit),
        context: "Root",
    },
    ApplicationShortcut {
        spec: (Shortcut::RefreshPage, "刷新当前页面", &["secondary-r"]),
        action: || Box::new(RefreshPage),
        context: "Global",
    },
];

pub fn application_shortcuts() -> impl Iterator<Item = ShortcutSpec> {
    APPLICATION.iter().map(|shortcut| shortcut.spec)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GridCommand {
    Left,
    Down,
    Up,
    Right,
    Open,
    QuickLook,
    OpenInNewWindow,
    PreviousCategory,
    NextCategory,
    Top,
}

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub struct NavigateGrid(pub GridCommand);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TabCommand {
    Position(usize),
    Cycle { backwards: bool },
}

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub struct NavigateToolbar(pub TabCommand);

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub struct CyclePlayerRegion(pub bool);

#[derive(gpui_kit::Action, Clone, Copy, PartialEq, Eq)]
#[action(no_json)]
pub enum MovePlayerPane {
    Recommendations,
    Up,
    Down,
    Left,
    Right,
}

#[derive(gpui_kit::Action, Clone, Copy, PartialEq, Eq)]
#[action(no_json)]
pub enum SeekInPlayerList {
    Backward,
    Forward,
}

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub struct ShowDanmakuStyle;

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub struct SendDanmaku;

pub const DANMAKU_INPUT_CONTEXT: &str = "DanmakuInput";
const DANMAKU_FIELD_CONTEXT: &str = "(DanmakuInput > Input)";
pub const COMMENT_REPLIES_CONTEXT: &str = "CommentReplies";
pub const COMMENT_INPUT_CONTEXT: &str = "CommentInput";

#[derive(gpui_kit::Action, Clone, PartialEq)]
#[action(no_json)]
pub struct SendComment;

#[derive(gpui_kit::Action, Clone, Copy, PartialEq, Eq)]
#[action(no_json)]
pub enum CommentCommand {
    Previous,
    Next,
    ToggleReplies,
    OpenPicture,
    Compose,
    Like,
    Reply,
    Sort,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SidebarSection {
    Playlist,
    Recommendations,
}

#[derive(gpui_kit::Action, Clone, Copy, PartialEq, Eq)]
#[action(no_json)]
pub enum SidebarCommand {
    Previous,
    Next,
    PreviousTab,
    NextTab,
    Open,
    Enqueue,
    JumpTo(SidebarSection),
}

#[derive(Clone, Copy)]
pub enum FixedScope {
    System,
    Settings,
    Tabs(TabCommand),
    Grid(GridCommand),
    PlayerPage,
    PlayerPanes(MovePlayerPane),
    Playback,
    PanePlayback,
    DanmakuInput,
    CommentInput,
    Sidebar,
    SidebarSections(SidebarSection),
    Comments,
    CommentReplies,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FixedAction {
    None,
    SettingsSearch,
    Dismiss,
    Toolbar(TabCommand),
    Region(bool),
    Pane(MovePlayerPane),
    PaneSeek(SeekInPlayerList),
    DanmakuStyle,
    SendDanmaku,
    SendComment,
    Comment(CommentCommand),
    Sidebar(SidebarCommand),
    Grid(GridCommand),
}

pub struct FixedShortcut {
    pub label: &'static str,
    pub keys: &'static [&'static str],
    pub scope: FixedScope,
    pub action: FixedAction,
}

impl FixedShortcut {
    const fn new(label: &'static str, keys: &'static [&'static str], scope: FixedScope) -> Self {
        let action = match scope {
            FixedScope::Tabs(command) => FixedAction::Toolbar(command),
            FixedScope::Grid(command) => FixedAction::Grid(command),
            FixedScope::PlayerPanes(direction) => FixedAction::Pane(direction),
            FixedScope::SidebarSections(section) => {
                FixedAction::Sidebar(SidebarCommand::JumpTo(section))
            }
            FixedScope::CommentReplies => FixedAction::Comment(CommentCommand::ToggleReplies),
            _ => FixedAction::None,
        };
        Self { label, keys, scope, action }
    }

    const fn action(mut self, action: FixedAction) -> Self {
        self.action = action;
        self
    }

    fn binding(&self) -> Option<(Box<dyn Action>, &'static str, bool)> {
        Some(match self.action {
            FixedAction::None => return None,
            FixedAction::SettingsSearch => (Box::new(FocusSettingsSearch), "Settings", false),
            FixedAction::Dismiss => (Box::new(Dismiss), "Global", false),
            FixedAction::Toolbar(command) => (Box::new(NavigateToolbar(command)), "Global", true),
            FixedAction::Region(backwards) => {
                (Box::new(CyclePlayerRegion(backwards)), "PlayerPage", true)
            }
            FixedAction::Pane(action @ MovePlayerPane::Recommendations) => {
                (Box::new(action), "CommentList && PlayerLists", true)
            }
            FixedAction::Pane(action) => (Box::new(action), "VideoPage", true),
            FixedAction::PaneSeek(action) => (Box::new(action), "PlayerLists", true),
            FixedAction::DanmakuStyle => (Box::new(ShowDanmakuStyle), DANMAKU_INPUT_CONTEXT, false),
            FixedAction::SendDanmaku => (Box::new(SendDanmaku), DANMAKU_FIELD_CONTEXT, false),
            FixedAction::SendComment => (Box::new(SendComment), COMMENT_INPUT_CONTEXT, false),
            FixedAction::Comment(CommentCommand::ToggleReplies) => {
                (Box::new(CommentCommand::ToggleReplies), COMMENT_REPLIES_CONTEXT, true)
            }
            FixedAction::Comment(action) => (Box::new(action), "CommentList", true),
            FixedAction::Sidebar(action) => (Box::new(action), "RightSidebar", true),
            FixedAction::Grid(command) => (Box::new(NavigateGrid(command)), "Grid", true),
        })
    }

    fn overlaps(&self, shortcut: Shortcut) -> bool {
        let player = player_shortcuts().any(|(action, _, _)| action == shortcut);
        match self.scope {
            FixedScope::Settings => !player && shortcut != Shortcut::Search,
            FixedScope::Grid(_)
            | FixedScope::DanmakuInput
            | FixedScope::CommentInput
            | FixedScope::CommentReplies => !player,
            FixedScope::Sidebar
            | FixedScope::SidebarSections(_)
            | FixedScope::Comments
            | FixedScope::PanePlayback => {
                !player || matches!(shortcut, Shortcut::PlayPause | Shortcut::Mute)
            }
            _ => true,
        }
    }
}

const PREVIOUS_TAB: TabCommand = TabCommand::Cycle { backwards: true };
const NEXT_TAB: TabCommand = TabCommand::Cycle { backwards: false };

pub const SEND_DANMAKU_SHORTCUT: FixedShortcut =
    FixedShortcut::new("发送弹幕", &["ctrl-enter"], FixedScope::DanmakuInput)
        .action(FixedAction::SendDanmaku);

pub const SEND_COMMENT_SHORTCUT: FixedShortcut = FixedShortcut::new(
    "发送评论",
    if cfg!(target_os = "macos") {
        &["ctrl-enter", "cmd-enter"]
    } else {
        &["ctrl-enter"]
    },
    FixedScope::CommentInput,
)
.action(FixedAction::SendComment);

pub const FIXED: &[FixedShortcut] = &[
    FixedShortcut::new("关闭面板／退出全屏或影院模式", &[DISMISS], FixedScope::System)
        .action(FixedAction::Dismiss),
    FixedShortcut::new("搜索设置", &[SEARCH], FixedScope::Settings).action(FixedAction::SettingsSearch),
    FixedShortcut::new("下一个控件", &["tab"], FixedScope::System),
    FixedShortcut::new("上一个控件", &["shift-tab"], FixedScope::System),
    FixedShortcut::new("复制", &[COPY], FixedScope::System),
    FixedShortcut::new("切换到第 1 个顶部标签", &["alt-1"], FixedScope::Tabs(TabCommand::Position(0))),
    FixedShortcut::new("切换到第 2 个顶部标签", &["alt-2"], FixedScope::Tabs(TabCommand::Position(1))),
    FixedShortcut::new("切换到第 3 个顶部标签", &["alt-3"], FixedScope::Tabs(TabCommand::Position(2))),
    FixedShortcut::new("切换到第 4 个顶部标签", &["alt-4"], FixedScope::Tabs(TabCommand::Position(3))),
    FixedShortcut::new("切换到第 5 个顶部标签", &["alt-5"], FixedScope::Tabs(TabCommand::Position(4))),
    FixedShortcut::new("切换到第 6 个顶部标签", &["alt-6"], FixedScope::Tabs(TabCommand::Position(5))),
    FixedShortcut::new("下一个顶部标签", &["ctrl-tab"], FixedScope::Tabs(NEXT_TAB)),
    FixedShortcut::new("上一个顶部标签", &["ctrl-shift-tab"], FixedScope::Tabs(PREVIOUS_TAB)),
    FixedShortcut::new("向左选卡片", &["left", "h"], FixedScope::Grid(GridCommand::Left)),
    FixedShortcut::new("向下选卡片", &["down", "j"], FixedScope::Grid(GridCommand::Down)),
    FixedShortcut::new("向上选卡片", &["up", "k"], FixedScope::Grid(GridCommand::Up)),
    FixedShortcut::new("向右选卡片", &["right", "l"], FixedScope::Grid(GridCommand::Right)),
    FixedShortcut::new("视频速览与封面", &["space"], FixedScope::Grid(GridCommand::QuickLook)),
    FixedShortcut::new("打开卡片", &["enter"], FixedScope::Grid(GridCommand::Open)),
    FixedShortcut::new(
        "在新窗口打开卡片",
        &["shift-enter"],
        FixedScope::Grid(GridCommand::OpenInNewWindow),
    ),
    FixedShortcut::new("上一个分区", &["["], FixedScope::Grid(GridCommand::PreviousCategory)),
    FixedShortcut::new("下一个分区", &["]"], FixedScope::Grid(GridCommand::NextCategory)),
    FixedShortcut::new("返回顶部", &["home", "g g"], FixedScope::Grid(GridCommand::Top)),
    FixedShortcut::new("下一个播放区块", &["f6"], FixedScope::PlayerPage)
        .action(FixedAction::Region(false)),
    FixedShortcut::new("上一个播放区块", &["shift-f6"], FixedScope::PlayerPage)
        .action(FixedAction::Region(true)),
    FixedShortcut::new(
        "焦点移到评论区",
        &["ctrl-down", "ctrl-j"],
        FixedScope::PlayerPanes(MovePlayerPane::Down),
    ),
    FixedShortcut::new(
        "焦点移到播放侧栏",
        &["ctrl-right", "ctrl-l"],
        FixedScope::PlayerPanes(MovePlayerPane::Right),
    ),
    FixedShortcut::new(
        "从评论移到相关推荐",
        if cfg!(target_os = "macos") {
            &["ctrl-right", "cmd-right", "ctrl-l"]
        } else {
            &["ctrl-right", "ctrl-l"]
        },
        FixedScope::PlayerPanes(MovePlayerPane::Recommendations),
    ),
    FixedShortcut::new(
        "从评论回到播放器",
        &["ctrl-up", "ctrl-k"],
        FixedScope::PlayerPanes(MovePlayerPane::Up),
    ),
    FixedShortcut::new(
        "从右栏回到播放器",
        &["ctrl-left", "ctrl-h"],
        FixedScope::PlayerPanes(MovePlayerPane::Left),
    ),
    FixedShortcut::new("跳转进度 0% 至 90%", PERCENT_KEYS, FixedScope::Playback),
    FixedShortcut::new("在列表中后退", &["shift-left"], FixedScope::PanePlayback)
        .action(FixedAction::PaneSeek(SeekInPlayerList::Backward)),
    FixedShortcut::new("在列表中快进", &["shift-right"], FixedScope::PanePlayback)
        .action(FixedAction::PaneSeek(SeekInPlayerList::Forward)),
    FixedShortcut::new("输入弹幕时打开样式", &["secondary-t"], FixedScope::DanmakuInput)
        .action(FixedAction::DanmakuStyle),
    SEND_DANMAKU_SHORTCUT,
    FixedShortcut::new(
        "跳到播放列表",
        &["ctrl-up", "ctrl-k"],
        FixedScope::SidebarSections(SidebarSection::Playlist),
    ),
    FixedShortcut::new(
        "跳到相关推荐",
        &["ctrl-down", "ctrl-j"],
        FixedScope::SidebarSections(SidebarSection::Recommendations),
    ),
    FixedShortcut::new("上一条侧栏项目", &["up", "k"], FixedScope::Sidebar)
        .action(FixedAction::Sidebar(SidebarCommand::Previous)),
    FixedShortcut::new("下一条侧栏项目", &["down", "j"], FixedScope::Sidebar)
        .action(FixedAction::Sidebar(SidebarCommand::Next)),
    FixedShortcut::new("上一个侧栏标签", &["left", "h"], FixedScope::Sidebar)
        .action(FixedAction::Sidebar(SidebarCommand::PreviousTab)),
    FixedShortcut::new("下一个侧栏标签", &["right", "l"], FixedScope::Sidebar)
        .action(FixedAction::Sidebar(SidebarCommand::NextTab)),
    FixedShortcut::new("播放选中视频／定位弹幕", &["enter"], FixedScope::Sidebar)
        .action(FixedAction::Sidebar(SidebarCommand::Open)),
    FixedShortcut::new("添加推荐视频到播放列表", &["shift-enter"], FixedScope::Sidebar)
        .action(FixedAction::Sidebar(SidebarCommand::Enqueue)),
    FixedShortcut::new("上一条评论", &["up", "k"], FixedScope::Comments)
        .action(FixedAction::Comment(CommentCommand::Previous)),
    FixedShortcut::new("下一条评论", &["down", "j"], FixedScope::Comments)
        .action(FixedAction::Comment(CommentCommand::Next)),
    FixedShortcut::new("展开／收起回复", &["shift-enter"], FixedScope::CommentReplies),
    FixedShortcut::new("查看评论图片", &["enter"], FixedScope::Comments)
        .action(FixedAction::Comment(CommentCommand::OpenPicture)),
    FixedShortcut::new("写评论", &["/"], FixedScope::Comments)
        .action(FixedAction::Comment(CommentCommand::Compose)),
    SEND_COMMENT_SHORTCUT,
    FixedShortcut::new("点赞所选评论", &["l"], FixedScope::Comments)
        .action(FixedAction::Comment(CommentCommand::Like)),
    FixedShortcut::new("回复所选评论", &["r"], FixedScope::Comments)
        .action(FixedAction::Comment(CommentCommand::Reply)),
    FixedShortcut::new("切换热门／最新评论", &["s"], FixedScope::Comments)
        .action(FixedAction::Comment(CommentCommand::Sort)),
];

const MODALS: &str = "!Modal && !Dialog && !PopupMenu && !PopoverContent && !Sheet && !AppMenuBar";
const PLAYBACK_POPOVER: &str = "PlayerPage > (Popover && !Input)";

fn scoped_binding(
    key: &str,
    action: Box<dyn Action>,
    context: &str,
    protect_input: bool,
    cx: &App,
) -> Option<KeyBinding> {
    load_binding(key, action, Some(context_predicate(context, protect_input)), cx)
}

fn load_binding(
    key: &str,
    action: Box<dyn Action>,
    predicate: Option<KeyBindingContextPredicate>,
    cx: &App,
) -> Option<KeyBinding> {
    KeyBinding::load(key, action, predicate.map(Into::into), false, None, cx)
        .map_err(|error| eprintln!("无法绑定快捷键：{error}"))
        .ok()
}

#[expect(
    clippy::expect_used,
    reason = "binding contexts and guards are fixed application expressions"
)]
fn context_predicate(context: &str, protect_input: bool) -> KeyBindingContextPredicate {
    let guard = if protect_input { " && !Input" } else { "" };
    let predicate = format!("{context} && {MODALS}{guard}");
    KeyBindingContextPredicate::parse(&predicate).expect("有效的快捷键上下文")
}

pub fn bind_application_keys(cx: &mut App) {
    let playback_popover = KeyBinding::new(PLAYBACK_SPACE, gpui_kit::NoAction, Some(PLAYBACK_POPOVER));
    let fixed = FIXED
        .iter()
        .filter_map(|shortcut| shortcut.binding().map(|binding| (shortcut, binding)))
        .collect::<Vec<_>>();
    let actions = APPLICATION
        .iter()
        .map(|shortcut| (shortcut.action)())
        .collect::<Vec<_>>();
    let mut bindings = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|binding| {
            if binding.action().as_any().is::<gpui_kit::NoAction>()
                && binding.predicate() == playback_popover.predicate()
            {
                return false;
            }
            #[cfg(target_os = "macos")]
            if binding.is_menu_only() && binding.action().as_any().is::<MenuAction>() {
                return false;
            }
            !actions
                .iter()
                .any(|action| binding.action().partial_eq(action.as_ref()))
                && !fixed
                    .iter()
                    .any(|(_, (action, _, _))| binding.action().partial_eq(action.as_ref()))
        })
        .cloned()
        .collect::<Vec<_>>();
    let overrides = &cx.global::<CurrentSettings>().0.shortcuts;
    let os = cx.platform_info().os;
    for shortcut in APPLICATION {
        let (action, _, defaults) = shortcut.spec;
        for key in overrides.keys(action, defaults) {
            let stroke = match Keystroke::parse_with_os(key, os) {
                Ok(stroke) => stroke,
                Err(error) => {
                    eprintln!("无法解析快捷键 {key}：{error}");
                    continue;
                }
            };
            let protect_input = !(stroke.modifiers.platform || stroke.modifiers.control);
            let context = overrides.application_context(shortcut);
            bindings.extend(native_binding_keys(key).filter_map(|key| {
                if matches!(
                    action,
                    Shortcut::Quit | Shortcut::HideApp | Shortcut::HideOtherApps | Shortcut::CloseWindow
                ) && !protect_input
                {
                    load_binding(&key, (shortcut.action)(), None, cx)
                } else {
                    scoped_binding(&key, (shortcut.action)(), context, protect_input, cx)
                }
            }));
        }
    }
    for (shortcut, (action, context, protect_input)) in fixed {
        bindings.extend(
            overrides
                .fixed_keys(shortcut)
                .flat_map(native_binding_keys)
                .filter_map(|key| {
                    scoped_binding(&key, action.boxed_clone(), context, protect_input, cx)
                }),
        );
    }
    bindings.push(playback_popover);
    #[cfg(target_os = "macos")]
    for (shortcut, _, defaults) in player_shortcuts() {
        let action = match shortcut {
            Shortcut::PlayPause => MenuAction::PlayPause,
            Shortcut::Mute => MenuAction::Mute,
            Shortcut::Pip => MenuAction::PictureInPicture,
            Shortcut::Danmaku => MenuAction::Danmaku,
            Shortcut::Captions => MenuAction::Captions,
            Shortcut::Theater => MenuAction::Theater,
            Shortcut::Repeat => MenuAction::Repeat,
            Shortcut::Screenshot => MenuAction::Screenshot,
            Shortcut::Rotate => MenuAction::Rotate,
            Shortcut::CopyTimeLink => MenuAction::CopyTimeLink,
            Shortcut::Stats => MenuAction::Stats,
            _ => continue,
        };
        bindings.extend(
            overrides
                .keys(shortcut, defaults)
                .flat_map(native_binding_keys)
                .filter_map(|key| {
                    load_binding(&key, Box::new(action), None, cx).map(|binding| binding.for_menu())
                }),
        );
    }
    cx.clear_key_bindings();
    cx.bind_keys(bindings);
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct ShortcutBindings(
    #[serde(deserialize_with = "read_bindings")] BTreeMap<Shortcut, Option<String>>,
);

fn read_bindings<'de, D>(deserializer: D) -> Result<BTreeMap<Shortcut, Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let mut bindings = BTreeMap::deserialize(deserializer)?;
    bindings.remove(&Shortcut::Retired);
    Ok(bindings)
}

impl ShortcutBindings {
    pub fn history_yields_to_episodes(&self, action: Shortcut) -> bool {
        let episode = match action {
            Shortcut::Back if BACK == PREVIOUS_EPISODE => Shortcut::PreviousEpisode,
            Shortcut::Forward if FORWARD == NEXT_EPISODE => Shortcut::NextEpisode,
            _ => return false,
        };
        !self.is_modified(episode) && !self.is_modified(action)
    }

    fn application_context(&self, shortcut: &ApplicationShortcut) -> &'static str {
        if self.history_yields_to_episodes(shortcut.spec.0) {
            "Global && !EpisodeNavigation"
        } else {
            shortcut.context
        }
    }

    pub fn label(&self, action: Shortcut, os: OperatingSystem) -> Option<String> {
        let (_, _, defaults) = player_shortcuts()
            .chain(application_shortcuts())
            .find(|(id, _, _)| *id == action)?;
        self.keys(action, defaults).next().map(|key| display_key(key, os))
    }

    pub fn keys<'a>(&'a self, action: Shortcut, defaults: &'a [&str]) -> impl Iterator<Item = &'a str> {
        let custom = self.0.get(&action);
        let defaults = if custom.is_some() { &[] } else { defaults };
        let custom = custom.and_then(|key| key.as_deref());
        custom.into_iter().chain(
            defaults
                .iter()
                .copied()
                .filter(|key| !self.0.values().flatten().any(|custom| same_key(custom, key))),
        )
    }

    pub fn fixed_keys(&self, fixed: &FixedShortcut) -> impl Iterator<Item = &'static str> + '_ {
        let keys = fixed.keys;
        let overlapping = self
            .0
            .iter()
            .filter(|(action, _)| fixed.overlaps(**action))
            .filter_map(|(_, key)| key.as_deref())
            .collect::<Vec<_>>();
        keys.iter().copied().filter(move |key| {
            !overlapping
                .iter()
                .any(|custom| key.split_whitespace().any(|stroke| same_key(custom, stroke)))
        })
    }

    pub fn resolve(event: &Keystroke, cx: &App) -> Option<Shortcut> {
        let key = canonical_key(event)?;
        let bindings = &cx.global::<CurrentSettings>().0.shortcuts;
        player_shortcuts().find_map(|(action, _, defaults)| {
            bindings
                .keys(action, defaults)
                .any(|bound| bound == key)
                .then_some(action)
        })
    }

    pub fn conflict(&self, action: Shortcut, key: &str) -> Option<&'static str> {
        if action != Shortcut::PlayPause && same_key(key, PLAYBACK_SPACE) {
            return Some("播放／暂停");
        }
        if self
            .0
            .get(&action)
            .and_then(|assigned| assigned.as_deref())
            .is_some_and(|assigned| assigned == key)
        {
            return None;
        }
        let player = player_shortcuts().any(|(id, _, _)| id == action);
        FIXED
            .iter()
            .find_map(|fixed| {
                (fixed.overlaps(action)
                    && fixed
                        .keys
                        .iter()
                        .any(|bound| bound.split_whitespace().any(|stroke| same_key(key, stroke))))
                .then_some(fixed.label)
            })
            .or_else(|| {
                player_shortcuts()
                    .chain(application_shortcuts())
                    .find_map(|(other, label, defaults)| {
                        (other != action && self.keys(other, defaults).any(|bound| same_key(key, bound)))
                            .then_some(label)
                    })
            })
            .or_else(|| (!player && matches!(key, "space" | "enter")).then_some("激活当前控件"))
    }

    pub fn assign(&mut self, action: Shortcut, key: String) {
        let Some(key) = parsed_key(&key) else {
            return;
        };
        if player_shortcuts()
            .chain(application_shortcuts())
            .any(|(id, _, defaults)| {
                id == action && matches!(defaults, [default] if same_key(&key, default))
            })
        {
            self.reset(action);
        } else {
            self.0.insert(action, Some(key));
        }
    }

    pub fn is_modified(&self, action: Shortcut) -> bool {
        self.0.contains_key(&action)
    }

    pub fn unbind(&mut self, action: Shortcut) {
        self.0.insert(action, None);
    }

    pub fn reset(&mut self, action: Shortcut) {
        self.0.remove(&action);
    }

    pub fn is_default(&self) -> bool {
        self.0.is_empty()
    }

    pub fn normalize(&mut self) {
        let mut used = BTreeSet::new();
        self.0 = mem::take(&mut self.0)
            .into_iter()
            .filter_map(|(action, raw)| {
                let Some(raw) = raw else {
                    return Some((action, None));
                };
                let key = parsed_key(&raw)?;
                (!matches!(key.as_str(), DISMISS | "tab" | "shift-tab")
                    && !same_key(&key, COPY)
                    && (action == Shortcut::PlayPause || !same_key(&key, PLAYBACK_SPACE))
                    && used.insert(key.clone()))
                .then_some((action, Some(key)))
            })
            .collect();
    }
}

pub fn display_key(key: &str, os: OperatingSystem) -> String {
    key.split_whitespace()
        .map(|key| match key {
            DISMISS => "Esc".into(),
            "shift-/" => "?".into(),
            _ => Keystroke::parse_with_os(key, os)
                .map(|stroke| stroke.display(os).to_string())
                .unwrap_or_else(|_| key.to_owned()),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

const HOST_OS: OperatingSystem = if cfg!(target_os = "macos") {
    OperatingSystem::Mac
} else {
    OperatingSystem::Linux
};

fn parsed_key(key: &str) -> Option<String> {
    canonical_key(&Keystroke::parse_with_os(key, HOST_OS).ok()?)
}

fn same_key(key: &str, other: &str) -> bool {
    key == other || parsed_key(other).is_some_and(|other| other == key)
}

pub fn canonical_key(event: &Keystroke) -> Option<String> {
    if event.is_modifier_key() || event.key.is_empty() || event.key.contains(char::is_whitespace) {
        return None;
    }
    let name = key_name(event);
    let alias = SHIFTED_DEFAULTS
        .iter()
        .find_map(|&(symbol, number)| (name == symbol).then_some(number));
    let mut key = Keystroke {
        key: alias.unwrap_or(name).to_owned(),
        modifiers: event.modifiers,
        key_char: None,
    };
    key.modifiers.shift |= alias.is_some();
    Some(key.unparse(OperatingSystem::Mac))
}

const SHIFTED_DEFAULTS: &[(&str, &str)] = &[("!", "1"), ("@", "2"), ("?", "/"), ("|", "\\"), ("+", "=")];

fn native_binding_keys(key: &str) -> impl Iterator<Item = String> {
    let alias = Keystroke::parse_with_os(key, HOST_OS).ok().and_then(|mut stroke| {
        let shifted = stroke.modifiers.shift;
        let alias = SHIFTED_DEFAULTS.iter().find_map(|&(symbol, key)| {
            let (source, target) = if shifted { (key, symbol) } else { (symbol, key) };
            (stroke.key == source).then_some(target)
        })?;
        stroke.key = alias.to_owned();
        stroke.modifiers.shift = !shifted;
        Some(stroke.unparse(OperatingSystem::Mac))
    });
    std::iter::once(key.to_owned()).chain(alias)
}

fn key_name(event: &Keystroke) -> &str {
    match event.key.as_str() {
        "comma" => ",",
        "period" => ".",
        "bracketleft" | "【" => "[",
        "bracketright" | "】" => "]",
        key => key,
    }
}

pub fn release_key(event: &Keystroke) -> &str {
    match key_name(event) {
        "!" => "1",
        "@" => "2",
        "#" => "3",
        "$" => "4",
        "%" => "5",
        "^" => "6",
        "&" => "7",
        "*" => "8",
        "(" => "9",
        ")" => "0",
        "<" => ",",
        ">" => ".",
        "{" => "[",
        "}" => "]",
        ":" => ";",
        "\"" => "'",
        "?" => "/",
        "_" => "-",
        "+" => "=",
        "~" => "`",
        "|" => "\\",
        key => key,
    }
}

pub fn dismiss_key(event: &Keystroke) -> bool {
    event.key == DISMISS && !event.modifiers.modified()
}

pub fn has_context(window: &Window, name: &str) -> bool {
    window.context_stack().iter().any(|context| context.contains(name))
}

#[cfg(test)]
mod tests {
    use gpui_kit::KeyContext;

    use super::*;

    #[cfg(target_os = "macos")]
    #[test]
    fn native_player_menu_binding_does_not_take_over_the_player_key() {
        let action = MenuAction::Theater;
        let key = Keystroke::parse("t").unwrap();
        let keymap = gpui_kit::Keymap::new(vec![KeyBinding::new("t", action, None).for_menu()]);

        let binding = keymap.bindings_for_action(&action).next().unwrap();
        assert_eq!(binding.keystrokes()[0].key(), "t");
        assert_eq!(binding.match_keystrokes(&[key]), None);
    }

    #[test]
    fn interface_zoom_accepts_plus_in_both_forms() {
        let physical = parsed_key("secondary-shift-=").unwrap();
        assert_eq!(parsed_key("secondary-+"), Some(physical.clone()));
        assert!(native_binding_keys("secondary-+").any(|key| key == physical));
    }

    #[test]
    fn episode_shortcuts_keep_plain_brackets_and_respect_overrides() {
        for (episode, symbol, alias) in [
            (Shortcut::PreviousEpisode, "[", "【"),
            (Shortcut::NextEpisode, "]", "】"),
        ] {
            let (_, _, defaults) = player_shortcuts().find(|s| s.0 == episode).unwrap();
            let modified = parsed_key(&format!("secondary-{symbol}")).unwrap();
            assert_eq!(parsed_key(&format!("secondary-{alias}")), Some(modified.clone()));
            let mut bindings = ShortcutBindings::default();
            assert_eq!(
                bindings.keys(episode, defaults).collect::<Vec<_>>(),
                [modified.as_str(), symbol]
            );
            bindings.assign(episode, "shift-n".into());
            assert_eq!(bindings.keys(episode, defaults).collect::<Vec<_>>(), ["shift-n"]);
            bindings.unbind(episode);
            assert!(bindings.keys(episode, defaults).next().is_none());
        }
    }

    #[test]
    fn history_yields_only_to_an_active_episode_binding() {
        for (history, episode) in [
            (Shortcut::Back, Shortcut::PreviousEpisode),
            (Shortcut::Forward, Shortcut::NextEpisode),
        ] {
            let action = APPLICATION.iter().find(|s| s.spec.0 == history).unwrap();
            let global = KeyContext::parse("Global").unwrap();
            let audio = KeyContext::parse("Global Settings EpisodeNavigation").unwrap();
            let video = KeyContext::parse("PlayerControls EpisodeNavigation").unwrap();
            let mut bindings = ShortcutBindings::default();
            let predicate = context_predicate(bindings.application_context(action), false);
            assert!(predicate.depth_of(std::slice::from_ref(&global)).is_some());
            assert_eq!(
                predicate.depth_of(std::slice::from_ref(&audio)).is_none(),
                cfg!(target_os = "macos")
            );
            assert_eq!(predicate.depth_of(&[global, video]).is_none(), cfg!(target_os = "macos"));
            bindings.unbind(episode);
            let predicate = context_predicate(bindings.application_context(action), false);
            assert!(predicate.depth_of(&[audio]).is_some());
        }
    }

    #[test]
    fn grid_bindings_yield_to_inputs_and_menus_at_any_depth() {
        let grid = context_predicate("Grid", true);
        let global = context_predicate("Global", false);
        let mut stack = ["Root", "Global", "Grid"]
            .map(|context| KeyContext::parse(context).unwrap())
            .to_vec();
        assert!(grid.depth_of(&stack).is_some());
        stack.push(KeyContext::parse("Input mode=editor").unwrap());
        assert!(grid.depth_of(&stack).is_none());
        assert!(global.depth_of(&stack).is_some());
        stack.pop();
        stack.push(KeyContext::parse("PopupMenu").unwrap());
        assert!(grid.depth_of(&stack).is_none());
        assert!(global.depth_of(&stack).is_none());
    }

    #[test]
    fn player_pane_bindings_protect_text_and_keep_danmaku_style_in_its_composer() {
        let predicate = |key| {
            let (_, context, protect_input) = FIXED
                .iter()
                .find(|fixed| fixed.keys.contains(&key))
                .and_then(FixedShortcut::binding)
                .unwrap();
            context_predicate(context, protect_input)
        };
        let can_move = predicate("ctrl-up");
        let can_seek = predicate("shift-left");
        let can_compose = predicate("/");
        let can_style = predicate("secondary-t");
        let context = |name| KeyContext::parse(name).unwrap();
        let page = [context("Global PlayerPage"), context("VideoPage")];
        let mut stack = page.to_vec();
        stack.push(context("CommentList PlayerLists"));
        for predicate in [&can_move, &can_seek, &can_compose] {
            assert!(predicate.depth_of(&stack).is_some());
        }
        stack.push(context("Input"));
        for predicate in [&can_move, &can_seek, &can_compose, &can_style] {
            assert!(predicate.depth_of(&stack).is_none());
        }

        stack = page.to_vec();
        stack.extend([context("PlayerControls"), context("DanmakuInput"), context("Input")]);
        assert!(can_style.depth_of(&stack).is_some());
        assert!(can_seek.depth_of(&stack).is_none());
        stack.push(context("PopoverContent"));
        assert!(can_style.depth_of(&stack).is_none());
    }

    #[test]
    fn comment_recommendations_override_sidebar_focus_only_in_player_comments() {
        let pane = |direction| {
            FIXED.iter().find(|fixed| matches!(fixed.scope, FixedScope::PlayerPanes(target) if target == direction)).unwrap()
        };
        let predicate = |fixed: &FixedShortcut| {
            let (_, context, protect_input) = fixed.binding().unwrap();
            context_predicate(context, protect_input)
        };
        let recommendations = pane(MovePlayerPane::Recommendations);
        assert!(recommendations.keys.contains(&"ctrl-right"));
        assert_eq!(recommendations.keys.contains(&"cmd-right"), cfg!(target_os = "macos"));
        let jump = predicate(recommendations);
        let right = predicate(pane(MovePlayerPane::Right));
        let mut stack = vec![KeyContext::parse("VideoPage").unwrap()];
        assert!(jump.depth_of(&stack).is_none());
        stack.push(KeyContext::parse("CommentList PlayerLists").unwrap());
        assert!(jump.depth_of(&stack).unwrap() > right.depth_of(&stack).unwrap());
        stack.push(KeyContext::parse("Input").unwrap());
        assert!(jump.depth_of(&stack).is_none());
        assert!(jump.depth_of(&[KeyContext::parse("CommentList").unwrap()]).is_none());
    }

    #[test]
    fn sidebar_section_keys_take_precedence_inside_the_sidebar() {
        let page = KeyContext::parse("VideoPage").unwrap();
        let sidebar = KeyContext::parse("RightSidebar PlayerLists").unwrap();
        let input = KeyContext::parse("Input").unwrap();
        for (section, keys) in [
            (SidebarSection::Playlist, ["ctrl-up", "ctrl-k"]),
            (SidebarSection::Recommendations, ["ctrl-down", "ctrl-j"]),
        ] {
            for key in keys {
                let predicate = |matches_scope: fn(FixedScope) -> bool| {
                    let (_, context, protect_input) = FIXED
                        .iter()
                        .find(|fixed| fixed.keys.contains(&key) && matches_scope(fixed.scope))
                        .and_then(FixedShortcut::binding)
                        .unwrap();
                    context_predicate(context, protect_input)
                };
                let jump = FIXED
                    .iter()
                    .find(|fixed| {
                        fixed.keys.contains(&key)
                            && matches!(fixed.scope, FixedScope::SidebarSections(target) if target == section)
                    })
                    .and_then(FixedShortcut::binding)
                    .unwrap();
                let jump = context_predicate(jump.1, jump.2);
                let move_pane = predicate(|scope| matches!(scope, FixedScope::PlayerPanes(_)));
                assert!(jump.depth_of(std::slice::from_ref(&page)).is_none());
                let stack = [page.clone(), sidebar.clone()];
                let move_depth = move_pane.depth_of(&stack).unwrap();
                assert!(jump.depth_of(&stack).is_some_and(|depth| depth > move_depth));
                let stack = [page.clone(), sidebar.clone(), input.clone()];
                assert!(jump.depth_of(&stack).is_none());
            }
        }
    }

    #[test]
    fn comment_replies_do_not_take_playback_space() {
        let fixed = FIXED
            .iter()
            .find(|fixed| matches!(fixed.scope, FixedScope::CommentReplies))
            .unwrap();
        let (action, context, protect_input) = fixed.binding().unwrap();
        assert!(action.partial_eq(&CommentCommand::ToggleReplies));
        assert_eq!(fixed.keys, &["shift-enter"]);
        assert!(!fixed.overlaps(Shortcut::PlayPause));

        let predicate = context_predicate(context, protect_input);
        let comments = KeyContext::parse("CommentList PlayerLists").unwrap();
        assert!(predicate.depth_of(std::slice::from_ref(&comments)).is_none());
        let mut with_replies = comments;
        with_replies.add(COMMENT_REPLIES_CONTEXT);
        assert!(predicate.depth_of(std::slice::from_ref(&with_replies)).is_some());
        for blocked in ["Input", "PopoverContent"] {
            let stack = [with_replies.clone(), KeyContext::parse(blocked).unwrap()];
            assert!(predicate.depth_of(&stack).is_none());
        }
    }

    #[test]
    fn space_does_not_open_a_popover_on_a_playback_page() {
        let bindings = gpui_kit::Keymap::new(vec![
            KeyBinding::new(
                PLAYBACK_SPACE,
                gpui_kit::base::actions::Confirm { secondary: false },
                Some("Popover"),
            ),
            KeyBinding::new(PLAYBACK_SPACE, gpui_kit::NoAction, Some(PLAYBACK_POPOVER)),
        ]);
        let space = [Keystroke::parse(PLAYBACK_SPACE).unwrap()];
        let popover = KeyContext::parse("Popover").unwrap();
        let player = KeyContext::parse("Global PlayerPage").unwrap();
        assert!(
            !bindings
                .bindings_for_input(&space, std::slice::from_ref(&popover))
                .0
                .is_empty()
        );
        assert!(bindings.bindings_for_input(&space, &[player, popover]).0.is_empty());
    }

    #[test]
    fn danmaku_send_binding_matches_at_the_focused_input_depth() {
        let (action, context, protect_input) = SEND_DANMAKU_SHORTCUT.binding().unwrap();
        assert!(action.partial_eq(&SendDanmaku));
        assert_eq!(SEND_DANMAKU_SHORTCUT.keys, &["ctrl-enter"]);

        let predicate = context_predicate(context, protect_input);
        let player = KeyContext::parse("PlayerControls").unwrap();
        let composer = KeyContext::parse(DANMAKU_INPUT_CONTEXT).unwrap();
        let input = KeyContext::parse("Input").unwrap();
        let popover = KeyContext::parse("PopoverContent").unwrap();
        assert!(predicate.depth_of(&[player.clone(), input.clone()]).is_none());
        assert!(predicate.depth_of(&[player.clone(), composer.clone()]).is_none());
        assert_eq!(
            predicate.depth_of(&[player.clone(), composer.clone(), input.clone()]),
            Some(3)
        );
        assert!(predicate.depth_of(&[player, composer, input, popover]).is_none());
    }

    #[test]
    fn comment_send_keys_match_only_the_composer() {
        let fixed = FIXED
            .iter()
            .find(|fixed| matches!(fixed.scope, FixedScope::CommentInput))
            .unwrap();
        let (action, context, protect_input) = fixed.binding().unwrap();
        assert!(action.partial_eq(&SendComment));
        #[cfg(target_os = "macos")]
        assert_eq!(fixed.keys, &["ctrl-enter", "cmd-enter"]);
        #[cfg(not(target_os = "macos"))]
        assert_eq!(fixed.keys, &["ctrl-enter"]);

        let predicate = context_predicate(context, protect_input);
        let comments = KeyContext::parse("CommentList PlayerLists").unwrap();
        let input = KeyContext::parse("Input").unwrap();
        let composer = KeyContext::parse(COMMENT_INPUT_CONTEXT).unwrap();
        let popover = KeyContext::parse("PopoverContent").unwrap();
        assert!(predicate.depth_of(&[comments.clone(), input.clone()]).is_none());
        assert!(
            predicate
                .depth_of(&[comments.clone(), composer.clone(), input.clone()])
                .is_some()
        );
        assert!(predicate.depth_of(&[comments, composer, input, popover]).is_none());
    }

    #[test]
    fn fifth_primary_shortcut_has_the_platform_navigation_modifier() {
        let (shortcut, _, keys) = application_shortcuts()
            .find(|(shortcut, _, _)| *shortcut == Shortcut::FifthPrimary)
            .unwrap();
        assert_eq!(shortcut.primary_position(), Some(PrimaryNavigationPosition::Fifth),);
        let [key] = keys else {
            panic!("expected one default binding");
        };
        for (os, native) in [(OperatingSystem::Mac, "cmd-5"), (OperatingSystem::Linux, "ctrl-5")] {
            assert_eq!(
                Keystroke::parse_with_os(key, os).unwrap(),
                Keystroke::parse_with_os(native, os).unwrap()
            );
        }
    }

    #[test]
    fn disabled_bindings_roundtrip_and_reset_to_defaults() {
        let mut bindings = ShortcutBindings::default();
        bindings.unbind(Shortcut::Help);
        assert!(bindings.is_modified(Shortcut::Help));
        assert_eq!(serde_json::to_string(&bindings).unwrap(), r#"{"help":null}"#);

        let mut bindings: ShortcutBindings = serde_json::from_str(r#"{"help":null}"#).unwrap();
        bindings.normalize();
        assert!(bindings.is_modified(Shortcut::Help));
        assert_eq!(bindings.keys(Shortcut::Help, &["shift-/"]).next(), None);

        bindings.reset(Shortcut::Help);
        assert!(!bindings.is_modified(Shortcut::Help));
        assert_eq!(bindings.keys(Shortcut::Help, &["shift-/"]).next(), Some("shift-/"));
    }

    #[test]
    fn recording_the_sole_default_clears_a_legacy_override() {
        let mut bindings: ShortcutBindings =
            serde_json::from_str(r#"{"home":"alt-h","skip_or_compose":"y","mute":null}"#).unwrap();
        bindings.normalize();
        assert_eq!(bindings.keys(Shortcut::FirstPrimary, &["secondary-1"]).next(), Some("alt-h"));
        assert_eq!(bindings.keys(Shortcut::ComposeDanmaku, &["/"]).next(), Some("y"));

        bindings.assign(Shortcut::FirstPrimary, "secondary-1".to_owned());
        bindings.assign(Shortcut::Mute, "m".to_owned());
        assert!(!bindings.is_modified(Shortcut::FirstPrimary));
        assert!(!bindings.is_modified(Shortcut::Mute));
        assert_eq!(serde_json::to_string(&bindings).unwrap(), r#"{"compose_danmaku":"y"}"#);
    }

    #[test]
    fn saved_bindings_take_priority_over_new_defaults() {
        let mut bindings: ShortcutBindings = serde_json::from_str(
            r#"{"refresh_recommendations":"h","triple_or_refresh":"y","mute":"space"}"#,
        )
        .unwrap();
        bindings.normalize();
        assert_eq!(
            bindings
                .keys(Shortcut::RefreshPage, &["secondary-r"])
                .collect::<Vec<_>>(),
            ["h"]
        );
        assert_eq!(bindings.keys(Shortcut::Like, &["q"]).collect::<Vec<_>>(), ["y"]);
        assert_eq!(
            bindings.keys(Shortcut::PlayPause, &[PLAYBACK_SPACE]).next(),
            Some(PLAYBACK_SPACE)
        );
        assert_eq!(bindings.keys(Shortcut::Mute, &["m"]).next(), Some("m"));
        let grid_left = FIXED
            .iter()
            .find(|fixed| matches!(fixed.scope, FixedScope::Grid(GridCommand::Left)))
            .unwrap();
        assert_eq!(bindings.fixed_keys(grid_left).collect::<Vec<_>>(), ["left"]);
    }

    #[test]
    fn player_sidebar_keeps_default_key_and_saved_override() {
        let (_, _, defaults) = player_shortcuts()
            .find(|(shortcut, _, _)| *shortcut == Shortcut::PlayerSidebar)
            .unwrap();
        assert_eq!(defaults, &["b"]);

        let saved = r#"{"fullscreen_sidebar":"shift-b"}"#;
        let bindings: ShortcutBindings = serde_json::from_str(saved).unwrap();
        assert_eq!(bindings.keys(Shortcut::PlayerSidebar, defaults).next(), Some("shift-b"));
        assert_eq!(serde_json::to_string(&bindings).unwrap(), saved);
    }

    #[test]
    fn retired_bindings_release_keys_without_discarding_other_overrides() {
        for retired in [
            "in_app_fullscreen",
            "player_sidebar",
            "toggle_right_sidebar",
            "rate_double",
            "follow",
            "reload_video",
        ] {
            let saved = format!(r#"{{"{retired}":"s","mute":"b"}}"#);
            let bindings: ShortcutBindings = serde_json::from_str(&saved).unwrap();
            assert_eq!(bindings.keys(Shortcut::Screenshot, &["s"]).next(), Some("s"));
            assert_eq!(serde_json::to_string(&bindings).unwrap(), r#"{"mute":"b"}"#);
        }
    }
}
