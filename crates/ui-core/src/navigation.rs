use app_core::{
    messages::NoticeKind,
    pgc_browse::{BrowseKind, FilmCategory},
};
use gpui_kit::{Window, WindowId, assets::IconName};
use serde::{Deserialize, Serialize};

use crate::preferences::{NavigationLayout, NavigationPrefs};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Destination {
    Home,
    Search,
    Dynamics,
    Live,
    Anime,
    Film,
    Messages,
    Me,
    Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrimaryNavigationPosition {
    First,
    Second,
    Third,
    Fourth,
    Fifth,
}

impl PrimaryNavigationPosition {
    pub const ALL: [Self; 5] = [Self::First, Self::Second, Self::Third, Self::Fourth, Self::Fifth];

    pub fn destination(self, navigation: &NavigationPrefs) -> Option<Destination> {
        navigation.primary_destinations().nth(self as usize)
    }

    pub fn of(destination: Destination, navigation: &NavigationPrefs) -> Option<Self> {
        navigation
            .primary_destinations()
            .zip(Self::ALL)
            .find_map(|(item, position)| (item == destination).then_some(position))
    }
}

impl NavigationPrefs {
    pub fn sidebar_tools(&self) -> impl Iterator<Item = Destination> + '_ {
        self.destinations
            .iter()
            .filter(|entry| entry.item == Destination::Messages && entry.visible)
            .map(|entry| entry.item)
            .chain([Destination::Settings, Destination::Me])
    }

    pub fn primary_destinations(&self) -> impl Iterator<Item = Destination> + '_ {
        self.destinations
            .iter()
            .filter(|entry| entry.visible && entry.item.reorderable_in(NavigationLayout::Sidebar))
            .map(|entry| entry.item)
    }
}

impl Destination {
    const MENU: [(Self, &'static str, IconName); 9] = [
        (Self::Home, "首页", IconName::House),
        (Self::Search, "搜索", IconName::Search),
        (Self::Dynamics, "动态", IconName::Activity),
        (Self::Live, "直播", IconName::Antenna),
        (Self::Anime, "番剧", IconName::Tv),
        (Self::Film, "影视", IconName::Clapperboard),
        (Self::Messages, "消息", IconName::Bell),
        (Self::Me, "我的", IconName::CircleUser),
        (Self::Settings, "设置", IconName::Settings),
    ];

    pub const ALL: [Self; 9] = [
        Self::MENU[0].0,
        Self::MENU[1].0,
        Self::MENU[2].0,
        Self::MENU[3].0,
        Self::MENU[4].0,
        Self::MENU[5].0,
        Self::MENU[6].0,
        Self::MENU[7].0,
        Self::MENU[8].0,
    ];

    pub const fn label(self) -> &'static str {
        Self::MENU[self as usize].1
    }

    pub fn icon(self) -> IconName {
        Self::MENU[self as usize].2
    }

    pub fn can_start(self) -> bool {
        !matches!(self, Self::Messages | Self::Settings)
    }

    pub fn is_fixed(self) -> bool {
        matches!(self, Self::Me | Self::Settings)
    }

    pub fn editable_in(self, layout: NavigationLayout) -> bool {
        !self.is_fixed() && (layout == NavigationLayout::Bottom || self != Self::Search)
    }

    pub fn reorderable_in(self, layout: NavigationLayout) -> bool {
        self.editable_in(layout) && (layout == NavigationLayout::Bottom || self != Self::Messages)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeTab {
    #[default]
    Recommend,
    Popular,
    Ranking,
    Weekly,
    Classics,
}

impl HomeTab {
    pub const ALL: [Self; 5] = [
        Self::Recommend,
        Self::Popular,
        Self::Ranking,
        Self::Weekly,
        Self::Classics,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Recommend => "推荐",
            Self::Popular => "热门",
            Self::Ranking => "排行榜",
            Self::Weekly => "每周必看",
            Self::Classics => "入站必刷",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FeedTab {
    #[default]
    All,
    Video,
    TextAndImage,
    Forward,
    Pgc,
}

impl FeedTab {
    pub const TABS: [(Self, &'static str); 5] = [
        (Self::All, "全部"),
        (Self::Video, "投稿"),
        (Self::TextAndImage, "图文"),
        (Self::Forward, "转发"),
        (Self::Pgc, "番剧"),
    ];

    pub fn source(self) -> app_core::dynamics::Source {
        use app_core::dynamics::Source;
        match self {
            Self::All => Source::All,
            Self::Video => Source::Video,
            Self::TextAndImage => Source::TextAndImage,
            Self::Forward => Source::Forward,
            Self::Pgc => Source::Pgc,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Library {
    History,
    WatchLater,
    Favorites,
    Subscriptions,
    Offline,
}

impl Library {
    pub const ALL: [Self; 5] = [
        Self::History,
        Self::WatchLater,
        Self::Favorites,
        Self::Subscriptions,
        Self::Offline,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::History => "观看记录",
            Self::WatchLater => "稍后再看",
            Self::Favorites => "我的收藏",
            Self::Subscriptions => "我的订阅",
            Self::Offline => "离线缓存",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::History => IconName::ListVideo,
            Self::WatchLater => IconName::Clock,
            Self::Favorites => IconName::Star,
            Self::Subscriptions => IconName::Bookmark,
            Self::Offline => IconName::Download,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MineTab {
    Media,
    Library(Library),
    Profile,
    Connections,
    Blacklist,
}

impl MineTab {
    pub fn all() -> impl Iterator<Item = Self> {
        [Self::Media, Self::Library(Library::Favorites), Self::Profile].into_iter()
    }

    pub fn primary(self) -> Self {
        match self {
            Self::Connections | Self::Blacklist => Self::Profile,
            Self::Library(Library::Subscriptions) => Self::Library(Library::Favorites),
            Self::Library(Library::History | Library::WatchLater | Library::Offline) => Self::Media,
            tab => tab,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Library(Library::Favorites) => "收藏",
            Self::Library(Library::Subscriptions) => "订阅",
            Self::Library(Library::Offline) => "离线",
            Self::Library(item) => item.label(),
            Self::Media => "媒体库",
            Self::Profile => "空间",
            Self::Connections => "关注与粉丝",
            Self::Blacklist => "屏蔽与黑名单",
        }
    }

    pub fn icon(self) -> IconName {
        match self {
            Self::Media => IconName::ListVideo,
            Self::Library(item) => item.icon(),
            Self::Profile => IconName::CircleUser,
            Self::Connections => IconName::Users,
            Self::Blacklist => IconName::Shield,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum MessageTab {
    Inbox,
    Notices(NoticeKind),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Page {
    Home(HomeTab),
    Section(Destination),
    Mine(MineTab),
    Messages(MessageTab),
    Settings(SettingsSection),
}

impl Page {
    pub fn pgc_kind(self) -> Option<BrowseKind> {
        match self {
            Self::Section(Destination::Anime) => Some(BrowseKind::Anime),
            Self::Section(Destination::Film) => Some(BrowseKind::Film),
            _ => None,
        }
    }
    pub fn destination(self) -> Destination {
        match self {
            Self::Home(_) => Destination::Home,
            Self::Section(destination) => destination,
            Self::Mine(_) => Destination::Me,
            Self::Messages(_) => Destination::Messages,
            Self::Settings(_) => Destination::Settings,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Hash, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SettingsSection {
    Appearance,
    Playback,
    Danmaku,
    Subtitles,
    Content,
    #[default]
    Accounts,
    General,
    Shortcuts,
    NetworkData,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub enum SettingsCategory {
    Appearance,
    Viewing,
    Content,
    Accounts,
    System,
}

impl SettingsCategory {
    pub const ALL: [Self; 5] = [
        Self::Accounts,
        Self::Appearance,
        Self::Viewing,
        Self::Content,
        Self::System,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Appearance => "外观",
            Self::Viewing => "观看",
            Self::Content => "内容",
            Self::Accounts => "账号",
            Self::System => "系统",
        }
    }

    pub fn tabs(self) -> &'static [SettingsSection] {
        use SettingsSection as Section;
        match self {
            Self::Appearance => &[],
            Self::Viewing => &[Section::Playback, Section::Danmaku, Section::Subtitles],
            Self::Content => &[],
            Self::Accounts => &[],
            Self::System => &[Section::General, Section::Shortcuts, Section::NetworkData],
        }
    }

    pub fn target(self, active: SettingsSection) -> SettingsSection {
        if active.category() == self {
            active
        } else if self == Self::Accounts {
            SettingsSection::Accounts
        } else if self == Self::Content {
            SettingsSection::Content
        } else {
            self.tabs().first().copied().unwrap_or(SettingsSection::Appearance)
        }
    }
}

impl SettingsSection {
    pub fn category(self) -> SettingsCategory {
        match self {
            Self::Appearance => SettingsCategory::Appearance,
            Self::Playback | Self::Danmaku | Self::Subtitles => SettingsCategory::Viewing,
            Self::Content => SettingsCategory::Content,
            Self::Accounts => SettingsCategory::Accounts,
            Self::General | Self::NetworkData | Self::Shortcuts => SettingsCategory::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Appearance => self.category().label(),
            Self::Playback => "播放",
            Self::Danmaku => "弹幕",
            Self::Subtitles => "字幕",
            Self::Content => self.category().label(),
            Self::Accounts => self.category().label(),
            Self::General => "通用",
            Self::Shortcuts => "快捷键",
            Self::NetworkData => "网络与数据",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct VisitKey {
    pub window: WindowId,
    pub id: u64,
}

impl VisitKey {
    pub fn new(window: &Window, id: u64) -> Self {
        Self { window: window.window_handle().window_id(), id }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BrowseSubpage {
    Live(LiveTab),
    Anime(PgcMode),
    Film(FilmTab),
}

impl BrowseSubpage {
    pub fn page(self) -> Page {
        match self {
            Self::Live(_) => Page::Section(Destination::Live),
            Self::Anime(_) => Page::Section(Destination::Anime),
            Self::Film(_) => Page::Section(Destination::Film),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LiveTab {
    #[default]
    Area,
    Hot,
    Following,
}

impl LiveTab {
    pub const TABS: [(Self, &'static str); 3] =
        [(Self::Area, "全部分区"), (Self::Hot, "热门"), (Self::Following, "关注")];

    pub fn empty_text(self) -> &'static str {
        match self {
            Self::Hot => "暂无热门直播",
            Self::Following => "关注的主播暂未开播",
            Self::Area => "当前分区暂无直播",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PgcMode {
    Cards(PgcCardList),
    Schedule,
}

impl PgcMode {
    pub const ANIME_TABS: [(Self, &'static str); 4] = [
        (Self::Cards(PgcCardList::Recommendations), "精选"),
        (Self::Cards(PgcCardList::Follows), "我的追番"),
        (Self::Schedule, "时间表"),
        (Self::Cards(PgcCardList::Index), "全部番剧"),
    ];
}

impl Default for PgcMode {
    fn default() -> Self {
        Self::Cards(PgcCardList::Recommendations)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PgcCardList {
    Recommendations,
    Follows,
    Index,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FilmTab {
    Featured,
    Following,
    Category(FilmCategory),
}

impl FilmTab {
    pub const DEFAULT_CATEGORY: FilmCategory = FilmCategory::Movie;

    pub fn tabs(category: FilmCategory) -> [(Self, &'static str); 3] {
        [
            (Self::Featured, "精选"),
            (Self::Following, "我的追剧"),
            (Self::Category(category), "全部影视"),
        ]
    }

    pub const CATEGORIES: [FilmCategory; 4] = [
        FilmCategory::Movie,
        FilmCategory::Series,
        FilmCategory::Documentary,
        FilmCategory::Variety,
    ];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_open_on_accounts_first_in_the_toolbar() {
        assert_eq!(SettingsSection::default(), SettingsSection::Accounts);
        assert_eq!(
            SettingsCategory::ALL.map(SettingsCategory::label),
            ["账号", "外观", "观看", "内容", "系统"]
        );
    }

    #[test]
    fn sidebar_places_messages_above_settings_regardless_of_saved_order() {
        let mut prefs: NavigationPrefs = serde_json::from_str(
            r#"{"destinations":[{"item":"settings","visible":true},{"item":"messages","visible":true}]}"#,
        ).unwrap();
        assert_eq!(
            prefs.sidebar_tools().collect::<Vec<_>>(),
            [Destination::Messages, Destination::Settings, Destination::Me]
        );
        assert_eq!(prefs.editable_destinations().last().unwrap().item, Destination::Messages);
        assert_eq!(PrimaryNavigationPosition::of(Destination::Messages, &prefs), None);
        prefs.toggle_destination(Destination::Messages);
        assert_eq!(
            prefs.sidebar_tools().collect::<Vec<_>>(),
            [Destination::Settings, Destination::Me]
        );
        prefs.toggle_destination(Destination::Messages);
        assert_eq!(prefs.sidebar_tools().next(), Some(Destination::Messages));
    }

    #[test]
    fn fifth_primary_position_follows_the_visible_sidebar_order() {
        let mut navigation = NavigationPrefs::default();
        assert_eq!(
            navigation.primary_destinations().collect::<Vec<_>>(),
            [
                Destination::Home,
                Destination::Dynamics,
                Destination::Live,
                Destination::Anime,
                Destination::Film,
            ],
        );
        let fifth = PrimaryNavigationPosition::Fifth;
        assert_eq!(fifth.destination(&navigation), Some(Destination::Film));
        assert_eq!(PrimaryNavigationPosition::of(Destination::Film, &navigation), Some(fifth),);

        navigation.move_destination(Destination::Home, Destination::Film);
        assert_eq!(fifth.destination(&navigation), Some(Destination::Home));

        navigation.toggle_destination(Destination::Home);
        assert_eq!(fifth.destination(&navigation), None);
        assert_eq!(
            PrimaryNavigationPosition::of(Destination::Film, &navigation),
            Some(PrimaryNavigationPosition::Fourth),
        );
    }
}
