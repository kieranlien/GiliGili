use app_core::messages::{MessageTarget, SessionGroup};
use gpui_kit::{
    Context, Div,
    assets::IconName,
    component::{
        Selectable,
        button::{Button, ButtonVariants},
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
};
use ui_kit::ui;

use crate::{MessagesView, Screen};

impl MessagesView {
    pub(crate) fn inbox_shortcuts(&self, cx: &Context<Self>) -> Div {
        let narrow = self.layout.narrow();
        let active = matches!(self.screen, Screen::Assistant(_));
        let mut controls = div().flex().items_center().gap_1();
        if !narrow {
            controls = controls.child(
                self.header_button("assistant", "应援团助手", IconName::MessageCircle)
                    .track_focus(&self.assistant_trigger)
                    .selected(active)
                    .on_click(cx.listener(|view, _, window, cx| {
                        if matches!(view.screen, Screen::Assistant(_)) {
                            view.open_inbox(cx);
                        } else {
                            view.open_target(&MessageTarget::FanGroupAssistant, window, cx);
                        }
                    })),
            );
        }
        if !narrow && self.inbox.shortcuts.is_empty() {
            return controls;
        }
        let mut items: Vec<_> = self
            .inbox
            .shortcuts
            .iter()
            .map(|peer| (peer.name.clone(), MessageTarget::Conversation(peer.id)))
            .collect();
        if narrow {
            items.push(("应援团助手".into(), MessageTarget::FanGroupAssistant));
        }
        let view = cx.weak_entity();
        controls.child(
            ui::page::icon_button("inbox-more", IconName::Ellipsis, "更多私信入口")
                .when(narrow, |button| button.track_focus(&self.assistant_trigger))
                .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, _| {
                    for (label, target) in &items {
                        let view = view.clone();
                        let target = target.clone();
                        menu = menu.item(PopupMenuItem::new(label.clone()).on_click(
                            move |_, window, cx| {
                                let _ =
                                    view.update(cx, |view, cx| view.open_target(&target, window, cx));
                            },
                        ));
                    }
                    menu
                }),
        )
    }

    pub(super) fn assistant_view(&self, cx: &Context<Self>) -> Option<Div> {
        let Screen::Assistant(page) = &self.screen else {
            return None;
        };
        let group = SessionGroup::GROUP;
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .px_3()
            .py_2()
            .child(
                ui::page::icon_button("close-assistant", IconName::ArrowLeft, "返回私信").on_click(
                    cx.listener(|view, _, window, cx| {
                        view.open_inbox(cx);
                        window.focus(&view.assistant_trigger, cx);
                    }),
                ),
            )
            .child(self.title("应援团消息助手").flex_1().min_w_0().truncate())
            .child(
                Button::new("assistant-groups")
                    .ghost()
                    .label(group.title())
                    .icon(IconName::Users)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.open_group(group, group.title().into(), cx)
                    })),
            );
        let list = ui::virtual_list("assistant-list", &page.rows, cx, |view, row, cx| {
            let Screen::Assistant(page) = &view.screen else {
                return None;
            };
            let wrap = div().p_3().min_w_0();
            if row == page.items.len() {
                return Some(
                    wrap.flex()
                        .justify_center()
                        .child(view.list_status(
                            page,
                            "暂无应援团消息",
                            "加载更多消息",
                            "more-assistant",
                            Self::load_assistant,
                            cx,
                        ))
                        .into_any_element(),
                );
            }
            let item = page.items.get(row)?;
            Some(
                wrap.flex()
                    .flex_col()
                    .gap_2()
                    .border_b_1()
                    .border_color(view.palette.panel_border())
                    .children(
                        super::render::time_separator(None, item.timestamp)
                            .map(|time| view.caption(time)),
                    )
                    .child(view.message_body(None, &item.body, cx))
                    .into_any_element(),
            )
        });
        Some(
            div()
                .flex_1()
                .min_h_0()
                .min_w_0()
                .flex()
                .flex_col()
                .bg(self.palette.surface_fill())
                .child(header)
                .child(self.divider())
                .child(list),
        )
    }
}
