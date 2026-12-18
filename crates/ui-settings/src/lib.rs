mod about;
mod appearance;
mod cache_path;
mod cards;
mod cdn;
mod controls;
mod content;
mod danmaku;
mod data;
mod desktop;
mod details;
mod diagnostics;
pub use details::{SettingsBreadcrumb, SettingsDetail};
mod dynamics;
mod feed;
mod keywords;
mod maintenance;
mod media;
mod messages;
mod navigation;
mod network_data;
mod playback;
mod privacy;
mod search;
mod sections;
mod segments;
mod shortcuts;
#[cfg(windows)]
mod system_switches;
mod subtitles;
mod typography;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod uninstall;
mod updates;
mod view;
mod watching;

use std::num::NonZeroU64;
#[cfg(windows)]
use gpui_kit::component::Sizable;

use app_core::{accounts::Purpose, favorites::Folder};
use gpui_kit::{
    AnyElement, Context, Div, Entity, Focusable, FontWeight, Window,
    base::input::InputState,
    component::{
        Disableable,
        button::{Button, ButtonVariants},
    },
    div,
    prelude::*,
    px, rgb,
};
use platform::{APP_NAME, REPOSITORY_URL};
use ui_account as account_view;
use ui_core::{
    accounts::VideoIdentity,
    actions::Dismiss,
    incognito::Incognito,
    navigation::SettingsSection as Section,
    preferences::{self, Settings},
    services::{CurrentSettings, LocalHistory, application, local_data},
    snapshot::Read,
    sponsor,
};
use ui_kit::ui::{
    self, Palette,
    page::{PAGE_INSET as INSET, content_width},
    settings::{READING_WIDTH, SECTION_GAP, SECTION_PADDING, SettingRow, hint, section},
    theme::InterfaceFonts,
};

use cards::Card;
use controls::{choice, segmented};
use data::DataSettings;
use feed::FeedSettings;
use messages::MessageSettings;
use watching::{PlaybackPanel, WatchRows};

pub use updates::{check_on_startup, init as init_updates};
#[cfg(target_os = "macos")]
pub use updates::check as check_for_updates;
pub use view::{SettingsEvent, SettingsPersistence, SettingsView, SettingsVisit};

const AUTO_CHECK: &str = "自动检查更新";
const RESTART: &str = "下次启动生效";
#[cfg(any(target_os = "linux", windows))]
const OPEN_WITH_TITLE: &str = "添加到视频文件的打开方式";
#[cfg(windows)]
const DEFAULT_APPS_TITLE: &str = "默认应用";

type FavoritePicker = Read<(NonZeroU64, Vec<Folder>)>;

impl SettingsView {
    fn settings_page(
        &self,
        visit: &SettingsVisit,
        width: f32,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let selected = visit.section.get();
        let scale = self.settings.scale();
        let usable_width = content_width(width, scale).min(READING_WIDTH);
        let row_width = (usable_width - 2. * SECTION_PADDING).max(0.);
        let reading_column = || details::reading_column(scale);
        if let Some(detail) = visit.detail.get() {
            return self.detail_page(detail, visit, row_width, palette, cx);
        }
        let query = visit.input.read(cx).value().trim().to_lowercase();
        let filtering = !query.is_empty();
        let shortcut_page = selected == Section::Shortcuts && !filtering;
        let tabs = (!filtering).then(|| sections::tabs(selected, palette, cx)).flatten();
        div()
            .id("settings")
            .track_focus(&self.focus_handle(cx))
            .min_w_0()
            .min_h_0()
            .flex_1()
            .flex()
            .flex_col()
            .pt(px(INSET * scale))
            .children(tabs.map(|tabs| reading_column().flex_none().mb(ui::rem(12.)).child(tabs)))
            .when(shortcut_page, |layout| {
                layout.child(
                    reading_column()
                        .flex_none()
                        .mb(SECTION_GAP)
                        .child(self.shortcut_toolbar(usable_width, palette, cx)),
                )
            })
            .child(ui::scroll_area(
                &visit.scroll,
                div().id("settings-options").min_w_0().w_full().child(if shortcut_page {
                    reading_column().pb(px(INSET * scale)).child(
                        self.shortcut_cards(palette, cx)
                            .id(Card::ShortcutGroups.heading())
                            .anchor_scroll(visit.anchor_for(Card::ShortcutGroups)),
                    )
                } else {
                    self.settings_options(visit, &query, row_width, reading_column(), palette, cx)
                }),
            ))
            .into_any_element()
    }

    fn settings_options(
        &self,
        visit: &SettingsVisit,
        query: &str,
        row_width: f32,
        reading_column: Div,
        palette: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let selected = visit.section.get();
        let filtering = !query.is_empty();
        let settings = &self.settings;
        let scale = settings.scale();
        let show_shortcut_link = filtering
            && [
                Section::Shortcuts.label(),
                Section::Shortcuts.category().label(),
                "按键",
                "组合键",
            ]
            .iter()
            .any(|label| label.contains(query));
        let show_accounts = if filtering {
            Section::Accounts.label() == query
                || [
                    "登录",
                    "已保存账号",
                    "账号用途",
                    "账号管理",
                    "分场景指定账号",
                    "添加账号",
                    account_view::GUEST_MODE,
                    "匿名",
                ]
                .into_iter()
                .chain(Purpose::ALL.map(Purpose::label))
                .any(|label| label.contains(query))
        } else {
            selected == Section::Accounts
        };
        let show_cloud = if filtering {
            Section::Accounts.label().contains(query)
                || privacy::matches(query)
                || MessageSettings::matches(query)
        } else {
            selected == Section::Accounts
        };
        let (tray_label, taskbar, tray, hide, minimize) = if cfg!(target_os = "macos") {
            ("菜单栏图标", "Dock", "菜单栏", "隐藏到菜单栏", "最小化到菜单栏")
        } else {
            ("托盘图标", "任务栏", "系统托盘", "隐藏到托盘", "最小化到托盘")
        };
        let matches = |card: Card, title: &str| {
            if filtering {
                if card == Card::WindowAndSystem
                    && match title {
                        "最小化主窗口时" => {
                            taskbar.to_lowercase().contains(query)
                                || tray.contains(query)
                                || minimize.contains(query)
                        }
                        "关闭主窗口时" => {
                            ["退出应用", hide].iter().any(|label| label.contains(query))
                        }
                        _ => false,
                    }
                {
                    return true;
                }
                #[cfg(windows)]
                if card == Card::WindowAndSystem {
                    use system_switches::Setting;

                    if title == DEFAULT_APPS_TITLE
                        && (Setting::LinkProtocol.title().to_lowercase().contains(query)
                            || Setting::LinkProtocol.search_matches(query)
                            || OPEN_WITH_TITLE.contains(query)
                            || "文件关联".contains(query))
                    {
                        return true;
                    }
                    if [Setting::DesktopShortcut, Setting::LinkProtocol]
                        .into_iter()
                        .any(|setting| title == setting.title() && setting.search_matches(query))
                    {
                        return true;
                    }
                }
                title.to_lowercase().contains(query)
                    || card.heading().to_lowercase().contains(query)
                    || card.matches_location(query)
                    || matches!(card, Card::Theme | Card::Wallpaper | Card::Layout)
                        && appearance::matches_display(title, query)
                    || title == messages::UNREAD_BADGES
                        && crate::preferences::message_badge::BadgeSource::ALL.into_iter().any(
                            |source| {
                                source.label().contains(query) || source.short_label().contains(query)
                            },
                        )
                    || content::matches(card, title, query)
                    || watching::matches_setting(card, title, query)
            } else {
                card.visible_in(selected)
            }
        };
        let render_row = |card: Card, title: &'static str, row: SettingRow| {
            matches(card, title).then(|| (card, row.render(cx).id(title)))
        };
        let can_register_associations = crate::desktop::can_register_associations();
        #[cfg(windows)]
        let packaged = matches!(platform::package::is_packaged(), Ok(true));
        let row = |card, title, help, controls: AnyElement| {
            render_row(card, title, SettingRow::new(title, controls).help(help))
        };
        let [log, cdn, environment] = diagnostics::rows(
            matches,
            || local_data(cx).error_log_size().ok(),
            || self.cdn_settings.summary(),
            cx,
        );
        #[cfg(not(target_os = "macos"))]
        let titlebar_available = platform::desktop::system_titlebar_available(cx);
        let [comment_sections, comment_info] = self.comment_choices(palette, cx);
        let options = [
            row(
                Card::Privacy,
                "启动时开启无痕模式",
                "",
                crate::ui::settings::settings_switch(
                    "persistent-incognito",
                    "启动时开启无痕模式",
                    settings.persistent_incognito,
                    cx,
                )
                .on_click(cx.listener(|_, &enabled, _, cx| {
                    let mode = if enabled {
                        Incognito::Persistent
                    } else {
                        Incognito::Off
                    };
                    cx.emit(SettingsEvent::SetIncognito(mode));
                }))
                .into_any_element(),
            ),
            matches(Card::Privacy, privacy::WATCH_SYNC)
                .then(|| {
                    row(
                        Card::Privacy,
                        privacy::WATCH_SYNC,
                        "",
                        self.watch_sync_control(cx).into_any_element(),
                    )
                })
                .flatten(),
            row(
                Card::Privacy,
                messages::UNREAD_BADGES,
                "",
                self.badge_choices(palette, cx).into_any_element(),
            ),
            #[cfg(target_os = "linux")]
            row(
                Card::Privacy,
                messages::NOTIFICATION_PREVIEW,
                "",
                ui::settings::settings_switch(
                    "message-notification-preview",
                    messages::NOTIFICATION_PREVIEW,
                    settings.messages.notification_preview,
                    cx,
                )
                .on_change(cx.listener(|view, &checked, window, cx| {
                    view.edit_settings(window, cx, |settings| {
                        settings.messages.notification_preview = checked
                    })
                }))
                .into_any_element(),
            ),
            row(
                Card::Recommendations,
                "首页推荐来源",
                "",
                segmented(
                    "settings-recommendation-source",
                    crate::preferences::feed::FeedPrefs::SOURCES,
                    settings.feed.source,
                    |_, source, _, cx| cx.emit(SettingsEvent::ChooseRecommendationSource(source)),
                    cx,
                )
                .into_any_element(),
            ),
            row(
                Card::Recommendations,
                "刷新时保留已加载的推荐",
                "",
                self.settings_toggle(
                    "keep-feed-on-refresh",
                    "刷新时保留已加载的推荐",
                    settings.feed.keep_on_refresh,
                    |settings| &mut settings.feed.keep_on_refresh,
                    cx,
                )
                .into_any_element(),
            ),
            row(Card::Comments, content::DISPLAY, "", comment_sections.into_any_element()),
            row(Card::Comments, content::INFO, "", comment_info.into_any_element()),
            row(Card::Comments, content::FOLD, "", self.comment_folding(cx).into_any_element()),
            row(
                Card::Comments,
                "快速收藏",
                "",
                controls::toggle_group()
                    .gap_2()
                    .items_center()
                    .when(settings.video.quick_favorite, |group| {
                        group.child(self.video_favorite_settings(palette, cx))
                    })
                    .child(self.settings_toggle(
                        "quick-video-favorite",
                        "快速收藏",
                        settings.video.quick_favorite,
                        |settings| &mut settings.video.quick_favorite,
                        cx,
                    ))
                    .into_any_element(),
            ),
            row(
                Card::Comments,
                "记录已发送评论",
                "在评论区顶部的「我的」中查看。",
                self.settings_toggle(
                    "record-sent-comments",
                    "记录已发送评论",
                    settings.comments.record_sent,
                    |settings| &mut settings.comments.record_sent,
                    cx,
                )
                .into_any_element(),
            ),
            row(
                Card::Comments,
                "评论与动态图片显示来源",
                "",
                self.settings_toggle(
                    "interaction-image-source",
                    "评论与动态图片显示来源",
                    settings.interactions.image_source,
                    |settings| &mut settings.interactions.image_source,
                    cx,
                )
                .into_any_element(),
            ),
            row(
                Card::Comments,
                "发布后防吞检测",
                "发布后检查内容在游客模式下是否可见。",
                self.settings_toggle(
                    "interaction-visibility-check",
                    "发布后防吞检测",
                    settings.interactions.check_visibility,
                    |settings| &mut settings.interactions.check_visibility,
                    cx,
                )
                .into_any_element(),
            ),
            #[cfg(not(target_os = "macos"))]
            row(
                Card::WindowAndSystem,
                "系统标题栏",
                if !titlebar_available {
                    "当前桌面环境需要使用应用内标题栏"
                } else if cfg!(target_os = "linux") {
                    "修改后重启生效"
                } else {
                    ""
                },
                self.settings_toggle(
                    "system-titlebar",
                    "系统标题栏",
                    titlebar_available && settings.window.system_titlebar,
                    |settings| &mut settings.window.system_titlebar,
                    cx,
                )
                .disabled(!titlebar_available)
                .into_any_element(),
            ),
            #[cfg(not(target_os = "macos"))]
            if titlebar_available && settings.window.system_titlebar {
                None
            } else {
                use platform::desktop::WindowControls;
                let title = "窗口控制按钮";
                let id = "window-controls";
                let control = ui::settings::settings_switch(
                    id,
                    title,
                    settings.window.controls == WindowControls::Auto,
                    cx,
                )
                .on_change(cx.listener(|view, &checked, window, cx| {
                    view.edit_settings(window, cx, |settings| {
                        settings.window.controls = if checked {
                            WindowControls::Auto
                        } else {
                            WindowControls::Hide
                        };
                    });
                }));
                row(
                    Card::WindowAndSystem,
                    title,
                    if cfg!(target_os = "linux") {
                        "开启后，按钮的显示和排列遵循桌面环境设置"
                    } else {
                        ""
                    },
                    control.into_any_element(),
                )
            },
            #[cfg(windows)]
            {
                let setting = system_switches::Setting::DesktopShortcut;
                let (status, control) = setting.controls(cx);
                render_row(
                    Card::WindowAndSystem,
                    setting.title(),
                    SettingRow::new(setting.title(), control)
                        .help(setting.help())
                        .status(status),
                )
            },
            row(
                Card::WindowAndSystem,
                tray_label,
                if cfg!(target_os = "macos") {
                    "关闭后，仅在主窗口隐藏到菜单栏时显示图标"
                } else {
                    "关闭后，仅在主窗口隐藏到托盘时显示图标"
                },
                self.settings_toggle(
                    "tray",
                    tray_label,
                    settings.window.tray,
                    |settings| &mut settings.window.tray,
                    cx,
                )
                .into_any_element(),
            ),
            row(
                Card::WindowAndSystem,
                "最小化主窗口时",
                if cfg!(target_os = "macos") {
                    "菜单栏图标不可用时，窗口会最小化到 Dock"
                } else {
                    "托盘不可用时，窗口会最小化到任务栏"
                },
                {
                    use platform::desktop::MinimizeTarget;
                    segmented(
                        "main-window-minimize",
                        [(MinimizeTarget::Taskbar, taskbar), (MinimizeTarget::Tray, tray)],
                        settings.window.minimize,
                        |view, target, window, cx| {
                            view.edit_settings(window, cx, |settings| settings.window.minimize = target)
                        },
                        cx,
                    )
                    .into_any_element()
                },
            ),
            row(
                Card::WindowAndSystem,
                "关闭主窗口时",
                if cfg!(target_os = "macos") {
                    "选择隐藏到菜单栏后，若图标不可用，主窗口会最小化到 Dock"
                } else {
                    "选择隐藏到托盘后，若托盘不可用，主窗口会最小化到任务栏"
                },
                {
                    use platform::desktop::CloseBehavior;

                    segmented(
                        "main-window-close",
                        [(CloseBehavior::KeepRunning, hide), (CloseBehavior::Quit, "退出应用")],
                        settings.window.close,
                        |view, close, window, cx| {
                            view.edit_settings(window, cx, |settings| settings.window.close = close)
                        },
                        cx,
                    )
                    .into_any_element()
                },
            ),
            #[cfg(any(target_os = "linux", windows))]
            can_register_associations
                .then(|| {
                    row(
                        Card::WindowAndSystem,
                        OPEN_WITH_TITLE,
                        "",
                        self.video_association_control(palette, cx).into_any_element(),
                    )
                })
                .flatten(),
            #[cfg(windows)]
            can_register_associations
                .then(|| {
                    let setting = system_switches::Setting::LinkProtocol;
                    let (status, control) = setting.controls(cx);
                    render_row(
                        Card::WindowAndSystem,
                        setting.title(),
                        SettingRow::new(setting.title(), control)
                            .help(setting.help())
                            .status(status),
                    )
                })
                .flatten(),
            #[cfg(windows)]
            packaged
                .then(|| {
                    row(
                        Card::WindowAndSystem,
                        DEFAULT_APPS_TITLE,
                        "",
                        Button::new("windows-default-apps")
                            .secondary()
                            .outline()
                            .small()
                            .label("在 Windows 中管理")
                            .on_click(|_, _, cx| match platform::package::default_apps_settings_url() {
                                Ok(url) => cx.open_url(url.as_str()),
                                Err(error) => eprintln!("无法生成 Windows 默认应用设置地址：{error}"),
                            })
                            .into_any_element(),
                    )
                })
                .flatten(),
            #[cfg(not(windows))]
            can_register_associations
                .then(|| {
                    row(
                        Card::WindowAndSystem,
                        "B 站深度链接",
                        if cfg!(target_os = "macos") {
                            "从 GiliGili.app 启动后，可将 bilibili:// 链接交给 GiliGili 打开"
                        } else {
                            "允许系统用 GiliGili 打开 bilibili:// 链接"
                        },
                        Button::new("register-bilibili-links")
                            .secondary()
                            .outline()
                            .label("设为默认应用")
                            .on_click(|_, window, cx| crate::desktop::register_link_protocol(window, cx))
                            .into_any_element(),
                    )
                })
                .flatten(),
            log,
            cdn,
            environment,
            ["检查更新", "当前版本", crate::APP_NAME]
                .into_iter()
                .any(|title| matches(Card::AboutAndUpdates, title))
                .then(|| (Card::AboutAndUpdates, self.update_card(cx).id("app-update-card"))),
            updates::supports_automatic_check()
                .then(|| {
                    row(
                        Card::AboutAndUpdates,
                        AUTO_CHECK,
                        "每次启动时检查新版本，不会自动下载或安装",
                        self.settings_toggle(
                            "auto-check-updates",
                            AUTO_CHECK,
                            settings.auto_check_updates,
                            |settings| &mut settings.auto_check_updates,
                            cx,
                        )
                        .into_any_element(),
                    )
                })
                .flatten(),
            about::SUPPORT_KEYWORDS
                .into_iter()
                .any(|title| matches(Card::AboutAndUpdates, title))
                .then(|| (Card::AboutAndUpdates, about::repository_footer(cx).id("repository-footer"))),
            #[cfg(any(target_os = "linux", target_os = "macos", windows))]
            {
                let detail = SettingsDetail::Uninstall;
                let card = detail.parent();
                ([detail.title(), uninstall::BUTTON_LABEL]
                    .into_iter()
                    .any(|title| matches(card, title))
                    && platform::uninstall::Target::detect().is_some())
                .then(|| {
                    let entry = detail.entry(hint("选择要移除的数据", cx), cx);
                    (card, div().id(detail.title()).child(entry))
                })
            },
        ];
        let watching = WatchRows::new(visit, query, &matches, row_width).render(self, palette, cx);
        let appearance = if filtering || selected == Section::Appearance {
            let mut rows = self.display_rows(&matches, palette, cx);
            rows.extend(self.navigation_rows(&matches, palette, cx));
            rows
        } else {
            Vec::new()
        };
        let mut cards: Vec<(Card, Vec<_>)> = Vec::new();
        for (card, row) in options
            .into_iter()
            .flatten()
            .chain(appearance)
            .chain(self.search_setting_rows(matches, palette, cx))
            .chain(self.filter_entries(matches, cx))
            .chain(watching)
            .chain(self.network_data_rows(query, matches, cx))
        {
            if let Some((_, rows)) = cards.iter_mut().find(|(group, _)| *group == card) {
                rows.push(row);
            } else {
                cards.push((card, vec![row]));
            }
        }
        let show_data_notice = cards
            .iter()
            .any(|(card, _)| matches!(card, Card::Theme | Card::Wallpaper | Card::Layout));
        reading_column
            .flex()
            .flex_col()
            .gap(SECTION_GAP)
            .pb(px(INSET * scale))
            .when(filtering, |column| {
                column.child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(palette.muted))
                        .child("搜索结果"),
                )
            })
            .when(show_shortcut_link, |content| {
                content.child(section(
                    Section::Shortcuts.label(),
                    None,
                    [ui::settings::detail_entry(
                        "应用与播放器按键",
                        hint("搜索快捷键", cx),
                        ui::settings::Entry::Page,
                    )
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::OpenShortcutSearch)))],
                    cx,
                ))
            })
            .children(
                self.settings_error.as_ref().map(|error| {
                    div().text_sm().text_color(rgb(palette.danger.ink)).child(error.clone())
                }),
            )
            .when(show_data_notice, |content| {
                content.children(
                    self.data_settings
                        .notice(None)
                        .map(|message| hint(message.to_owned(), cx)),
                )
            })
            .when(show_accounts, |content| {
                self.account_view
                    .update(cx, |accounts, cx| accounts.set_palette(palette, cx));
                content.child(self.account_view.clone())
            })
            .when(
                cards.is_empty() && !show_accounts && !show_cloud && !show_shortcut_link,
                |rows| rows.child(ui::notice(palette, "没有匹配的设置", Some("试试其他关键词。"))),
            )
            .children(cards.into_iter().map(|(card, rows)| {
                let note = card.note().map(|text| hint(text, cx).into_any_element());
                section(card.heading(), note, rows, cx)
                    .id(card.heading())
                    .anchor_scroll(visit.anchor_for(card))
            }))
            .when(show_cloud, |column| {
                column.child(
                    self.cloud_settings(cx)
                        .id(Card::Cloud.heading())
                        .anchor_scroll(visit.anchor_for(Card::Cloud)),
                )
            })
    }

    fn video_favorite_settings(&self, palette: Palette, cx: &Context<Self>) -> Div {
        let muted = |text: String| div().text_sm().text_color(rgb(palette.muted)).child(text);
        let picker = &self.favorite_picker;
        let content = controls::toggle_group().gap_2().items_center().child(
            Button::new("load-video-favorite-default")
                .secondary()
                .outline()
                .label("选择收藏夹")
                .disabled(matches!(picker, Read::Loading { .. }))
                .on_click(cx.listener(|view, _, _, cx| view.load_video_favorite_choices(cx))),
        );
        let choices = match picker {
            Read::Idle => return content,
            Read::Loading { .. } => muted("正在加载收藏夹…".into()).into_any_element(),
            Read::Failed(error) => muted(error.to_string())
                .text_color(rgb(palette.accent))
                .into_any_element(),
            Read::Ready((_, folders)) if folders.is_empty() => {
                muted("当前账号暂无收藏夹。".into()).into_any_element()
            }
            Read::Ready((mid, folders)) => {
                let mid = *mid;
                let selected = self.settings.video.default_folders.get(&mid).copied();
                let label = folders
                    .iter()
                    .find(|folder| Some(folder.id) == selected)
                    .map(|folder| folder.title.clone())
                    .unwrap_or_else(|| "未设置".into());
                return controls::toggle_group()
                    .items_center()
                    .child(
                        choice(
                            ("default-video-folder", mid.get()),
                            "默认收藏夹",
                            std::iter::once((None, "未设置".into())).chain(
                                folders.iter().map(|folder| (Some(folder.id), folder.title.clone())),
                            ),
                            (selected, label),
                            move |view, folder, window, cx| {
                                view.set_video_favorite_folder(mid, folder, window, cx)
                            },
                            cx,
                        )
                        .dropdown(controls::SELECT_WIDTH),
                    )
                    .child(
                        ui::page::icon_button(
                            "refresh-favorite-folders",
                            gpui_kit::assets::IconName::RefreshCw,
                            "刷新收藏夹",
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.load_video_favorite_choices(cx))),
                    );
            }
        };
        content.child(choices)
    }

    fn load_video_favorite_choices(&mut self, cx: &mut Context<Self>) {
        if matches!(self.favorite_picker, Read::Loading { .. }) {
            return;
        }
        let api = crate::application(cx);
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let identity = VideoIdentity::required(&api)?;
                    let account = identity.account();
                    let folders = api.favorites().favorite_folders(account.mid, account.cookie)?;
                    Ok((account.mid, folders))
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.favorite_picker = result.into();
                cx.notify();
            });
        });
        self.favorite_picker = Read::Loading { _task: task };
        cx.notify();
    }

    fn set_video_favorite_folder(
        &mut self,
        mid: NonZeroU64,
        folder: Option<NonZeroU64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !VideoIdentity::required(&crate::application(cx)).is_ok_and(|identity| identity.mid() == mid)
        {
            self.load_video_favorite_choices(cx);
            return;
        }
        self.edit_settings(window, cx, |settings| match folder {
            Some(id) => {
                settings.video.default_folders.insert(mid, id);
            }
            None => {
                settings.video.default_folders.remove(&mid);
            }
        });
    }

    #[cfg(any(target_os = "linux", windows))]
    fn video_association_control(&self, palette: Palette, cx: &Context<Self>) -> Div {
        use crate::{desktop::VideoAssociation, ui::settings::settings_switch};

        let (enabled, status, error) = match cx.global::<VideoAssociation>() {
            VideoAssociation::Loading => (false, Some("正在读取"), None),
            VideoAssociation::Ready(enabled, error) => (*enabled, None, error.as_ref()),
            VideoAssociation::Changing(enabled) => (*enabled, Some("正在更新"), None),
            VideoAssociation::Unavailable(error) => {
                return div()
                    .flex()
                    .flex_col()
                    .items_start()
                    .gap_1()
                    .child(
                        Button::new("retry-video-open-with")
                            .secondary()
                            .outline()
                            .label("重试")
                            .on_click(|_, _, cx| VideoAssociation::toggle(cx)),
                    )
                    .child(div().text_color(rgb(palette.muted)).child(error.clone()));
            }
        };
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap_1()
            .child(
                settings_switch("video-open-with", "添加到视频文件的打开方式", enabled, cx)
                    .disabled(status.is_some())
                    .on_change(|_, _, cx| VideoAssociation::toggle(cx)),
            )
            .children(status.map(|status| div().text_sm().child(status)))
            .children(error.map(|error| div().text_color(rgb(palette.muted)).child(error.clone())))
    }
}

fn settings_input(
    value: &str,
    placeholder: &'static str,
    masked: bool,
    window: &mut Window,
    cx: &mut Context<SettingsView>,
) -> Entity<InputState> {
    cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder(placeholder).masked(masked);
        input.set_value(value.to_owned(), window, cx);
        input
    })
}

fn choices(items: impl IntoIterator<Item = impl IntoElement>) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .justify_end()
        .gap_2()
        .children(items)
}
