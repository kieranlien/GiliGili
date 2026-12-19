use app_core::list::{
    AddedOrder, ListItem, ListKey, WatchLaterCleanup, WatchLaterFilter, WatchLaterTransfer,
};
use chrono::Local;
use gpui_kit::{
    AnyElement, Context, Div, FontWeight, ObjectFit, Stateful, WeakEntity, Window,
    accesskit::Role,
    assets::IconName,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        menu::{ContextMenuExt, DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, rgb,
};

use ui_core::snapshot::Read;
use ui_core::services::CurrentSettings;
use ui_core::watch_sync::{self, Status};

use ui_kit::{
    gallery::{VideoCardAction, VideoCardMenu, VideoCardWrite, VideoCreator},
    ui::{
        self, AuthGateEmptyState,
        browse::{CONTROL_HEIGHT, FilterBar},
        page::*,
        settings::settings_switch,
    },
};

use super::{Append, Contents, LibraryEvent, LibraryList, LibraryView, actions::Change};

#[derive(Default)]
pub(super) struct HistoryGroups {
    day: Option<chrono::NaiveDate>,
    indexed: usize,
    groups: [Vec<usize>; 4],
}

impl HistoryGroups {
    fn update(&mut self, items: &[ListItem], today: chrono::NaiveDate) {
        if self.day != Some(today) {
            *self = Self { day: Some(today), ..Default::default() };
        }
        let yesterday = today.pred_opt();
        for (index, item) in items.iter().enumerate().skip(self.indexed) {
            let group = match item.viewed_at.map(|date| date.with_timezone(&Local).date_naive()) {
                Some(date) if date == today => 0,
                Some(date) if Some(date) == yesterday => 1,
                Some(date) if date < today => 2,
                _ => 3,
            };
            self.groups[group].push(index);
        }
        self.indexed = items.len();
    }
}

impl LibraryView {
    fn filters(&self, cx: &Context<Self>) -> FilterBar {
        let row = FilterBar::wrapping();
        match self.list {
            LibraryList::History => row.filter(self.history_filter(cx)),
            LibraryList::WatchLater => {
                let filters = [WatchLaterFilter::All, WatchLaterFilter::Unfinished];
                let filter = segmented_filter("watch-later-filter")
                    .h(CONTROL_HEIGHT)
                    .children(["全部", "未看完"])
                    .selected_index(usize::from(self.watch_later.filter == WatchLaterFilter::Unfinished))
                    .on_click(cx.listener(move |view, &index, _, cx| {
                        if !view.actions.working() && view.watch_later.filter != filters[index] {
                            view.watch_later.filter = filters[index];
                            view.submit(cx);
                        }
                    }));
                let current = self.watch_later.order;
                let label = match current {
                    AddedOrder::Newest => "最近添加",
                    AddedOrder::Oldest => "最早添加",
                };
                let view = cx.weak_entity();
                row.filter(filter).filter(
                    Button::new("watch-later-order")
                        .ghost()
                        .small()
                        .h(CONTROL_HEIGHT)
                        .label(label)
                        .dropdown_caret(true)
                        .disabled(self.actions.working())
                        .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |menu, _, _| {
                            [(AddedOrder::Newest, "最近添加"), (AddedOrder::Oldest, "最早添加")]
                                .into_iter()
                                .fold(menu, |menu, (order, label)| {
                                    menu.item(
                                        menu_item(&view, label, false, move |view, _, cx| {
                                            if !view.actions.working() && view.watch_later.order != order
                                            {
                                                view.watch_later.order = order;
                                                view.submit(cx);
                                            }
                                        })
                                        .checked(current == order),
                                    )
                                })
                        }),
                )
            }
        }
    }

    fn history_filter(&self, cx: &Context<Self>) -> gpui_kit::AnyElement {
        let categories = std::iter::once(None)
            .chain(self.history_categories.iter().cloned().map(Some))
            .collect::<Vec<_>>();
        let labels = categories
            .iter()
            .map(|category| {
                category
                    .as_ref()
                    .map_or_else(|| "全部".to_owned(), |category| category.name.clone())
            })
            .collect::<Vec<_>>();
        let selected = categories
            .iter()
            .position(|category| *category == self.history_category)
            .unwrap_or(0);
        let available = self.width / cx.global::<CurrentSettings>().0.scale();
        let filter_width: f32 = labels
            .iter()
            .map(|label| 24. + 14. * label.chars().count() as f32)
            .sum();
        if available >= 420. + filter_width {
            segmented_filter("history-filter")
                .h(CONTROL_HEIGHT)
                .children(labels)
                .selected_index(selected)
                .on_click(cx.listener(move |view, &index: &usize, _, cx| {
                    if !view.actions.working() && view.history_category != categories[index] {
                        view.history_category = categories[index].clone();
                        view.submit(cx);
                    }
                }))
                .into_any_element()
        } else {
            let view = cx.weak_entity();
            Button::new("history-filter")
                .ghost()
                .small()
                .h(CONTROL_HEIGHT)
                .label(labels[selected].clone())
                .dropdown_caret(true)
                .disabled(self.actions.working())
                .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |menu, _, _| {
                    categories.iter().zip(&labels).enumerate().fold(
                        menu,
                        |menu, (index, (category, label))| {
                            let category = category.clone();
                            menu.item(
                                menu_item(&view, label.clone(), false, move |view, _, cx| {
                                    if !view.actions.working() && view.history_category != category {
                                        view.history_category = category.clone();
                                        view.submit(cx);
                                    }
                                })
                                .checked(selected == index),
                            )
                        },
                    )
                })
                .into_any_element()
        }
    }

    fn menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let view = cx.weak_entity();
        let list = self.list;
        let has_completed = self.entries().is_some_and(|entries| entries.has_completed);
        let recording = self
            .account
            .as_ref()
            .and_then(|account| watch_sync::history_paused(account.uid, cx));
        let (recording, retry_status) = match recording {
            Some(Ok(paused)) => (Ok(paused), false),
            Some(Err(_)) => (Err("重试查询记录状态"), true),
            None => (Err("正在查询记录状态…"), false),
        };
        more_button("library-more")
            .h(CONTROL_HEIGHT)
            .disabled(self.actions.working() || self.entries().is_none())
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |menu, _, _| match list {
                LibraryList::History => {
                    let recording = match recording {
                        Ok(paused) => menu_item(
                            &view,
                            if paused {
                                "恢复观看记录"
                            } else {
                                "暂停观看记录"
                            },
                            false,
                            move |view, window, cx| {
                                view.change(Change::PauseHistory(!paused), window, cx)
                            },
                        ),
                        Err(label) => menu_item(&view, label, !retry_status, |view, _, cx| {
                            view.refresh_history_status(cx)
                        }),
                    };
                    menu.item(recording)
                        .separator()
                        .item(menu_item(
                            &view,
                            "删除已加载的已看完记录",
                            !has_completed,
                            |view, window, cx| view.delete_completed(window, cx),
                        ))
                        .item(
                            menu_item(&view, "清空全部记录", false, |view, window, cx| {
                                view.change(Change::ClearHistory, window, cx)
                            })
                            .danger(),
                        )
                }
                LibraryList::WatchLater => [
                    (WatchLaterCleanup::Invalid, "清空失效视频"),
                    (WatchLaterCleanup::Completed, "清空已看完视频"),
                    (WatchLaterCleanup::All, "清空全部"),
                ]
                .into_iter()
                .fold(menu, |menu, (cleanup, label)| {
                    menu.item(
                        menu_item(&view, label, false, move |view, window, cx| {
                            view.change(Change::ClearLater(cleanup), window, cx)
                        })
                        .when(matches!(cleanup, WatchLaterCleanup::All), PopupMenuItem::danger),
                    )
                }),
            })
    }

    fn watch_sync_control(&self, cx: &Context<Self>) -> Div {
        let status = watch_sync::status(cx);
        let disabled = matches!(status, Status::Incognito);
        let label = match status {
            Status::Incognito => "无痕模式 · 不同步进度".into(),
            Status::Off => "进度同步已关闭".into(),
            Status::Checking => "正在查询云端记录状态…".into(),
            Status::SignIn => "进度同步需要登录观看记录账号".into(),
            Status::Paused => "云端观看记录已暂停".into(),
            Status::On => "进度同步已开启".into(),
            Status::ShadowFailed(error) => format!("无法查询云端记录状态。{error}"),
            Status::ReportFailed(error) => format!("未能确认进度同步。{error}"),
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(rgb(self.palette.muted))
                    .child("同步进度"),
            )
            .child(
                settings_switch(
                    "library-watch-sync",
                    format!("同步进度：{label}"),
                    cx.global::<ui_core::services::CurrentSettings>().0.watch_sync_enabled(),
                    cx,
                )
                .disabled(disabled)
                .tooltip(label)
                .on_change(cx.listener(|_, enabled, _, cx| {
                    cx.emit(LibraryEvent::WatchSync(*enabled));
                })),
            )
    }

    fn selection_bar(&self, cx: &Context<Self>) -> Option<BatchBar> {
        let selection = self.selection.as_ref()?;
        let selectable = self.entries().map_or(0, |entries| entries.keys.len());
        let has_entries = selectable > 0;
        let all = has_entries && selection.len() == selectable;
        let busy = self.actions.working() || self.entries().is_none();
        let disabled = busy || selection.is_empty();
        let select_all = SelectionMark::from_selection(all, !selection.is_empty())
            .checkbox("select-loaded-library", "全选已加载")
            .disabled(busy || !has_entries)
            .on_click(cx.listener(|view, _, _, cx| view.select_loaded(cx)));
        let done = batch_done("finish-library-selection")
            .disabled(self.actions.working())
            .on_click(cx.listener(|view, _, _, cx| view.set_selection_mode(false, cx)));
        let bar = BatchBar::new(self.palette, select_all, selection.len(), done).remove(
            batch_remove("delete-selected-library", "删除", self.palette, cx)
                .disabled(disabled)
                .on_click(cx.listener(|view, _, window, cx| view.delete_selected(window, cx))),
        );
        Some(if matches!(self.list, LibraryList::WatchLater) {
            bar.action(self.transfer_action(WatchLaterTransfer::Copy, disabled, cx))
                .action(self.transfer_action(WatchLaterTransfer::Move, disabled, cx))
        } else {
            bar
        })
    }

    fn transfer_action(
        &self,
        operation: WatchLaterTransfer,
        disabled: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let (id, icon, label) = match operation {
            WatchLaterTransfer::Copy => ("copy-later-to-favorites", IconName::Copy, "复制到"),
            WatchLaterTransfer::Move => ("move-later-to-favorites", IconName::ArrowRight, "移动到"),
        };
        let button = batch_action(id, icon, label).dropdown_caret(true).disabled(disabled);
        let Some(transfer) = self.actions.transfer.as_ref().filter(|transfer| {
            matches!(
                (transfer.operation, operation),
                (WatchLaterTransfer::Copy, WatchLaterTransfer::Copy)
                    | (WatchLaterTransfer::Move, WatchLaterTransfer::Move)
            )
        }) else {
            return button
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.choose_transfer(operation, window, cx);
                }))
                .into_any_element();
        };
        let folders = transfer.folders.clone();
        let view = cx.weak_entity();
        button
            .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, _| {
                for folder in &folders {
                    let view = view.clone();
                    let folder = folder.clone();
                    menu = menu.item(PopupMenuItem::new(folder.title.clone()).on_click(
                        move |_, window, cx| {
                            let _ = view.update(cx, |view, cx| {
                                view.transfer_to(folder.clone(), operation, window, cx)
                            });
                        },
                    ));
                }
                menu
            })
            .into_any_element()
    }

    fn preview_section(&self, cx: &Context<Self>) -> Div {
        let history = matches!(self.list, LibraryList::History);
        let title = if self.local_history() {
            "观看记录（本机）"
        } else if history {
            "继续观看"
        } else {
            self.list.label()
        };
        let entries = self.entries();
        let items = entries.map_or(&[][..], |entries| &entries.items[..]);
        let settings = &cx.global::<CurrentSettings>().0;
        let loading = matches!(self.contents, Read::Idle | Read::Loading { .. });
        let rail = MediaRail::preview(self.width, settings, &self.scroll, items.len());
        let actions = div().when(!history && (loading || !items.is_empty()), |actions| {
            actions.child(list_playback_button(
                "watch-later-playback",
                !loading && !self.actions.working(),
                "播放全部稍后再看",
                self.palette,
                cx,
                Self::play_list,
            ))
        });
        let can_load = self.revalidation.is_none() && !self.actions.working();
        let prefetch = entries.is_some_and(|entries| entries.prefetch());
        let next = entries.map(|entries| &entries.next);
        let load_label = match next {
            Some(Append::Failed { .. }) => Some("加载失败，重试"),
            Some(Append::Ready(_)) if !prefetch => Some("继续加载"),
            _ => None,
        };
        let actions = actions.when_some(load_label, |row, label| {
            row.child(
                Button::new("more-preview")
                    .small()
                    .ghost()
                    .disabled(!can_load)
                    .label(label)
                    .on_click(cx.listener(|view, _, _, cx| view.retry_append(cx))),
            )
        });
        let more = Button::new("view-all")
            .label("查看全部")
            .on_click(cx.listener(|_, _, _, cx| cx.emit(LibraryEvent::ViewAll)));
        let section = div()
            .flex()
            .flex_col()
            .gap_1()
            .min_w_0()
            .when(can_load && prefetch, |section| rail.on_near_end(section, cx, Self::append))
            .child(rail.heading(
                title,
                actions.when(self.preview_failed, |row| {
                    row.child(ui::caption(self.palette).child("刷新失败，显示上次结果"))
                }),
                more,
            ));
        if items.is_empty() {
            if prefetch || matches!(next, Some(Append::Loading { .. })) {
                return section.child(rail.placeholder(cx));
            }
            let message = match &self.contents {
                Read::Idle | Read::Loading { .. } => return section.child(rail.placeholder(cx)),
                Read::Failed(error) if error.needs_sign_in() => "登录后查看",
                Read::Failed(_) => "暂时无法加载",
                Read::Ready(Contents::Guest) => "登录后查看",
                Read::Ready(_) if matches!(next, Some(Append::Failed { .. })) => "暂时无法加载更多内容",
                Read::Ready(_) if matches!(next, Some(Append::Ready(_))) => {
                    "最近的记录中没有符合条件的视频"
                }
                Read::Ready(_) if history => "暂无未看完的视频",
                Read::Ready(_) => "暂无稍后再看",
            };
            return section.child(ui::caption(self.palette).text_sm().py_2().child(message).when(
                matches!(self.contents, Read::Failed(_)),
                |row| {
                    row.child(
                        Button::new("retry")
                            .small()
                            .ghost()
                            .label("重试")
                            .on_click(cx.listener(|view, _, _, cx| view.refresh(cx))),
                    )
                },
            ));
        }
        section.child(rail.items(cx, move |view, index, width, cx| {
            let item = view.entries()?.items.get(index)?;
            let cover = thumbnail(
                ui::cover(item.cover.as_ref(), ObjectFit::Cover),
                item.duration,
                item.progress,
                view.palette,
            );
            let subtitle = [
                Some(item.subtitle.clone()).filter(|s| !s.is_empty()),
                progress_label(item.progress),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(" · ");
            let content = ui::page::media_card(
                ("preview", index),
                &item.title,
                subtitle,
                cover,
                width,
                view.palette,
            );
            Some(view.entry_link(content, item, cx))
        }))
    }

    fn body(&self, width: f32, cx: &Context<Self>) -> Div {
        let icon = match self.list {
            LibraryList::History => IconName::ListVideo,
            LibraryList::WatchLater => IconName::Clock,
        };
        match &self.contents {
            Read::Idle | Read::Loading { .. } => ui::append_loading(cx),
            Read::Failed(error) if error.needs_sign_in() => {
                ui::status(self.palette, ui::Notice::SignIn, "需要登录", Some(&error.to_string())).child(
                    ui_account::login_button("login-library", self.list.purpose(), cx, |view, _, cx| {
                        view.refresh_account(cx)
                    }),
                )
            }
            Read::Failed(error) => {
                ui::status(self.palette, ui::Notice::Error, "无法加载列表", Some(&error.to_string()))
                    .child(
                        Button::new("retry-library")
                            .label("重试")
                            .disabled(self.actions.working())
                            .on_click(cx.listener(|view, _, _, cx| view.first_page(&[], cx))),
                    )
            }
            Read::Ready(Contents::Guest) => {
                AuthGateEmptyState::WatchLater.render(self.palette, cx, ui_account::open_guest_login)
            }
            Read::Ready(Contents::Entries(entries)) if entries.items.is_empty() => empty_state(
                icon,
                if self.keyword.is_empty() {
                    match self.list {
                        LibraryList::History => "暂无观看记录",
                        LibraryList::WatchLater => "暂无稍后再看",
                    }
                } else {
                    "没有匹配的内容"
                },
                (!self.keyword.is_empty()).then_some("试试其他关键词。"),
                self.palette,
            ),
            Read::Ready(Contents::Entries(entries)) => {
                let settings = &cx.global::<CurrentSettings>().0;
                let scale = settings.scale();
                let metrics = ui::MediaRow::new(width / scale, scale);
                let later = matches!(self.list, LibraryList::WatchLater);
                let (grid, height) = self.layout.row_grid_with_metadata(width, settings, later);
                if later {
                    return div().child(grid.items(
                        entries.items.len(),
                        height,
                        cx,
                        move |view, index, cx| {
                            let item = view.entries()?.items.get(index)?;
                            Some(view.entry(index, item, metrics, None, cx).into_any_element())
                        },
                    ));
                }
                let history = &entries.history;
                let labels = ["今天", "昨天", "更早", "未注明日期"];
                div().flex().flex_col().gap_5().children(
                    history
                        .groups
                        .iter()
                        .enumerate()
                        .filter(|(_, indices)| !indices.is_empty())
                        .map(|(group, indices)| {
                            div()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .px_2()
                                        .pt_2()
                                        .pb_1()
                                        .text_sm()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(rgb(self.palette.muted))
                                        .child(labels[group]),
                                )
                                .child(grid.items(
                                    indices.len(),
                                    height,
                                    cx,
                                    move |view, position, cx| {
                                        let entries = view.entries()?;
                                        let index = *entries.history.groups[group].get(position)?;
                                        let item = entries.items.get(index)?;
                                        Some(
                                            view.entry(index, item, metrics, Some(group), cx)
                                                .into_any_element(),
                                        )
                                    },
                                ))
                        }),
                )
            }
        }
    }

    fn entry(
        &self,
        index: usize,
        item: &ListItem,
        metrics: ui::MediaRow,
        group: Option<usize>,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let progress = progress_label(item.progress);
        let grid = self.layout == MediaLayout::Grid;
        let history = group.is_some();
        let viewed = item.viewed_at.map(|date| {
            let format = match (group, grid) {
                (Some(0), true) => "今天 %H:%M",
                (Some(1), true) => "昨天 %H:%M",
                (Some(0 | 1), false) => "%H:%M",
                _ => "%Y-%m-%d %H:%M",
            };
            date.with_timezone(&Local).format(format).to_string()
        });
        let image = ui::cover(item.cover.as_ref(), ObjectFit::Cover);
        let cover = if history && grid {
            history_thumbnail(image, item.duration, item.progress, self.palette, viewed.clone())
        } else {
            thumbnail(image, item.duration, item.progress, self.palette)
        };
        let row = VideoRow::new(("library-entry", index), self.layout, metrics, self.palette)
            .compact(history || !grid);
        let mut subtitle = item.subtitle.clone();
        if !grid && let Some(progress) = &progress {
            if !subtitle.is_empty() {
                subtitle.push_str(" · ");
            }
            subtitle.push_str(progress);
        }
        let content = row.content(&item.title, &subtitle, Some(cover));
        let content = if self.selection.is_some() {
            content.into_any_element()
        } else {
            self.entry_link(content, item, cx)
        };
        let selection = self.selection.as_ref().zip(item.key.clone()).map(|(selection, key)| {
            RowSelection::new(
                format!("选择 {}", item.title),
                selection.contains(&key),
                self.actions.working(),
                cx.listener(move |view, &checked: &bool, _, cx| view.set_selected(&key, checked, cx)),
            )
        });
        let metadata = if history && grid { None } else { viewed };
        let actions = self.entry_actions(item, cx).map(|actions| {
            if !grid {
                actions.fade_on_hover(self.hovered == Some(index))
            } else {
                actions
            }
        });
        row.metadata(metadata.into_iter().chain(progress.filter(|_| !history && grid)))
            .selection(selection)
            .actions(actions)
            .render(content)
            .when(!grid, |row| {
                row.on_hover(cx.listener(move |view, &hovered, _, cx| {
                    if hovered || view.hovered == Some(index) {
                        view.hovered = hovered.then_some(index);
                        cx.notify();
                    }
                }))
            })
    }

    fn entry_link(&self, content: Stateful<Div>, item: &ListItem, cx: &Context<Self>) -> AnyElement {
        let accent = rgb(self.palette.accent);
        let hover = self.palette.hover_fill();
        let action = item.target.clone().map(|target| LibraryEvent::Open {
            target,
            progress: item.progress,
            play_now: false,
        });
        let play = action.clone();
        let busy = self.actions.working();
        let video = item.target.as_ref().and_then(|target| {
            VideoCardMenu::from_link(
                target,
                &item.title,
                item.cover.as_deref(),
                VideoCreator::known(item.owner_id, &item.subtitle),
            )
        });
        let content = content.when_some(action.filter(|_| !busy), |content, action| {
            content
                .role(Role::Link)
                .aria_label(item.title.clone())
                .cursor_pointer()
                .focusable()
                .tab_stop(true)
                .hover(move |content| content.text_color(accent))
                .focus_visible(move |content| content.bg(hover).text_color(accent))
                .on_click(cx.listener(move |view, _, _, cx| view.open_item(action.clone(), cx)))
        });
        match (video, self.list) {
            (Some(video), list) => {
                let video = video.on_play(cx.listener(move |view, _, _, cx| {
                    if let Some(LibraryEvent::Open { target, progress, .. }) = &play
                        && !view.actions.working()
                    {
                        view.open_item(
                            LibraryEvent::Open {
                                target: target.clone(),
                                progress: *progress,
                                play_now: true,
                            },
                            cx,
                        );
                    }
                }));
                let video = match list {
                    LibraryList::WatchLater => {
                        let remove = self.remove_later_item(item, cx);
                        video.watch_later_item(true, remove)
                    }
                    LibraryList::History => video,
                };
                VideoCardMenu::bind(content, Some(video))
            }
            (None, LibraryList::WatchLater) if matches!(item.key, Some(ListKey::WatchLater(_))) => {
                let remove = self.remove_later_item(item, cx);
                content
                    .focusable()
                    .tab_stop(true)
                    .context_menu(move |menu, _, _| menu.item(remove()))
                    .into_any_element()
            }
            (None, _) => content.into_any_element(),
        }
    }

    fn entry_actions(&self, item: &ListItem, cx: &Context<Self>) -> Option<RowActions> {
        if self.selection.is_some() {
            return None;
        }
        let (label, change) = match item.key.clone()? {
            ListKey::WatchLater(aid) => ("从稍后再看移除", Change::RemoveLater(vec![aid])),
            ListKey::History(key) => ("删除此条观看记录", Change::RemoveHistory(vec![key])),
        };
        let mut actions = RowActions::default();
        if matches!(self.list, LibraryList::History)
            && self.layout == MediaLayout::List
            && let Some(
                app_core::links::LinkTarget::Video(link)
                | app_core::links::LinkTarget::VideoComment(link, _),
            ) = &item.target
        {
            let action = VideoCardAction::Write(
                VideoCardWrite::WatchLater(link.id.clone()),
                ui_core::accounts::AccountChanges::revision(cx, app_core::accounts::Purpose::Main),
                None,
            );
            actions = actions.child(
                icon_button("history-add-later", IconName::Clock, "加入稍后再看")
                    .disabled(self.actions.working())
                    .on_click(move |_, window, cx| window.dispatch_action(Box::new(action.clone()), cx)),
            );
        }
        Some(
            actions.child(
                icon_button("delete-library-entry", IconName::Trash, label)
                    .disabled(self.actions.working())
                    .on_click(
                        cx.listener(move |view, _, window, cx| view.change(change.clone(), window, cx)),
                    ),
            ),
        )
    }

    fn remove_later_item(
        &self,
        item: &ListItem,
        cx: &Context<Self>,
    ) -> impl Fn() -> PopupMenuItem + use<> {
        let aid = match item.key {
            Some(ListKey::WatchLater(aid)) => Some(aid),
            _ => None,
        };
        let disabled = self.actions.working() || aid.is_none();
        let view = cx.weak_entity();
        move || {
            menu_item(&view, "从稍后再看移除", disabled, move |view, window, cx| {
                if let Some(aid) = aid {
                    view.change(Change::RemoveLater(vec![aid]), window, cx);
                }
            })
            .danger()
        }
    }

    fn append_status(&self, cx: &Context<Self>) -> Option<Div> {
        match &self.entries()?.next {
            Append::Loading { .. } => Some(ui::append_loading(cx)),
            Append::Failed { error, .. } => Some(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_center()
                    .items_center()
                    .gap_2()
                    .py_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(rgb(self.palette.muted))
                            .child(format!("无法加载更多内容。{error}")),
                    )
                    .child(
                        Button::new("retry-append-library")
                            .small()
                            .ghost()
                            .label("重试")
                            .disabled(self.actions.working())
                            .on_click(cx.listener(|view, _, _, cx| view.retry_append(cx))),
                    ),
            ),
            _ => None,
        }
    }
}

fn menu_item(
    view: &WeakEntity<LibraryView>,
    label: impl Into<gpui_kit::SharedString>,
    disabled: bool,
    run: impl Fn(&mut LibraryView, &mut Window, &mut Context<LibraryView>) + 'static,
) -> PopupMenuItem {
    let view = view.clone();
    PopupMenuItem::new(label)
        .disabled(disabled)
        .on_click(move |_, window, cx| {
            let _ = view.update(cx, |view, cx| run(view, window, cx));
        })
}

impl Render for LibraryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.preview {
            return self.preview_section(cx);
        }
        let busy = self.actions.working();
        if matches!(self.list, LibraryList::History)
            && let Read::Ready(Contents::Entries(entries)) = &mut self.contents
        {
            entries.history.update(&entries.items, Local::now().date_naive());
        }
        let has_items = self.entries().is_some_and(|entries| !entries.items.is_empty());
        let body = self.body(library_body_width(self.width, window), cx);
        let history = matches!(self.list, LibraryList::History);
        if !history && matches!(self.contents, Read::Ready(Contents::Guest)) {
            return body;
        }
        let mut toolbar = LibraryToolbar {
            search: Some(library_search(&self.search, cx).disabled(busy)),
            ..LibraryToolbar::default()
        };
        if self.account.is_some() {
            toolbar.filters = Some(self.filters(cx).into_any_element());
            toolbar.view = Some(
                self.layout
                    .switch("library-view", self.palette, cx, |view, layout, cx| {
                        if view.layout != layout {
                            view.layout = layout;
                            view.hovered = None;
                            view.scroll.set_offset(Default::default());
                            cx.notify();
                        }
                    })
                    .into_any_element(),
            );
            let selecting = self.selection.is_some();
            if matches!(self.list, LibraryList::WatchLater) {
                toolbar.primary.push(
                    list_playback_button(
                        "watch-later-playback",
                        !busy && has_items && !selecting,
                        "播放当前稍后再看列表",
                        self.palette,
                        cx,
                        Self::play_list,
                    )
                    .into_any_element(),
                );
            }
            toolbar.batch = Some(
                batch_button("library-selection-mode", selecting, self.palette, cx)
                    .disabled(busy || (!has_items && !selecting))
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.set_selection_mode(view.selection.is_none(), cx)
                    })),
            );
            toolbar.more = Some(self.menu(cx).into_any_element());
        }
        if self.local_history() {
            toolbar.filters = Some(div().text_sm().child("仅本机保存").into_any_element());
            let view = cx.weak_entity();
            toolbar.primary.push(
                Button::new("history-login")
                    .ghost()
                    .label("切换同步账号")
                    .dropdown_menu_with_anchor(gpui_kit::Anchor::TopCenter, move |mut menu, _, cx| {
                        use app_core::accounts::{Purpose, Identity};
                        use ui_core::accounts::AccountChanges;
                        if let Ok(accounts) =
                            ui_core::services::application(cx).accounts().and_then(|s| s.accounts())
                        {
                            for account in accounts {
                                menu = menu.item(menu_item(
                                    &view,
                                    account.name,
                                    false,
                                    move |_, window, cx| {
                                        if let Err(error) = ui_core::services::application(cx)
                                            .accounts()
                                            .and_then(|store| {
                                                AccountChanges::switch(
                                                    store.as_ref(),
                                                    Some(Purpose::History),
                                                    Identity::Saved(account.mid),
                                                    cx,
                                                )
                                            })
                                        {
                                            use gpui_kit::component::WindowExt;
                                            window.push_notification(error, cx);
                                        }
                                    },
                                ));
                            }
                        }
                        menu.item(menu_item(&view, "登录其他账号", false, |_, window, cx| {
                            ui_account::open_guest_login(Purpose::History, window, cx)
                        }))
                    })
                    .into_any_element(),
            );
            toolbar.primary.push(
                Button::new("clear-local")
                    .ghost()
                    .label("清空")
                    .disabled(busy)
                    .on_click(
                        cx.listener(|view, _, window, cx| view.change(Change::ClearHistory, window, cx)),
                    )
                    .into_any_element(),
            );
        } else if history {
            toolbar.primary.extend(toolbar.view.take());
            toolbar.primary.push(self.watch_sync_control(cx).into_any_element());
        }
        let header = toolbar.without_title(self.palette, self.selection_bar(cx));
        let can_append = !busy
            && self
                .entries()
                .is_some_and(|entries| matches!(entries.next, Append::Ready(_)));
        let on_bottom = cx.weak_entity();
        let threshold = window.rem_size() * 3.;
        let scroll = self.scroll.clone();
        let list = div()
            .when(can_append, |list| {
                list.on_children_prepainted(move |_, window, cx| {
                    if scroll.bounds().size.height > px(0.)
                        && scroll.max_offset().y + scroll.offset().y <= threshold
                    {
                        let view = on_bottom.clone();
                        window.defer(cx, move |_, cx| {
                            let _ = view.update(cx, |view, cx| view.append(cx));
                        });
                    }
                })
            })
            .id("library-items")
            .child(body)
            .children(self.append_status(cx));
        PageLayout::library(&self.scroll, header, list).render()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeZone, Utc};

    #[test]
    fn continue_watching_requires_a_target_and_unfinished_progress() {
        use app_core::{links::LinkTarget, list::Progress};
        use std::time::Duration;
        let mut item = ListItem {
            title: String::new(),
            subtitle: String::new(),
            owner_id: None,
            cover: None,
            target: LinkTarget::parse("https://www.bilibili.com/video/av123"),
            key: None,
            progress: None,
            duration: Some(Duration::from_secs(90)),
            viewed_at: None,
            queueable: true,
        };
        assert!(!LibraryList::History.preview_item(&item));
        assert!(LibraryList::WatchLater.preview_item(&item));
        item.progress = Some(Progress::Completed);
        assert!(!LibraryList::History.preview_item(&item));
        for seconds in [0, 1, 89, 90, 100] {
            item.progress = Some(Progress::Elapsed(Duration::from_secs(seconds)));
            assert_eq!(LibraryList::History.preview_item(&item), (1..90).contains(&seconds));
        }
        item.target = None;
        assert!(!LibraryList::WatchLater.preview_item(&item));
    }

    #[test]
    fn history_groups_append_once_and_update_at_midnight() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let item = |day: Option<chrono::NaiveDate>| ListItem {
            title: String::new(),
            subtitle: String::new(),
            owner_id: None,
            cover: None,
            target: None,
            key: None,
            progress: None,
            duration: None,
            viewed_at: day.map(|date| {
                Local
                    .from_local_datetime(&date.and_hms_opt(12, 0, 0).unwrap())
                    .unwrap()
                    .with_timezone(&Utc)
            }),
            queueable: false,
        };
        let items = [item(Some(today)), item(None), item(today.pred_opt()), item(Some(today))];
        let mut history = HistoryGroups::default();
        history.update(&items[..2], today);
        history.update(&items, today);
        history.update(&items, today);
        assert_eq!(history.groups, [vec![0, 3], vec![2], vec![], vec![1]]);
        history.update(&items, today.succ_opt().unwrap());
        assert_eq!(history.groups, [vec![], vec![0, 3], vec![2], vec![1]]);
    }
}
