mod actions;
mod render;

use ui_core::network::{Priority, ReadExecutor};
use std::{collections::BTreeSet, num::NonZeroU64};

use app_core::{
    Application, RequestError,
    accounts::Purpose,
    links::LinkTarget,
    list::{Cursor, HistoryCategory, List, ListItem, ListKey, ListPage, Progress, WatchLaterQuery},
};
use gpui_kit::{
    App, Context, Entity, EventEmitter, ScrollHandle, Subscription, Task, Window,
    base::input::{InputEvent, InputState},
    prelude::*,
};
use http::HeaderValue;

use ui_core::snapshot::{LoadMode, Read};
use ui_core::{accounts::AccountChanges, watch_sync};
use ui_core::navigation::Library;
use ui_kit::ui::{Palette, page::MediaLayout};

#[derive(Clone, Copy)]
pub enum LibraryList {
    History,
    WatchLater,
}

#[derive(Clone)]
pub struct LibraryVisit {
    list: LibraryList,
    input: String,
    keyword: String,
    watch_later: WatchLaterQuery,
    history: Option<(NonZeroU64, HistoryCategory)>,
    layout: MediaLayout,
}

impl LibraryVisit {
    pub fn new(list: LibraryList) -> Self {
        Self {
            list,
            input: String::new(),
            keyword: String::new(),
            watch_later: WatchLaterQuery::default(),
            history: None,
            layout: MediaLayout::default(),
        }
    }

    pub fn is_history(&self) -> bool {
        matches!(self.list, LibraryList::History)
    }
}

impl LibraryList {
    fn label(&self) -> &'static str {
        match self {
            Self::History => Library::History.label(),
            Self::WatchLater => Library::WatchLater.label(),
        }
    }

    fn preview_item(self, item: &ListItem) -> bool {
        if item.target.is_none() {
            return false;
        }
        match self {
            Self::WatchLater => true,
            Self::History => matches!(item.progress, Some(Progress::Elapsed(elapsed))
                if !elapsed.is_zero() && item.duration.is_none_or(|duration| duration.is_zero() || elapsed < duration)),
        }
    }

    fn purpose(&self) -> Purpose {
        match self {
            Self::History => Purpose::History,
            _ => Purpose::Main,
        }
    }

    fn source(self, category: Option<&HistoryCategory>, watch_later: WatchLaterQuery) -> List<'_> {
        match self {
            Self::History => List::History(category),
            Self::WatchLater => List::WatchLater(watch_later),
        }
    }
}

#[derive(Clone)]
pub enum LibraryEvent {
    ViewAll,
    Open {
        target: LinkTarget,
        progress: Option<Progress>,
        play_now: bool,
    },
    Playlist(ui_core::playback::ListPlayback),
    WatchSync(bool),
}

#[derive(Clone)]
struct LibraryAccount {
    uid: NonZeroU64,
    cookie: HeaderValue,
    csrf: Option<String>,
}

enum Contents {
    Guest,
    Entries(Entries),
}

enum Append {
    Ready(Cursor),
    Loading { _task: Task<()> },
    Failed { cursor: Cursor, error: RequestError },
    Finished,
}

struct Entries {
    preview: Option<LibraryList>,
    empty_pages: usize,
    items: Vec<ListItem>,
    keys: BTreeSet<ListKey>,
    has_completed: bool,
    history: Box<render::HistoryGroups>,
    next: Append,
    consumed: Vec<Cursor>,
    removed: Vec<NonZeroU64>,
}

impl Entries {
    const MAX_EMPTY_PREVIEW_PAGES: usize = 3;

    fn new(page: ListPage, removed: Vec<NonZeroU64>, preview: Option<LibraryList>) -> Self {
        let mut entries = Self {
            preview,
            empty_pages: 0,
            items: Vec::new(),
            keys: BTreeSet::new(),
            has_completed: false,
            history: Default::default(),
            next: Append::Finished,
            consumed: Vec::new(),
            removed,
        };
        entries.append(page);
        entries
    }

    fn prefetch(&self) -> bool {
        matches!(self.next, Append::Ready(_)) && self.empty_pages < Self::MAX_EMPTY_PREVIEW_PAGES
    }

    fn append(&mut self, page: ListPage) {
        let start = self.items.len();
        self.items.extend(page.items.into_iter().filter(|item| {
            let fresh = match &item.key {
                Some(ListKey::WatchLater(aid)) if self.removed.contains(aid) => false,
                Some(key) => self.keys.insert(key.clone()),
                None => true,
            };
            fresh && self.preview.is_none_or(|list| list.preview_item(item))
        }));
        if self.preview.is_some() && start == self.items.len() {
            self.empty_pages += 1;
        } else {
            self.empty_pages = 0;
        }
        self.has_completed |= self.items[start..].iter().any(|item| {
            matches!(item.key, Some(ListKey::History(_))) && item.progress == Some(Progress::Completed)
        });
        self.next = page
            .next
            .filter(|cursor| !self.consumed.contains(cursor))
            .map_or(Append::Finished, Append::Ready);
    }
}

pub struct LibraryView {
    preview: bool,
    revalidation: Option<Task<()>>,
    last_checked: std::time::Instant,
    restore_offset: Option<f32>,
    preview_failed: bool,
    list: LibraryList,
    search: Entity<InputState>,
    _search_events: Subscription,
    _watch_sync_events: Option<Subscription>,
    keyword: String,
    watch_later: WatchLaterQuery,
    history_category: Option<HistoryCategory>,
    history_categories: Vec<HistoryCategory>,
    account: Option<LibraryAccount>,
    account_revision: u64,
    history_watermark: u64,
    hovered: Option<usize>,
    contents: Read<Contents>,
    actions: actions::Actions,
    selection: Option<BTreeSet<ListKey>>,
    layout: MediaLayout,
    scroll: ScrollHandle,
    palette: Palette,
    width: f32,
}

impl EventEmitter<LibraryEvent> for LibraryView {}

impl LibraryView {
    pub fn restore(visit: LibraryVisit, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::create(visit, false, window, cx)
    }

    fn create(visit: LibraryVisit, preview: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let previous = visit.history.as_ref().map(|(uid, _)| *uid);
        let mut view = Self::new(visit, preview, window, cx);
        if matches!(view.list, LibraryList::History) {
            watch_sync::refresh(false, cx);
        }
        view.load_first_page(&[], previous, LoadMode::Open, false, cx);
        view
    }

    fn new(visit: LibraryVisit, preview: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_global::<ui_core::feed::WatchLater>(|_, cx| cx.notify())
            .detach();
        let LibraryVisit { list, input, keyword, watch_later, history, layout } = visit;
        let (search, _search_events) = {
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(format!("搜索{}", list.label()))
                    .default_value(input)
            });
            let events = cx.subscribe(&input, |view, _, event, cx| {
                if matches!(event, InputEvent::PressEnter { .. })
                    || (matches!(event, InputEvent::Change)
                        && !view.keyword.is_empty()
                        && view.search.read(cx).value().trim().is_empty())
                {
                    view.submit(cx);
                }
            });
            (input, events)
        };
        let _watch_sync_events = matches!(list, LibraryList::History).then(|| {
            let sync = watch_sync::global(cx).clone();
            cx.observe(&sync, |_, _, cx| cx.notify())
        });
        Self {
            preview,
            revalidation: None,
            last_checked: std::time::Instant::now(),
            restore_offset: None,
            preview_failed: false,
            account_revision: AccountChanges::revision(cx, list.purpose()),
            history_watermark: 0,
            hovered: None,
            list,
            search,
            _search_events,
            _watch_sync_events,
            keyword,
            watch_later,
            history_category: history.map(|(_, category)| category),
            history_categories: Vec::new(),
            account: None,
            contents: Read::Idle,
            actions: actions::Actions::default(),
            selection: None,
            layout,
            scroll: ScrollHandle::new(),
            palette: Palette::LIGHT,
            width: 720.,
        }
    }

    pub fn preview(list: LibraryList, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::create(LibraryVisit::new(list), true, window, cx)
    }

    pub fn activate_preview(&mut self, entering: bool, cx: &mut Context<Self>) {
        if entering
            && self.can_refresh()
            && self.revalidation.is_none()
            && !matches!(self.contents, Read::Loading { .. })
        {
            let previous = self.account.as_ref().map(|account| account.uid);
            self.load_first_page(&[], previous, LoadMode::Open, true, cx);
        } else {
            self.refresh_account(cx);
        }
    }

    pub fn session_offset(&self) -> f32 {
        if self.keyword.is_empty()
            && self.watch_later == WatchLaterQuery::default()
            && self.history_category.is_none()
        {
            self.scroll.offset().y.into()
        } else {
            0.
        }
    }

    pub fn restore_offset(&mut self, offset: f32) {
        self.restore_offset = (offset < 0.).then_some(offset);
    }

    pub fn visit(&self, cx: &App) -> LibraryVisit {
        LibraryVisit {
            list: self.list,
            input: self.search.read(cx).value().to_string(),
            keyword: self.keyword.clone(),
            watch_later: self.watch_later,
            layout: self.layout,
            history: self
                .account
                .as_ref()
                .zip(self.history_category.clone())
                .map(|(account, category)| (account.uid, category)),
        }
    }

    pub fn set_layout(&mut self, width: f32, palette: Palette, cx: &mut Context<Self>) {
        if self.palette != palette || self.width != width {
            self.palette = palette;
            self.width = width;
            cx.notify();
        }
    }

    pub fn refresh_account(&mut self, cx: &mut Context<Self>) {
        let history = matches!(self.list, LibraryList::History);
        if history {
            watch_sync::refresh(false, cx);
        }
        if self.account_revision != AccountChanges::revision(cx, self.list.purpose()) {
            self.actions = actions::Actions::default();
            self.first_page(&[], cx);
        } else if !self.actions.working()
            && self.revalidation.is_none()
            && self.entries().is_some()
            && (self.local_history()
                || self.last_checked.elapsed() >= app_core::snapshots::LIBRARY_FRESH
                || history
                    && self.account.as_ref().is_some_and(|account| {
                        watch_sync::history_revision(account.uid, cx) > self.history_watermark
                    }))
        {
            self.revalidate(cx);
        }
    }

    fn revalidate(&mut self, cx: &mut Context<Self>) {
        let previous = self.account.as_ref().map(|account| account.uid);
        self.load_first_page(&[], previous, LoadMode::Refresh, true, cx);
    }

    fn submit(&mut self, cx: &mut Context<Self>) {
        if self.actions.working() {
            return;
        }
        self.keyword = self.search.read(cx).value().trim().to_owned();
        self.first_page(&[], cx);
    }

    pub fn can_refresh(&self) -> bool {
        !self.actions.working()
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.refresh_history_status(cx);
        self.first_page(&[], cx);
    }

    fn first_page(&mut self, removed: &[NonZeroU64], cx: &mut Context<Self>) {
        let previous = self.account.as_ref().map(|account| account.uid);
        self.load_first_page(removed, previous, LoadMode::Refresh, self.preview, cx);
    }

    fn load_first_page(
        &mut self,
        removed: &[NonZeroU64],
        previous: Option<NonZeroU64>,
        mode: LoadMode,
        background: bool,
        cx: &mut Context<Self>,
    ) {
        let list = self.list;
        if matches!(list, LibraryList::History) {
            self.history_watermark = watch_sync::history_watermark(cx);
        }
        let revision = AccountChanges::revision(cx, list.purpose());
        let keep = background && revision == self.account_revision && self.entries().is_some();
        self.revalidation = None;
        self.last_checked = std::time::Instant::now();
        if revision != self.account_revision {
            self.account = None;
            self.preview_failed = false;
            self.selection = None;
        } else if !keep && let Some(selection) = &mut self.selection {
            selection.clear();
        }
        self.account_revision = revision;
        if !keep {
            self.restore_offset = None;
            self.actions.transfer = None;
            self.scroll.set_offset(Default::default());
        }

        let api = ui_core::services::application(cx);
        let watch_later = self.watch_later;
        let category = self.history_category.clone();
        let keyword = self.keyword.clone();
        let removed = removed.to_vec();
        let cacheable = removed.is_empty();
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::page(keep), async move {
                    account(&api, list.purpose()).map(|account| {
                        if account.is_none() && matches!(list, LibraryList::History) {
                            return Some((
                                None,
                                local_page(&api, &keyword, None).map(|page| (page, false)),
                            ));
                        }
                        account.map(|account| {
                            let source = list.source(
                                category.as_ref().filter(|_| previous == Some(account.uid)),
                                watch_later,
                            );
                            let page = if cacheable {
                                api.library_first_page(
                                    source,
                                    &keyword,
                                    &account.cookie,
                                    account.uid,
                                    mode,
                                )
                            } else {
                                api.library()
                                    .content_list(source, &keyword, None, &account.cookie)
                                    .map(|page| (page, false))
                            };
                            (Some(account), page)
                        })
                    })
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                if revision != AccountChanges::revision(cx, list.purpose()) {
                    return;
                }
                view.revalidation = None;
                view.preview_failed = false;
                let current = result
                    .as_ref()
                    .ok()
                    .and_then(Option::as_ref)
                    .and_then(|(account, _)| account.as_ref().map(|a| a.uid));
                if current != previous {
                    view.history_category = None;
                    view.history_categories.clear();
                    view.selection = None;
                }
                let mut revalidate = false;
                view.contents = match result {
                    Ok(Some((account, page))) => {
                        view.account = account;
                        if keep && current == previous && removed.is_empty() {
                            if matches!(page, Err(RequestError::Network(_) | RequestError::Retryable(_)))
                            {
                                view.preview_failed = true;
                                cx.notify();
                                return;
                            }
                            if !view.preview
                                && page.is_ok()
                                && (view.scroll.offset().y != gpui_kit::Pixels::ZERO
                                    || view.actions.working()
                                    || view.selection.is_some()
                                    || view.entries().is_some_and(|entries| {
                                        !entries.consumed.is_empty()
                                            || matches!(entries.next, Append::Loading { .. })
                                    }))
                            {
                                cx.notify();
                                return;
                            }
                        }
                        page.map(|(mut page, stale)| {
                            revalidate = stale;
                            if let Some(categories) = page.categories.take() {
                                view.history_categories = categories;
                            }
                            let removed = if current == previous { removed } else { Vec::new() };
                            Contents::Entries(Entries::new(page, removed, view.preview.then_some(list)))
                        })
                        .into()
                    }
                    result => {
                        view.account = None;
                        view.actions = actions::Actions::default();
                        result.map(|_| Contents::Guest).into()
                    }
                };
                if let Some(offset) = view.restore_offset.take()
                    && view.entries().is_some()
                {
                    view.scroll
                        .set_offset(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(offset)));
                }
                if revalidate {
                    view.revalidate(cx);
                } else {
                    cx.notify();
                }
            });
        });
        if keep {
            self.revalidation = Some(task);
        } else {
            self.contents = Read::Loading { _task: task };
        }
        cx.notify();
    }

    fn local_history(&self) -> bool {
        matches!(self.list, LibraryList::History) && self.account.is_none() && self.entries().is_some()
    }

    fn entries(&self) -> Option<&Entries> {
        match &self.contents {
            Read::Ready(Contents::Entries(entries)) => Some(entries),
            _ => None,
        }
    }

    fn append(&mut self, cx: &mut Context<Self>) {
        let revision = self.account_revision;
        if revision != AccountChanges::revision(cx, self.list.purpose())
            || self.actions.working()
            || self.revalidation.is_some()
        {
            return;
        }
        let Read::Ready(Contents::Entries(entries)) = &mut self.contents else {
            return;
        };
        let Append::Ready(cursor) = &entries.next else {
            return;
        };
        let cursor = cursor.clone();
        let request_cursor = cursor.clone();
        let api = ui_core::services::application(cx);
        let list = self.list;
        let watch_later = self.watch_later;
        let category = self.history_category.clone();
        let keyword = self.keyword.clone();
        let cookie = self.account.as_ref().map(|a| a.cookie.clone());
        let task = cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Background, async move {
                    let Some(cookie) = cookie else {
                        let Cursor::Local(before) = request_cursor else {
                            return Err(RequestError::Unavailable("本机分页位置无效".into()));
                        };
                        return local_page(&api, &keyword, Some(before));
                    };
                    api.library().content_list(
                        list.source(category.as_ref(), watch_later),
                        &keyword,
                        Some(&request_cursor),
                        &cookie,
                    )
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                if revision != AccountChanges::revision(cx, list.purpose()) {
                    return;
                }
                let Read::Ready(Contents::Entries(entries)) = &mut view.contents else {
                    return;
                };
                match result {
                    Ok(page) => {
                        entries.consumed.push(cursor);
                        entries.append(page);
                    }
                    Err(error) => entries.next = Append::Failed { cursor, error },
                }
                cx.notify();
            });
        });
        entries.next = Append::Loading { _task: task };
        cx.notify();
    }

    fn retry_append(&mut self, cx: &mut Context<Self>) {
        if let Read::Ready(Contents::Entries(entries)) = &mut self.contents {
            if let Append::Failed { cursor, .. } = &entries.next {
                entries.next = Append::Ready(cursor.clone());
            }
            entries.empty_pages = 0;
            self.append(cx);
        }
    }
}

fn local_page(
    api: &Application,
    keyword: &str,
    before: Option<NonZeroU64>,
) -> Result<ListPage, RequestError> {
    api.history()
        .map_err(RequestError::Unavailable)?
        .guest_history(keyword, before)
        .map_err(|_| RequestError::Unavailable("无法读取本机观看记录".into()))
}

fn account(api: &Application, purpose: Purpose) -> Result<Option<LibraryAccount>, RequestError> {
    let (session, buvid) = api
        .read_account(purpose, app_core::accounts::AccountScope::SavedOnly)
        .map_err(|reason| purpose.read_error(reason))?
        .require_saved("请重新登录此账号。")
        .map_err(RequestError::SignIn)?;
    Ok(session.map(|session| LibraryAccount {
        uid: session.account().mid,
        cookie: session.cookie_header(buvid.as_ref()),
        csrf: session.csrf().map(str::to_owned),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{TestAppContext, TestDispatcher, base::test_support::find, component::Root};
    use std::{num::NonZeroU32, time::Duration};
    use ui_core::{incognito::Incognito, services::CurrentSettings};

    fn library_app(incognito: Incognito) -> TestAppContext {
        let app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(|cx| {
            gpui_kit::init(cx);
            cx.set_global(CurrentSettings(Default::default()));
            cx.set_global(incognito);
            watch_sync::init(cx);
        });
        app
    }

    fn page(ids: std::ops::RangeInclusive<u64>, next: u32) -> ListPage {
        let items = ids
            .map(|id| ListItem {
                title: id.to_string(),
                subtitle: String::new(),
                owner_id: None,
                cover: None,
                target: LinkTarget::parse(&format!("av{id}")),
                key: Some(ListKey::WatchLater(NonZeroU64::new(id).unwrap())),
                progress: Some(Progress::Elapsed(Duration::from_secs(1))),
                duration: None,
                viewed_at: None,
                queueable: true,
            })
            .collect();
        ListPage {
            items,
            next: NonZeroU32::new(next).map(Cursor::Page),
            categories: None,
        }
    }

    #[test]
    fn history_preview_scrolls_over_video_cards() {
        use gpui_kit::{ScrollDelta, ScrollEvent, ScrollHandle, ScrollSource, TouchPhase, point, px};
        let mut app = library_app(Incognito::Off);
        let scroll = ScrollHandle::new();
        let (_, cx) = app.add_window_view(|window, cx| {
            window.set_rem_size(ui_kit::ui::BASE_REM_SIZE);
            let view = cx.new(|cx| {
                let list = LibraryList::History;
                let mut view = LibraryView::new(LibraryVisit::new(list), true, window, cx);
                view.scroll = scroll.clone();
                let mut page = page(1..=20, 0);
                for (index, item) in page.items.iter_mut().enumerate() {
                    item.key = Some(ListKey::History(app_core::list::HistoryKey {
                        business: "archive".into(),
                        kid: NonZeroU64::new(index as u64 + 1).unwrap(),
                    }));
                }
                view.contents = Read::Ready(Contents::Entries(Entries::new(page, vec![], Some(list))));
                view
            });
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        assert!(scroll.max_offset().x > px(0.));
        let position = scroll.bounds().origin + point(px(40.), px(60.));
        cx.simulate_mouse_move(position, None, Default::default());
        for (source, delta) in [
            (ScrollSource::Trackpad, ScrollDelta::Pixels(point(px(-50.), px(0.)))),
            (ScrollSource::Wheel, ScrollDelta::Lines(point(-1., 0.))),
            (ScrollSource::Wheel, ScrollDelta::Lines(point(0., -1.))),
            (ScrollSource::Pointer, ScrollDelta::Pixels(point(px(0.), px(-15.)))),
        ] {
            let before = scroll.offset().x;
            cx.simulate_event(ScrollEvent {
                position,
                source,
                delta,
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
            assert!(scroll.offset().x < before, "{source:?} {delta:?}");
        }
    }

    #[test]
    fn guest_history_opens_from_preview_and_full_list_with_progress() {
        use std::{cell::RefCell, rc::Rc};

        let target = LinkTarget::parse("https://www.bilibili.com/video/BV1xx411c7mD?p=2&t=18").unwrap();
        let progress = Some(Progress::Elapsed(Duration::from_secs(18)));
        for layout in [None, Some(MediaLayout::Grid), Some(MediaLayout::List)] {
            let mut app = library_app(Incognito::Off);
            let opened = Rc::new(RefCell::new(Vec::new()));
            let (_, cx) = app.add_window_view(|window, cx| {
                window.set_rem_size(ui_kit::ui::BASE_REM_SIZE);
                let view = cx.new(|cx| {
                    let list = LibraryList::History;
                    let mut visit = LibraryVisit::new(list);
                    visit.layout = layout.unwrap_or_default();
                    let mut view = LibraryView::new(visit, layout.is_none(), window, cx);
                    let mut page = page(1..=1, 0);
                    let item = &mut page.items[0];
                    item.title = "BV1xx411c7mD".into();
                    item.key = Some(ListKey::History(app_core::list::HistoryKey {
                        business: item.title.clone(),
                        kid: NonZeroU64::MIN,
                    }));
                    item.target = Some(target.clone());
                    item.progress = progress;
                    view.contents = Read::Ready(Contents::Entries(Entries::new(
                        page,
                        vec![],
                        view.preview.then_some(list),
                    )));
                    view
                });
                let events = opened.clone();
                cx.subscribe(&view, move |_, _, event, _| {
                    if let LibraryEvent::Open { target, progress, .. } = event {
                        events.borrow_mut().push((target.clone(), *progress));
                    }
                })
                .detach();
                Root::new(view, window, cx)
            });
            cx.run_until_parked();
            let card = cx.update(|window, _| {
                let remove = find(window, &[], &"card-remove".into()).unwrap();
                remove.bounds().center() - gpui_kit::point(gpui_kit::px(72.), gpui_kit::px(0.))
            });
            cx.simulate_click(card, Default::default());
            cx.run_until_parked();
            assert_eq!(opened.take(), [(target.clone(), progress)]);
        }
    }

    #[test]
    fn library_cards_share_removal_without_activating_the_video() {
        use gpui_kit::component::WindowExt;

        for (list, quick, label) in [
            (LibraryList::WatchLater, "card-favorite", "从稍后再看移除"),
            (LibraryList::History, "watch-later", "删除此条观看记录"),
        ] {
            let mut app = library_app(Incognito::Temporary);
            let mut library = None;
            let (_, cx) = app.add_window_view(|window, cx| {
                window.set_rem_size(ui_kit::ui::BASE_REM_SIZE);
                let view = cx.new(|cx| {
                    let mut view = LibraryView::new(LibraryVisit::new(list), true, window, cx);
                    view.account = Some(LibraryAccount {
                        uid: NonZeroU64::MIN,
                        cookie: HeaderValue::from_static(""),
                        csrf: None,
                    });
                    let mut page = page(1..=1, 0);
                    if matches!(list, LibraryList::History) {
                        page.items[0].key = Some(ListKey::History(app_core::list::HistoryKey {
                            business: "archive".into(),
                            kid: NonZeroU64::MIN,
                        }));
                    }
                    view.contents =
                        Read::Ready(Contents::Entries(Entries::new(page, vec![], Some(list))));
                    view
                });
                cx.subscribe(&view, |_, _, event, _| {
                    assert!(!matches!(event, LibraryEvent::Open { .. }));
                })
                .detach();
                library = Some(view.clone());
                Root::new(view, window, cx)
            });
            let library = library.unwrap();
            for layout in [None, Some(MediaLayout::Grid), Some(MediaLayout::List)] {
                library.update(cx, |view, cx| {
                    view.preview = layout.is_none();
                    view.layout = layout.unwrap_or_default();
                    cx.notify();
                });
                cx.run_until_parked();
                let remove = cx.update(|window, _| {
                    let remove = find(window, &[], &"card-remove".into()).expect("removal button");
                    assert_eq!(remove.label(), Some(label));
                    let quick = find(window, &[], &quick.into()).expect("quick action");
                    assert!(quick.bounds().right() <= remove.bounds().left());
                    assert!(find(window, &[], &"card-more".into()).is_some());
                    remove.bounds().center()
                });
                if layout.is_none() {
                    let cover = remove - gpui_kit::point(gpui_kit::px(72.), gpui_kit::px(0.));
                    cx.simulate_mouse_move(cover, None, Default::default());
                    cx.update(|window, cx| {
                        window.draw(cx).clear(cx);
                        assert!(window.painted_quads().iter().any(|quad| {
                            quad.bounds.contains(&remove.scale(window.scale_factor()))
                                && quad.background == Palette::LIGHT.card_action_fill().into()
                        }));
                    });
                }
                cx.simulate_mouse_move(remove, None, Default::default());
                cx.simulate_click(remove, Default::default());
                cx.run_until_parked();
                cx.update(|window, cx| assert!(window.has_active_dialog(cx)));
                cx.simulate_keystrokes("escape");
                cx.run_until_parked();
                cx.update(|window, cx| assert!(!window.has_active_dialog(cx)));
                library.update(cx, |view, _| assert!(!view.actions.working()));
            }
            library.update(cx, |view, cx| view.set_selection_mode(true, cx));
            cx.run_until_parked();
            cx.update(|window, _| {
                for id in [quick, "card-remove", "card-more"] {
                    assert!(find(window, &[], &id.into()).is_none());
                }
            });
        }
    }

    #[test]
    fn watch_later_preview_keeps_full_pages_and_skips_overlap_and_unavailable_items() {
        let mut entries = Entries::new(page(1..=20, 2), vec![], Some(LibraryList::WatchLater));
        let mut more = page(20..=40, 0);
        more.items[1].target = None;
        entries.append(more);
        assert_eq!(entries.items.len(), 39);
        assert_eq!(entries.items[19].title, "20");
        assert_eq!(entries.items[20].title, "22");
        assert!(matches!(entries.next, Append::Finished));
    }

    #[test]
    fn continue_watching_filters_every_page_and_pauses_after_consecutive_empty_pages() {
        let history = |id, progress| {
            let mut page = page(id..=id, 0);
            let kid = NonZeroU64::new(id).unwrap();
            page.items[0].key = Some(ListKey::History(app_core::list::HistoryKey {
                business: "archive".into(),
                kid,
            }));
            page.items[0].progress = Some(progress);
            page.next = Some(Cursor::History(app_core::list::HistoryPosition {
                item_id: id,
                viewed_at: kid,
                business: Some(app_core::list::HistoryBusiness::Video),
            }));
            page
        };
        let mut entries =
            Entries::new(history(1, Progress::Completed), vec![], Some(LibraryList::History));
        assert!(entries.prefetch());
        entries.append(history(2, Progress::Completed));
        assert!(entries.prefetch());
        entries.append(history(3, Progress::Completed));
        assert!(entries.items.is_empty());
        assert!(!entries.prefetch());
        assert!(matches!(entries.next, Append::Ready(_)));
        entries.append(history(4, Progress::Elapsed(Duration::from_secs(3))));
        assert_eq!(entries.items[0].title, "4");
        assert!(entries.prefetch());
    }
}
