use super::Section;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Card {
    Privacy,
    Cloud,
    ShortcutGroups,
    Theme,
    Wallpaper,
    Layout,
    Navigation,
    PlaybackBehavior,
    AutoSkip,
    PlaybackQuality,
    Enhancement,
    Subtitles,
    SubtitleStyle,
    DanmakuDefaults,
    DanmakuFilters,
    SystemMedia,
    Recommendations,
    Comments,
    Filters,
    WindowAndSystem,
    AboutAndUpdates,
    Diagnostics,
    Network,
    Storage,
    BackupAndReset,
}

impl Card {
    pub(super) fn section(self) -> Section {
        match self {
            Self::Privacy | Self::Cloud => Section::Accounts,
            Self::ShortcutGroups => Section::Shortcuts,
            Self::Theme | Self::Wallpaper | Self::Layout | Self::Navigation => Section::Appearance,
            Self::PlaybackBehavior
            | Self::AutoSkip
            | Self::PlaybackQuality
            | Self::Enhancement
            | Self::SystemMedia => Section::Playback,
            Self::Subtitles | Self::SubtitleStyle => Section::Subtitles,
            Self::DanmakuDefaults | Self::DanmakuFilters => Section::Danmaku,
            Self::Recommendations | Self::Comments | Self::Filters => Section::Content,
            Self::WindowAndSystem | Self::AboutAndUpdates | Self::Diagnostics => Section::General,
            Self::Network | Self::Storage | Self::BackupAndReset => Section::NetworkData,
        }
    }

    pub(super) fn visible_in(self, selected: Section) -> bool {
        self.section() == selected
    }

    pub(super) fn matches_location(self, query: &str) -> bool {
        let section = self.section();
        if section.category().label() == query || section.label() == query {
            return true;
        }
        let group = match self {
            Self::Privacy => "隐私",
            Self::Navigation => "导航",
            Self::Network => "网络",
            Self::Storage | Self::BackupAndReset => "数据",
            _ => section.label(),
        };
        group.contains(query)
    }

    pub(super) fn heading(self) -> &'static str {
        match self {
            Self::Privacy => "隐私与消息入口",
            Self::Cloud => "B 站云端设置",
            Self::ShortcutGroups => "快捷键分组",
            Self::Theme => "主题与配色",
            Self::Wallpaper => "背景壁纸",
            Self::Layout => "排版与布局",
            Self::Navigation => "导航",
            Self::PlaybackBehavior => "播放与交互",
            Self::AutoSkip => "自动跳过",
            Self::Subtitles => "策略",
            Self::SubtitleStyle => "样式与预览",
            Self::DanmakuDefaults => "显示与样式",
            Self::DanmakuFilters => "过滤与屏蔽",
            Self::PlaybackQuality => "画质与音质",
            Self::Enhancement => "画面增强",
            Self::SystemMedia => "系统音频与媒体控制",
            Self::Recommendations => "推荐与搜索",
            Self::Comments => "评论与互动",
            Self::Filters => "屏蔽与过滤",
            Self::WindowAndSystem => "窗口与系统",
            Self::AboutAndUpdates => "关于与更新",
            Self::Diagnostics => "诊断",
            Self::Network => "网络连接",
            Self::Storage => "缓存与存储",
            Self::BackupAndReset => "备份与重置",
        }
    }

    pub(super) fn note(self) -> Option<&'static str> {
        match self {
            Self::DanmakuDefaults => Some("播放器弹幕设置面板中的调整只影响当前分 P。"),
            Self::Enhancement => Some("放大时启用超分，持续掉帧时自动降级"),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_cards_share_one_page() {
        for card in [Card::Recommendations, Card::Comments, Card::Filters] {
            assert!(card.visible_in(Section::Content));
            assert!(card.matches_location("内容"));
            assert!(!card.visible_in(Section::Appearance));
        }
    }

    #[test]
    fn watching_tabs_isolate_controls_and_keep_category_search() {
        for &section in Section::Playback.category().tabs() {
            assert_eq!(Card::PlaybackBehavior.visible_in(section), section == Section::Playback);
            assert_eq!(Card::DanmakuDefaults.visible_in(section), section == Section::Danmaku);
            assert_eq!(Card::Subtitles.visible_in(section), section == Section::Subtitles);
        }
        assert!(Card::Privacy.visible_in(Section::Accounts));
        assert!(Card::Navigation.visible_in(Section::Appearance));
        assert!(Card::Subtitles.matches_location("观看"));
        assert!(!Card::DanmakuDefaults.matches_location("字幕"));
    }
}
