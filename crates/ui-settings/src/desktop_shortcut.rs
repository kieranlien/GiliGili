use gpui_kit::{
    AnyElement, App, Task,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
    },
    prelude::*,
};

use platform::desktop::shortcut;

use super::Section;
use crate::{local_data, ui::settings::settings_switch};

pub(super) const TITLE: &str = "桌面图标";

enum Status {
    Ready(bool),
    Pending { checked: bool, _task: Task<()> },
    Failed { change: Option<bool>, message: String },
}

impl gpui_kit::Global for Status {}

pub(super) fn search_matches(query: &str) -> bool {
    [
        "添加到桌面",
        "从桌面移除",
        "桌面快捷方式",
        "添加桌面图标",
        "移除桌面图标",
    ]
    .iter()
    .any(|label| label.contains(query))
}

pub(super) fn controls(cx: &App) -> (Option<AnyElement>, AnyElement) {
    let (present, busy) = match cx.try_global::<Status>() {
        None => (false, true),
        Some(Status::Ready(present)) => (*present, false),
        Some(Status::Pending { checked, .. }) => (*checked, true),
        Some(Status::Failed { message, .. }) => {
            let retry = Button::new("retry-desktop-shortcut")
                .secondary()
                .outline()
                .small()
                .label("重试")
                .on_click(move |_, _, cx| {
                    if let Some(Status::Failed { change, .. }) = cx.try_global::<Status>() {
                        refresh(*change, cx);
                    }
                });
            return (Some(message.clone().into_any_element()), retry.into_any_element());
        }
    };
    let control = settings_switch("desktop-shortcut", TITLE, present, cx)
        .disabled(busy)
        .on_change(move |&checked, _, cx| {
            if let Some(Status::Ready(present)) = cx.try_global::<Status>()
                && checked != *present
            {
                refresh(Some(checked), cx);
            }
        });
    (None, control.into_any_element())
}

fn refresh(change: Option<bool>, cx: &mut App) {
    let operation = match change {
        Some(true) => "启用",
        Some(false) => "停用",
        None => "读取",
    };
    let data = local_data(cx);
    let task = cx.spawn(async move |cx| {
        let result = cx
            .background_executor()
            .spawn(async move {
                match change {
                    Some(enabled) => shortcut::set_present(enabled),
                    None => shortcut::present(),
                }
            })
            .await;
        let status = match result {
            Ok(present) => Status::Ready(present),
            Err(error) => {
                let operation = format!("无法{operation}{TITLE}");
                data.record_error(&operation, &error.to_string());
                Status::Failed { change, message: format!("{operation}。{error}") }
            }
        };
        cx.update(|cx| {
            cx.set_global(status);
            cx.refresh_windows();
        });
    });
    cx.set_global(Status::Pending {
        checked: change.is_some_and(|checked| !checked),
        _task: task,
    });
    cx.refresh_windows();
}

pub(super) fn refresh_on_entry(section: Section, cx: &mut App) {
    match cx.try_global::<Status>() {
        None => refresh(None, cx),
        Some(Status::Ready(_) | Status::Failed { .. }) if section == Section::General => {
            refresh(None, cx)
        }
        _ => {}
    }
}
