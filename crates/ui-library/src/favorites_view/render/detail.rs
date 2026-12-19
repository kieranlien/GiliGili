use gpui_kit::component::tooltip::ManagedTooltipExt as _;
use std::num::NonZeroU64;

use app_core::{
    favorites::{FavoriteResource, Folder, MANUAL_SORT_LIMIT, SubscriptionId, Transfer},
    links::LinkTarget,
};
use chrono::Utc;
use gpui_kit::{
    Anchor, Context, Div, FontWeight, ObjectFit, Window,
    assets::IconName,
    base::input::InputState,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        input::Input,
        tooltip::Tooltip,
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb,
};
use ui_core::services::CurrentSettings;
use ui_kit::{
    gallery::VideoCreator,
    ui::{
        self,
        browse::CONTROL_HEIGHT,
        page::{
            BatchBar, LibraryToolbar, PageHeader, RowActions, RowSelection, SelectionMark, VideoRow,
            batch_action, batch_done, batch_remove, icon_button, library_body_width, more_button,
            search_input, thumbnail,
        },
    },
};

use super::{DetailOrigin, FavoritesEvent, FavoritesView, Location, MediaLayout, Resources, bar};
use crate::{
    favorites_view::{Confirmation, Panel, SearchScope},
    relative_date,
};

impl FavoritesView {
    fn detail_heading(&self, title: &str, cx: &Context<Self>) -> Div {
        if self.searching_all() {
            return bar().child("全部收藏");
        }
        let info = self.details.info.as_ref();
        let title = info.map_or(title, |info| &info.title);
        let summary = info.map(|info| format!("{} 个视频", info.media_count));

        bar()
            .when(self.directory.is_none(), |bar| {
                bar.child(
                    icon_button("back-from-favorites", IconName::ArrowLeft, "返回")
                        .disabled(self.work.is_some())
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(FavoritesEvent::CloseFolder))),
                )
            })
            .child(div().min_w_0().line_clamp(2).child(title.to_owned()))
            .when(self.directory.is_none(), |bar| bar.children(self.folder_switcher(cx)))
            .children(summary.map(|summary| self.caption(summary).font_weight(FontWeight::NORMAL)))
    }

    fn folder_switcher(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let current = self.folder_id()?;
        if self.folders.iter().all(|folder| folder.id == current) {
            return None;
        }
        let view = cx.weak_entity();
        Some(
            icon_button("switch-favorite-folder", IconName::ChevronDown, "切换收藏夹")
                .disabled(self.work.is_some())
                .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, cx| {
                    let Some(owner) = view.upgrade() else { return menu };
                    owner.read(cx).folders.iter().fold(menu, |menu, folder| {
                        let view = view.clone();
                        let id = folder.id;
                        let title = folder.title.clone();
                        menu.item(PopupMenuItem::new(title.clone()).checked(id == current).on_click(
                            move |_, _, cx| {
                                if id != current {
                                    let _ = view.update(cx, |_, cx| {
                                        cx.emit(FavoritesEvent::Show(Location::Detail {
                                            id: SubscriptionId::Folder(id),
                                            title: title.clone(),
                                            origin: DetailOrigin::Folder,
                                        }));
                                    });
                                }
                            },
                        ))
                    })
                }),
        )
    }

    fn resource_search(&self, cx: &Context<Self>) -> Input {
        let input = search_input(&self.input, cx).disabled(self.work.is_some());
        if self.directory.is_none() || self.input.read(cx).value().trim().is_empty() {
            return input;
        }
        let scope = self.scope;
        let owner = cx.weak_entity();
        let current = if self.folder_id().is_some() {
            "此收藏夹"
        } else {
            "此合集"
        };
        let button = Button::new("favorite-search-scope")
            .small()
            .ghost()
            .compact()
            .disabled(self.work.is_some())
            .accessibility_label("搜索范围")
            .label(if scope == SearchScope::Current {
                "当前"
            } else {
                "全部"
            })
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                [(SearchScope::Current, current), (SearchScope::All, "全部收藏夹")]
                    .into_iter()
                    .fold(menu, |menu, (value, label)| {
                        let owner = owner.clone();
                        menu.item(PopupMenuItem::new(label).checked(scope == value).on_click(
                            move |_, _, cx| {
                                let _ = owner.update(cx, |view, cx| view.change_scope(value, cx));
                            },
                        ))
                    })
            });
        input.suffix(button)
    }

    pub(super) fn detail_header(
        &self,
        title: &str,
        resources: Option<&Resources>,
        cx: &Context<Self>,
    ) -> PageHeader {
        let header = PageHeader::new(self.detail_heading(title, cx), self.palette);
        if let Some(panel) = self.panel(cx) {
            return header.filter(panel);
        }
        let selecting = self.batch_selection.is_some();
        let toolbar = LibraryToolbar {
            search: self.searchable().then(|| self.resource_search(cx)),
            primary: vec![
                self.resource_order(cx).into_any_element(),
                self.playback_control(resources.filter(|_| !selecting), cx)
                    .into_any_element(),
            ],
            more: Some(self.folder_menu(resources, cx).into_any_element()),
            ..LibraryToolbar::default()
        };
        let header = header.library_toolbar(toolbar);
        if selecting && let Some(folder) = self.folder_id() {
            return header.batch(self.batch_toolbar(folder, resources, cx));
        }
        header
    }

    fn folder_menu(&self, resources: Option<&Resources>, cx: &Context<Self>) -> impl IntoElement {
        let layout = self.layout;
        let can_select = self.can_select_resources() && self.batch_selection.is_none();
        let has_items = resources.is_some_and(|page| !page.positions.is_empty());
        let owned = self.owned_folder().is_some();
        let folder_info = self
            .folder_id()
            .zip(self.details.info.clone())
            .filter(|(_, info)| !self.searching_all() && (owned || info.is_public()));
        let subscription = match self.location {
            Location::Detail { id, .. }
                if !self.searching_all()
                    && (self.folder_id().is_none()
                        || self.details.info.as_ref().is_some_and(Folder::is_public)) =>
            {
                self.details.subscribed.map(|subscribed| (id, subscribed))
            }
            _ => None,
        };
        let view = cx.weak_entity();
        more_button("favorite-folder-actions")
            .h(CONTROL_HEIGHT)
            .disabled(self.busy())
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |mut menu, _, _| {
                for (choice, label) in [(MediaLayout::Grid, "网格视图"), (MediaLayout::List, "列表视图")]
                {
                    let owner = view.clone();
                    menu = menu.item(PopupMenuItem::new(label).checked(layout == choice).on_click(
                        move |_, _, cx| {
                            let _ = owner.update(cx, |view, cx| {
                                if view.layout != choice {
                                    view.layout = choice;
                                    view.scroll.set_offset(Default::default());
                                    cx.notify();
                                }
                            });
                        },
                    ));
                }
                if can_select {
                    let owner = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new("批量管理")
                            .icon(IconName::SquareCheckBig)
                            .disabled(!has_items)
                            .on_click(move |_, _, cx| {
                                let _ = owner.update(cx, |view, cx| {
                                    if view.can_select_resources() && !view.busy() {
                                        view.batch_selection = Some(Default::default());
                                        cx.notify();
                                    }
                                });
                            }),
                    );
                }
                if let Some((id, subscribed)) = subscription {
                    let label = match (id, subscribed) {
                        (SubscriptionId::Folder(_), false) => "收藏此收藏夹",
                        (SubscriptionId::Folder(_), true) => "取消收藏夹订阅",
                        (SubscriptionId::Season(_), false) => "订阅合集",
                        (SubscriptionId::Season(_), true) => "取消合集订阅",
                    };
                    let owner = view.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new(label).icon(IconName::Bookmark).on_click(
                            move |_, window, cx| {
                                let _ = owner.update(cx, |view, cx| {
                                    view.set_subscription(id, !subscribed, window, cx)
                                });
                            },
                        ),
                    );
                }
                let Some((folder, info)) = &folder_info else {
                    return menu;
                };
                let folder = *folder;
                menu = menu.separator();
                if owned {
                    let edit_view = view.clone();
                    let edit_info = info.clone();
                    let sort_view = view.clone();
                    let clean_view = view.clone();
                    menu = menu
                        .item(PopupMenuItem::new("编辑收藏夹").icon(IconName::Pencil).on_click(
                            move |_, window, cx| {
                                let _ = edit_view.update(cx, |view, cx| {
                                    view.edit_folder(Some(edit_info.clone()), window, cx)
                                });
                            },
                        ))
                        .item(
                            PopupMenuItem::new("手动排序")
                                .icon(IconName::ArrowUpDown)
                                .disabled(!(2..=MANUAL_SORT_LIMIT).contains(&info.media_count))
                                .on_click(move |_, window, cx| {
                                    let _ = sort_view.update(cx, |view, cx| {
                                        view.start_resource_order(folder, window, cx)
                                    });
                                }),
                        )
                        .item(PopupMenuItem::new("清除失效内容").icon(IconName::Delete).on_click(
                            move |_, _, cx| {
                                let _ = clean_view.update(cx, |view, cx| {
                                    view.panel = Some(Panel::Confirm(Confirmation::Clean(folder)));
                                    cx.notify();
                                });
                            },
                        ));
                }
                if info.is_public() {
                    let share_view = view.clone();
                    if owned {
                        menu = menu.separator();
                    }
                    menu = menu
                        .item(
                            ui::feedback::copy_text_item("复制收藏夹链接", info.link().to_string())
                                .icon(IconName::Link2),
                        )
                        .item(PopupMenuItem::new("分享到动态").icon(IconName::Send).on_click(
                            move |_, window, cx| {
                                let _ = share_view.update(cx, |view, cx| {
                                    if view.uid.is_none() {
                                        cx.emit(FavoritesEvent::SignIn);
                                        return;
                                    }
                                    let text = cx.new(|cx| {
                                        InputState::new(window, cx).placeholder("分享留言（可选）")
                                    });
                                    view.panel = Some(Panel::Share { folder, text });
                                    cx.notify();
                                });
                            },
                        ));
                }
                if owned && !info.is_default() {
                    let delete_view = view.clone();
                    menu = menu.separator().item(
                        PopupMenuItem::new("删除收藏夹")
                            .icon(IconName::Trash)
                            .danger()
                            .on_click(move |_, window, cx| {
                                let _ = delete_view.update(cx, |view, cx| {
                                    view.confirm_folder_deletion(folder, window, cx);
                                });
                            }),
                    );
                }
                menu
            })
    }

    fn batch_toolbar(
        &self,
        folder: NonZeroU64,
        resources: Option<&Resources>,
        cx: &Context<Self>,
    ) -> BatchBar {
        let busy = self.busy();
        let selection = self.batch_selection.as_ref();
        let count = selection.map_or(0, |items| items.len());
        let loaded = resources.map_or(0, |resources| resources.positions.len());
        let mark = SelectionMark::from_selection(loaded > 0 && count == loaded, count > 0);
        let select_all = mark
            .checkbox("select-loaded-favorites", "全选已加载")
            .disabled(busy || loaded == 0)
            .on_click(cx.listener(|view, &checked: &bool, _, cx| {
                if let (
                    Some(selection),
                    ui_core::snapshot::Read::Ready(super::Page::Resources(resources)),
                ) = (&mut view.batch_selection, &view.data)
                {
                    if checked {
                        selection.clone_from(&resources.positions);
                    } else {
                        selection.clear();
                    }
                    cx.notify();
                }
            }));
        let done = batch_done("finish-favorite-management")
            .disabled(self.work.is_some())
            .on_click(cx.listener(|view, _, _, cx| view.finish_batch(cx)));
        let bar = BatchBar::new(self.palette, select_all, count, done).action(self.transfer_menu(
            folder,
            Transfer::Copy,
            cx,
        ));
        if self.owned_folder().is_some() {
            bar.action(self.transfer_menu(folder, Transfer::Move, cx)).remove(
                batch_remove("remove-favorite-resources", "移除", self.palette, cx)
                    .disabled(busy || count == 0)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.confirm_resource_removal(folder, view.selected_resources(), cx);
                    })),
            )
        } else {
            bar
        }
    }

    fn transfer_menu(
        &self,
        source: NonZeroU64,
        operation: Transfer,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let has_target = self.folders.iter().any(|folder| folder.id != source);
        let view = cx.weak_entity();
        let (id, icon, label) = match operation {
            Transfer::Copy => ("copy-favorite-resources", IconName::Copy, "复制到"),
            Transfer::Move => ("move-favorite-resources", IconName::ArrowRight, "移动到"),
        };
        batch_action(id, icon, label)
            .dropdown_caret(true)
            .disabled(
                self.busy()
                    || self.batch_selection.as_ref().is_none_or(|items| items.is_empty())
                    || !has_target,
            )
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, cx| {
                let Some(owner) = view.upgrade() else { return menu };
                owner.read(cx).folders.iter().filter(|folder| folder.id != source).fold(
                    menu,
                    |menu, folder| {
                        let target = folder.clone();
                        let view = view.clone();
                        menu.item(PopupMenuItem::new(folder.title.clone()).on_click(
                            move |_, window, cx| {
                                let _ = view.update(cx, |view, cx| {
                                    view.transfer(source, &target, operation, window, cx)
                                });
                            },
                        ))
                    },
                )
            })
    }

    pub(super) fn resource_rows(
        &self,
        resources: &Resources,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        if resources.items.is_empty() && matches!(resources.next, super::Append::Finished) {
            return self.empty();
        }
        let settings = &cx.global::<CurrentSettings>().0;
        let width = library_body_width(self.detail_width(cx), window);
        let (grid, height) = self.layout.row_grid_with_metadata(width, settings, false);
        let grid_mode = self.layout == MediaLayout::Grid;
        let row_gap = if grid_mode {
            30. * settings.scale()
        } else {
            grid.gap
        };
        let scale = settings.scale();
        let metrics = ui::MediaRow::new(width / scale, scale);
        let now = Utc::now();
        let selecting = self.batch_selection.is_some();
        div().child(grid.items_with_row_gap(
            resources.items.len(),
            height,
            px(row_gap),
            cx,
            move |view, index, cx| {
                let ui_core::snapshot::Read::Ready(super::Page::Resources(resources)) = &view.data
                else {
                    return None;
                };
                let item = resources.items.get(index)?;
                let creator = VideoCreator::known(item.owner_id, &item.subtitle);
                let event = item.target.as_ref().filter(|_| !selecting).map(|target| {
                    if let LinkTarget::Video(link) = target
                        && let Some(mut card) = ui_core::content_links::video_card_preview(
                            link,
                            &item.title,
                            creator.as_ref().map_or("", |creator| creator.name.as_str()),
                            item.owner_id,
                            item.cover.as_deref(),
                        )
                    {
                        card.duration = item.duration;
                        card.views = item.views;
                        FavoritesEvent::Video { link: link.clone(), card, play_now: false }
                    } else {
                        FavoritesEvent::Open(target.clone())
                    }
                });
                let cover = if item.target.is_some() {
                    thumbnail(
                        ui::cover(item.cover.as_ref(), ObjectFit::Cover),
                        item.duration,
                        None,
                        view.palette,
                    )
                } else {
                    thumbnail(div().size_full().bg(rgb(view.palette.surface)), None, None, view.palette)
                };
                let row =
                    VideoRow::new(("favorite-resource", index), view.layout, metrics, view.palette);
                let plays = item.views.map(|views| format!("{}播放", ui::abbreviated_count(views)));
                let (row, link) = if grid_mode {
                    let row = row.natural_title();
                    let subtitle = grid_subtitle(&item.subtitle, plays.as_deref());
                    let link = row.content(&item.title, &subtitle, Some(cover)).when_some(
                        item.added_at,
                        |link, date| {
                            let date =
                                date.with_timezone(&chrono::Local).format("收藏于 %Y-%m-%d").to_string();
                            link.managed_tooltip(move |window, cx| {
                                Tooltip::new(date.clone()).build(window, cx)
                            })
                        },
                    );
                    (row, link)
                } else {
                    let link = row.content(&item.title, &item.subtitle, Some(cover));
                    (
                        row.metadata(
                            [item.added_at.map(|time| relative_date(time, now)), plays]
                                .into_iter()
                                .flatten(),
                        ),
                        link,
                    )
                };
                let link = view.card_link(link, &item.title, item.cover.as_deref(), event, creator, cx);
                let selection = item.id.filter(|_| selecting && view.can_select_resources()).map(|id| {
                    let checked = view
                        .batch_selection
                        .as_ref()
                        .is_some_and(|items| items.contains_key(&id));
                    RowSelection::new(
                        format!("选择 {}", item.title),
                        checked,
                        view.busy() || view.panel.is_some(),
                        cx.listener(move |view, &checked: &bool, _, cx| {
                            view.set_resource_selection(id, checked, cx);
                        }),
                    )
                });
                Some(
                    row.selection(selection)
                        .actions(view.resource_actions(item, cx))
                        .render(link)
                        .into_any_element(),
                )
            },
        ))
    }

    fn resource_actions(&self, item: &FavoriteResource, cx: &Context<Self>) -> Option<RowActions> {
        if self.batch_selection.is_some() || self.panel.is_some() || !self.location.public() {
            return None;
        }
        let remove = self.folder_id().zip(item.id).filter(|_| self.owned_folder().is_some());
        let watch_later = match &item.target {
            Some(LinkTarget::Video(link)) => {
                let video = link.id.clone();
                Some(
                    icon_button("favorite-watch-later", IconName::Clock, "加入稍后再看")
                        .disabled(self.busy())
                        .on_click(cx.listener(move |view, _, window, cx| {
                            view.add_watch_later(video.clone(), window, cx)
                        })),
                )
            }
            _ => None,
        };
        let remove =
            remove.map(|(folder, id)| {
                icon_button("favorite-remove-resource", IconName::Trash, "移出收藏夹")
                    .disabled(self.busy())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.confirm_resource_removal(folder, vec![id], cx)
                    }))
            });
        (watch_later.is_some() || remove.is_some())
            .then(|| RowActions::default().children(watch_later).children(remove))
    }
}

fn grid_subtitle(creator: &str, plays: Option<&str>) -> String {
    match (creator.trim(), plays) {
        ("", plays) => plays.unwrap_or_default().to_owned(),
        (creator, None) => creator.to_owned(),
        (creator, Some(plays)) => format!("{creator} · {plays}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_subtitles_only_separate_present_fields() {
        assert_eq!(grid_subtitle("老王指南", Some("1.6万播放")), "老王指南 · 1.6万播放");
        assert_eq!(grid_subtitle("  ", Some("0播放")), "0播放");
        assert_eq!(grid_subtitle("已失效", None), "已失效");
        assert_eq!(grid_subtitle("", None), "");
    }
}
