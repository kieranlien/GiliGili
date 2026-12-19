use std::{fmt::Display, future::Future, path::PathBuf};

use app_core::backup::{BackupInput, FontChange, Format, PreparedImport, WebDavPrefs};
use chrono::{Local, Utc};
use gpui_kit::{
    Anchor, App, ClipboardItem, Context, Div, ElementId, Entity, Focusable, PathPromptOptions,
    Subscription, Window,
    base::input::{InputEvent, InputState, TextareaState},
    component::{
        ActiveTheme, Disableable, Sizable, WindowExt,
        button::{Button, ButtonVariant, ButtonVariants},
        input::Textarea,
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
};

use ui_core::{accounts::AccountChanges, services::DataWork};
use crate::{
    CurrentSettings, InterfaceFonts, SettingsView, local_data,
    preferences::{Settings, WebDavSettings},
    network_data::NetworkPage,
    ui::feedback::{COPIED_LABEL, Feedback},
};

use crate::ui::settings::{SettingRow, RowLayout, hint, inset_input, row_inset};

use ui_core::preferences::changes::DataRestored;

use super::{choices, controls::divided_rows, settings_input};

const BACKUP_BUTTON_WIDTH: gpui_kit::Rems = gpui_kit::rems(76. / 14.);
const WEBDAV_FIELDS: [(&str, &str); 4] = [
    ("服务器地址", "webdav-address"),
    ("账号", "webdav-username"),
    ("密码", "webdav-password"),
    ("备份目录", "webdav-directory"),
];

enum WebDavFeedback {
    Saved,
    Checking,
    Connected,
    Failed(String),
}

pub(crate) struct DataSettings {
    webdav: [Entity<InputState>; WEBDAV_FIELDS.len()],
    webdav_feedback: Option<WebDavFeedback>,
    manual: Option<(Format, Entity<TextareaState>)>,
    copied: Option<(Format, Entity<Feedback>)>,
    notice: Option<String>,
    notice_page: Option<NetworkPage>,
    _webdav_events: [Subscription; WEBDAV_FIELDS.len()],
}

impl DataSettings {
    pub(crate) fn new(prefs: &WebDavPrefs, window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        let webdav = [
            settings_input(&prefs.address, "https://…", false, window, cx),
            settings_input(&prefs.username, "", false, window, cx),
            settings_input(&prefs.password, "", true, window, cx),
            settings_input(&prefs.directory, "/", false, window, cx),
        ];
        let events = webdav.each_ref().map(|input| {
            cx.subscribe(input, |view, _, event, cx| {
                if matches!(event, InputEvent::Change) {
                    view.data_settings.clear_webdav_feedback();
                    cx.notify();
                }
            })
        });
        Self {
            webdav,
            webdav_feedback: None,
            manual: None,
            copied: None,
            notice: None,
            notice_page: None,
            _webdav_events: events,
        }
    }

    pub(super) fn webdav_matches(query: &str) -> bool {
        WEBDAV_FIELDS.iter().any(|(label, _)| label.contains(query)) || "测试连接".contains(query)
    }

    pub(super) fn notice(&self, page: Option<NetworkPage>) -> Option<&str> {
        self.notice.as_deref().filter(|_| self.notice_page == page)
    }

    pub(crate) fn clear_webdav_feedback(&mut self) {
        self.webdav_feedback = None;
    }

    pub(super) fn editing_json(&self, format: Format) -> bool {
        self.manual.as_ref().is_some_and(|(target, _)| *target == format)
    }

    fn webdav_changed(&self, prefs: &WebDavPrefs, cx: &App) -> bool {
        let [address, username, password, directory] =
            self.webdav.each_ref().map(|input| input.read(cx).value());
        address.trim() != prefs.address
            || username.as_ref() != prefs.username
            || password.as_ref() != prefs.password
            || directory.trim() != prefs.directory
    }

    fn webdav_draft(&self, cx: &App) -> WebDavPrefs {
        let [address, username, password, directory] =
            self.webdav.each_ref().map(|input| input.read(cx).value().to_string());
        WebDavPrefs {
            address: address.trim().to_owned(),
            username,
            password,
            directory: directory.trim().to_owned(),
        }
    }

    pub(crate) fn sync(
        &mut self,
        prefs: &WebDavPrefs,
        window: &mut Window,
        cx: &mut Context<SettingsView>,
    ) {
        self.clear_webdav_feedback();
        let values = [&prefs.address, &prefs.username, &prefs.password, &prefs.directory];
        for (field, value) in self.webdav.iter().zip(values) {
            field.update(cx, |field, cx| field.set_value(value.clone(), window, cx));
        }
    }
}

type BackupAction = fn(&mut SettingsView, Format, &mut Window, &mut Context<SettingsView>);

impl SettingsView {
    pub(super) fn json_backup_controls(&self, format: Format, cx: &Context<Self>) -> impl IntoElement {
        let manual = self
            .data_settings
            .manual
            .as_ref()
            .filter(|(target, _)| *target == format);
        let export_label = if self
            .data_settings
            .copied
            .as_ref()
            .is_some_and(|(target, feedback)| *target == format && feedback.read(cx).active())
        {
            COPIED_LABEL
        } else {
            "导出"
        };
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(choices([
                self.json_backup_menu(
                    "export-json",
                    export_label,
                    format,
                    &[
                        ("复制 JSON", Self::copy_backup),
                        ("导出到 JSON 文件…", Self::save_backup),
                    ],
                    cx,
                ),
                self.json_backup_menu(
                    "import-json",
                    "导入",
                    format,
                    &[
                        ("从剪贴板导入", Self::paste_backup),
                        ("从 JSON 文件导入…", Self::open_backup),
                        ("手动输入 JSON", Self::edit_backup_text),
                    ],
                    cx,
                ),
            ]))
            .children(manual.map(|(_, input)| {
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(Textarea::new(input).accessibility_id("backup-import-json"))
                    .child(choices([
                        self.data_button("dismiss-json", "取消", cx, |view, _, cx| {
                            view.data_settings.manual = None;
                            cx.notify();
                        })
                        .secondary()
                        .outline(),
                        self.data_button("parse-json", "导入 JSON", cx, move |view, window, cx| {
                            let text = view
                                .data_settings
                                .manual
                                .as_ref()
                                .map(|(_, input)| input.read(cx).value().to_string());
                            view.read_backup_text(format, text, window, cx);
                        })
                        .secondary()
                        .outline(),
                    ]))
            }))
    }

    fn json_backup_menu(
        &self,
        id: &'static str,
        label: &'static str,
        format: Format,
        actions: &'static [(&'static str, BackupAction)],
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let view = cx.weak_entity();
        Button::new(id)
            .secondary()
            .outline()
            .small()
            .w(BACKUP_BUTTON_WIDTH)
            .label(label)
            .dropdown_caret(true)
            .disabled(DataWork::busy(cx))
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                actions.iter().fold(menu, |menu, &(label, action)| {
                    let view = view.clone();
                    menu.item(PopupMenuItem::new(label).on_click(move |_, window, cx| {
                        if !DataWork::busy(cx) {
                            let _ = view.update(cx, |view, cx| action(view, format, window, cx));
                        }
                    }))
                })
            })
    }

    fn paste_backup(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        self.read_backup_text(format, text, window, cx);
    }

    fn edit_backup_text(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        if !self.data_settings.editing_json(format) {
            let input = cx.new(|cx| TextareaState::new(window, cx).rows(5));
            self.data_settings.manual = Some((format, input));
        }
        if let Some((_, input)) = &self.data_settings.manual {
            let focus = input.read(cx).focus_handle(cx);
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
        cx.notify();
    }

    pub(super) fn archive_controls(&self, cx: &Context<Self>) -> Div {
        choices([
            self.data_button("save-data-archive", "导出", cx, |view, window, cx| {
                view.save_backup(Format::Archive, window, cx);
            })
            .w(BACKUP_BUTTON_WIDTH)
            .secondary()
            .outline(),
            self.data_button("open-data-archive", "导入", cx, |view, window, cx| {
                view.open_backup(Format::Archive, window, cx);
            })
            .w(BACKUP_BUTTON_WIDTH)
            .secondary()
            .outline(),
        ])
    }

    pub(super) fn webdav_summary(&self, cx: &Context<Self>) -> String {
        let webdav = &self.settings.webdav;
        webdav_status(
            webdav,
            self.data_settings.webdav_changed(&webdav.prefs, cx),
            self.data_settings.webdav_feedback.as_ref(),
        )
    }

    pub(super) fn webdav_rows(&self, cx: &Context<Self>) -> Div {
        let prefs = &self.settings.webdav.prefs;
        let data = &self.data_settings;
        let changed = data.webdav_changed(prefs, cx);
        let busy = DataWork::busy(cx);
        let empty = data.webdav[0].read(cx).value().trim().is_empty();
        let status =
            webdav_form_status(changed, prefs.address.is_empty(), data.webdav_feedback.as_ref());
        let actions = choices([
            self.data_button("check-webdav", "测试连接", cx, Self::test_webdav)
                .secondary()
                .outline()
                .disabled(busy || empty),
            self.data_button("save-webdav", "保存配置", cx, Self::save_webdav)
                .primary()
                .disabled(busy || !changed),
        ]);
        let footer = row_inset()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_2()
            .child(
                hint(format!("状态：{status}"), cx)
                    .when(matches!(data.webdav_feedback, Some(WebDavFeedback::Failed(_))), |label| {
                        label.text_color(cx.theme().danger)
                    }),
            )
            .child(actions.ml_auto());
        webdav_form(&data.webdav, footer, cx)
    }

    pub(super) fn webdav_sync_controls(&self, cx: &Context<Self>) -> (String, Div) {
        let webdav = &self.settings.webdav;
        let disabled = DataWork::busy(cx)
            || webdav.prefs.address.is_empty()
            || self.data_settings.webdav_changed(&webdav.prefs, cx);
        let actions = choices([
            self.data_button("put-webdav", "立即备份至云端", cx, Self::backup_to_webdav)
                .secondary()
                .outline()
                .disabled(disabled),
            self.data_button("get-webdav", "从云端恢复", cx, |view, window, cx| {
                let prefs = cx.global::<CurrentSettings>().0.webdav.prefs.clone();
                let worker = cx.background_executor().clone();
                let application = crate::application(cx);
                let local = local_data(cx);
                view.data_task(
                    Some(NetworkPage::WebDav),
                    window,
                    cx,
                    async move {
                        worker
                            .spawn(async move {
                                application.prepare_webdav_restore(local.as_ref(), &prefs).map(Some)
                            })
                            .await
                    },
                    Self::confirm_import,
                );
            })
            .secondary()
            .outline()
            .disabled(disabled),
        ]);
        (last_backup(webdav), actions)
    }

    pub(super) fn reset_rows(&self, cx: &Context<Self>) -> [Div; 2] {
        let preferences = self
            .data_button("reset-exported-settings", "重置偏好…", cx, |view, window, cx| {
                view.prompt_import(
                    Some(NetworkPage::Cleanup),
                    local_data(cx).prepare_settings_reset(),
                    "重置偏好设置",
                    "重置",
                    window,
                    cx,
                );
            })
            .secondary()
            .outline();
        let everything = self
            .data_button("reset-all-data", "重置全部…", cx, Self::confirm_reset)
            .danger()
            .outline();
        [
            SettingRow::new("偏好设置", preferences)
                .status(Some("保留登录信息与离线缓存".into_any_element()))
                .render(cx),
            SettingRow::new("全部本地数据", everything)
                .status(Some("清除登录信息、历史和离线内容并重启".into_any_element()))
                .render(cx),
        ]
    }

    pub(super) fn data_button(
        &self,
        id: impl Into<ElementId>,
        label: &'static str,
        cx: &Context<Self>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        Button::new(id)
            .small()
            .label(label)
            .disabled(DataWork::busy(cx))
            .on_click(cx.listener(move |view, _, window, cx| {
                if !DataWork::busy(cx) {
                    run(view, window, cx);
                }
            }))
    }

    fn data_task<T: 'static>(
        &mut self,
        page: Option<NetworkPage>,
        window: &Window,
        cx: &mut Context<Self>,
        task: impl Future<Output = Result<Option<T>, String>> + 'static,
        finish: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if DataWork::busy(cx) {
            return;
        }
        cx.set_global(DataWork);
        self.data_settings.notice = None;
        self.data_settings.notice_page = page;
        cx.refresh_windows();
        let handle = window.window_handle();
        cx.spawn(async move |view, cx| {
            let result = task.await;
            cx.update(|cx| {
                cx.remove_global::<DataWork>();
                if let Err(error) = &result {
                    local_data(cx).record_error("应用数据操作失败", error);
                }
                let _ = handle.update(cx, |_, window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        match result {
                            Ok(Some(value)) => finish(view, value, window, cx),
                            Ok(None) => {}
                            Err(error) => view.data_settings.notice = Some(error),
                        }
                        cx.notify();
                    });
                });
                cx.refresh_windows();
            });
        })
        .detach();
    }

    fn save_webdav(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prefs = self.data_settings.webdav_draft(cx);
        if self.data_settings.notice_page == Some(NetworkPage::WebDav) {
            self.data_settings.notice = None;
        }
        let result = prefs.validate_for_save().and_then(|_| {
            self.try_edit_settings(window, cx, |settings| settings.webdav.set_prefs(prefs))
        });
        self.data_settings.webdav_feedback = Some(match result {
            Ok(()) => WebDavFeedback::Saved,
            Err(error) => WebDavFeedback::Failed(error),
        });
        cx.notify();
    }

    fn test_webdav(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prefs = self.data_settings.webdav_draft(cx);
        self.data_settings.webdav_feedback = Some(WebDavFeedback::Checking);
        let application = crate::application(cx);
        let local = local_data(cx);
        let worker = cx.background_executor().clone();
        self.data_task(
            Some(NetworkPage::WebDav),
            window,
            cx,
            async move {
                let result = worker
                    .spawn(async move {
                        match application.check_webdav(&prefs) {
                            Ok(()) => WebDavFeedback::Connected,
                            Err(error) => {
                                local.record_error("检查 WebDAV 连接失败", &error);
                                WebDavFeedback::Failed(error)
                            }
                        }
                    })
                    .await;
                Ok(Some(result))
            },
            |view, result, _, _| {
                if matches!(view.data_settings.webdav_feedback, Some(WebDavFeedback::Checking)) {
                    view.data_settings.webdav_feedback = Some(result);
                }
            },
        );
    }

    fn backup_to_webdav(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let settings = cx.global::<CurrentSettings>().0.clone();
        let application = crate::application(cx);
        let local = local_data(cx);
        let worker = cx.background_executor().clone();
        let app = cx.to_async();
        let publish = self.persistence.publish;
        self.data_task(
            Some(NetworkPage::WebDav),
            window,
            cx,
            async move {
                let uploaded_at = worker
                    .spawn(async move {
                        application.upload_settings_backup(
                            local.as_ref(),
                            &settings.webdav.prefs,
                            &settings,
                        )?;
                        Ok::<_, String>(Utc::now())
                    })
                    .await?;
                app.update(|cx| {
                    let mut settings = cx.global::<CurrentSettings>().0.clone();
                    settings.webdav.last_backup_at = Some(uploaded_at);
                    local_data(cx)
                        .save_settings(&settings)
                        .map_err(|_| "已备份至云端，无法保存备份时间。".to_owned())?;
                    publish(settings, cx);
                    Ok(Some(()))
                })
            },
            |view, (), _, _| view.data_settings.notice = Some("已备份至云端。".into()),
        );
    }

    fn copy_backup(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let settings = cx.global::<CurrentSettings>().0.clone();
        let local = local_data(cx);
        let worker = cx.background_executor().clone();
        self.data_task(
            Some(NetworkPage::LocalBackup),
            window,
            cx,
            async move {
                worker
                    .spawn(async move {
                        let data = local.encode_backup(format, &settings)?;
                        let text = String::from_utf8(data).map_err(|error| error.to_string())?;
                        Ok(Some(text))
                    })
                    .await
            },
            move |view, text, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
                view.data_settings.copied = Some((format, Feedback::pulse(cx)));
            },
        );
    }

    fn save_backup(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let directory = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let prompt = cx.prompt_for_new_path(&directory, Some(format.filename()));
        let settings = cx.global::<CurrentSettings>().0.clone();
        let local = local_data(cx);
        let worker = cx.background_executor().clone();
        self.data_task(
            Some(NetworkPage::LocalBackup),
            window,
            cx,
            async move {
                let Some(path) = selected(prompt.await)? else {
                    return Ok(None);
                };
                worker
                    .spawn(async move {
                        local.write_backup(format, &path, &settings)?;
                        Ok(Some(path))
                    })
                    .await
            },
            |view, path, _, _| {
                view.data_settings.notice = Some(format!("备份已导出到 {}", path.display()));
            },
        );
    }

    fn open_backup(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(file_picker("选择备份文件"));
        let local = local_data(cx);
        let worker = cx.background_executor().clone();
        self.data_task(
            Some(NetworkPage::LocalBackup),
            window,
            cx,
            async move {
                let Some(path) = first_path(selected(prompt.await)?) else {
                    return Ok(None);
                };
                worker
                    .spawn(
                        async move { local.prepare_backup(format, BackupInput::File(&path)).map(Some) },
                    )
                    .await
            },
            Self::confirm_import,
        );
    }

    fn read_backup_text(
        &mut self,
        format: Format,
        text: Option<String>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let local = local_data(cx);
        let worker = cx.background_executor().clone();
        self.data_task(
            Some(NetworkPage::LocalBackup),
            window,
            cx,
            async move {
                let text = text
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(|| "没有可导入的 JSON 文本。".to_owned())?;
                worker
                    .spawn(async move {
                        local
                            .prepare_backup(format, BackupInput::Bytes(text.as_bytes()))
                            .map(Some)
                    })
                    .await
            },
            Self::confirm_import,
        );
    }

    fn confirm_import(
        &mut self,
        import: Box<dyn PreparedImport<Settings>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompt_import(
            self.data_settings.notice_page,
            import,
            "确认覆盖本地数据",
            "覆盖",
            window,
            cx,
        );
    }

    fn prompt_import(
        &mut self,
        page: Option<NetworkPage>,
        import: Box<dyn PreparedImport<Settings>>,
        title: &'static str,
        label: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if DataWork::busy(cx) {
            return;
        }
        let prompt = confirmation(window, cx, title, import.confirmation(), label);
        self.data_task(
            page,
            window,
            cx,
            async move { Ok((prompt.recv().await == Ok(true)).then_some(import)) },
            Self::apply_import,
        );
    }

    fn apply_import(
        &mut self,
        import: Box<dyn PreparedImport<Settings>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.set_global(DataWork);
        self.data_settings.notice = Some("正在恢复应用数据…".into());
        self.data_settings.manual = None;
        cx.refresh_windows();
        let handle = window.window_handle();
        let settings = cx.global::<CurrentSettings>().0.clone();
        let publish = self.persistence.publish;
        cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { import.apply(&settings) })
                .await;
            cx.update(|cx| {
                cx.remove_global::<DataWork>();
                let (message, settings_changed, accounts_changed) = match result {
                    Ok(report) => {
                        let mut message = report.message();
                        if report.has_failures() {
                            local_data(cx).record_error("恢复应用数据失败", &message);
                        }
                        let settings_changed = report.settings.is_some();
                        if let Some(settings) = report.settings {
                            publish(settings, cx);
                            message.push_str("\n重启后应用全部设置。");
                        }
                        if let Some(change) = report.font_change {
                            InterfaceFonts::apply_change(change, cx);
                        }
                        (message, settings_changed, report.accounts_changed)
                    }
                    Err(error) => {
                        local_data(cx).record_error("恢复应用数据失败", &error);
                        (error, false, false)
                    }
                };
                cx.set_global(DataRestored {
                    settings: settings_changed,
                    accounts: accounts_changed,
                });
                let _ = handle.update(cx, |_, _, cx| {
                    let _ = view.update(cx, |view, cx| {
                        view.data_settings.notice = Some(message);
                        cx.notify();
                    });
                });
                if accounts_changed {
                    AccountChanges::notify(cx, None);
                }
                cx.refresh_windows();
            });
        })
        .detach();
    }

    pub(super) fn open_font(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(file_picker("选择字体文件"));
        let local = local_data(cx);
        let worker = cx.background_executor().clone();
        self.change_font(window, cx, async move {
            let Some(path) = first_path(selected(prompt.await)?) else {
                return Ok(None);
            };
            worker
                .spawn(async move {
                    local
                        .install_font(&path)
                        .map(|file| Some(FontChange::Installed(file)))
                })
                .await
        });
    }

    pub(super) fn remove_font(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let local = local_data(cx);
        let worker = cx.background_executor().clone();
        self.change_font(window, cx, async move {
            worker
                .spawn(async move { local.remove_font().map(|()| Some(FontChange::Removed)) })
                .await
        });
    }

    fn change_font(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
        task: impl Future<Output = Result<Option<FontChange>, String>> + 'static,
    ) {
        let app = cx.to_async();
        self.data_task(
            None,
            window,
            cx,
            async move {
                if let Some(change) = task.await? {
                    app.update(|cx| InterfaceFonts::apply_change(change, cx));
                }
                Ok(None::<()>)
            },
            |_, _, _, _| {},
        );
    }

    fn confirm_reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = confirmation(
            window,
            cx,
            "重置全部数据",
            "重启后将清除本机设置、登录信息、历史记录、黑名单、字体、日志及已下载的离线内容。".into(),
            "重置并重启",
        );
        self.data_task(
            Some(NetworkPage::Cleanup),
            window,
            cx,
            async move { Ok((prompt.recv().await == Ok(true)).then_some(())) },
            |view, (), _, cx| match local_data(cx).schedule_reset() {
                Ok(()) => cx.restart(),
                Err(error) => {
                    local_data(cx).record_error("无法安排重置", &error.kind().to_string());
                    view.data_settings.notice = Some(format!("无法安排重置。{error}"));
                }
            },
        );
    }
}

fn webdav_form(inputs: &[Entity<InputState>; WEBDAV_FIELDS.len()], footer: Div, cx: &App) -> Div {
    let busy = DataWork::busy(cx);
    let fields = WEBDAV_FIELDS.iter().zip(inputs).map(|(&(label, id), input)| {
        let editor = inset_input(input, cx).disabled(busy).accessibility_id(id).w_full();
        let field = div().w_full().debug_selector(move || id.to_owned()).child(editor);
        SettingRow::new(label, field).layout(RowLayout::Editor).render(cx)
    });
    divided_rows(fields.chain([footer]), cx)
}

fn webdav_form_status(changed: bool, unconfigured: bool, check: Option<&WebDavFeedback>) -> &str {
    match check {
        Some(WebDavFeedback::Checking) => "正在测试连接…",
        Some(WebDavFeedback::Connected) if changed => "连接成功 · 尚未保存",
        Some(WebDavFeedback::Connected) => "连接成功",
        Some(WebDavFeedback::Failed(error)) => error,
        Some(WebDavFeedback::Saved) if unconfigured => "已清除配置",
        Some(WebDavFeedback::Saved) => "配置已保存",
        None if changed => "有未保存的更改",
        None if unconfigured => "未配置",
        None => "已配置",
    }
}

fn webdav_status(webdav: &WebDavSettings, changed: bool, check: Option<&WebDavFeedback>) -> String {
    if changed {
        return "有未保存的更改".into();
    }
    match check {
        Some(WebDavFeedback::Checking) => "正在检查连接…".into(),
        Some(WebDavFeedback::Failed(_)) => "连接失败".into(),
        _ if webdav.prefs.address.is_empty() => "未配置".into(),
        _ if webdav.last_backup_at.is_some() => last_backup(webdav),
        Some(WebDavFeedback::Connected) => "连接成功 · 未备份".into(),
        None | Some(WebDavFeedback::Saved) => "已配置 · 未备份".into(),
    }
}

fn last_backup(webdav: &WebDavSettings) -> String {
    webdav.last_backup_at.map_or_else(
        || "未备份".to_owned(),
        |time| time.with_timezone(&Local).format("上次备份 %F %R").to_string(),
    )
}

fn confirmation(
    window: &mut Window,
    cx: &mut App,
    title: &'static str,
    detail: String,
    action: &'static str,
) -> async_channel::Receiver<bool> {
    let (answer, receiver) = async_channel::bounded(1);
    window.open_alert_dialog(cx, move |dialog, _, _| {
        let confirmed = answer.clone();
        let dismissed = answer.clone();
        dialog
            .confirm()
            .centered()
            .title(title)
            .description(detail.clone())
            .ok_text(action)
            .ok_variant(ButtonVariant::Danger)
            .cancel_text("取消")
            .cancel_variant(ButtonVariant::Ghost)
            .on_ok(move |_, _, _| {
                let _ = confirmed.try_send(true);
                true
            })
            .on_close(move |_, _, _| {
                let _ = dismissed.try_send(false);
            })
    });
    receiver
}

pub(crate) fn file_picker(title: &'static str) -> PathPromptOptions {
    PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some(title.into()),
    }
}

pub(crate) fn first_path(paths: Option<Vec<PathBuf>>) -> Option<PathBuf> {
    paths.and_then(|paths| paths.into_iter().next())
}

pub(crate) fn selected<T, E: Display, C>(
    result: Result<Result<Option<T>, E>, C>,
) -> Result<Option<T>, String> {
    match result {
        Ok(Ok(selection)) => Ok(selection),
        Ok(Err(error)) => Err(format!("无法打开文件对话框。{error}")),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    fn webdav_fields_share_edges_and_leave_the_footer_below() {
        use gpui_kit::{TestAppContext, TestDispatcher, component::Root, px};

        struct Form([Entity<InputState>; WEBDAV_FIELDS.len()]);
        impl Render for Form {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                let footer = row_inset().debug_selector(|| "footer".into());
                div().w(px(620.)).child(webdav_form(&self.0, footer, cx))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let (_, cx) = app.add_window_view(|window, cx| {
            let form =
                cx.new(|cx| Form(WEBDAV_FIELDS.map(|_| cx.new(|cx| InputState::new(window, cx)))));
            Root::new(form, window, cx)
        });
        cx.run_until_parked();
        let fields = WEBDAV_FIELDS.map(|(_, id)| cx.debug_bounds(id).unwrap());
        assert!(fields[0].size.width > px(300.));
        for field in fields {
            assert_eq!(field.origin.x, fields[0].origin.x);
            assert_eq!(field.size, fields[0].size);
            assert!(field.bottom() <= cx.debug_bounds("footer").unwrap().origin.y);
        }
    }

    #[test]
    fn testing_a_draft_keeps_the_unsaved_status_visible() {
        use WebDavFeedback::*;
        assert_eq!(webdav_form_status(false, true, None), "未配置");
        assert_eq!(webdav_form_status(true, true, Some(&Connected)), "连接成功 · 尚未保存");
        assert_eq!(webdav_form_status(false, false, Some(&Saved)), "配置已保存");
        assert_eq!(webdav_form_status(false, true, Some(&Saved)), "已清除配置");
        assert_eq!(webdav_form_status(true, false, None), "有未保存的更改");
    }

    #[test]
    fn webdav_status_is_specific_without_disclosing_server_or_credentials() {
        let mut webdav = WebDavSettings::default();
        assert_eq!(webdav_status(&webdav, false, None), "未配置");
        webdav.prefs.address = "https://example.com/private".into();
        webdav.prefs.username = "private-user".into();
        webdav.prefs.password = "private-password".into();
        assert_eq!(webdav_status(&webdav, false, None), "已配置 · 未备份");
        webdav.last_backup_at = Some(Utc::now());
        assert_eq!(webdav_status(&webdav, false, None), last_backup(&webdav));
        assert_eq!(webdav_status(&webdav, true, None), "有未保存的更改");
        let failure = WebDavFeedback::Failed("private error details".into());
        assert_eq!(webdav_status(&webdav, false, Some(&failure)), "连接失败");
    }
}
