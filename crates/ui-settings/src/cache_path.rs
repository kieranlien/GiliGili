use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use std::{fs, path::PathBuf};

use gpui_kit::{
    Anchor, Context, Div, Entity, Focusable, PathPromptOptions, Window,
    assets::IconName,
    base::input::InputState,
    component::{
        ActiveTheme, Disableable, Sizable,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    rems,
};

use ui_core::services::DataWork;
use ui_downloads as downloads;

use crate::{
    SettingsView,
    ui::{
        self,
        settings::{RowLayout, SettingRow, hint, inset_input},
    },
};

pub(crate) struct CachePathEditor {
    input: Entity<InputState>,
    editing: bool,
    notice: Option<String>,
}

impl CachePathEditor {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<SettingsView>) -> Self {
        Self {
            input: cx.new(|cx| InputState::new(window, cx).placeholder("缓存目录的完整路径")),
            editing: false,
            notice: None,
        }
    }
}

impl SettingsView {
    pub(crate) fn cache_path_controls(&self, cx: &Context<Self>) -> (Div, Div) {
        let editor = &self.maintenance.cache_path;
        let root = downloads::global(cx).read(cx).root().cloned();
        let location = root
            .as_ref()
            .map_or_else(|error| (*error).to_owned(), |path| path.display().to_string());
        let root = root.ok();
        let weak = cx.weak_entity();
        let customized = self.settings.offline_cache_path.is_some();
        let more = ui::page::icon_button("cache-path-options", IconName::Ellipsis, "目录操作")
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, cx| {
                let edit = weak.clone();
                let reset = weak.clone();
                menu.item(PopupMenuItem::new("手动输入路径").on_click(move |_, window, cx| {
                    let _ = edit.update(cx, |view, cx| view.edit_cache_path(window, cx));
                }))
                .when_some(root.as_ref(), |menu, path| {
                    let open = path.clone();
                    let copy = path.clone();
                    let view = weak.clone();
                    menu.item(PopupMenuItem::new("打开路径").on_click(move |_, _, cx| {
                        match fs::create_dir_all(&open) {
                            Ok(()) => cx.open_with_system(&open),
                            Err(error) => {
                                let _ = view.update(cx, |view, cx| {
                                    view.maintenance.cache_path.notice = Some(error.to_string());
                                    cx.notify();
                                });
                            }
                        }
                    }))
                    .item(ui::feedback::copy_text_item("复制路径", copy.display().to_string()))
                })
                .item(
                    PopupMenuItem::new("恢复默认目录")
                        .danger()
                        .disabled(!customized || DataWork::busy(cx))
                        .on_click(move |_, window, cx| {
                            let _ = reset.update(cx, |view, cx| view.set_cache_path(None, window, cx));
                        }),
                )
            });
        let actions = ui::settings::action_flow()
            .justify_end()
            .child(
                hint(location.clone(), cx)
                    .id("cache-location")
                    .font_family(cx.theme().mono_font_family.clone())
                    .max_w(rems(20.))
                    .whitespace_nowrap()
                    .text_ellipsis_middle()
                    .managed_tooltip(move |window, cx| {
                        gpui_kit::component::tooltip::Tooltip::new(location.clone()).build(window, cx)
                    }),
            )
            .child(
                Button::new("pick-cache-path")
                    .secondary()
                    .outline()
                    .small()
                    .label("更改…")
                    .disabled(DataWork::busy(cx))
                    .on_click(cx.listener(|view, _, window, cx| view.pick_cache_path(window, cx))),
            )
            .child(more);
        let details = div()
            .when(editor.editing, |column| {
                let controls = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .min_w_0()
                    .child(
                        div().flex_1().min_w_0().child(
                            inset_input(&editor.input, cx)
                                .w_full()
                                .accessibility_id("cache-path-input"),
                        ),
                    )
                    .child(
                        Button::new("cancel-cache-path")
                            .secondary()
                            .outline()
                            .small()
                            .label("取消")
                            .on_click(cx.listener(|view, _, _, cx| {
                                view.maintenance.cache_path.editing = false;
                                view.maintenance.cache_path.notice = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("apply-cache-path")
                            .secondary()
                            .outline()
                            .small()
                            .label("应用路径")
                            .disabled(DataWork::busy(cx))
                            .on_click(cx.listener(|view, _, window, cx| {
                                let path = PathBuf::from(
                                    view.maintenance.cache_path.input.read(cx).value().trim(),
                                );
                                view.set_cache_path(Some(path), window, cx);
                            })),
                    );
                column.child(
                    SettingRow::new("新缓存目录", controls)
                        .layout(RowLayout::Editor)
                        .help("应用后切换缓存目录")
                        .render(cx),
                )
            })
            .children(
                editor
                    .notice
                    .as_ref()
                    .map(|notice| hint(notice.clone(), cx).px_4().pb_2().text_color(cx.theme().danger)),
            );
        (actions, details)
    }

    fn edit_cache_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let location = downloads::global(cx)
            .read(cx)
            .root()
            .as_ref()
            .map_or_else(|_| String::new(), |path| path.display().to_string());
        let editor = &mut self.maintenance.cache_path;
        if !editor.editing {
            editor.editing = true;
            editor
                .input
                .update(cx, |input, cx| input.set_value(location, window, cx));
        }
        let focus = editor.input.read(cx).focus_handle(cx);
        window.defer(cx, move |window, cx| window.focus(&focus, cx));
        cx.notify();
    }

    fn pick_cache_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("选择缓存目录".into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = result.await;
            match result {
                Ok(Ok(Some(paths))) => {
                    if let Some(path) = paths.into_iter().next() {
                        let _ = view.update_in(cx, |view, window, cx| {
                            view.set_cache_path(Some(path), window, cx)
                        });
                    }
                }
                Ok(Err(error)) => {
                    let _ = view.update_in(cx, |view, _, cx| {
                        view.maintenance.cache_path.notice = Some(error.to_string());
                        cx.notify();
                    });
                }
                _ => {}
            }
        })
        .detach();
    }

    fn set_cache_path(&mut self, path: Option<PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let directory = match path.as_ref() {
            Some(path) if path.is_absolute() => Ok(path.clone()),
            Some(_) => Err("请输入完整的缓存目录路径。".into()),
            None => downloads::cache_path(None, cx),
        };
        let result = directory.and_then(|directory| {
            crate::application(cx)
                .offline()
                .prepare_directory(&directory)
                .map_err(|error| format!("无法使用缓存目录。{error}"))
        });
        match result {
            Ok(directory) => {
                self.edit_settings(window, cx, move |settings| {
                    settings.offline_cache_path = path.map(|_| directory)
                });
                if self.settings_error.is_none() {
                    self.maintenance.cache_path.editing = false;
                    self.maintenance.cache_path.notice = None;
                }
            }
            Err(error) => self.maintenance.cache_path.notice = Some(error),
        }
        cx.notify();
    }
}
