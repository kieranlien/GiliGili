mod detail;
mod sidebar;

use app_core::{
    favorites::{FavoriteEntry, FavoriteEntryTarget, Folder, SubscriptionId},
    pgc::FollowStatus,
};
use gpui_kit::{
    AnyElement, Context, Div, ElementId, FontWeight, Stateful, Window,
    accesskit::Role,
    assets::IconName,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::{Input, Textarea},
        menu::{DropdownMenu, PopupMenuItem},
        tab::{Tab as Segment, TabBar},
    },
    div,
    prelude::*,
    px, rems, rgb,
};

use super::{
    Append, DetailOrigin, Editor, FavoritesEvent, FavoriteOrder, FavoritesTab, FavoritesView, Location,
    NoteKind, Page, Panel, Resources,
    reorder::{Direction, OrderItem, OrderList, OrderRow},
};
use ui_core::snapshot::Read;
use ui_core::services::CurrentSettings;
use ui_kit::{
    gallery::{CardMenu, CardRemoval, VideoCardMenu, VideoCreator},
    ui::{
        self, AuthGateEmptyState,
        browse::CONTROL_HEIGHT,
        grid::CardGrid,
        page::{
            LibraryToolbar, MediaLayout, PageLayout, RowActions, RowSelection, VideoRow, empty_state,
            icon_button, library_body_width, list_playback_button, more_button, segmented_filter,
        },
    },
};

impl FavoritesView {
    fn caption(&self, text: impl Into<String>) -> Div {
        ui::caption(self.palette).text_sm().child(text.into())
    }

    fn category_controls(&self, cx: &Context<Self>) -> Option<TabBar> {
        let disabled = self.work.is_some();
        Some(match self.tab {
            FavoritesTab::Anime | FavoritesTab::Films => {
                let options = FollowStatus::FOLLOWING;
                segmented_filter("favorite-follow-filters")
                    .children(
                        options
                            .map(|status| Segment::new().label(follow_label(status)).disabled(disabled)),
                    )
                    .when_some(
                        options.iter().position(|&status| status == self.follow),
                        TabBar::selected_index,
                    )
                    .on_click(cx.listener(move |view, &index: &usize, _, cx| {
                        let status = options[index];
                        if view.follow != status {
                            view.follow = status;
                            view.first(cx);
                        }
                    }))
            }
            FavoritesTab::Notes => {
                let options = [(NoteKind::Private, "未发布笔记"), (NoteKind::Published, "公开笔记")];
                segmented_filter("favorite-note-filters")
                    .children(options.map(|(_, label)| Segment::new().label(label).disabled(disabled)))
                    .when_some(
                        options.iter().position(|&(kind, _)| kind == self.notes),
                        TabBar::selected_index,
                    )
                    .on_click(cx.listener(move |view, &index: &usize, _, cx| {
                        let (kind, _) = options[index];
                        if view.notes != kind {
                            view.notes = kind;
                            view.first(cx);
                        }
                    }))
            }
            _ => return None,
        })
    }

    fn root_header(&self, cx: &Context<Self>) -> Div {
        if let Some(panel) = self.panel(cx) {
            return panel;
        }
        let mut toolbar = LibraryToolbar {
            filters: Some(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.tab.label())
                    .into_any_element(),
            ),
            ..LibraryToolbar::default()
        };
        toolbar
            .primary
            .extend(self.category_controls(cx).map(IntoElement::into_any_element));
        toolbar
            .without_title(self.palette, None)
            .when(!self.selected_notes.is_empty(), |header| {
                header.child(self.note_selection(cx))
            })
    }

    fn favorite_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let sortable = self.folders.iter().filter(|folder| !folder.is_default()).count() >= 2;
        let view = cx.weak_entity();
        more_button("favorite-actions")
            .h(CONTROL_HEIGHT)
            .disabled(self.busy() || self.panel.is_some())
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |menu, _, _| {
                let sort_view = view.clone();
                menu.item(PopupMenuItem::new("收藏夹排序").disabled(!sortable).on_click(
                    move |_, _, cx| {
                        let _ = sort_view.update(cx, |view, cx| {
                            view.panel = Some(Panel::FolderOrder(OrderList::new(view.folders.clone())));
                            view.scroll.set_offset(Default::default());
                            cx.notify();
                        });
                    },
                ))
            })
    }

    fn resource_order(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let selected = self.order;
        let all_on_season = self.searching_all() && self.folder_id().is_none();
        let reverse = self.reversed();
        let searchable = self.folder_id().is_some() || self.searching_all();
        let directions = [(false, "正序"), (true, "倒序")];
        let direction = directions[usize::from(reverse)].1;
        let label = match (searchable, reverse) {
            (true, true) => format!("{} · 倒序", selected.label()),
            (true, false) => selected.label().to_owned(),
            (false, _) => direction.to_owned(),
        };
        Button::new("favorite-order")
            .small()
            .ghost()
            .h(CONTROL_HEIGHT)
            .dropdown_caret(true)
            .label(label)
            .disabled(self.busy())
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, _| {
                if searchable {
                    for order in FavoriteOrder::ALL {
                        let view = view.clone();
                        menu = menu.item(
                            PopupMenuItem::new(order.label()).checked(order == selected).on_click(
                                move |_, _, cx| {
                                    let _ = view.update(cx, |view, cx| {
                                        if view.order != order {
                                            view.order = order;
                                            view.first(cx);
                                        }
                                    });
                                },
                            ),
                        );
                    }
                    if all_on_season {
                        return menu;
                    }
                    menu = menu.separator();
                }
                directions.into_iter().fold(menu, |menu, (direction, label)| {
                    let view = view.clone();
                    menu.item(PopupMenuItem::new(label).checked(reverse == direction).on_click(
                        move |_, _, cx| {
                            let _ = view.update(cx, |view, cx| {
                                if view.reverse != direction {
                                    view.reverse = direction;
                                    view.first(cx);
                                }
                            });
                        },
                    ))
                })
            })
    }

    fn playback_control(
        &self,
        resources: Option<&Resources>,
        cx: &Context<Self>,
    ) -> ui::page::ListPlaybackButton {
        let tooltip = match self.location {
            _ if !self.keyword.is_empty() => "播放搜索结果中的全部视频",
            Location::Detail { id: SubscriptionId::Season(_), .. } => "播放此合集中的全部视频",
            _ => "播放当前收藏列表",
        };
        list_playback_button(
            "favorite-playback",
            !self.busy() && resources.is_some_and(|resources| !resources.items.is_empty()),
            tooltip,
            self.palette,
            cx,
            Self::play_list,
        )
    }

    fn set_subscription(
        &mut self,
        id: SubscriptionId,
        subscribed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !subscribed && matches!(id, SubscriptionId::Season(_)) {
            let revision = self.revision;
            let answer = ui::confirm_collection_unsubscribe(window, cx);
            cx.spawn_in(window, async move |view, cx| {
                if answer.recv().await == Ok(true) {
                    let _ = view.update_in(cx, |view, window, cx| {
                        if view.revision == revision {
                            view.apply_subscription(id, false, window, cx);
                        }
                    });
                }
            })
            .detach();
            return;
        }
        self.apply_subscription(id, subscribed, window, cx);
    }

    fn apply_subscription(
        &mut self,
        id: SubscriptionId,
        subscribed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let receipt = if subscribed {
            "已订阅"
        } else {
            "已取消订阅"
        };
        self.change(window, cx, receipt.into(), move |api, account| {
            api.favorites().set_favorite_subscription(account, id, subscribed)
        });
    }

    fn note_selection(&self, cx: &Context<Self>) -> Div {
        bar()
            .child(self.caption(format!("已选 {} 条笔记", self.selected_notes.len())))
            .child(
                Button::new("delete-selected-notes")
                    .small()
                    .label("删除所选笔记")
                    .disabled(self.busy())
                    .on_click(cx.listener(|view, _, window, cx| {
                        let ids = view.selected_notes.iter().copied().collect();
                        view.confirm_note_deletion(view.notes, ids, window, cx);
                    })),
            )
            .child(
                Button::new("clear-note-selection")
                    .small()
                    .ghost()
                    .label("清空选择")
                    .disabled(self.busy())
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.selected_notes.clear();
                        cx.notify();
                    })),
            )
    }

    fn order_card(
        &self,
        title: &str,
        subtitle: &str,
        cover: Option<&String>,
        cx: &Context<Self>,
    ) -> AnyElement {
        div()
            .id("favorite-order-card")
            .min_w_0()
            .flex_1()
            .flex()
            .items_center()
            .gap_3()
            .children(cover.map(|cover| self.media_row(cx).thumbnail(ui::video_cover(Some(cover)))))
            .child(self.card_text(title, subtitle))
            .into_any_element()
    }

    fn video_menu(
        &self,
        title: &str,
        cover: Option<&str>,
        event: &Option<FavoritesEvent>,
        creator: Option<VideoCreator>,
        cx: &Context<Self>,
    ) -> Option<VideoCardMenu> {
        match event {
            Some(FavoritesEvent::Video { link, card, .. }) => {
                let link = link.clone();
                let card = card.clone();
                Some(VideoCardMenu::new(link.clone(), title, cover, creator).on_play(cx.listener(
                    move |_, _, _, cx| {
                        cx.emit(FavoritesEvent::Video {
                            link: link.clone(),
                            card: card.clone(),
                            play_now: true,
                        });
                    },
                )))
            }
            Some(FavoritesEvent::Open(target)) => {
                VideoCardMenu::from_link(target, title, cover, creator)
            }
            _ => None,
        }
    }

    fn card_link(
        &self,
        element: Stateful<Div>,
        title: &str,
        event: Option<FavoritesEvent>,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let accent = self.palette.accent;
        let hover = self.palette.hover_fill();
        element.when_some(event, |item, event| {
            item.role(Role::Link)
                .aria_label(title.to_owned())
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(move |item| item.text_color(rgb(accent)))
                .focus_visible(move |item| item.bg(hover).text_color(rgb(accent)))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(event.clone())))
        })
    }

    fn card_text(&self, title: &str, subtitle: &str) -> Div {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(14.))
                    .line_height(px(22.))
                    .line_clamp(2)
                    .child(title.to_owned()),
            )
            .when(!subtitle.is_empty(), |item| item.child(self.caption(subtitle).line_clamp(2)))
    }

    fn media_row(&self, cx: &Context<Self>) -> ui::MediaRow {
        let scale = cx.global::<ui_core::services::CurrentSettings>().0.scale();
        ui::MediaRow::new(ui_kit::ui::page::content_width(self.detail_width(cx), scale), scale)
    }

    fn item(&self, cx: &Context<Self>) -> Div {
        bar()
            .flex_nowrap()
            .min_h(self.media_row(cx).height)
            .gap(px(12.))
            .py(px(8.))
    }

    fn category_entry(&self, index: usize, item: &FavoriteEntry, cx: &Context<Self>) -> Stateful<Div> {
        let selecting = !self.selected_notes.is_empty();
        let event = item.link.clone().filter(|_| !selecting).map(FavoritesEvent::Open);
        let video = self.video_menu(&item.title, item.cover.as_deref(), &event, None, cx);
        let busy = self.busy() || self.panel.is_some();
        let remove = item.action.filter(|_| !selecting).map(|action| {
            let label = match action {
                FavoriteEntryTarget::Note { .. } => "删除笔记",
                FavoriteEntryTarget::Pgc { .. } => "取消追更",
                _ => "取消收藏",
            };
            CardRemoval::new(
                label,
                busy,
                cx.listener(move |view, _, window, cx| match action {
                    FavoriteEntryTarget::Note { kind, id } => {
                        view.confirm_note_deletion(kind, vec![id], window, cx)
                    }
                    FavoriteEntryTarget::Pgc { season, status } => {
                        view.confirm_removal(
                            window,
                            cx,
                            "取消追更？",
                            None,
                            label,
                            move |view, window, cx| {
                                view.set_pgc_follow(
                                    season,
                                    status,
                                    FollowStatus::Unfollowed,
                                    window,
                                    cx,
                                );
                            },
                        );
                    }
                    _ => view.confirm_removal(
                        window,
                        cx,
                        "取消收藏这项内容？",
                        None,
                        label,
                        move |view, window, cx| {
                            view.change(window, cx, "已取消收藏".into(), move |api, account| {
                                api.favorite_categories().remove_favorite_entry(account, action)
                            });
                        },
                    ),
                }),
            )
        });
        let menu = if selecting {
            None
        } else {
            CardMenu::managed(video, item.link.as_ref(), remove.clone())
        };
        let row = VideoRow::new(
            ("favorite-entry-row", index),
            MediaLayout::List,
            self.media_row(cx),
            self.palette,
        )
        .menu(menu);
        let content = row.content(
            &item.title,
            &item.subtitle,
            item.cover.as_ref().map(|cover| ui::video_cover(Some(cover))),
        );
        let card = self.card_link(content, &item.title, event, cx);
        if let Some(FavoriteEntryTarget::Note { id, .. }) = item.action {
            let checked = self.selected_notes.contains(&id);
            let checkbox = Checkbox::new("select-favorite-note")
                .accessibility_label(format!("选择 {}", item.title))
                .checked(checked)
                .disabled(busy)
                .on_click(cx.listener(move |view, _: &bool, _, cx| view.toggle_note(id, cx)));
            return row
                .selection(Some(RowSelection::checkbox_only(checkbox, checked)))
                .actions(remove.map(|remove| RowActions::default().child(remove.button())))
                .render(card);
        }
        let actions = remove.map(|remove| {
            let actions = RowActions::default();
            let actions = if let Some(FavoriteEntryTarget::Pgc { season, status }) = item.action {
                let view = cx.entity().downgrade();
                actions.child(
                    Button::new(("favorite-follow-status", index))
                        .small()
                        .label(follow_label(status))
                        .disabled(self.busy())
                        .dropdown_menu_with_anchor(
                            gpui_kit::Anchor::TopCenter,
                            move |mut menu, _, _| {
                                for next in
                                    FollowStatus::FOLLOWING.into_iter().filter(|next| *next != status)
                                {
                                    let view = view.clone();
                                    menu = menu.item(PopupMenuItem::new(follow_label(next)).on_click(
                                        move |_, window, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                this.set_pgc_follow(season, status, next, window, cx);
                                            });
                                        },
                                    ));
                                }
                                menu
                            },
                        ),
                )
            } else {
                actions
            };
            actions.child(remove.button())
        });
        row.actions(actions).render(card)
    }

    fn empty(&self) -> Div {
        match self.location {
            Location::Favorites if self.tab == FavoritesTab::Videos => {
                empty_state(IconName::Folder, "暂无收藏夹", None, self.palette)
            }
            Location::Favorites => empty_state(IconName::Star, "暂无收藏", None, self.palette),
            Location::Detail { .. } => ui::notice(
                self.palette,
                if self.keyword.is_empty() {
                    "暂无内容"
                } else {
                    "没有匹配的内容"
                },
                None,
            ),
        }
    }

    fn body(&self, window: &Window, cx: &Context<Self>) -> Div {
        match &self.data {
            Read::Idle | Read::Loading { .. } => ui::notice(self.palette, "正在加载…", None),
            Read::Failed(error) if error.needs_sign_in() => {
                ui::status(self.palette, ui::Notice::SignIn, "登录后查看收藏", None).child(
                    ui_account::login_button(
                        "login-favorites",
                        app_core::accounts::Purpose::Main,
                        cx,
                        |view, _, cx| {
                            view.refresh_account(cx);
                        },
                    ),
                )
            }
            Read::Failed(error) => ui::request_notice(
                self.palette,
                "无法加载收藏",
                error,
                Button::new("retry-favorites")
                    .label("重试")
                    .on_click(cx.listener(|view, _, _, cx| view.load(cx))),
            ),
            Read::Ready(Page::Guest) => {
                AuthGateEmptyState::Favorites.render(self.palette, cx, ui_account::open_guest_login)
            }
            Read::Ready(Page::Resources(resources)) => self.resource_rows(resources, window, cx),
            Read::Ready(Page::Entries { items, .. }) if !items.is_empty() => {
                let width = library_body_width(self.detail_width(cx), window);
                let grid = CardGrid::fit(width, 8. * cx.global::<CurrentSettings>().0.scale(), 1);
                div().child(grid.items(items.len(), self.media_row(cx).height, cx, |view, index, cx| {
                    let Read::Ready(Page::Entries { items, .. }) = &view.data else {
                        return None;
                    };
                    Some(view.category_entry(index, items.get(index)?, cx).into_any_element())
                }))
            }
            _ => self.empty(),
        }
    }

    fn order_rows(&self, cx: &Context<Self>) -> Option<Vec<OrderRow>> {
        match self.panel.as_ref()? {
            Panel::FolderOrder(order) => Some(
                order
                    .items
                    .iter()
                    .enumerate()
                    .map(|(index, folder)| {
                        let card = self.order_card(
                            &folder.title,
                            &folder_summary(folder),
                            folder.cover.as_ref(),
                            cx,
                        );
                        self.order_row(order, index, card, cx)
                    })
                    .collect(),
            ),
            Panel::ResourceOrder { order, .. } => Some(
                order
                    .items
                    .iter()
                    .enumerate()
                    .map(|(index, (_, item))| {
                        let card = self.order_card(&item.title, &item.subtitle, item.cover.as_ref(), cx);
                        self.order_row(order, index, card, cx)
                    })
                    .collect(),
            ),
            _ => None,
        }
    }

    fn order_row<T: OrderItem>(
        &self,
        order: &OrderList<T>,
        index: usize,
        card: AnyElement,
        cx: &Context<Self>,
    ) -> OrderRow {
        let key = order.items[index].key();
        let buttons = Direction::ALL.map(|direction| {
            Button::new(direction.label())
                .small()
                .label(direction.label())
                .disabled(self.busy() || order.destination(index, direction).is_none())
                .on_click(cx.listener(move |view, event: &gpui_kit::ClickEvent, _, cx| {
                    view.move_order_item(key, direction, event.is_keyboard(), cx);
                }))
        });
        OrderRow {
            id: key.element_id(),
            revision: order.revision,
            child: self
                .item(cx)
                .flex_shrink_0()
                .bg(self.palette.field_fill())
                .block_mouse_except_scroll()
                .child(card)
                .children(buttons)
                .into_any_element(),
        }
    }

    fn editor(&self, editor: &Editor, cx: &Context<Self>) -> Div {
        let locked = editor.folder.as_ref().is_some_and(Folder::is_default);
        let busy = self.busy();
        let selected_cover = editor
            .local_cover
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        bar()
            .child(Input::new(&editor.title).w(rems(16.)).disabled(locked || busy))
            .when(!locked, |bar| {
                bar.child(Textarea::new(&editor.intro).w(rems(21.)).h(rems(4.5)).disabled(busy))
                    .child(
                        Button::new("choose-favorite-cover")
                            .label("选择封面")
                            .disabled(busy)
                            .on_click(cx.listener(|view, _, window, cx| view.choose_cover(window, cx))),
                    )
                    .when_some(selected_cover, |bar, name| bar.child(self.caption(name)))
                    .when(editor.cover.is_some() || editor.local_cover.is_some(), |bar| {
                        bar.child(
                            Button::new("clear-favorite-cover")
                                .label("移除封面")
                                .disabled(busy)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Some(Panel::Editor(editor)) = &mut view.panel {
                                        editor.cover = None;
                                        editor.local_cover = None;
                                        cx.notify();
                                    }
                                })),
                        )
                    })
            })
            .child(
                choice(
                    "favorite-folder-privacy",
                    if editor.public { "公开" } else { "私密" },
                    editor.public,
                )
                .disabled(busy)
                .on_click(cx.listener(|view, _, _, cx| {
                    if let Some(Panel::Editor(editor)) = &mut view.panel {
                        editor.public = !editor.public;
                        cx.notify();
                    }
                })),
            )
            .child(
                Button::new("save-favorite-folder")
                    .primary()
                    .label("保存收藏夹")
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| view.save_folder(window, cx))),
            )
    }

    fn panel(&self, cx: &Context<Self>) -> Option<Div> {
        let busy = self.busy();
        let inside = match self.panel.as_ref()? {
            Panel::Editor(editor) => self.editor(editor, cx),
            Panel::FolderOrder(_) => bar().child(
                Button::new("save-favorite-folder-order")
                    .primary()
                    .label("保存收藏夹顺序")
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| view.save_folder_order(window, cx))),
            ),
            Panel::ResourceOrder { .. } => bar().child(
                Button::new("save-favorite-resource-order")
                    .primary()
                    .label("保存视频顺序")
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, window, cx| view.save_resource_order(window, cx))),
            ),
            Panel::Share { folder, text } => {
                let folder = *folder;
                let text = text.clone();
                bar().child(Input::new(&text).w(rems(21.)).disabled(busy)).child(
                    Button::new("publish-favorite-folder")
                        .primary()
                        .label("发布动态")
                        .disabled(busy)
                        .on_click(cx.listener(move |view, _, window, cx| {
                            let text = text.read(cx).value().to_string();
                            view.change(window, cx, "已分享到动态".into(), move |api, account| {
                                api.favorites().share_favorite_folder(account, folder, &text)
                            });
                        })),
                )
            }
        };
        Some(
            inside.child(
                Button::new("close-favorite-panel")
                    .ghost()
                    .label("取消")
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.dismiss_panel(cx);
                    })),
            ),
        )
    }

    fn results(&self, window: &Window, cx: &Context<Self>) -> Div {
        let body = self.body(window, cx);
        let Read::Ready(data) = &self.data else {
            return body;
        };
        if self.panel.is_some() {
            return body;
        }
        let owner = cx.weak_entity();
        match data.next() {
            Append::Ready(_) if self.work.is_some() => body,
            Append::Ready(number) => {
                let number = *number;
                ui::page::on_list_near_bottom(
                    div().child(body),
                    ui::page::PaginationTrigger::HalfViewportBeforeBottom,
                    px(0.),
                    move |cx| {
                        let _ = owner.update(cx, |view, cx| view.append(number, cx));
                    },
                )
            }
            Append::Loading { .. } => body.child(ui::append_loading(cx)),
            Append::Failed { page, error } => {
                let number = *page;
                body.child(
                    bar()
                        .justify_center()
                        .py_2()
                        .child(self.caption(format!("无法加载更多内容。{error}")))
                        .child(
                            Button::new("retry-more-favorites")
                                .small()
                                .ghost()
                                .label("重试")
                                .disabled(self.work.is_some())
                                .on_click(cx.listener(move |view, _, _, cx| view.append(number, cx))),
                        ),
                )
            }
            Append::Finished => body,
        }
    }
}

impl Render for FavoritesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.reset_input) {
            self.input.update(cx, |input, cx| {
                input.set_value("", window, cx);
            });
        }
        if matches!(self.data, Read::Ready(Page::Guest)) {
            return self.body(window, cx);
        }
        let reveal = match self.panel.as_mut() {
            Some(Panel::FolderOrder(order)) => order.take_reveal(),
            Some(Panel::ResourceOrder { order, .. }) => order.take_reveal(),
            _ => None,
        };
        if let Some(index) = reveal {
            self.scroll.scroll_to_item(index);
        }
        let list = div().id("favorite-items");
        let list = if let Some(rows) = self.order_rows(cx) {
            list.flex().flex_col().gap_2().children(rows)
        } else {
            list.child(self.results(window, cx))
        };
        let header = match &self.location {
            Location::Favorites => self.root_header(cx).into_any_element(),
            Location::Detail { title, .. } => {
                let resources = match &self.data {
                    Read::Ready(Page::Resources(resources)) => Some(resources),
                    _ => None,
                };
                self.detail_header(title, resources, cx).into_any_element()
            }
        };
        let header = div()
            .when(!self.palette.has_wallpaper(), |header| {
                header.bg(rgb(self.palette.background))
            })
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .child(header);
        let detail = PageLayout::library(&self.scroll, header, list).render();
        self.with_directory(detail, cx)
    }
}

fn bar() -> Div {
    div().flex().flex_wrap().items_center().gap_2()
}

fn choice(id: impl Into<gpui_kit::ElementId>, label: &'static str, selected: bool) -> Button {
    let button = Button::new(id).label(label);
    if selected {
        button.primary()
    } else {
        button.ghost()
    }
}

fn folder_summary(folder: &Folder) -> String {
    let privacy = if folder.is_public() { "公开" } else { "私密" };
    format!("{privacy} · {} 个视频", folder.media_count)
}

fn follow_label(status: FollowStatus) -> &'static str {
    match status {
        FollowStatus::Finished => "看过",
        _ => status.label(),
    }
}
