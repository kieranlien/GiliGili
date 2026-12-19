use std::time::Duration;

use gpui_kit::{
    App, AppContext, ClipboardItem, Context, Div, ElementId, Entity, IntoElement, RenderOnce,
    SharedString, Task, Window,
    component::{Icon, button::Button, menu::PopupMenuItem},
    div,
    prelude::*,
    rgb,
};

pub const COPIED_LABEL: &str = "✓ 已复制";
const DURATION: Duration = Duration::from_millis(1200);

#[derive(Default)]
pub struct Feedback(Option<Task<()>>);

impl Feedback {
    pub fn pulse(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let mut feedback = Self::default();
            feedback.show(cx);
            feedback
        })
    }

    pub fn for_control(id: impl Into<ElementId>, window: &mut Window, cx: &mut App) -> Entity<Self> {
        window.use_keyed_state((id.into(), "feedback"), cx, |_, _| Self::default())
    }

    pub fn active(&self) -> bool {
        self.0.is_some()
    }

    pub fn copied_label<'a>(&self, idle: &'a str) -> &'a str {
        if self.active() { COPIED_LABEL } else { idle }
    }

    pub fn show(&mut self, cx: &mut Context<Self>) {
        self.0 = Some(cx.spawn(async move |state, cx| {
            cx.background_executor().timer(DURATION).await;
            let _ = state.update(cx, |state, cx| {
                state.0 = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

pub fn hud_capsule() -> Div {
    div()
        .rounded_full()
        .bg(rgb(0x171717).opacity(0.82))
        .text_color(rgb(0xffffff))
}

pub fn copy_menu_item(item: PopupMenuItem) -> PopupMenuItem {
    item.confirm_label(COPIED_LABEL, DURATION)
}

pub fn copy_text_item(label: impl Into<SharedString>, text: String) -> PopupMenuItem {
    copy_menu_item(PopupMenuItem::new(label)).on_click(move |_, _, cx| {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
    })
}

#[derive(IntoElement)]
pub struct CopyButton {
    id: ElementId,
    label: SharedString,
    text: String,
    icon: Option<Icon>,
    configure: Box<dyn FnOnce(Button) -> Button>,
}

impl CopyButton {
    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }
}

impl RenderOnce for CopyButton {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = Feedback::for_control(self.id.clone(), window, cx);
        let label = state.read(cx).copied_label(&self.label).to_owned();
        (self.configure)(Button::new(self.id).accessibility_label(label.clone()))
            .map(|button| {
                if let Some(icon) = self.icon {
                    button.icon(icon).label(label)
                } else {
                    button.child(
                        div()
                            .flex()
                            .flex_col()
                            .min_w_0()
                            .whitespace_nowrap()
                            .child(div().h_0().overflow_hidden().invisible().child(self.label))
                            .child(div().h_0().overflow_hidden().invisible().child(COPIED_LABEL))
                            .child(div().text_center().truncate().child(label)),
                    )
                }
            })
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(self.text.clone()));
                state.update(cx, |state, cx| state.show(cx));
            })
    }
}

pub fn copy_button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    text: String,
    configure: impl FnOnce(Button) -> Button + 'static,
) -> CopyButton {
    CopyButton {
        icon: None,
        id: id.into(),
        label: label.into(),
        text,
        configure: Box::new(configure),
    }
}
