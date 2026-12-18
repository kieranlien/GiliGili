use app_core::accounts::{Identity, Purpose};
use gpui_kit::{
    Anchor, Context, Div, ElementId, Entity, FontWeight, MouseButton, StyleRefinement, Window,
    assets::IconName,
    component::{
        Icon, WindowExt,
        button::{Button, ButtonVariants},
        popover::{Popover, PopoverState},
    },
    div,
    prelude::*,
    px, rgb,
};
use ui_core::{
    accounts::AccountChanges, actions::OpenSettings, navigation::SettingsSection as Section,
    services::application,
};
use ui_kit::ui::Palette;
use super::AccountView;

#[derive(IntoElement)]
pub struct Switcher {
    menu: Popover,
    accounts: Entity<AccountView>,
    right_click: bool,
}

impl RenderOnce for Switcher {
    fn render(self, window: &mut Window, cx: &mut gpui_kit::App) -> impl IntoElement {
        let accounts = self.accounts;
        if !self.right_click {
            return self
                .menu
                .on_open_change(move |open, _, cx| {
                    if *open {
                        accounts.update(cx, AccountView::refresh_memberships);
                    }
                })
                .into_any_element();
        }
        let state = window.use_keyed_state("account-switcher-open", cx, |_, _| false);
        let changed = state.clone();
        let held = accounts.clone();
        let menu = self.menu.open(*state.read(cx)).on_open_change(move |open, _, cx| {
            if *open {
                accounts.update(cx, AccountView::refresh_memberships);
            }
            changed.update(cx, |value, cx| {
                *value = *open;
                cx.notify();
            });
        });
        div()
            .relative()
            .w_full()
            .child(menu)
            .child(ui_kit::ui::page::long_press_menu(move |_, cx| {
                held.update(cx, AccountView::refresh_memberships);
                state.update(cx, |open, cx| {
                    *open = true;
                    cx.notify();
                });
            }))
            .into_any_element()
    }
}

pub fn switcher(
    accounts: Entity<AccountView>,
    trigger: Button,
    anchor: Anchor,
    mouse_button: MouseButton,
    scale: f32,
    palette: Palette,
) -> Switcher {
    let id = match mouse_button {
        MouseButton::Right => "navigation-accounts",
        _ => "mine-accounts",
    };
    let owner = accounts.clone();
    let menu = Popover::new(id)
        .anchor(anchor)
        .offset(px(6. * scale))
        .mouse_button(mouse_button)
        .bg(rgb(palette.popover))
        .trigger_style(StyleRefinement::default().w_full())
        .trigger(trigger)
        .p_1()
        .content(move |_, window, cx| account_menu(accounts.read(cx), scale, palette, window, cx));
    Switcher {
        menu,
        accounts: owner,
        right_click: mouse_button == MouseButton::Right,
    }
}

fn account_menu(
    accounts: &AccountView,
    scale: f32,
    palette: Palette,
    window: &Window,
    cx: &Context<PopoverState>,
) -> Div {
    let viewport = window.viewport_size();
    let title = |label: &'static str| {
        div()
            .px_2()
            .py_1()
            .text_xs()
            .font_weight(FontWeight::MEDIUM)
            .text_color(rgb(palette.muted))
            .child(label)
    };
    let button = |id: ElementId| {
        Button::new(id)
            .ghost()
            .flex_none()
            .w_full()
            .min_h(px(34. * scale))
            .px_2()
    };
    let action = |id: &'static str, icon, label: &'static str| {
        button(id.into()).accessibility_label(label).child(
            div()
                .flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(Icon::new(icon).size(px(16. * scale)))
                .child(div().truncate().child(label)),
        )
    };
    let mut menu = div()
        .max_w(px(288. * scale).min((viewport.width - px(40.)).max(px(1.))))
        .flex()
        .flex_col()
        .child(title("切换当前账号（全部用途）"));
    if let Ok(saved) = accounts.snapshot() {
        let main = saved.selected(Purpose::Main);
        let mut split = saved.assignments().filter(|&(_, identity)| identity != main).peekable();
        let is_split = split.peek().is_some();
        let choices = saved.accounts.iter().map(|account| {
            (
                Identity::Saved(account.mid),
                ("switch-account", account.mid.get()).into(),
                account.name.as_str(),
            )
        });
        let rows = choices
            .chain([(Identity::Guest, "switch-guest".into(), super::GUEST_MODE)])
            .map(|(identity, id, name)| {
                let selected = !is_split && identity == main;
                let profile = accounts.summary(identity);
                let avatar = profile.and_then(|profile| profile.avatar.as_ref());
                let membership = super::membership_label(profile);
                button(id)
                    .accessibility_label(
                        if selected {
                            format!("{name}，当前全部用途")
                        } else {
                            name.to_owned()
                        } + &membership
                            .as_ref()
                            .map_or_else(String::new, |label| format!("，{label}")),
                    )
                    .on_click(cx.listener(move |state, _, window, cx| {
                        state.dismiss(window, cx);
                        let result = application(cx).accounts().and_then(|store| {
                            AccountChanges::switch(store.as_ref(), None, identity, cx)
                        });
                        if let Err(error) = result {
                            window.push_notification(format!("无法切换账号：{error}"), cx);
                        }
                    }))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .w_full()
                            .min_w_0()
                            .child(div().flex_none().w(px(14. * scale)).when(selected, |check| {
                                check.child(
                                    Icon::new(IconName::Check)
                                        .size(px(14. * scale))
                                        .text_color(rgb(palette.accent)),
                                )
                            }))
                            .child(super::avatar(avatar, px(24. * scale), palette))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_col()
                                    .child(div().truncate().child(name.to_owned()))
                                    .children(membership.map(|membership| {
                                        div()
                                            .truncate()
                                            .text_xs()
                                            .text_color(rgb(palette.muted))
                                            .child(membership)
                                    })),
                            ),
                    )
            });
        menu = menu
            .child(
                div()
                    .id("account-choices")
                    .max_h(viewport.height * 0.4)
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .children(rows),
            )
            .when(is_split, |menu| {
                menu.child(
                    div()
                        .mt_1()
                        .pt_1()
                        .pb_1()
                        .border_t_1()
                        .border_color(rgb(palette.border))
                        .child(title("当前分流状态"))
                        .children(split.map(|(purpose, identity)| {
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .px_2()
                                .py_0p5()
                                .text_xs()
                                .child(
                                    div()
                                        .flex_none()
                                        .text_color(rgb(palette.muted))
                                        .child(purpose.label()),
                                )
                                .child(div().min_w_0().truncate().child(saved.label(identity)))
                        })),
                )
            });
    } else {
        menu = menu.child(title("无法读取已保存账号"));
    }
    menu.child(
        div()
            .mt_1()
            .pt_1()
            .border_t_1()
            .border_color(rgb(palette.border))
            .child(action("add-account", IconName::Plus, "添加新账号…").on_click(cx.listener(
                |state, _, window, cx| {
                    state.dismiss(window, cx);
                    super::open_add_account(window, cx);
                },
            )))
            .child(action("manage-accounts", IconName::Settings, "管理账号与用途").on_click(
                cx.listener(|state, _, window, cx| {
                    state.dismiss(window, cx);
                    window.dispatch_action(Box::new(OpenSettings::Section(Section::Accounts)), cx);
                }),
            )),
    )
}
