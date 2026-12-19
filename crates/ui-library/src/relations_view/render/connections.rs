use std::collections::BTreeSet;

use app_core::{
    links::LinkTarget,
    space::relations::{
        ConnectionEdit, FollowOrder, FollowState, GroupId, RelationUser, RelationshipChange,
    },
};
use gpui_kit::{
    Anchor, AnyElement, ClipboardItem, Context, Div, ScrollHandle, Window,
    assets::IconName,
    div,
    prelude::*,
    rgb,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        menu::{ContextMenuExt, DropdownMenu, PopupMenu, PopupMenuItem},
        popover::Popover,
        tab::Tab,
    },
};
use ui_core::{actions::MessageUser, navigation::MineTab, snapshot::Read};
use ui_kit::ui::{
    self,
    page::{
        BatchBar, PageHeader, PageLayout, RowActions, batch_action, batch_button, batch_remove,
        more_button, search_input, segmented_filter, soft_accent_colors, underline_tab, underline_tabs,
    },
};

use super::{Editor, EditorLocation, Following, Panel, RelationsEvent, RelationsView, column};
use crate::{
    relations_view::{OwnRelationsTab, feed::RelationFeed},
    user_card::UserCard,
};

impl RelationsView {
    pub(super) fn connections_page(
        &self,
        scroll: &ScrollHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tabs = [
            (OwnRelationsTab::Following, "my-following", "关注", self.counts.0),
            (OwnRelationsTab::Fans, "my-fans", "粉丝", self.counts.1),
        ];
        let busy = self.editing;
        let tabs = underline_tabs("my-relation-tabs").children(tabs.map(|(tab, id, label, count)| {
            underline_tab(id, label, self.panel == Some(tab.into()), self.palette)
                .gap_1()
                .when_some(count, |tab, count| {
                    tab.accessibility_label(format!("{label} {}", ui::grouped_count(count)))
                        .child(self.connection_badge(&ui::abbreviated_count(count), false))
                })
                .disabled(busy)
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.own_tab() != Some(tab) {
                        cx.emit(tab);
                    }
                }))
        }));
        let following = self.panel == Some(Panel::Following);
        let header = PageHeader::new(MineTab::Connections.label(), self.palette)
            .filter(tabs)
            .map(|header| {
                if following {
                    let header = header
                        .tool(
                            search_input(&self.search_input, cx)
                                .accessibility_id("my-following-search")
                                .disabled(busy),
                        )
                        .action(self.following_group_menu(cx));
                    match self.following {
                        Following::Quiet | Following::Search(_) => header,
                        _ => header.action(self.following_order(cx)),
                    }
                } else {
                    header.action(self.fans_filter(cx))
                }
            })
            .tool(self.feed_batch_button("manage-connections", cx));
        let header = if let Some(bar) = self.panel.and_then(|panel| self.feed_batch_bar(panel, cx)) {
            header.batch(bar)
        } else {
            header
        };
        let header = column().child(header).when(self.connections.menu.is_none(), |header| {
            header
                .children(self.editor_at(EditorLocation::Connections, cx))
                .when(self.editor.is_none(), |header| header.children(self.feedback()))
        });
        let body = column()
            .id("my-relation-scroll")
            .when(following, |body| {
                body.children(self.group_load_error(cx))
                    .when(self.managing_groups, |body| body.child(self.group_management(cx)))
                    .children(match &self.following {
                        Following::Search(name) => Some(self.muted(&format!("“{name}”的搜索结果"))),
                        _ => None,
                    })
            })
            .children(self.panel.map(|panel| self.render_feed(panel, window, cx)));
        PageLayout::library(scroll, header, body).render()
    }

    pub fn blacklist_batch_controls(
        &self,
        cx: &Context<Self>,
    ) -> (Button, Option<BatchBar>, Option<Div>) {
        (
            self.feed_batch_button("manage-platform-blacklist", cx),
            self.feed_batch_bar(Panel::Blacklist, cx),
            self.selection.is_active().then(|| self.feedback()).flatten(),
        )
    }

    fn feed_batch_button(&self, id: &'static str, cx: &Context<Self>) -> Button {
        batch_button(id, self.selection.is_active(), self.palette, cx)
            .disabled(self.editing)
            .on_click(cx.listener(|view, _, _, cx| {
                view.set_connection_menu(None, cx);
                view.selection.toggle();
                cx.notify();
            }))
    }

    fn following_group_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut options = vec![
            (Following::All, "全部关注".to_owned()),
            (Following::Group(GroupId::SPECIAL), "特别关注".to_owned()),
            (Following::Quiet, "悄悄关注".to_owned()),
        ];
        if let Read::Ready(groups) = &self.groups {
            options.extend(
                groups
                    .iter()
                    .filter(|group| group.id == GroupId::DEFAULT || group.id.is_custom())
                    .map(|group| (Following::Group(group.id), group.name.clone())),
            );
        }
        let selected = self.following.clone();
        let label = options
            .iter()
            .find(|(filter, _)| *filter == selected)
            .map(|(_, label)| label.as_str())
            .unwrap_or(if matches!(selected, Following::Search(_)) {
                "搜索结果"
            } else {
                "关注分组"
            });
        let managing = self.managing_groups;
        let view = cx.weak_entity();
        Button::new("my-following-groups")
            .secondary()
            .outline()
            .small()
            .label(label.to_owned())
            .dropdown_caret(true)
            .accessibility_label(format!("关注分组：{label}"))
            .disabled(self.editing)
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                let menu = options.iter().fold(menu, |menu, (filter, label)| {
                    let view = view.clone();
                    let choice = filter.clone();
                    menu.item(PopupMenuItem::new(label.clone()).checked(*filter == selected).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.set_following(choice.clone(), cx);
                                view.search_input
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                            });
                        },
                    ))
                });
                let management = view.clone();
                let create = view.clone();
                menu.separator()
                    .item(
                        PopupMenuItem::new("管理分组")
                            .checked(managing)
                            .on_click(move |_, _, cx| {
                                let _ =
                                    management.update(cx, |view, cx| view.toggle_group_management(cx));
                            }),
                    )
                    .item(PopupMenuItem::new("新建分组").icon(IconName::Plus).on_click(
                        move |_, window, cx| {
                            let create = create.clone();
                            window.defer(cx, move |window, cx| {
                                let _ =
                                    create.update(cx, |view, cx| view.edit_name(None, "", window, cx));
                            });
                        },
                    ))
            })
    }

    fn following_order(&self, cx: &Context<Self>) -> impl IntoElement {
        let orders = [(FollowOrder::Recent, "最近关注"), (FollowOrder::Frequent, "最常访问")];
        segmented_filter("my-following-order")
            .children(orders.map(|(_, label)| Tab::new().label(label).disabled(self.editing)))
            .selected_index(usize::from(self.order == FollowOrder::Frequent))
            .on_click(
                cx.listener(move |view, &index: &usize, _, cx| view.change_order(orders[index].0, cx)),
            )
    }

    fn fans_filter(&self, cx: &Context<Self>) -> impl IntoElement {
        segmented_filter("my-fans-filter")
            .children(["全部", "互相关注"].map(|label| Tab::new().label(label).disabled(self.editing)))
            .selected_index(usize::from(self.connections.mutual_only))
            .on_click(cx.listener(|view, &index: &usize, _, cx| view.set_mutual_filter(index == 1, cx)))
    }

    pub(super) fn user_card_grid(
        &self,
        panel: Panel,
        feed: &RelationFeed,
        count: usize,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let Some(grid) = self.user_grid else {
            return div();
        };
        let view = cx.weak_entity();
        let scope = feed.scope.clone();
        grid.render(count, window, move |rows, window, cx| {
            view.update(cx, |view, cx| {
                let Some(feed) = view.feed.as_ref().filter(|feed| feed.scope == scope) else {
                    return Vec::new();
                };
                let cards = feed.cards();
                if let Some(uid) = view.connections.menu
                    && !rows.card_range().any(|index| cards[index].uid == uid)
                {
                    let view = cx.weak_entity();
                    window.defer(cx, move |_, cx| {
                        let _ = view.update(cx, |view, cx| {
                            if view.connections.menu == Some(uid) {
                                view.set_connection_menu(None, cx);
                            }
                        });
                    });
                }
                rows.render(|index| view.relation_card(panel, cards[index], window, cx))
            })
            .unwrap_or_default()
        })
    }

    fn relation_card(
        &self,
        panel: Panel,
        user: &RelationUser,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let uid = user.uid;
        let open = cx.listener(move |_, _, _, cx| cx.emit(RelationsEvent::OpenSpace(uid)));
        let busy = self.editing;
        let blacklist = panel == Panel::Blacklist;
        let card = if blacklist {
            let uid_label = format!("UID {uid}");
            let subtitle = user
                .signature
                .as_deref()
                .or_else(|| (user.name != uid_label).then_some(uid_label.as_str()));
            UserCard::new(("relation-user", uid.get()), user.name.clone(), self.palette)
                .avatar(user.avatar.as_ref())
                .when_some(subtitle, |card, subtitle| card.subtitle(subtitle.to_owned()))
        } else {
            let relation = &user.relationship;
            UserCard::new(("connection", uid.get()), user.name.clone(), self.palette)
                .avatar(user.avatar.as_ref())
                .live(user.live)
                .subtitle(user.signature.as_deref().unwrap_or("暂无签名").to_owned())
                .when(relation.state == FollowState::Quiet, |card| {
                    card.badge(self.connection_badge("悄悄关注", false))
                })
                .when(relation.special(), |card| card.badge(self.connection_badge("★ 特别", true)))
        };
        if self.selection.is_active() {
            return card
                .selectable(
                    Checkbox::new(("select-connection", uid.get()))
                        .disabled(busy || !self.connection_selectable(panel, user))
                        .on_click(cx.listener(move |view, &checked: &bool, _, cx| {
                            view.select_connection(uid, checked, cx);
                        })),
                    self.selection.contains(uid),
                    window,
                    cx,
                )
                .into_any_element();
        }
        if blacklist {
            let name = user.name.clone();
            return card
                .link(
                    RowActions::in_group(UserCard::HOVER_GROUP).child(
                        ui::page::icon_button("space-unblock-user", IconName::ShieldOff, "解除拉黑")
                            .disabled(busy)
                            .on_click(cx.listener(move |view, _, window, cx| {
                                view.confirm_relationship_change(
                                    "解除拉黑",
                                    name.clone(),
                                    [uid].into(),
                                    RelationshipChange::Unblock,
                                    window,
                                    cx,
                                );
                            })),
                    ),
                    open,
                    window,
                    cx,
                )
                .into_any_element();
        }
        let menu = self.connection_menu(panel, user, cx);
        let more = more_button(("connection-more", uid.get()))
            .disabled(busy || self.connections.staged(uid).is_some())
            .dropdown_menu_with_anchor(Anchor::TopCenter, menu.clone());
        let more = if panel == Panel::Fans {
            RowActions::in_group(UserCard::HOVER_GROUP)
                .child(more)
                .into_any_element()
        } else {
            more.into_any_element()
        };
        let actions = div()
            .flex()
            .items_center()
            .gap_1()
            .child(self.connection_action(panel, user, window, cx))
            .child(more);
        card.link(actions, open, window, cx)
            .context_menu(menu)
            .into_any_element()
    }

    fn connection_badge(&self, label: &str, special: bool) -> Div {
        let color = rgb(if special {
            self.palette.warning.ink
        } else {
            self.palette.muted
        });
        div()
            .flex_none()
            .rounded_sm()
            .px_1()
            .text_xs()
            .whitespace_nowrap()
            .bg(color.opacity(0.10 * self.palette.interface_alpha()))
            .text_color(color)
            .child(label.to_owned())
    }

    fn connection_action(
        &self,
        panel: Panel,
        user: &RelationUser,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let uid = user.uid;
        let staged = self.connections.staged(uid);
        let relation = &user.relationship;
        let busy = self.editing;
        if relation.blocked() {
            return self.connection_badge("已拉黑", false).into_any_element();
        }
        if staged.is_some() || !relation.follows() {
            let label = if panel == Panel::Fans { "回关" } else { "关注" };
            return column()
                .items_end()
                .gap_0()
                .child(
                    Button::new(("follow-connection", uid.get()))
                        .small()
                        .compact()
                        .custom(soft_accent_colors(self.palette, cx))
                        .icon(IconName::Plus)
                        .label(label)
                        .disabled(staged == Some(true) || (staged.is_none() && busy))
                        .when(staged == Some(false), |button| button.tooltip("撤销取消关注"))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            if staged.is_some() {
                                view.undo_unfollow(uid, cx);
                            } else {
                                view.edit_feed(
                                    [uid].into(),
                                    ConnectionEdit::Relationship(RelationshipChange::Follow),
                                    cx,
                                );
                            }
                        })),
                )
                .when(staged == Some(false), |actions| {
                    actions.child(
                        Button::new(("undo-unfollow", uid.get()))
                            .xsmall()
                            .compact()
                            .ghost()
                            .label("撤销")
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.stop_propagation();
                                view.undo_unfollow(uid, cx);
                            })),
                    )
                })
                .into_any_element();
        }

        let open = self.connections.menu == Some(uid);
        let view = cx.weak_entity();
        let focus = window
            .use_keyed_state(("connection-trigger-focus", uid.get()), cx, |_, cx| cx.focus_handle());
        let focus = focus.read(cx).clone();
        let mutual = relation.state == FollowState::Mutual;
        let label = if mutual { "已互粉" } else { "已关注" };
        Popover::new(("connection-relationship", uid.get()))
            .anchor(Anchor::TopCenter)
            .w(ui::rem(264.))
            .p_2()
            .open(open)
            .trigger(
                Button::new(("connection-trigger", uid.get()))
                    .small()
                    .compact()
                    .secondary()
                    .label(label)
                    .dropdown_caret(true)
                    .aria_expanded(open)
                    .track_focus(&focus)
                    .disabled(busy)
                    .when(mutual, |button| button.icon(IconName::Repeat2)),
            )
            .on_open_change(move |&opened, window, cx| {
                let _ = view.update(cx, |view, cx| {
                    if opened && !view.editing {
                        view.set_connection_menu(Some(uid), cx);
                    } else if !opened && view.connections.menu == Some(uid) {
                        view.set_connection_menu(None, cx);
                        focus.focus(window, cx);
                    }
                });
            })
            .children(open.then(|| self.connection_relationship_menu(user, cx)))
            .into_any_element()
    }

    fn connection_relationship_menu(&self, user: &RelationUser, cx: &Context<Self>) -> Div {
        let uid = user.uid;
        let relation = &user.relationship;
        let groups: BTreeSet<_> = relation
            .groups()
            .iter()
            .copied()
            .filter(|group| group.is_custom())
            .collect();
        let special = relation.special();
        let busy = self.editing;
        let divider = || div().border_t_1().border_color(self.palette.panel_border());
        let group_picker = match &self.groups {
            Read::Ready(options) => column()
                .id("connection-groups")
                .max_h(ui::rem(216.))
                .overflow_y_scroll()
                .gap_1()
                .child(
                    Checkbox::new("connection-default-group")
                        .label("默认分组")
                        .checked(groups.is_empty())
                        .disabled(busy || groups.is_empty())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.edit_feed(
                                [uid].into(),
                                ConnectionEdit::AssignGroups(BTreeSet::new()),
                                cx,
                            );
                        })),
                )
                .children(options.iter().filter(|group| group.id.is_custom()).enumerate().map(
                    |(index, option)| {
                        let id = option.id;
                        let groups = groups.clone();
                        Checkbox::new(("connection-group", index))
                            .label(option.name.clone())
                            .checked(groups.contains(&id))
                            .disabled(busy)
                            .on_click(cx.listener(move |view, &checked: &bool, _, cx| {
                                let mut groups = groups.clone();
                                if checked {
                                    groups.insert(id);
                                } else {
                                    groups.remove(&id);
                                }
                                view.edit_feed([uid].into(), ConnectionEdit::AssignGroups(groups), cx);
                            }))
                    },
                ))
                .into_any_element(),
            Read::Failed(_) => column().children(self.group_load_error(cx)).into_any_element(),
            _ => self.muted("正在读取关注分组…").into_any_element(),
        };
        column()
            .child(self.muted("设置分组"))
            .child(group_picker)
            .when(matches!(self.editor, Some(Editor::GroupName(None))), |menu| {
                menu.child(self.group_name_form(
                    cx,
                    self.action("cancel-connection-group", "取消", false, cx, |view, _, cx| {
                        view.close_editor(cx)
                    }),
                ))
            })
            .when(self.editor.is_none(), |menu| {
                menu.child(
                    Button::new("create-connection-group")
                        .small()
                        .ghost()
                        .icon(IconName::Plus)
                        .label("新建分组")
                        .justify_start()
                        .disabled(busy)
                        .on_click(
                            cx.listener(|view, _, window, cx| view.edit_name(None, "", window, cx)),
                        ),
                )
            })
            .child(divider())
            .child(
                Button::new("special-connection")
                    .small()
                    .ghost()
                    .icon(IconName::Star)
                    .label(if special {
                        "取消特别关注"
                    } else {
                        "设为特别关注"
                    })
                    .justify_start()
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.edit_feed([uid].into(), ConnectionEdit::Special(!special), cx);
                    })),
            )
            .child(divider())
            .child(
                Button::new("unfollow-connection")
                    .small()
                    .ghost()
                    .justify_start()
                    .icon(IconName::X)
                    .text_color(rgb(self.palette.danger.ink))
                    .label("取消关注")
                    .disabled(busy)
                    .on_click(cx.listener(move |view, _, _, cx| view.stage_unfollow(uid, cx))),
            )
            .children(self.feedback())
    }

    fn connection_menu(
        &self,
        panel: Panel,
        user: &RelationUser,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + Clone + 'static {
        let uid = user.uid;
        let name = user.name.clone();
        let followed = user.relationship.follows();
        let blocked = user.relationship.blocked();
        let busy = self.editing || self.connections.staged(uid).is_some();
        let view = cx.weak_entity();
        move |menu, _, _| {
            let message_name = name.clone();
            let manage = view.clone();
            let remove = view.clone();
            let block = view.clone();
            let block_name = name.clone();
            let link = LinkTarget::user_home(uid).to_string();
            menu.when(followed, |menu| {
                menu.item(PopupMenuItem::new("设置分组").disabled(busy).on_click(
                    move |_, window, cx| {
                        let manage = manage.clone();
                        window.defer(cx, move |_, cx| {
                            let _ =
                                manage.update(cx, |view, cx| view.set_connection_menu(Some(uid), cx));
                        });
                    },
                ))
                .separator()
            })
            .item(
                PopupMenuItem::new("发私信")
                    .disabled(blocked)
                    .on_click(move |_, window, cx| {
                        window.dispatch_action(Box::new(MessageUser(uid, message_name.clone())), cx);
                    }),
            )
            .item(PopupMenuItem::new("复制主页链接").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(link.clone()));
            }))
            .item(PopupMenuItem::new("复制 UID").on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(uid.to_string()));
            }))
            .separator()
            .when(panel == Panel::Fans, |menu| {
                menu.item(PopupMenuItem::new("移除粉丝").danger().disabled(busy).on_click(
                    move |_, _, cx| {
                        let _ = remove.update(cx, |view, cx| {
                            view.edit_feed(
                                [uid].into(),
                                ConnectionEdit::Relationship(RelationshipChange::RemoveFan),
                                cx,
                            )
                        });
                    },
                ))
            })
            .item(
                PopupMenuItem::new("加入黑名单")
                    .danger()
                    .disabled(busy || blocked)
                    .on_click(move |_, window, cx| {
                        let _ = block.update(cx, |view, cx| {
                            view.confirm_relationship_change(
                                "加入黑名单",
                                block_name.clone(),
                                [uid].into(),
                                RelationshipChange::Block,
                                window,
                                cx,
                            );
                        });
                    }),
            )
        }
    }

    fn feed_batch_bar(&self, panel: Panel, cx: &Context<Self>) -> Option<BatchBar> {
        let candidates = self
            .feed
            .as_ref()
            .into_iter()
            .flat_map(|feed| &feed.users)
            .filter(|user| self.connection_selectable(panel, user))
            .map(|user| user.uid);
        let (label, change) = match panel {
            Panel::Following => ("批量取消关注", RelationshipChange::Unfollow),
            Panel::Fans => ("批量移除粉丝", RelationshipChange::RemoveFan),
            Panel::Blacklist => ("批量解除拉黑", RelationshipChange::Unblock),
            _ => return None,
        };
        let bar = self
            .selection
            .batch_bar(candidates, self.editing, self.palette, |view| &mut view.selection, cx)?
            .remove(
                batch_remove("remove-selected-users", label, self.palette, cx)
                    .disabled(self.editing || self.selection.is_empty())
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let targets = view.selection.targets();
                        view.confirm_relationship_change(
                            label,
                            format!("已选 {} 位用户", targets.len()),
                            targets,
                            change,
                            window,
                            cx,
                        );
                    })),
            );
        if panel == Panel::Following {
            Some(bar.action(self.batch_move_connections(cx)))
        } else {
            Some(bar)
        }
    }

    fn batch_move_connections(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut groups = vec![(GroupId::DEFAULT, "默认分组".to_owned())];
        let ready = if let Read::Ready(options) = &self.groups {
            groups.extend(
                options
                    .iter()
                    .filter(|group| group.id.is_custom())
                    .map(|group| (group.id, group.name.clone())),
            );
            true
        } else {
            false
        };
        let view = cx.weak_entity();
        batch_action("move-connections", IconName::FolderCog, "批量移动分组")
            .dropdown_caret(true)
            .disabled(self.editing || self.selection.is_empty() || !ready)
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                groups.iter().fold(menu, |menu, (id, label)| {
                    let id = *id;
                    let view = view.clone();
                    menu.item(PopupMenuItem::new(label.clone()).on_click(move |_, _, cx| {
                        let _ = view.update(cx, |view, cx| {
                            let groups = if id == GroupId::DEFAULT {
                                BTreeSet::new()
                            } else {
                                [id].into()
                            };
                            view.edit_feed(
                                view.selection.targets(),
                                ConnectionEdit::AssignGroups(groups),
                                cx,
                            );
                        });
                    }))
                })
            })
    }
}
