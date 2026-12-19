use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    time::Duration,
};

use app_core::{
    list::Progress,
    offline::{Entry, Key, Kind, MediaAvailability, Metadata, State, UpdateKind},
};
use gpui_kit::{
    Anchor, AnyElement, Context, Div, ElementId, Entity, FontWeight, ObjectFit, ScrollHandle, ListState,
    ListAlignment, Subscription, Window,
    accesskit::Role,
    assets::IconName,
    base::input::{InputEvent, InputState},
    component::{
        Disableable, Sizable,
        button::{Button, ButtonVariants},
        checkbox::Checkbox,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    div,
    prelude::*,
    px, relative, rgb,
};

use ui_kit::gallery::{CardMenu, CardRemoval};
use ui_downloads::{
    cache::{GroupKey, episode_order, group_key},
    cache_cover,
};

use crate::{
    MainView, PageContent, downloads,
    mine::MineSubpage,
    navigation::{Library, MineTab, Page, Subpage},
    ui::{
        self, ConfirmAction, Palette,
        page::{self, MediaLayout},
    },
};

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OfflineTab {
    #[default]
    Cached,
    Queue,
}

struct CacheItem {
    index: usize,
    playlist: Rc<[Key]>,
}

struct CacheGroup {
    keys: Rc<BTreeSet<Key>>,
    checked: RefCell<(std::rc::Weak<BTreeSet<Key>>, usize)>,
}

impl CacheGroup {
    fn new(keys: BTreeSet<Key>) -> Self {
        Self { keys: Rc::new(keys), checked: Default::default() }
    }

    fn selected_count(&self, selection: &Rc<BTreeSet<Key>>) -> usize {
        let mut cached = self.checked.borrow_mut();
        if !cached.0.upgrade().is_some_and(|old| Rc::ptr_eq(&old, selection)) {
            *cached = (Rc::downgrade(selection), self.keys.intersection(selection).count());
        }
        cached.1
    }
}

enum CacheRow {
    Download(usize),
    Heading {
        title: String,
        total: usize,
        shown: CacheGroup,
        first: usize,
    },
    Media(Vec<CacheItem>),
}

struct CacheIndex {
    cached: usize,
    columns: usize,
    visible: CacheGroup,
    rows: Vec<CacheRow>,
}

impl CacheIndex {
    fn build(entries: &[Entry], tab: OfflineTab, query: &str, columns: usize) -> Self {
        let mut cached = 0;
        let mut groups: BTreeMap<(GroupKey, Kind), Vec<usize>> = BTreeMap::new();
        let mut rows = Vec::new();
        let mut visible = BTreeSet::new();
        for (index, entry) in entries.iter().enumerate() {
            if OfflineTab::Cached.includes(entry) {
                cached += 1;
                if tab == OfflineTab::Cached {
                    groups
                        .entry((group_key(entry), entry.options.kind()))
                        .or_default()
                        .push(index);
                }
            } else if tab == OfflineTab::Queue && matches_query(entry, query) {
                visible.insert(entry.key());
                rows.push(CacheRow::Download(index));
            }
        }
        let (singles, series): (Vec<_>, Vec<_>) =
            groups.into_values().partition(|episodes| episodes.len() == 1);
        for mut episodes in singles.into_iter().chain(series) {
            episodes.sort_by_key(|&index| episode_order(&entries[index]));
            let shown = episodes
                .iter()
                .copied()
                .filter(|&i| matches_query(&entries[i], query))
                .collect::<Vec<_>>();
            let Some(&first) = shown.first() else { continue };
            let playlist: Rc<[Key]> = episodes.iter().map(|&i| entries[i].key()).collect();
            if episodes.len() > 1 {
                rows.push(CacheRow::Heading {
                    title: group_title(&entries[first]).to_owned(),
                    first,
                    total: episodes.len(),
                    shown: CacheGroup::new(shown.iter().map(|&i| entries[i].key()).collect()),
                });
            }
            for index in shown {
                visible.insert(entries[index].key());
                let item = CacheItem { index, playlist: playlist.clone() };
                if let Some(CacheRow::Media(row)) = rows.last_mut()
                    && row.len() < columns
                {
                    row.push(item);
                } else {
                    rows.push(CacheRow::Media(vec![item]));
                }
            }
        }
        Self {
            cached,
            columns,
            visible: CacheGroup::new(visible),
            rows,
        }
    }
}

pub struct CachePage {
    index: Option<CacheIndex>,
    rows: ListState,
    query: Entity<InputState>,
    tab: OfflineTab,
    selection: Option<Rc<BTreeSet<Key>>>,
    inspect: Option<Key>,
    layout: MediaLayout,
    _events: [Subscription; 3],
}

impl CachePage {
    pub fn new(window: &mut Window, cx: &mut Context<MainView>) -> Rc<RefCell<Self>> {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("搜索离线缓存"));
        let changed = cx.subscribe(&query, |view, query, event, cx| {
            if matches!(event, InputEvent::Change) {
                if let Some(page) = view.current_page()
                    && let PageContent::Offline(cache) = &page.content
                    && cache.borrow().query == query
                {
                    let mut cache = cache.borrow_mut();
                    cache.index = None;
                    cache.rows.scroll_to(Default::default());
                    page.scroll.set_offset(Default::default());
                }
                cx.notify();
            }
        });
        Rc::new_cyclic(|page: &std::rc::Weak<RefCell<Self>>| {
            let downloads = downloads::global(cx);
            let owner = page.clone();
            let progress =
                cx.subscribe(&downloads, move |view, _, _: &downloads::ProgressChanged, cx| {
                    if let Some(active) = view.offline()
                        && owner.upgrade().is_some_and(|page| Rc::ptr_eq(&page, active))
                        && active.borrow().tab == OfflineTab::Queue
                    {
                        cx.notify();
                    }
                });
            let page = page.clone();
            let queue =
                cx.observe(&downloads, move |view, queue, cx| {
                    let Some(cache) = page.upgrade() else { return };
                    let mut page = cache.borrow_mut();
                    page.index = None;
                    let queue = queue.read(cx);
                    let tab = page.tab;
                    if let Some(selection) = &mut page.selection {
                        Rc::make_mut(selection)
                            .retain(|key| queue.get(key).is_some_and(|entry| tab.includes(entry)));
                    }
                    if page.inspect.as_ref().is_some_and(|key| {
                        queue.get(key).is_none_or(|entry| entry.state != State::Complete)
                    }) {
                        page.inspect = None;
                    }
                    if view.offline().is_some_and(|active| Rc::ptr_eq(active, &cache)) {
                        cx.notify();
                    }
                });
            RefCell::new(Self {
                index: None,
                rows: ListState::new(0, ListAlignment::Top, px(320.)),
                query,
                tab: OfflineTab::default(),
                selection: None,
                inspect: None,
                layout: MediaLayout::default(),
                _events: [changed, queue, progress],
            })
        })
    }

    pub(crate) fn tab(&self) -> OfflineTab {
        self.tab
    }

    fn set_tab(&mut self, tab: OfflineTab) -> bool {
        if self.tab == tab {
            return false;
        }
        self.index = None;
        self.rows.scroll_to(Default::default());
        self.tab = tab;
        if let Some(selection) = &mut self.selection {
            Rc::make_mut(selection).clear();
        }
        self.inspect = None;
        true
    }
}

impl OfflineTab {
    fn includes(self, entry: &Entry) -> bool {
        (self == Self::Cached) == (entry.state == State::Complete)
    }
}

#[derive(Default)]
pub(super) struct OfflinePreview {
    scroll: ScrollHandle,
    indices: RefCell<Option<Rc<[usize]>>>,
}

impl OfflinePreview {
    pub(super) fn invalidate(&self) {
        self.indices.borrow_mut().take();
    }

    fn items(&self, entries: &[Entry]) -> Rc<[usize]> {
        self.indices
            .borrow_mut()
            .get_or_insert_with(|| {
                entries
                    .iter()
                    .enumerate()
                    .filter_map(|(index, entry)| OfflineTab::Cached.includes(entry).then_some(index))
                    .collect()
            })
            .clone()
    }
}

impl MainView {
    pub(crate) fn open_offline_queue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_page_with_subpage(
            Page::Mine(MineTab::Library(Library::Offline)),
            Subpage::Mine(MineSubpage::Offline(OfflineTab::Queue)),
            window,
            cx,
        );
    }

    pub(crate) fn restore_offline_subpage(&mut self, tab: OfflineTab, cx: &mut Context<Self>) {
        let Some(page) = self.current_page() else {
            return;
        };
        let PageContent::Offline(cache) = &page.content else {
            return;
        };
        if cache.borrow_mut().set_tab(tab) {
            page.reset_scroll();
            cx.notify();
        }
    }

    fn offline(&self) -> Option<&Rc<RefCell<CachePage>>> {
        match &self.current_page()?.content {
            PageContent::Offline(page) => Some(page),
            _ => None,
        }
    }

    pub(super) fn offline_preview(
        &self,
        preview: &OfflinePreview,
        width: f32,
        palette: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement + use<> {
        let downloads = downloads::global(cx);
        let queue = downloads.read(cx);
        let entries = queue.entries();
        let items = preview.items(entries.unwrap_or_default());
        let rail = page::MediaRail::new(width, &self.settings, &preview.scroll, items.len());
        let more = Button::new("manage-downloads").label("下载管理").on_click(cx.listener(
            |view, _, window, cx| {
                view.open_page(Page::Mine(MineTab::Library(Library::Offline)), window, cx)
            },
        ));
        let section = div()
            .id("offline-preview")
            .flex()
            .flex_col()
            .gap_1()
            .child(rail.heading("离线缓存", div(), more));
        if items.is_empty() {
            let (title, hint) = match entries {
                Ok(_) => ("暂无已缓存媒体", Some("在详情页选择「下载视频」，即可在这里离线观看。")),
                Err(_) if queue.opening() => ("正在读取离线缓存…", None),
                Err(_) => ("无法读取离线缓存", Some("请在下载管理中查看详情。")),
            };
            return section.child(
                page::empty_state(IconName::HardDrive, title, hint, palette)
                    .mt_1()
                    .rounded_lg()
                    .border_1()
                    .border_color(palette.panel_border())
                    .bg(palette.surface_fill().opacity(0.5)),
            );
        }
        let app = crate::application(cx);
        let scale = self.settings.scale();
        let compact = items.len() <= 2 && width / scale >= 640.;
        let card_width = (width - rail.gap()) / 2.;
        let count = items.len();
        let render = move |view: &Self, index: usize, width: f32, cx: &Context<Self>| {
            let queue = downloads.read(cx);
            let entry = queue.entries().ok()?.get(*items.get(index)?)?;
            let key = entry.key();
            let (duration, progress) = cache_progress(entry);
            let cover = page::thumbnail(
                cache_cover(app.offline().cover(entry), ObjectFit::Cover),
                Some(duration),
                progress,
                palette,
            );
            let media = queue.media_availability(&key);
            let available = matches!(media, Some(MediaAvailability::Available { .. }));
            let subtitle = if available {
                page::progress_label(progress).unwrap_or_else(|| "已缓存".into())
            } else if queue.checking_media() {
                "正在检查文件…".into()
            } else {
                "文件不可用".into()
            };
            let title = episode_title(entry);
            let card = if compact {
                let metrics = ui::MediaRow::new(card_width / scale, scale);
                div()
                    .id(("offline", index))
                    .w(px(card_width))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded_md()
                    .bg(palette.surface_fill())
                    .p_2()
                    .child(metrics.thumbnail(cover))
                    .pr(ui::rem(72.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(palette.title_weight())
                                    .line_clamp(2)
                                    .child(title.to_owned()),
                            )
                            .child(ui::caption(palette).text_xs().truncate().child(subtitle)),
                    )
            } else {
                page::media_card(("offline", index), title, subtitle, cover, width, palette)
            };
            let (menu, actions) = view.cached_controls(entry, media, None, queue.refreshing(), cx);
            let card = actions.attach(card, palette);
            Some(menu.attach(card.when(available, |card| {
                card.role(Role::Link)
                    .aria_label(title.to_owned())
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .hover(move |card| card.text_color(rgb(palette.accent)))
                    .focus_visible(move |card| card.bg(palette.hover_fill()))
                    .on_click(cx.listener(move |view, _, window, cx| {
                        let queue = downloads::global(cx);
                        let queue = queue.read(cx);
                        let Some(entry) = queue.get(&key) else { return };
                        let group = group_key(entry);
                        let mut episodes = queue
                            .entries()
                            .unwrap_or_default()
                            .iter()
                            .filter(|item| {
                                OfflineTab::Cached.includes(item)
                                    && item.options.kind() == key.kind
                                    && group_key(item) == group
                            })
                            .collect::<Vec<_>>();
                        episodes.sort_by_key(|entry| episode_order(entry));
                        let playlist = episodes.into_iter().map(Entry::key).collect();
                        view.open_cached(key.clone(), playlist, window, cx);
                    }))
            })))
        };
        if compact {
            section.child(rail.row((0..count).filter_map(|index| render(self, index, card_width, cx))))
        } else {
            section.child(rail.items(cx, render))
        }
    }

    pub fn offline_page(
        &self,
        scroll: &ScrollHandle,
        width: f32,
        palette: Palette,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(cache) = self.offline() else {
            return div().into_any_element();
        };
        let mut cache = cache.borrow_mut();
        let mut toolbar = page::LibraryToolbar {
            search: Some(page::library_search(&cache.query, cx)),
            ..page::LibraryToolbar::default()
        };
        let content = div().id("offline-items").flex().flex_col().gap_3();
        let entity = downloads::global(cx);
        let queue = entity.read(cx);
        let entries = match queue.entries() {
            Ok(entries) => entries,
            Err(message) if queue.opening() => {
                return ui::notice(palette, message, None).into_any_element();
            }
            Err(error) => {
                return page::PageLayout::library(
                    scroll,
                    toolbar.without_title(palette, None),
                    content.child(page::empty_state(
                        IconName::TriangleAlert,
                        "无法打开离线缓存",
                        Some(error),
                        palette,
                    )),
                )
                .render()
                .into_any_element();
            }
        };
        let tab = cache.tab;
        let query = cache.query.read(cx).value().trim().to_lowercase();
        let (grid, _) = cache.layout.row_grid(width, &self.settings);
        let columns = usize::from(grid.columns);
        if cache.index.as_ref().is_none_or(|index| index.columns != columns) {
            let index = CacheIndex::build(entries, tab, &query, columns);
            let top = cache.rows.logical_scroll_top();
            cache.rows.reset(index.rows.len());
            cache.rows.scroll_to(top);
            cache.index = Some(index);
        }
        let Some(index) = &cache.index else {
            return div().into_any_element();
        };
        let cached = index.cached;
        let tabs = [
            ("cached-tab", OfflineTab::Cached, format!("已缓存 · {cached}")),
            (
                "downloading-tab",
                OfflineTab::Queue,
                format!("下载任务 · {}", entries.len() - cached),
            ),
        ];
        toolbar.filters = Some(
            page::underline_tabs("offline-tabs")
                .children(tabs.into_iter().map(|(id, target, label)| {
                    page::underline_tab(id, label, tab == target, palette).on_click(cx.listener(
                        move |view, _, window, cx| {
                            view.open_subpage(Subpage::Mine(MineSubpage::Offline(target)), window, cx);
                        },
                    ))
                }))
                .into_any_element(),
        );
        if tab == OfflineTab::Cached {
            toolbar.view = Some(
                cache
                    .layout
                    .switch("cache-view", palette, cx, |view, layout, cx| {
                        let Some(page) = view.current_page() else { return };
                        let PageContent::Offline(cache) = &page.content else {
                            return;
                        };
                        let mut cache = cache.borrow_mut();
                        if cache.tab == OfflineTab::Cached && cache.layout != layout {
                            cache.layout = layout;
                            cache.rows.scroll_to(Default::default());
                            page.reset_scroll();
                            cx.notify();
                        }
                    })
                    .into_any_element(),
            );
        }
        let selecting = cache.selection.is_some();
        toolbar.batch =
            Some(page::batch_button("toggle-cache-selection", selecting, palette, cx).on_click(
                cx.listener(|view, _, _, cx| {
                    let Some(page) = view.offline() else {
                        return;
                    };
                    let mut page = page.borrow_mut();
                    page.selection = page.selection.is_none().then(Rc::default);
                    cx.notify();
                }),
            ));
        if tab == OfflineTab::Cached {
            let checking = queue.checking_media();
            toolbar.more = Some(
                page::more_button("offline-more")
                    .h(ui::browse::CONTROL_HEIGHT)
                    .disabled(cached == 0)
                    .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                        menu.item(
                            PopupMenuItem::new(if checking {
                                "正在检查文件…"
                            } else {
                                "重新检查文件"
                            })
                            .icon(IconName::RefreshCw)
                            .disabled(checking)
                            .on_click(|_, _, cx| {
                                downloads::global(cx).update(cx, |queue, cx| queue.check_media(cx))
                            }),
                        )
                    })
                    .into_any_element(),
            );
        }
        let batch = cache.selection.as_ref().map(|selection| {
            Self::cache_batch_actions(&index.visible, selection, tab, queue.refreshing(), palette, cx)
        });
        let header = toolbar.without_title(palette, batch);

        let notices = [queue.notice.as_deref(), queue.cache_refresh_notice()];
        let header = div().flex().flex_none().flex_col().gap_2().child(header).children(
            notices
                .into_iter()
                .flatten()
                .map(|notice| div().text_sm().text_color(rgb(palette.muted)).child(notice.to_owned())),
        );
        if index.rows.is_empty() {
            let (icon, title) = match (query.is_empty(), tab) {
                (false, _) => (IconName::Search, "没有匹配的缓存"),
                (true, OfflineTab::Cached) => (IconName::HardDrive, "暂无已缓存媒体"),
                (true, OfflineTab::Queue) => (IconName::Download, "下载队列为空"),
            };
            return page::PageLayout::library(
                scroll,
                header,
                content.child(page::empty_state(icon, title, None, palette)),
            )
            .render()
            .into_any_element();
        }
        let scale = self.settings.scale();
        let metrics = ui::MediaRow::new(width / scale, scale);
        let list = ui::virtual_list("offline-items", &cache.rows, cx, move |view, position, cx| {
            let cache = view.offline()?.borrow();
            let rows = &cache.index.as_ref()?.rows;
            let queue = downloads::global(cx).read(cx);
            let entries = queue.entries().ok()?;
            let row = page::PageLayout::library_row().when(position + 1 == rows.len(), |row| row.pb_4());
            let heading = |title: String| div().font_weight(FontWeight::SEMIBOLD).child(title);
            let row = match rows.get(position)? {
                CacheRow::Download(index) => row.child(view.download_row(
                    &cache,
                    entries.get(*index)?,
                    queue.refreshing(),
                    palette,
                    cx,
                )),
                CacheRow::Heading { title, total, first, shown } => {
                    let first = entries.get(*first)?;
                    row.when(position > 0, |row| row.pt_3()).child(
                        ui::settings::action_flow()
                            .px_2()
                            .py_1()
                            .children(cache.selection.as_ref().map(|selection| {
                                Self::cache_group_checkbox(
                                    format!(
                                        "select-cache-group-{}-{}-{:?}",
                                        first.episode.bvid,
                                        first.episode.cid,
                                        first.options.kind()
                                    ),
                                    "选择本组",
                                    shown,
                                    selection,
                                    cx,
                                )
                            }))
                            .child(heading(title.clone()))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child(format!("{total} 集")),
                            ),
                    )
                }
                CacheRow::Media(items) => {
                    let cards = items.iter().filter_map(|item| {
                        Some(view.cached_row(
                            &cache,
                            entries.get(item.index)?,
                            &item.playlist,
                            metrics,
                            palette,
                            cx,
                        ))
                    });
                    row.child(grid.container().pb(px(grid.gap)).children(cards))
                }
            };
            Some(row.into_any_element())
        });
        page::PageLayout::library_list(header, list).into_any_element()
    }

    fn cache_batch_actions(
        group: &CacheGroup,
        selection: &Rc<BTreeSet<Key>>,
        tab: OfflineTab,
        busy: bool,
        palette: Palette,
        cx: &Context<Self>,
    ) -> page::BatchBar {
        let disabled = selection.is_empty() || busy;
        let selected = selection.clone();
        let select_all = Self::cache_group_checkbox("select-all-cache", "全选", group, selection, cx);
        let done = page::batch_done("finish-cache-selection").on_click(cx.listener(|view, _, _, cx| {
            if let Some(page) = view.offline() {
                page.borrow_mut().selection = None;
                cx.notify();
            }
        }));
        let bar = page::BatchBar::new(palette, select_all, selection.len(), done).when(
            tab == OfflineTab::Cached,
            |bar| {
                let keys = selected.clone();
                bar.action(
                    page::batch_action("batch-cache-update", IconName::RefreshCw, "更新资料")
                        .dropdown_caret(true)
                        .disabled(disabled)
                        .dropdown_menu_with_anchor(Anchor::TopCenter, move |menu, _, _| {
                            refresh_items(menu, &keys.iter().cloned().collect::<Vec<_>>())
                        }),
                )
            },
        );
        bar.remove(
            page::batch_remove("batch-cache-delete", "删除", palette, cx)
                .disabled(disabled)
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.confirm_cache_removal(selected.iter().cloned().collect(), window, cx);
                })),
        )
    }

    fn cache_group_checkbox(
        id: impl Into<ElementId>,
        label: &'static str,
        group: &CacheGroup,
        selection: &Rc<BTreeSet<Key>>,
        cx: &Context<Self>,
    ) -> Checkbox {
        let keys = group.keys.clone();
        let selected = group.selected_count(selection);
        page::SelectionMark::from_selection(selected > 0 && selected == keys.len(), selected > 0)
            .checkbox(id, label)
            .small()
            .disabled(keys.is_empty())
            .on_click(cx.listener(move |view, checked: &bool, _, cx| {
                view.select_cache(keys.iter().cloned(), *checked, cx);
            }))
    }

    fn select_cache(
        &mut self,
        keys: impl IntoIterator<Item = Key>,
        checked: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(page) = self.offline() else {
            return;
        };
        let mut page = page.borrow_mut();
        let Some(selection) = &mut page.selection else {
            return;
        };
        let selection = Rc::make_mut(selection);
        if checked {
            selection.extend(keys);
        } else {
            for key in keys {
                selection.remove(&key);
            }
        }
        cx.notify();
    }

    fn cached_row(
        &self,
        cache: &CachePage,
        entry: &Entry,
        playlist: &Rc<[Key]>,
        metrics: ui::MediaRow,
        palette: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let key = entry.key();
        let layout = cache.layout;
        let queue = downloads::global(cx).read(cx);
        let media = queue.media_availability(&key);
        let busy = queue.refreshing();
        let inspect = cache.inspect.as_ref() == Some(&key);
        let title = episode_title(entry);
        let app = crate::application(cx);
        let (status, bytes) = match media {
            Some(MediaAvailability::Available { bytes }) => (None, Some(bytes)),
            Some(MediaAvailability::Incomplete) => (Some("文件缺失或不完整"), None),
            Some(MediaAvailability::ReadError(_)) => (Some("无法读取缓存文件"), None),
            None => (Some("正在检查文件…"), None),
        };
        let (duration, progress) = cache_progress(entry);
        let subtitle = [
            (key.kind == Kind::Audio).then_some("音频".to_owned()),
            status.map(str::to_owned),
            page::progress_label(progress),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ");
        let cover = page::thumbnail(
            cache_cover(app.offline().cover(entry), ObjectFit::Cover),
            Some(duration),
            progress,
            palette,
        );
        let row = page::VideoRow::new(
            format!("{}-{}-{:?}", key.bvid, key.cid, key.kind),
            layout,
            metrics,
            palette,
        )
        .compact(layout == MediaLayout::List);
        let selecting = cache.selection.is_some();
        let mut row = row;
        if !selecting {
            let (menu, actions) = self.cached_controls(entry, media, Some(inspect), busy, cx);
            row = row.actions(Some(actions)).menu(Some(menu));
        }
        let content = row.content(title, &subtitle, Some(cover));
        let selection = cache.selection.as_ref().map(|selection| {
            let checked = selection.contains(&key);
            let key = key.clone();
            page::RowSelection::new(
                format!("选择 {title}"),
                checked,
                false,
                cx.listener(move |view, &checked: &bool, _, cx| {
                    view.select_cache([key.clone()], checked, cx);
                }),
            )
        });
        let content = content.when(bytes.is_some() && !selecting, |row| {
            let playlist = playlist.clone();
            row.role(Role::Link)
                .aria_label(title.to_owned())
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .focus_visible(move |row| row.bg(palette.hover_fill()).text_color(rgb(palette.accent)))
                .on_click(cx.listener(move |view, _, window, cx| {
                    view.open_cached(key.clone(), playlist.to_vec(), window, cx)
                }))
        });
        let row = row
            .metadata(bytes.map(ui::format_bytes))
            .selection(selection)
            .render(content);
        div().min_w_0().flex().flex_col().child(row).when(inspect, |row| {
            row.child(metadata_details(app.offline().metadata(entry), palette))
        })
    }

    fn cache_entry_checkbox(
        cache: &CachePage,
        entry: &Entry,
        cx: &Context<Self>,
    ) -> Option<(Checkbox, bool)> {
        let selection = cache.selection.as_ref()?;
        let key = entry.key();
        let checked = selection.contains(&key);
        Some((
            Checkbox::new("select")
                .small()
                .accessibility_label(format!("选择 {}", episode_title(entry)))
                .checked(checked)
                .on_click(cx.listener(move |view, checked: &bool, _, cx| {
                    view.select_cache([key.clone()], *checked, cx);
                })),
            checked,
        ))
    }

    fn download_row(
        &self,
        cache: &CachePage,
        entry: &Entry,
        busy: bool,
        palette: Palette,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let key = entry.key();
        let selection = Self::cache_entry_checkbox(cache, entry, cx);
        let checked = selection.as_ref().is_some_and(|(_, checked)| *checked);
        let action = if selection.is_some() {
            None
        } else {
            match entry.state {
                State::Downloading => Some((IconName::Pause, "暂停")),
                State::Queued => Some((IconName::ArrowUp, "优先下载")),
                State::Paused | State::Failed(_) => Some((IconName::Download, "继续下载")),
                State::Complete | State::Removing | State::DeleteFailed(_) => None,
            }
        };
        let activate = || {
            let key = key.clone();
            cx.listener(move |_, _, _, cx| {
                downloads::global(cx).update(cx, |queue, cx| queue.activate(&key, cx));
            })
        };
        let fraction = entry
            .progress
            .total
            .filter(|&total| total > 0)
            .map(|total| (entry.progress.bytes as f32 / total as f32).clamp(0., 1.));
        let row = page::interactive_row(format!("{}-{}-{:?}", key.bvid, key.cid, key.kind), palette)
            .flex()
            .items_center()
            .gap_2()
            .min_h_11()
            .p_2()
            .when(checked, |row| row.bg(palette.selection_fill()))
            .children(selection.map(|(checkbox, _)| checkbox))
            .child(
                div()
                    .id("entry")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .when(action.is_some(), |body| body.cursor_pointer().on_click(activate()))
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .flex_1()
                            .flex_col()
                            .gap_1()
                            .child(div().font_weight(FontWeight::MEDIUM).text_ellipsis().child(
                                match key.kind {
                                    Kind::Audio => format!("{} · 音频", episode_title(entry)),
                                    Kind::Video => episode_title(entry).to_owned(),
                                },
                            ))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(rgb(palette.muted))
                                    .child(download_status(entry, fraction)),
                            )
                            .children(fraction.map(|fraction| {
                                div()
                                    .h(px(3.))
                                    .max_w(px(360.))
                                    .w_full()
                                    .bg(palette.panel_border())
                                    .rounded_full()
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(fraction))
                                            .bg(rgb(palette.primary_fill()))
                                            .rounded_full(),
                                    )
                            })),
                    ),
            )
            .children(action.map(|(icon, label)| {
                Button::new("cache-action")
                    .small()
                    .secondary()
                    .outline()
                    .icon(icon)
                    .label(label)
                    .on_click(activate())
            }));
        if cache.selection.is_some() {
            row.into_any_element()
        } else {
            let remove = self.cache_removal(entry, busy, cx);
            let menu = self.cache_row_menu(entry, None, busy, remove, cx);
            let more = menu.more();
            menu.bind(row.child(more))
        }
    }

    fn cached_controls(
        &self,
        entry: &Entry,
        media: Option<MediaAvailability>,
        inspect: Option<bool>,
        busy: bool,
        cx: &Context<Self>,
    ) -> (CardMenu, page::RowActions) {
        let quick = if media == Some(MediaAvailability::Incomplete) {
            let retry = entry.key();
            page::RowActions::icon_button("retry-cache", IconName::Download, "重新下载")
                .disabled(busy)
                .on_click(move |_, _, cx| {
                    downloads::global(cx).update(cx, |queue, cx| queue.retry_cached(&retry, cx))
                })
        } else {
            let directory = entry.directory();
            page::RowActions::icon_button("cache-folder", IconName::FolderOpen, cache_folder_label())
                .on_click(move |_, _, cx| cx.open_with_system(&directory))
        };
        let remove = self.cache_removal(entry, busy, cx);
        let actions = page::RowActions::default().child(quick).child(remove.button());
        (self.cache_row_menu(entry, inspect, busy, remove, cx), actions)
    }

    fn cache_removal(&self, entry: &Entry, busy: bool, cx: &Context<Self>) -> CardRemoval {
        let key = entry.key();
        let label = match entry.state {
            State::Complete => "删除离线缓存",
            State::DeleteFailed(_) => "删除",
            _ => "取消任务",
        };
        CardRemoval::new(
            label,
            busy || entry.state == State::Removing,
            cx.listener(move |view, _, window, cx| {
                view.confirm_cache_removal(vec![key.clone()], window, cx);
            }),
        )
    }

    fn cache_row_menu(
        &self,
        entry: &Entry,
        inspect: Option<bool>,
        busy: bool,
        remove: CardRemoval,
        cx: &Context<Self>,
    ) -> CardMenu {
        let key = entry.key();
        let directory = entry.directory();
        let cached = entry.state == State::Complete;
        let view = cx.weak_entity();
        CardMenu::new(None, move |mut menu, window, cx| {
            if cached {
                let directory = directory.clone();
                menu = menu.item(
                    PopupMenuItem::new(cache_folder_label())
                        .on_click(move |_, _, cx| cx.open_with_system(&directory)),
                );
            }
            if let Some(inspect) = inspect {
                let view = view.clone();
                let target = key.clone();
                menu = menu.item(
                    PopupMenuItem::new(if inspect {
                        "收起空降片段"
                    } else {
                        "空降片段"
                    })
                    .on_click(move |_, _, cx| {
                        let _ = view.update(cx, |view, cx| {
                            let Some(cache) = view.offline() else {
                                return;
                            };
                            let mut cache = cache.borrow_mut();
                            cache.inspect =
                                (cache.inspect.as_ref() != Some(&target)).then(|| target.clone());
                            cx.notify();
                        });
                    }),
                );
                menu = if busy {
                    menu.item(PopupMenuItem::new("更新缓存资料").disabled(true))
                } else {
                    let key = key.clone();
                    menu.submenu("更新缓存资料", window, cx, move |menu, _, _| {
                        refresh_items(menu, std::slice::from_ref(&key))
                    })
                };
            }
            menu.item(ui::feedback::copy_text_item(
                "复制链接",
                format!("https://www.bilibili.com/video/{}", key.bvid),
            ))
            .item(ui::feedback::copy_text_item("复制 BV 号", key.bvid.to_string()))
            .separator()
            .item(remove.item())
        })
    }

    fn confirm_cache_removal(&mut self, keys: Vec<Key>, window: &mut Window, cx: &mut Context<Self>) {
        let answer = ui::confirm(
            window,
            cx,
            format!("删除 {} 项离线缓存？", keys.len()),
            Some("下载任务和本地文件将一并删除。".into()),
            ConfirmAction::Danger("删除"),
        );
        cx.spawn(async move |_, cx| {
            if answer.recv().await == Ok(true) {
                cx.update(|cx| downloads::global(cx).update(cx, |queue, cx| queue.remove(keys, cx)));
            }
        })
        .detach();
    }
}

fn metadata_details(info: std::io::Result<Metadata>, palette: Palette) -> Div {
    let info = match info {
        Ok(info) => info,
        Err(error) => return ui::notice(palette, "无法读取缓存资料", Some(&error.to_string())),
    };
    div()
        .flex()
        .flex_col()
        .gap_1()
        .border_t_1()
        .border_color(palette.panel_border())
        .pt_2()
        .text_sm()
        .when(info.clips.is_empty(), |body| {
            body.child(div().text_color(rgb(palette.muted)).child("暂无空降片段"))
        })
        .children(info.clips.iter().map(|clip| {
            div().child(format!(
                "{} · {} 至 {}",
                clip.title,
                time((clip.start * 1000.) as u64),
                time((clip.end * 1000.) as u64)
            ))
        }))
        .children(
            info.warnings
                .into_iter()
                .map(|warning| div().text_color(rgb(palette.muted)).child(warning)),
        )
}

fn refresh_items(menu: PopupMenu, keys: &[Key]) -> PopupMenu {
    let all = keys.to_vec();
    let menu = menu.item(PopupMenuItem::new("更新全部资料").on_click(move |_, _, cx| {
        downloads::global(cx).update(cx, |queue, cx| {
            queue.refresh(
                downloads::RefreshRequest::CachePage { keys: &all, kinds: &UpdateKind::ALL },
                cx,
            )
        });
    }));
    UpdateKind::ALL.into_iter().fold(menu, |menu, kind| {
        let keys = keys.to_vec();
        menu.item(PopupMenuItem::new(format!("更新{}", kind.label())).on_click(move |_, _, cx| {
            downloads::global(cx).update(cx, |queue, cx| {
                queue.refresh(downloads::RefreshRequest::CachePage { keys: &keys, kinds: &[kind] }, cx)
            });
        }))
    })
}

fn download_status(entry: &Entry, fraction: Option<f32>) -> String {
    let phase = match &entry.state {
        State::Complete => "已完成".into(),
        State::Queued => "排队".into(),
        State::Downloading => "下载中".into(),
        State::Paused => "已暂停".into(),
        State::Failed(error) => format!("失败 · {error}"),
        State::Removing => "正在取消".into(),
        State::DeleteFailed(error) => format!("删除失败 · {error}"),
    };
    let size = format!(
        "{phase} · {} / {}",
        ui::format_bytes(entry.progress.bytes),
        entry.progress.total.map_or_else(|| "待获取".into(), ui::format_bytes)
    );
    match fraction {
        Some(fraction) => format!("{size} · {:.1}%", fraction * 100.),
        None => size,
    }
}

fn matches_query(entry: &Entry, query: &str) -> bool {
    let episode = &entry.episode;
    query.is_empty()
        || [
            episode.title.as_str(),
            episode.video_title.as_str(),
            episode.bvid.as_str(),
            group_title(entry),
        ]
        .into_iter()
        .any(|text| text.to_lowercase().contains(query))
}

fn group_title(entry: &Entry) -> &str {
    entry
        .episode
        .group
        .as_ref()
        .map_or(&entry.episode.video_title, |group| group.title.as_str())
}

fn cache_progress(entry: &Entry) -> (Duration, Option<Progress>) {
    let duration = Duration::from_millis(entry.episode.duration_ms);
    let position = Duration::from_millis(entry.position_ms);
    let progress = if !duration.is_zero() && position >= duration {
        Some(Progress::Completed)
    } else {
        Some(Progress::Elapsed(position))
    };
    (duration, progress)
}

fn episode_title(entry: &Entry) -> &str {
    if entry.episode.title.is_empty() {
        &entry.episode.video_title
    } else {
        &entry.episode.title
    }
}

fn cache_folder_label() -> &'static str {
    if cfg!(target_os = "macos") {
        "在访达中打开"
    } else if cfg!(target_os = "windows") {
        "在文件资源管理器中打开"
    } else {
        "在文件管理器中打开"
    }
}

fn time(millis: u64) -> String {
    page::duration_label(Duration::from_millis(millis))
}

#[cfg(test)]
mod tests {
    use super::*;
    use app_core::{accounts::Identity, download::Episode, links::Bvid, offline::Options};
    use std::num::{NonZeroU32, NonZeroU64};

    #[test]
    fn filtered_cache_rows_keep_the_complete_ordered_playlist_and_limit_selection() {
        let mut entries = (1..=6)
            .rev()
            .map(|part| {
                let mut entry = Entry::new(
                    Episode {
                        bvid: Bvid::from_aid(NonZeroU64::MIN).unwrap(),
                        aid: None,
                        cid: NonZeroU64::new(u64::from(part)).unwrap(),
                        part: NonZeroU32::new(part).unwrap(),
                        episode_id: None,
                        video_title: "系列".into(),
                        title: format!("第{part}集"),
                        cover: None,
                        duration_ms: 1000,
                        group: None,
                    },
                    Options::Audio { audio_quality: 30280 },
                    Identity::Guest,
                    Default::default(),
                );
                entry.state = State::Complete;
                entry
            })
            .collect::<Vec<_>>();
        entries[0].state = State::Downloading;
        let single = CacheIndex::build(&entries[1..2], OfflineTab::Cached, "", 3);
        assert!(matches!(single.rows.as_slice(), [CacheRow::Media(row)] if row.len() == 1));
        let all = CacheIndex::build(&entries, OfflineTab::Cached, "", 3);
        assert_eq!(all.rows.len(), 3);
        let CacheRow::Media(first) = &all.rows[1] else {
            panic!()
        };
        assert_eq!(first.len(), 3);
        let filtered = CacheIndex::build(&entries, OfflineTab::Cached, "第3集", 3);
        let [CacheRow::Heading { total, shown, .. }, CacheRow::Media(row)] = filtered.rows.as_slice()
        else {
            panic!()
        };
        assert_eq!(*total, 5);
        assert_eq!(shown.keys, filtered.visible.keys);
        assert_eq!(shown.keys.len(), 1);
        let mut selection = Rc::new(BTreeSet::from([entries[1].key()]));
        assert_eq!(shown.selected_count(&selection), 0);
        Rc::make_mut(&mut selection).insert(entries[3].key());
        assert_eq!(shown.selected_count(&selection), 1);
        assert_eq!(all.visible.selected_count(&selection), 2);
        Rc::make_mut(&mut selection).clear();
        assert_eq!(shown.selected_count(&selection), 0);
        assert_eq!(row[0].index, 3);
        assert_eq!(
            row[0].playlist.iter().map(|key| key.cid.get()).collect::<Vec<_>>(),
            [1, 2, 3, 4, 5]
        );
        let tasks = CacheIndex::build(&entries, OfflineTab::Queue, "", 1);
        assert!(matches!(tasks.rows.as_slice(), [CacheRow::Download(0)]));
    }
}
