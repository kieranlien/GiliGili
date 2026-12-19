use std::{collections::BTreeSet, fs, io::Write, num::NonZeroU64};

use app_core::{accounts::Purpose, links::SpaceLink};
use gpui_kit::{
    Anchor, ClipboardItem, Context, Div, Entity, PathPromptOptions, ScrollHandle, Stateful,
    Subscription, Task, Window,
    assets::IconName,
    base::input::{InputEvent, InputState},
    component::{
        Disableable, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        input::Input,
        menu::{DropdownMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    rems, rgb,
};
use tempfile::NamedTempFile;

use ui_core::{actions::OpenSettings, navigation::SettingsSection as Section};
use ui_library::user_card::{UserCard, UserCardGrid, UserSelection};

use ui_core::{
    accounts::{AccountChanges, numeric_uid},
    preferences::changes::{DataRestored, SearchSettingsChanged},
    services::DataWork,
};
use crate::{
    LocalHistory, MainView,
    navigation::{MineTab, Page, Route, Subpage},
    relations_view::{RelationsEvent, RelationsView},
    ui::{
        self, ConfirmAction, Palette,
        page::{
            PageHeader, PageLayout, RowActions, batch_button, batch_remove, empty_state, icon_button,
            underline_tab, underline_tabs,
        },
    },
};

use super::MineSubpage;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum BlacklistTab {
    #[default]
    Local,
    Platform,
    Search,
}

enum Tab {
    Local,
    Search(Result<Vec<NonZeroU64>, String>),
    Platform { revision: u64, list: PlatformList },
}

enum PlatformList {
    SignIn,
    Failed(String),
    Users(Entity<RelationsView>, [Subscription; 2]),
}

pub(crate) struct Blacklist {
    tab: Tab,
    input: Entity<InputState>,
    search_input: Entity<InputState>,
    search_error: Option<String>,
    notice: Option<String>,
    selection: UserSelection,
    dialog: Option<Task<()>>,
    _subscriptions: [Subscription; 4],
}

impl Blacklist {
    pub fn new(window: &mut Window, cx: &mut Context<MainView>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("UID，多个用逗号分隔"));
        let input_events = cx.subscribe_in(&input, window, |view, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                view.import_blacklist_input(window, cx);
            }
        });
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder("输入 UID"));
        let search_events =
            cx.subscribe_in(&search_input, window, |view, _, event, window, cx| match event {
                InputEvent::PressEnter { .. } => view.add_search_block(window, cx),
                InputEvent::Change => {
                    view.blacklist.search_error = None;
                    cx.notify();
                }
                _ => {}
            });
        Self {
            search_input,
            search_error: None,
            tab: Tab::Local,
            input,
            notice: None,
            selection: UserSelection::default(),
            dialog: None,
            _subscriptions: [
                input_events,
                search_events,
                cx.observe_global::<DataRestored>(MainView::refresh_search_blocks),
                cx.observe_global::<SearchSettingsChanged>(MainView::refresh_search_blocks),
            ],
        }
    }

    pub(super) fn tab(&self) -> BlacklistTab {
        match self.tab {
            Tab::Local => BlacklistTab::Local,
            Tab::Search(_) => BlacklistTab::Search,
            Tab::Platform { .. } => BlacklistTab::Platform,
        }
    }

    pub(crate) fn retain_local_selection(&mut self, keep: impl FnMut(&NonZeroU64) -> bool) {
        self.selection.retain(keep);
    }
}

impl MainView {
    pub(super) fn restore_blacklist_subpage(
        &mut self,
        tab: BlacklistTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.blacklist.tab() == tab {
            return;
        }
        if let Some(page) = self.current_page() {
            page.reset_scroll();
        }
        self.blacklist.selection.finish();
        match tab {
            BlacklistTab::Local => {
                self.blacklist.tab = Tab::Local;
                cx.notify();
            }
            BlacklistTab::Search => {
                self.blacklist.search_error = None;
                self.load_search_blocks(cx);
            }
            BlacklistTab::Platform => self.show_platform_blacklist(window, cx),
        }
    }

    pub(crate) fn refresh_blacklist_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Tab::Platform { revision, .. } = self.blacklist.tab
            && revision != AccountChanges::revision(cx, Purpose::Main)
        {
            self.show_platform_blacklist(window, cx);
        }
    }

    fn show_platform_blacklist(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let list = match crate::application(cx).space_client() {
            Err(error) => PlatformList::Failed(error.to_string()),
            Ok(client) => match client.uid() {
                None => PlatformList::SignIn,
                Some(uid) => {
                    let palette = self.palette(window);
                    let view = cx.new(|cx| {
                        let mut relations = RelationsView::for_blacklist(uid, window, cx);
                        relations.set_palette(palette, cx);
                        relations
                    });
                    let events = cx.subscribe_in(&view, window, |view, _, event, window, cx| {
                        let RelationsEvent::OpenSpace(uid) = *event;
                        view.open_space(SpaceLink::home(uid), window, cx);
                    });
                    let toolbar = cx.observe(&view, |main, sender, cx| {
                        if matches!(
                            main.history.current(),
                            Route::List(Page::Mine(MineTab::Blacklist), _)
                        ) && matches!(&main.blacklist.tab, Tab::Platform {
                                list: PlatformList::Users(active, _), ..
                            } if active == &sender)
                        {
                            cx.notify();
                        }
                    });
                    PlatformList::Users(view, [events, toolbar])
                }
            },
        };
        self.blacklist.tab = Tab::Platform {
            revision: AccountChanges::revision(cx, Purpose::Main),
            list,
        };
        cx.notify();
    }

    pub(super) fn blacklist_page(
        &self,
        scroll: &ScrollHandle,
        width: f32,
        palette: Palette,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tab = self.blacklist.tab();
        let local = tab == BlacklistTab::Local;
        let tabs = underline_tabs("blacklist-tabs").children(
            [
                ("blacklist-local", "本地", BlacklistTab::Local),
                ("blacklist-platform", "平台", BlacklistTab::Platform),
                ("blacklist-search", "仅搜索", BlacklistTab::Search),
            ]
            .map(|(id, label, target)| {
                underline_tab(id, label, tab == target, palette).on_click(cx.listener(
                    move |view, _, window, cx| {
                        view.open_subpage(Subpage::Mine(MineSubpage::Blacklist(target)), window, cx);
                    },
                ))
            }),
        );
        let mut header = PageHeader::new(MineTab::Blacklist.label(), palette).filter(tabs);
        if local {
            let busy = self.blacklist.dialog.is_some();
            header = header
                .tool(
                    Input::new(&self.blacklist.input)
                        .accessibility_id("blacklist-uids")
                        .cleanable(true)
                        .small()
                        .w(rems(14.))
                        .max_w_full(),
                )
                .tool(
                    Button::new("blacklist-import-text")
                        .primary()
                        .small()
                        .label("添加")
                        .on_click(cx.listener(|view, _, window, cx| {
                            view.import_blacklist_input(window, cx);
                        })),
                )
                .tool(self.blacklist_transfer_menu(cx))
                .tool(
                    batch_button(
                        "manage-local-blacklist",
                        self.blacklist.selection.is_active(),
                        palette,
                        cx,
                    )
                    .disabled(busy)
                    .on_click(cx.listener(|view, _, _, cx| {
                        view.blacklist.selection.toggle();
                        cx.notify();
                    })),
                );
            if let Some(bar) = self.blacklist.selection.batch_bar(
                self.home_feeds.local_blocks.keys().copied(),
                busy,
                palette,
                |view| &mut view.blacklist.selection,
                cx,
            ) {
                header = header.batch(
                    bar.remove(
                        batch_remove(
                            "remove-local-blacklist-selection",
                            "批量解除本地屏蔽",
                            palette,
                            cx,
                        )
                        .disabled(busy || self.blacklist.selection.is_empty())
                        .on_click(
                            cx.listener(|view, _, window, cx| view.confirm_local_unblock(window, cx)),
                        ),
                    ),
                );
            }
        }
        let mut feedback = None;
        let body = match &self.blacklist.tab {
            Tab::Local => {
                if self.blacklist.selection.is_active() {
                    feedback = self.local_blacklist_feedback(palette);
                }
                self.blocked_users(
                    self.home_feeds.local_blocks.keys().copied().collect(),
                    width,
                    palette,
                    window,
                    cx,
                )
            }
            Tab::Search(result) => {
                let busy = DataWork::busy(cx);
                let input = &self.blacklist.search_input;
                header = header
                    .tool(
                        Input::new(input)
                            .accessibility_id("search-block-uid")
                            .cleanable(true)
                            .small()
                            .w(rems(12.))
                            .max_w_full()
                            .disabled(busy),
                    )
                    .tool(
                        Button::new("add-search-block")
                            .primary()
                            .small()
                            .label("添加")
                            .disabled(busy || input.read(cx).value().trim().is_empty())
                            .on_click(
                                cx.listener(|view, _, window, cx| view.add_search_block(window, cx)),
                            ),
                    );
                feedback = Some(
                    div().text_sm().text_color(rgb(palette.muted)).child(
                        self.blacklist
                            .search_error
                            .clone()
                            .unwrap_or_else(|| "仅在搜索结果中隐藏这些用户及其发布的内容".into()),
                    ),
                );
                match result {
                    Ok(users) => self.blocked_users(users.clone(), width, palette, window, cx),
                    Err(error) => div()
                        .child(empty_state(
                            IconName::CircleAlert,
                            "无法读取搜索黑名单",
                            Some(error),
                            palette,
                        ))
                        .child(
                            Button::new("retry-search-blocks")
                                .secondary()
                                .small()
                                .label("重试")
                                .on_click(cx.listener(|view, _, _, cx| view.load_search_blocks(cx))),
                        ),
                }
            }
            Tab::Platform { list, .. } => match list {
                PlatformList::SignIn => div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(empty_state(IconName::Shield, "登录主账号以查看平台黑名单", None, palette))
                    .child(
                        Button::new("blacklist-sign-in")
                            .secondary()
                            .outline()
                            .small()
                            .label("账号与登录")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.open_settings(OpenSettings::Section(Section::Accounts), window, cx);
                            })),
                    ),
                PlatformList::Failed(error) => div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(empty_state(
                        IconName::CircleAlert,
                        "无法读取平台黑名单",
                        Some(error),
                        palette,
                    ))
                    .child(
                        Button::new("retry-platform-blacklist")
                            .secondary()
                            .outline()
                            .small()
                            .label("重试")
                            .on_click(cx.listener(|view, _, window, cx| {
                                view.show_platform_blacklist(window, cx);
                            })),
                    ),
                PlatformList::Users(view, _events) => {
                    let (button, bar, status) = view.update(cx, |view, cx| {
                        view.set_user_card_layout(width, palette, window, cx);
                        view.blacklist_batch_controls(cx)
                    });
                    feedback = status;
                    header = header.tool(button);
                    if let Some(bar) = bar {
                        header = header.batch(bar);
                    }
                    div().child(view.clone())
                }
            },
        };
        let header = div()
            .flex()
            .flex_none()
            .flex_col()
            .gap_2()
            .child(header)
            .children(feedback);
        PageLayout::library(scroll, header, div().id("mine-blacklist-scroll").child(body)).render()
    }

    fn blacklist_transfer_menu(&self, cx: &Context<Self>) -> impl IntoElement {
        let weak = cx.weak_entity();
        let busy = self.blacklist.dialog.is_some();
        Button::new("blacklist-transfer")
            .secondary()
            .outline()
            .small()
            .label("导入 / 导出")
            .icon(IconName::ChevronDown)
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                let paste = weak.clone();
                let import = weak.clone();
                let copy = weak.clone();
                let export = weak.clone();
                menu.item(PopupMenuItem::new("从剪贴板导入").on_click(move |_, window, cx| {
                    let parsed = cx
                        .read_from_clipboard()
                        .and_then(|item| item.text())
                        .ok_or_else(|| "剪贴板中没有文本。".to_owned())
                        .and_then(|text| parse_uids(&text));
                    let _ = paste.update(cx, |view, cx| view.import_blacklist(parsed, window, cx));
                }))
                .item(
                    PopupMenuItem::new("从文件导入")
                        .disabled(busy)
                        .on_click(move |_, window, cx| {
                            let _ = import.update(cx, |view, cx| view.import_blacklist_file(window, cx));
                        }),
                )
                .separator()
                .item(crate::ui::feedback::copy_menu_item(PopupMenuItem::new("复制 JSON")).on_click(
                    move |_, _, cx| {
                        let _ = copy.update(cx, |view, cx| match view.blacklist_json() {
                            Ok(json) => cx.write_to_clipboard(ClipboardItem::new_string(json)),
                            Err(error) => {
                                view.blacklist.notice = Some(error);
                                cx.notify();
                            }
                        });
                    },
                ))
                .item(PopupMenuItem::new("导出 JSON 文件").disabled(busy).on_click(
                    move |_, window, cx| {
                        let _ = export.update(cx, |view, cx| view.export_blacklist_file(window, cx));
                    },
                ))
            })
    }

    fn refresh_search_blocks(&mut self, cx: &mut Context<Self>) {
        if matches!(self.blacklist.tab, Tab::Search(_)) {
            self.load_search_blocks(cx)
        }
    }

    fn load_search_blocks(&mut self, cx: &mut Context<Self>) {
        let result = cx
            .global::<LocalHistory>()
            .store()
            .and_then(|store| store.search_blocked_users().map_err(|e| e.to_string()));
        if let Err(error) = &result {
            crate::local_data(cx).record_error("无法读取搜索黑名单", error);
        }
        self.blacklist.tab = Tab::Search(result);
        cx.notify();
    }

    fn add_search_block(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let value = self.blacklist.search_input.read(cx).value();
        let Some(uid) = numeric_uid(value.trim()) else {
            self.blacklist.search_error = Some("请输入有效的数字 UID。".into());
            cx.notify();
            return;
        };
        if self.set_search_block(uid, true, cx) {
            self.blacklist
                .search_input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn set_search_block(&mut self, uid: NonZeroU64, blocked: bool, cx: &mut Context<Self>) -> bool {
        if DataWork::busy(cx) || !matches!(self.blacklist.tab, Tab::Search(_)) {
            return false;
        }
        self.blacklist.search_error = match cx
            .global::<LocalHistory>()
            .store()
            .and_then(|store| store.set_search_user_blocked(uid, blocked).map_err(|e| e.to_string()))
        {
            Ok(()) => {
                cx.set_global(SearchSettingsChanged::new(None));
                None
            }
            Err(error) => {
                crate::local_data(cx).record_error("无法更新搜索黑名单", &error);
                Some(format!("无法更新搜索黑名单。{error}"))
            }
        };
        cx.notify();
        self.blacklist.search_error.is_none()
    }

    fn blocked_users(
        &self,
        users: Vec<NonZeroU64>,
        width: f32,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let tab = self.blacklist.tab();
        let search = tab == BlacklistTab::Search;
        let view = cx.weak_entity();
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(!search && !self.blacklist.selection.is_active(), |body| {
                body.children(self.local_blacklist_feedback(palette))
            })
            .when(users.is_empty(), |body| {
                body.h_full().child(
                    empty_state(
                        IconName::Shield,
                        if search {
                            "搜索黑名单为空"
                        } else {
                            "本地黑名单为空"
                        },
                        None,
                        palette,
                    )
                    .flex_1(),
                )
            })
            .when(!users.is_empty(), |body| {
                body.child(UserCardGrid::new(width, window).render(
                    users.len(),
                    window,
                    move |rows, window, cx| {
                        view.update(cx, |view, cx| {
                            if view.blacklist.tab() != tab {
                                return Vec::new();
                            }
                            rows.render(|index| {
                                let uid = users[index];
                                view.blocked_user_card(uid, palette, window, cx).into_any_element()
                            })
                        })
                        .unwrap_or_default()
                    },
                ))
            })
    }

    fn local_blacklist_feedback(&self, palette: Palette) -> Option<Div> {
        self.blacklist
            .notice
            .as_ref()
            .map(|notice| div().text_sm().text_color(rgb(palette.muted)).child(notice.clone()))
    }

    fn blocked_user_card(
        &self,
        uid: NonZeroU64,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let uid_label = format!("UID {uid}");
        let search = matches!(self.blacklist.tab, Tab::Search(_));
        let name = if search {
            &uid_label
        } else {
            self.home_feeds.local_blocks.get(&uid).unwrap_or(&uid_label)
        };
        let card = UserCard::new(("blocked-user", uid.get()), name.to_owned(), palette)
            .when(name != &uid_label, |card| card.subtitle(uid_label));
        if !search && self.blacklist.selection.is_active() {
            return card.selectable(
                Checkbox::new(("select-local-block", uid.get()))
                    .disabled(self.blacklist.dialog.is_some())
                    .on_click(cx.listener(move |view, &checked: &bool, _, cx| {
                        view.blacklist.selection.set(uid, checked);
                        cx.notify();
                    })),
                self.blacklist.selection.contains(uid),
                window,
                cx,
            );
        }
        let remove = if search {
            icon_button("remove-search-block", IconName::ShieldOff, "解除搜索屏蔽")
                .disabled(DataWork::busy(cx))
                .on_click(cx.listener(move |view, _, _, cx| {
                    view.set_search_block(uid, false, cx);
                }))
        } else {
            icon_button("remove-local-block", IconName::ShieldOff, "解除本地屏蔽")
                .on_click(cx.listener(move |view, _, _, cx| view.remove_local_block(uid, cx)))
        };
        card.link(
            RowActions::in_group(UserCard::HOVER_GROUP).child(remove),
            cx.listener(move |view, _, window, cx| view.open_space(SpaceLink::home(uid), window, cx)),
            window,
            cx,
        )
    }

    fn confirm_local_unblock(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let targets = self.blacklist.selection.targets();
        if targets.is_empty() || self.blacklist.dialog.is_some() {
            return;
        }
        let response = ui::confirm(
            window,
            cx,
            format!("解除 {} 位用户的本地屏蔽？", targets.len()),
            None,
            ConfirmAction::Danger("解除屏蔽"),
        );
        self.blacklist.dialog = Some(cx.spawn(async move |view, cx| {
            let confirmed = response.recv().await == Ok(true);
            let _ = view.update(cx, |view, cx| {
                view.blacklist.dialog = None;
                if confirmed && view.blacklist.tab() == BlacklistTab::Local {
                    let result = cx.global::<LocalHistory>().store().and_then(|store| {
                        store.unblock_authors(&targets).map_err(|error| error.to_string())
                    });
                    view.blacklist.notice = Some(match result {
                        Ok(removed) => {
                            view.blacklist.selection.retain(|uid| !targets.contains(uid));
                            view.home_feeds.local_blocks.retain(|uid, _| !targets.contains(uid));
                            view.refresh_local_blocks(cx);
                            format!("已解除 {removed} 位用户的本地屏蔽")
                        }
                        Err(error) => format!("无法批量解除本地屏蔽。{error}"),
                    });
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn remove_local_block(&mut self, uid: NonZeroU64, cx: &mut Context<Self>) {
        let result = cx
            .global::<LocalHistory>()
            .store()
            .and_then(|store| store.unblock_author(uid).map_err(|error| error.to_string()));
        self.blacklist.notice = match result {
            Ok(()) => {
                self.refresh_local_blocks(cx);
                None
            }
            Err(error) => Some(format!("无法解除本地屏蔽。{error}")),
        };
        cx.notify();
    }

    fn blacklist_notice(&mut self, notice: String, cx: &mut Context<Self>) {
        self.blacklist.notice = Some(notice);
        cx.notify();
    }

    fn import_blacklist_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let parsed = parse_uids(self.blacklist.input.read(cx).value().as_str());
        if self.import_blacklist(parsed, window, cx) {
            self.blacklist
                .input
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
    }

    fn import_blacklist(
        &mut self,
        parsed: Result<BTreeSet<NonZeroU64>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let result = parsed.and_then(|uids| {
            cx.global::<LocalHistory>()
                .store()?
                .import_blocked_authors(&uids)
                .map_err(|error| format!("无法保存本地黑名单。{error}"))
        });
        match result {
            Ok(added) => {
                self.refresh_local_blocks(cx);
                self.blacklist.notice = None;
                window.push_notification(format!("本地黑名单已添加 {added} 个 UID"), cx);
                cx.notify();
                true
            }
            Err(error) => {
                self.blacklist_notice(error, cx);
                false
            }
        }
    }

    fn import_blacklist_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("选择黑名单文件".into()),
        });
        self.blacklist.dialog = Some(cx.spawn_in(window, async move |view, cx| {
            let result = match prompt.await {
                Ok(Ok(Some(paths))) => match paths.into_iter().next() {
                    Some(path) => Some(
                        cx.background_executor()
                            .spawn(async move {
                                let text = fs::read_to_string(&path)
                                    .map_err(|error| format!("无法读取黑名单文件。{error}"))?;
                                parse_uids(&text)
                            })
                            .await,
                    ),
                    None => None,
                },
                Ok(Ok(None)) => None,
                Ok(Err(error)) => Some(Err(format!("无法打开文件选择窗口。{error}"))),
                Err(_) => Some(Err("文件选择窗口已关闭。".into())),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                view.blacklist.dialog = None;
                if let Some(result) = result {
                    view.import_blacklist(result, window, cx);
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn blacklist_json(&self) -> Result<String, String> {
        let uids: Vec<_> = self.home_feeds.local_blocks.keys().copied().collect();
        serde_json::to_string(&uids).map_err(|error| format!("无法导出黑名单。{error}"))
    }

    fn export_blacklist_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let json = match self.blacklist_json() {
            Ok(json) => json,
            Err(error) => {
                self.blacklist.notice = Some(error);
                cx.notify();
                return;
            }
        };
        let directory = dirs::download_dir()
            .or_else(dirs::home_dir)
            .unwrap_or_else(std::env::temp_dir);
        let prompt = cx.prompt_for_new_path(&directory, Some("blackMids.json"));
        self.blacklist.dialog = Some(cx.spawn_in(window, async move |view, cx| {
            let result = match prompt.await {
                Ok(Ok(Some(path))) => Some(
                    cx.background_executor()
                        .spawn(async move {
                            let write = || -> std::io::Result<()> {
                                let mut file =
                                    NamedTempFile::new_in(path.parent().unwrap_or(&directory))?;
                                file.write_all(json.as_bytes())?;
                                file.persist(path).map_err(|error| error.error)?;
                                Ok(())
                            };
                            write().map_err(|error| format!("无法导出黑名单文件。{error}"))
                        })
                        .await,
                ),
                Ok(Ok(None)) => None,
                Ok(Err(error)) => Some(Err(format!("无法打开文件保存窗口。{error}"))),
                Err(_) => Some(Err("文件保存窗口已关闭。".into())),
            };
            let _ = view.update_in(cx, |view, window, cx| {
                view.blacklist.dialog = None;
                match result {
                    Some(Ok(())) => {
                        view.blacklist.notice = None;
                        window.push_notification("已导出本地黑名单", cx);
                    }
                    Some(Err(error)) => view.blacklist.notice = Some(error),
                    None => {}
                }
                cx.notify();
            });
        }));
        cx.notify();
    }
}

fn parse_uids(text: &str) -> Result<BTreeSet<NonZeroU64>, String> {
    let text = text.trim();
    if text.starts_with('[') {
        serde_json::from_str(text).map_err(|error| format!("黑名单应为正整数 UID 的 JSON 数组。{error}"))
    } else {
        let uids = text
            .split(|ch: char| ch.is_whitespace() || matches!(ch, ',' | '，' | '、'))
            .filter(|uid| !uid.is_empty())
            .map(|uid| uid.parse().map_err(|_| format!("无效的 UID：{uid}")))
            .collect::<Result<BTreeSet<_>, _>>()?;
        if uids.is_empty() {
            return Err("请输入至少一个 UID。".into());
        }
        Ok(uids)
    }
}
