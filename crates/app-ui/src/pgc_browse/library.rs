use ui_core::network::{Priority, ReadExecutor};
use std::{
    cell::OnceCell,
    collections::BTreeMap,
    num::NonZeroU64,
    ops::Range,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use app_core::{
    RequestError,
    accounts::{Identity, Purpose},
    pgc::{FollowStatus, SeasonLink},
    pgc_browse::{
        FollowChange, FollowFilter, FollowLibrary, FollowResume, FollowSort, FollowWatchHistory,
        FollowedSeason,
    },
    snapshots::{self, FOLLOW_POLICY, SnapshotStore},
};
use gpui_kit::{
    Anchor, Bounds, Context, Div, Pixels, ScrollHandle, Task, Window,
    assets::IconName,
    canvas,
    component::{
        ActiveTheme,
        menu::{DropdownMenu, PopupMenu, PopupMenuItem},
    },
    div, point,
    prelude::*,
    px, relative, rems, rgb, size,
};

use super::{BrowseKind, CardList, FollowCardPresentation, PgcCardPreview, PgcCardStyle};
use ui_core::accounts::VideoIdentity;
use ui_core::content_links::SeasonOpen;
use ui_core::{actions::OpenSettings, navigation::SettingsSection as Section};

use ui_core::snapshot::{FollowSnapshotChanged, LoadMode, publish_follow_change};
use crate::{
    MainView,
    content::{CardGrid, copy_link_menu},
    ui::{
        self, Palette,
        browse::{BrowseSections, StripPlacement, filter_button, scroll_by, sub_tab, sub_tab_bar},
        reveal::CoverReveal,
    },
};

const UNDO_WINDOW: Duration = Duration::from_secs(5);
const CONTINUE_FOLLOWING_LIMIT: u16 = 8;

#[derive(PartialEq, Eq)]
struct RailPoster {
    id: NonZeroU64,
    url: Option<String>,
}

#[derive(Default)]
pub(super) struct RailReveal {
    posters: Rc<[RailPoster]>,
    covers: CoverReveal,
}

impl RailReveal {
    fn prepare(&mut self, posters: &Rc<[RailPoster]>) {
        if self.posters != *posters {
            self.covers.retain_shown(
                posters
                    .iter()
                    .map(|poster| self.posters.iter().position(|previous| previous == poster)),
            );
            self.posters = posters.clone();
        }
    }
}

fn continue_following_rail(rail: &ScrollHandle, row: Div) -> gpui_kit::Stateful<Div> {
    ui::browse::horizontal_strip(
        div().id("continue-following").group("continue-following"),
        row.id("continue-following-rail").flex().w_full(),
        rail,
    )
}

fn visible_rail_posters(
    bounds: Bounds<Pixels>,
    viewport: Bounds<Pixels>,
    count: usize,
    width: Pixels,
    gap: Pixels,
) -> Range<usize> {
    let visible = |index| {
        Bounds::new(
            bounds.origin + point((width + gap) * index as f32, px(0.)),
            size(width, bounds.size.height),
        )
        .intersects(&viewport)
    };
    let first = (0..count).find(|&index| visible(index)).unwrap_or(count);
    let end = (first..count).find(|&index| !visible(index)).unwrap_or(count);
    first..end
}

pub(crate) struct PgcLibrary {
    updates_only: bool,
    sort: FollowSort,
    anime: FollowList,
    film: FollowList,
    rail: ScrollHandle,
    revision: u64,
}

impl Default for PgcLibrary {
    fn default() -> Self {
        Self {
            updates_only: false,
            sort: FollowSort::default(),
            anime: FollowList::default(),
            film: FollowList::default(),
            rail: ScrollHandle::new(),
            revision: 0,
        }
    }
}

#[derive(Default)]
struct FollowList {
    snapshot: Option<FollowSnapshot>,
    cover_revision: u64,
    cache_revision: Option<u64>,
    fetch: Option<FollowFetch>,
    loaded_at: Option<Instant>,
    revalidate: bool,
    error: Option<RequestError>,
    writes: BTreeMap<NonZeroU64, FollowWrite>,
    notice: Option<String>,
    unapplied: Vec<FollowChange>,
}

enum FollowSnapshot {
    PendingHistory(FollowLibrary),
    HistoryReady(FollowLibrary),
}

impl FollowSnapshot {
    fn library(&self) -> &FollowLibrary {
        match self {
            Self::PendingHistory(library) | Self::HistoryReady(library) => library,
        }
    }

    fn library_mut(&mut self) -> &mut FollowLibrary {
        match self {
            Self::PendingHistory(library) | Self::HistoryReady(library) => library,
        }
    }
}

enum ContinueWatching<'a> {
    Ready(Vec<&'a FollowedSeason>),
    Loading(usize),
    Hidden,
}

impl FollowList {
    fn library(&self) -> Option<&FollowLibrary> {
        self.snapshot.as_ref().map(FollowSnapshot::library)
    }

    fn continue_watching(&self, logged_in: bool) -> ContinueWatching<'_> {
        self.continue_watching_state(self.fetch.is_some(), logged_in)
    }

    fn continue_watching_state(&self, loading: bool, logged_in: bool) -> ContinueWatching<'_> {
        match &self.snapshot {
            Some(FollowSnapshot::HistoryReady(library)) => {
                let items: Vec<_> = library
                    .select(FollowFilter::Watching, false, FollowSort::LastWatched)
                    .into_iter()
                    .filter(|item| item.watch.is_some() || item.position().is_some())
                    .take(usize::from(CONTINUE_FOLLOWING_LIMIT))
                    .collect();
                if items.is_empty() {
                    ContinueWatching::Hidden
                } else {
                    ContinueWatching::Ready(items)
                }
            }
            Some(FollowSnapshot::PendingHistory(library)) if loading => {
                let count = library
                    .select(FollowFilter::Watching, false, FollowSort::LastWatched)
                    .len()
                    .min(usize::from(CONTINUE_FOLLOWING_LIMIT));
                if count == 0 {
                    ContinueWatching::Hidden
                } else {
                    ContinueWatching::Loading(count)
                }
            }
            None if loading && logged_in => {
                ContinueWatching::Loading(usize::from(CONTINUE_FOLLOWING_LIMIT))
            }
            _ => ContinueWatching::Hidden,
        }
    }

    fn stage(&mut self, library: FollowLibrary) -> Option<FollowLibrary> {
        if matches!(self.snapshot, Some(FollowSnapshot::HistoryReady(_))) {
            return Some(library);
        }
        self.replace_snapshot(Some(FollowSnapshot::PendingHistory(library)));
        None
    }

    fn begin(
        &mut self,
        store: &dyn SnapshotStore,
        kind: BrowseKind,
        uid: NonZeroU64,
        forced: bool,
    ) -> (bool, bool) {
        let mode = if forced { LoadMode::Refresh } else { LoadMode::Open };
        let revision = store.revision();
        let (cached, fetch) = mode.plan(|| {
            snapshots::follows(kind, uid)
                .read(store)
                .and_then(|library| (library.account == uid).then_some(library))
        });
        let mut hydrated = false;
        if self.snapshot.is_none()
            && let Some(cached) = cached
        {
            self.hydrate(cached, revision);
            hydrated = true;
        }
        let fresh_in_memory =
            !forced && self.loaded_at.is_some_and(|at| at.elapsed() < FOLLOW_POLICY.fresh_for);
        (hydrated, fetch && !fresh_in_memory)
    }

    fn hydrate(&mut self, library: FollowLibrary, revision: u64) {
        self.cache_revision = Some(revision);
        self.replace_snapshot(Some(FollowSnapshot::HistoryReady(library)));
    }

    fn finish_history(
        &mut self,
        kind: BrowseKind,
        replacement: Option<FollowLibrary>,
        history: FollowWatchHistory,
    ) -> bool {
        let Some(mut library) = replacement.or_else(|| match self.snapshot.take() {
            Some(FollowSnapshot::PendingHistory(library)) => Some(library),
            snapshot => {
                self.snapshot = snapshot;
                None
            }
        }) else {
            return false;
        };
        library.merge_history(history);
        if library.history_error.is_none() {
            for change in std::mem::take(&mut self.unapplied) {
                change.apply(kind, &mut library);
            }
        }
        if let Some(FollowSnapshot::HistoryReady(current)) = &mut self.snapshot {
            if library.history_error.is_some() {
                return false;
            }
            if current.account == library.account && current.items == library.items {
                return false;
            }
        }
        let snapshot = if library.history_error.is_none() {
            FollowSnapshot::HistoryReady(library)
        } else {
            FollowSnapshot::PendingHistory(library)
        };
        self.replace_snapshot(Some(snapshot));
        true
    }

    fn persist(&self, store: &dyn SnapshotStore, kind: BrowseKind, revision: u64) {
        if self.cache_revision != Some(revision) {
            return;
        }
        let Some(FollowSnapshot::HistoryReady(library)) = &self.snapshot else {
            return;
        };
        if self.writes.is_empty() {
            snapshots::follows(kind, library.account).write_at(store, revision, library);
            return;
        }
        let mut library = library.clone();
        for item in &mut library.items {
            if let Some(FollowWrite::Undo { previous, .. } | FollowWrite::Saving { previous }) =
                self.writes.get(&item.id)
            {
                item.status = *previous;
            }
        }
        library.items.retain(|item| item.status != FollowStatus::Unfollowed);
        snapshots::follows(kind, library.account).write_at(store, revision, &library);
    }

    fn replace_snapshot(&mut self, snapshot: Option<FollowSnapshot>) {
        self.snapshot = snapshot;
        self.cover_revision = self.cover_revision.wrapping_add(1);
    }
}

struct FollowFetch {
    cancel: Arc<AtomicBool>,
    _task: Task<()>,
}

impl Drop for FollowFetch {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

struct FollowUpdate {
    kind: BrowseKind,
    account: NonZeroU64,
    id: NonZeroU64,
    previous: FollowStatus,
    next: FollowStatus,
    persist_revision: u64,
}

enum FollowWrite {
    Undo { previous: FollowStatus, _timer: Task<()> },
    Saving { previous: FollowStatus },
}

#[derive(Clone, Copy)]
pub(super) enum FollowAction {
    Resume,
    Episodes,
    SetStatus(FollowStatus),
}

impl PgcLibrary {
    fn list(&self, kind: BrowseKind) -> &FollowList {
        match kind {
            BrowseKind::Anime => &self.anime,
            BrowseKind::Film => &self.film,
        }
    }

    fn list_mut(&mut self, kind: BrowseKind) -> &mut FollowList {
        match kind {
            BrowseKind::Anime => &mut self.anime,
            BrowseKind::Film => &mut self.film,
        }
    }

    pub(super) fn visible(&self, kind: BrowseKind, filter: FollowFilter) -> Vec<&FollowedSeason> {
        self.list(kind)
            .library()
            .map_or_else(Vec::new, |library| library.select(filter, self.updates_only, self.sort))
    }

    pub(super) fn follows(&self, kind: BrowseKind, id: NonZeroU64) -> bool {
        self.list(kind).library().is_some_and(|library| {
            library
                .items
                .iter()
                .any(|item| item.id == id && item.status != FollowStatus::Unfollowed)
        })
    }

    pub(super) fn cover_revision(&self, kind: BrowseKind) -> (BrowseKind, u64, u64) {
        (kind, self.revision, self.list(kind).cover_revision)
    }

    pub(super) fn invalidate_reads(&mut self) {
        for list in [&mut self.anime, &mut self.film] {
            list.fetch = None;
            list.revalidate = true;
        }
    }

    pub(super) fn reset_account(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.anime = FollowList::default();
        self.film = FollowList::default();
    }
}

impl MainView {
    pub(crate) fn follow_snapshot_changed(&mut self, cx: &mut Context<Self>) {
        let api = crate::application(cx);
        let event = cx.global::<FollowSnapshotChanged>();
        let change = event.change.clone();
        let revision = event.revision;
        let persist = api.snapshots().revision() == revision;
        if !matches!(VideoIdentity::selected(&api), Ok(Some(identity)) if identity.mid() == change.account)
        {
            return;
        }
        ui_core::card_follow::CardFollows::apply_change(&change, cx);
        for kind in [BrowseKind::Anime, BrowseKind::Film] {
            if change.kind.is_some_and(|target| target != kind) {
                continue;
            }
            let list = self.pgc_library.list_mut(kind);
            if list.writes.contains_key(&change.id) {
                continue;
            }
            let (hydrated, changed) = match &mut list.snapshot {
                Some(FollowSnapshot::HistoryReady(library)) => (false, change.apply(kind, library)),
                _ if persist => {
                    let cached = snapshots::follows(kind, change.account)
                        .read(api.snapshots())
                        .into_value()
                        .filter(|library| library.account == change.account);
                    if let Some(library) = cached {
                        list.hydrate(library, revision);
                        (true, false)
                    } else {
                        (false, false)
                    }
                }
                _ => (false, false),
            };
            if hydrated || changed {
                list.fetch = None;
                if changed {
                    list.cover_revision = list.cover_revision.wrapping_add(1);
                    if persist {
                        list.persist(api.snapshots(), kind, revision);
                    }
                }
                cx.notify();
            } else if !matches!(list.snapshot, Some(FollowSnapshot::HistoryReady(_)))
                && change.kind == Some(kind)
            {
                list.unapplied.retain(|prior| prior.id != change.id);
                list.unapplied.push(change.clone());
                self.load_follow_library(kind, false, cx);
            }
        }
    }

    pub(super) fn load_follow_library(
        &mut self,
        kind: BrowseKind,
        refresh: bool,
        cx: &mut Context<Self>,
    ) {
        let list = self.pgc_library.list_mut(kind);
        if !list.writes.is_empty() {
            list.revalidate |= refresh;
            return;
        }
        if !refresh && list.fetch.is_some() {
            return;
        }
        let api = crate::application(cx);
        let identity = match VideoIdentity::selected(&api) {
            Ok(Some(identity)) => identity,
            Ok(None) => {
                *list = FollowList::default();
                return;
            }
            Err(error) => {
                if list.snapshot.is_none() {
                    list.error = Some(error);
                    cx.notify();
                }
                return;
            }
        };
        let uid = identity.mid();
        if list.library().is_some_and(|library| library.account != uid) {
            *list = FollowList::default();
        }
        let (hydrated, fetch) = list.begin(api.snapshots(), kind, uid, refresh || list.revalidate);
        if hydrated {
            cx.notify();
        }
        if !fetch {
            return;
        }

        list.error = None;
        let cancel = Arc::new(AtomicBool::new(false));
        let is_cancelled = cancel.clone();
        let persist_revision = api.snapshots().revision();
        let task = cx.spawn(async move |view, cx| {
            let request = api.clone();
            let cancel = is_cancelled.clone();
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    FollowLibrary::load(request.season_directory(), kind, &identity.account(), || {
                        cancel.load(Ordering::Relaxed)
                    })
                    .map(|library| library.map(|library| (identity, library)))
                })
                .await;
            let (identity, library) = match result {
                Ok(Some(loaded)) => loaded,
                result => {
                    let _ = view.update(cx, |view, cx| {
                        let list = view.pgc_library.list_mut(kind);
                        list.fetch = None;
                        if let Err(error) = result
                            && !matches!(list.snapshot, Some(FollowSnapshot::HistoryReady(_)))
                        {
                            list.error = Some(error);
                            cx.notify();
                        }
                    });
                    return;
                }
            };
            let seasons = library.items.iter().map(|item| item.id).collect();
            let Ok(replacement) = view.update(cx, |view, cx| {
                let list = view.pgc_library.list_mut(kind);
                let replacement = list.stage(library);
                if replacement.is_none() {
                    cx.notify();
                }
                replacement
            }) else {
                return;
            };
            let request = api.clone();
            let history = cx
                .background_executor()
                .spawn_read(Priority::Background, async move {
                    FollowLibrary::watch_history(
                        request.season_directory(),
                        identity.account().cookie,
                        seasons,
                        || is_cancelled.load(Ordering::Relaxed),
                    )
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                let list = view.pgc_library.list_mut(kind);
                list.fetch = None;
                let complete = history.is_complete();
                let changed = list.finish_history(kind, replacement, history);
                if complete {
                    list.cache_revision = Some(persist_revision);
                    list.loaded_at = Some(Instant::now());
                    list.revalidate = false;
                    list.persist(api.snapshots(), kind, persist_revision);
                }
                if changed {
                    cx.notify();
                }
            });
        });
        list.fetch = Some(FollowFetch { cancel, _task: task });
        if list.snapshot.is_none() {
            cx.notify();
        }
    }

    pub(super) fn activate_follow(
        &mut self,
        kind: BrowseKind,
        id: NonZeroU64,
        action: FollowAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let list = self.pgc_library.list_mut(kind);
        let Some(library) = list.library() else {
            return;
        };
        let Some(item) = library
            .items
            .iter()
            .find(|item| item.id == id && item.status != FollowStatus::Unfollowed)
        else {
            return;
        };
        let account = library.account;
        match action {
            FollowAction::Resume => {
                let resume = FollowResume {
                    account,
                    watch: item.watch,
                    position: item.position(),
                };
                list.revalidate = true;
                self.load_season(SeasonLink::Season(id), None, SeasonOpen::Resume(resume), window, cx);
            }
            FollowAction::Episodes => {
                self.load_season(SeasonLink::Season(id), None, SeasonOpen::Episodes, window, cx);
            }
            FollowAction::SetStatus(next) => {
                let previous = item.status;
                if next == previous || list.writes.contains_key(&id) {
                    return;
                }
                list.fetch = None;
                list.notice = None;
                let update = FollowUpdate {
                    kind,
                    account,
                    id,
                    previous,
                    next,
                    persist_revision: crate::application(cx).snapshots().revision(),
                };
                if next == FollowStatus::Unfollowed {
                    let timer = cx.spawn(async move |view, cx| {
                        cx.background_executor().timer(UNDO_WINDOW).await;
                        let _ = view.update(cx, |view, cx| {
                            view.save_follow(update, cx);
                        });
                    });
                    Self::update_follow_status(list, id, next);
                    list.writes.insert(id, FollowWrite::Undo { previous, _timer: timer });
                    cx.notify();
                } else {
                    self.save_follow(update, cx);
                }
            }
        }
    }

    fn update_follow_status(list: &mut FollowList, id: NonZeroU64, status: FollowStatus) {
        if let Some(snapshot) = &mut list.snapshot
            && let Some(item) = snapshot.library_mut().items.iter_mut().find(|item| item.id == id)
            && item.status != status
        {
            item.status = status;
            list.cover_revision = list.cover_revision.wrapping_add(1);
        }
    }

    fn save_follow(&mut self, update: FollowUpdate, cx: &mut Context<Self>) {
        let FollowUpdate {
            kind,
            account,
            id,
            previous,
            next,
            persist_revision,
        } = update;
        self.pgc_library
            .list_mut(kind)
            .writes
            .insert(id, FollowWrite::Saving { previous });
        let revision = self.pgc_library.revision;
        let api = crate::application(cx);
        cx.spawn(async move |view, cx| {
            let request = api.clone();
            let result = cx
                .background_executor()
                .spawn(async move {
                    let identity = VideoIdentity::required(&request)?;
                    if identity.mid() != account {
                        return Err(RequestError::SignIn("主账号已切换，请重新操作。".into()));
                    }
                    let session = identity.account();
                    if session.csrf.is_none_or(str::is_empty) {
                        return Err(RequestError::SignIn("当前主账号登录已失效，请重新登录。".into()));
                    }
                    request.seasons().set_season_follow(id, previous, next, &session)
                })
                .await;
            if result.is_ok() {
                cx.update(|cx| {
                    publish_follow_change(
                        cx,
                        FollowChange::new(account, id, next, Some(kind)),
                        persist_revision,
                    )
                });
            }
            let _ = view.update(cx, |view, cx| {
                if view.pgc_library.revision != revision {
                    return;
                }
                let list = view.pgc_library.list_mut(kind);
                if list.library().map(|library| library.account) != Some(account)
                    || !matches!(list.writes.remove(&id), Some(FollowWrite::Saving { .. }))
                {
                    return;
                }
                match result {
                    Ok(()) => {
                        Self::update_follow_status(list, id, next);
                        if next == FollowStatus::Unfollowed
                            && let Some(snapshot) = &mut list.snapshot
                        {
                            snapshot.library_mut().items.retain(|item| item.id != id);
                        }
                        list.persist(api.snapshots(), kind, persist_revision);
                    }
                    Err(error) => {
                        Self::update_follow_status(list, id, previous);
                        let label = follow_label(kind);
                        list.notice = Some(format!("{label}状态保存失败。{error}"));
                    }
                }
                if list.revalidate && list.writes.is_empty() {
                    view.load_follow_library(kind, true, cx);
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn undo_unfollow(&mut self, kind: BrowseKind, id: NonZeroU64, cx: &mut Context<Self>) {
        let list = self.pgc_library.list_mut(kind);
        if matches!(list.writes.get(&id), Some(FollowWrite::Undo { .. }))
            && let Some(FollowWrite::Undo { previous, .. }) = list.writes.remove(&id)
        {
            Self::update_follow_status(list, id, previous);
            if list.revalidate && list.writes.is_empty() {
                self.load_follow_library(kind, true, cx);
            }
            cx.notify();
        }
    }

    pub(crate) fn follow_feedback(
        &self,
        kind: BrowseKind,
        palette: Palette,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let list = self.pgc_library.list(kind);
        let library = list.library()?;
        if list.notice.is_none()
            && !list
                .writes
                .values()
                .any(|write| matches!(write, FollowWrite::Undo { .. }))
        {
            return None;
        }
        let pill = || {
            div()
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .rounded_md()
                .shadow_md()
                .border_1()
                .border_color(palette.panel_border())
                .bg(rgb(palette.popover))
                .text_sm()
        };
        Some(
            div()
                .absolute()
                .bottom_4()
                .right_5()
                .flex()
                .flex_col()
                .items_end()
                .gap_2()
                .children(list.notice.as_ref().map(|notice| {
                    pill().child(notice.clone()).child(
                        ui::button("dismiss-follow-notice", "关闭", false).on_click(cx.listener(
                            move |view, _, _, cx| {
                                view.pgc_library.list_mut(kind).notice = None;
                                cx.notify();
                            },
                        )),
                    )
                }))
                .children(
                    library
                        .items
                        .iter()
                        .filter(|item| {
                            matches!(list.writes.get(&item.id), Some(FollowWrite::Undo { .. }))
                        })
                        .map(|item| {
                            let id = item.id;
                            pill()
                                .child(format!("已取消{} · {}", follow_label(kind), item.card.title,))
                                .child(ui::button(("undo-unfollow", id.get()), "撤销", false).on_click(
                                    cx.listener(move |view, _, _, cx| {
                                        view.undo_unfollow(kind, id, cx);
                                    }),
                                ))
                        }),
                ),
        )
    }

    pub(super) fn follow_contents(
        &self,
        kind: BrowseKind,
        count: usize,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Div {
        let list = self.pgc_library.list(kind);
        let has_items = count != 0;
        let message = if let Some(error) = &list.error {
            Some(
                ui::notice(
                    palette,
                    &format!("{}加载失败", follow_label(kind)),
                    Some(&error.to_string()),
                )
                .child(ui::button("follow-retry", "重新加载", false).on_click(
                    cx.listener(move |view, _, _, cx| {
                        view.load_follow_library(kind, true, cx);
                    }),
                )),
            )
        } else if list.fetch.is_some() && list.snapshot.is_none() {
            Some(ui::notice(palette, &format!("正在更新{}…", follow_label(kind)), None))
        } else if list.snapshot.is_none() {
            Some(
                ui::notice(palette, &format!("登录主账号后查看{}", follow_label(kind)), None).child(
                    ui::button("follow-sign-in", "账号与登录", true).on_click(cx.listener(
                        |view, _, window, cx| {
                            view.open_settings(OpenSettings::Section(Section::Accounts), window, cx);
                        },
                    )),
                ),
            )
        } else if !has_items {
            let label = if self.pgc_library.updates_only {
                "没有未看的连载更新"
            } else {
                "这个状态下暂无作品"
            };
            Some(ui::notice(palette, label, None))
        } else {
            None
        };
        BrowseSections::tabbed(self.follow_controls(kind, palette, cx), palette)
            .render()
            .children(
                list.library()
                    .and_then(|library| library.history_error.as_ref())
                    .map(|error| {
                        div()
                            .text_sm()
                            .text_color(rgb(palette.muted))
                            .child(format!("观看历史暂不可用。{error}"))
                    }),
            )
            .when(has_items, |body| {
                body.child(self.pgc_grid(kind, count, grid, palette, window, cx))
            })
            .children(message)
    }

    fn follow_controls(&self, kind: BrowseKind, palette: Palette, cx: &Context<Self>) -> Div {
        let sort = self.pgc_library.sort;
        let filter = self.settings.pgc_follow_filter;
        let updates_only = self.pgc_library.updates_only;
        let list = self.pgc_library.list(kind);
        let tabs = sub_tab_bar(
            "follow-states",
            FollowFilter::ALL.into_iter().enumerate().map(|(index, option)| {
                let name = option.status().map_or("全部", status_label);
                let label = list.library().map_or_else(
                    || name.to_owned(),
                    |library| {
                        let count =
                            library.items.iter().filter(|item| option.matches(item.status)).count();
                        format!("{name} {count}")
                    },
                );
                sub_tab(("follow-status", index), label, None, option == filter, palette).on_click(
                    cx.listener(move |view, _, window, cx| {
                        view.edit_settings(window, cx, |settings| settings.pgc_follow_filter = option);
                        view.reset_follow_grid();
                    }),
                )
            }),
            palette,
            StripPlacement::InPage,
        );
        let pill = |id, active| filter_button(id, active, palette, cx).rounded_full().px_3();
        let update = pill("follow-updates", updates_only)
            .icon(if updates_only {
                IconName::CircleCheck
            } else {
                IconName::Circle
            })
            .label("仅看有更新")
            .toggled(updates_only)
            .on_click(cx.listener(move |view, _, _, cx| {
                view.pgc_library.updates_only = !view.pgc_library.updates_only;
                view.reset_follow_grid();
                cx.notify();
            }));
        let view = cx.weak_entity();
        let sort_select = pill("follow-sort", sort != FollowSort::default())
            .icon(IconName::ArrowUpDown)
            .accessibility_label(format!("排序 · {}", sort_label(sort)))
            .label(sort_label(sort))
            .dropdown_caret(true)
            .dropdown_menu_with_anchor(Anchor::TopCenter, move |mut menu, _, _| {
                for option in [FollowSort::LastWatched, FollowSort::LastUpdated, FollowSort::FollowedAt]
                {
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(sort_label(option)).checked(sort == option).on_click(
                            move |_, _, cx| {
                                let _ = view.update(cx, |view, cx| {
                                    view.pgc_library.sort = option;
                                    view.reset_follow_grid();
                                    cx.notify();
                                });
                            },
                        ),
                    );
                }
                menu
            });
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_x_3()
            .gap_y_1()
            .child(div().w(rems(19.)).max_w_full().child(tabs))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .ml_auto()
                    .child(update)
                    .child(sort_select),
            )
    }

    fn reset_follow_grid(&self) {
        let Some(page) = self.pgc_page() else {
            return;
        };
        let mut state = page.pgc().borrow_mut();
        state.keyboard.get_mut().clear();
        *state.grid_reveal.get_mut() = super::PgcGridReveal::default();
        page.reset_scroll();
    }

    pub(super) fn continue_following(
        &self,
        grid: CardGrid,
        palette: Palette,
        window: &Window,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let logged_in = self
            .account_view
            .read(cx)
            .snapshot()
            .is_ok_and(|saved| saved.selected(Purpose::Main) != Identity::Guest);
        let state = self.pgc_library.anime.continue_watching(logged_in);
        let count = match &state {
            ContinueWatching::Ready(recent) => recent.len(),
            ContinueWatching::Loading(count) => *count,
            ContinueWatching::Hidden => return None,
        };
        let scale = self.settings.scale();
        let gap = grid.gap;
        let pane_width = grid.width * f32::from(grid.columns) + gap * f32::from(grid.columns - 1);
        let limit = f32::from(CONTINUE_FOLLOWING_LIMIT);
        let width = (pane_width - gap * (limit - 1.)) / limit;
        let width = if count < usize::from(CONTINUE_FOLLOWING_LIMIT) {
            width.min(grid.width)
        } else {
            width
        }
        .max(120. * scale);
        let style = PgcCardStyle::new(BrowseKind::Anime, CardGrid { width, ..grid }, scale, window);
        let section = div()
            .flex()
            .flex_col()
            .gap_2()
            .pb_3()
            .border_b_1()
            .border_color(palette.panel_border().opacity(0.65))
            .child(self.anime_section_header(
                "continue-following-all",
                "继续追番",
                "全部",
                CardList::Follows,
                palette,
                cx,
            ));
        let ContinueWatching::Ready(recent) = state else {
            let skeleton = cx.theme().skeleton;
            let placeholders = (0..count).map(|_| {
                div()
                    .flex_none()
                    .w(px(width))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .h(style.layout.cover)
                            .rounded(style.radius())
                            .bg(skeleton)
                            .relative()
                            .child(ui::CoverOutline(style.radius())),
                    )
                    .child(
                        div()
                            .w_full()
                            .mt(style.layout.gap)
                            .h(style.layout.title)
                            .flex()
                            .items_center()
                            .child(div().w(relative(0.75)).h(px(12. * scale)).rounded_sm().bg(skeleton)),
                    )
                    .child(
                        div()
                            .w_full()
                            .mt(style.layout.metadata_gap)
                            .h(style.layout.metadata)
                            .flex()
                            .items_center()
                            .child(div().w(relative(0.5)).h(px(10. * scale)).rounded_sm().bg(skeleton)),
                    )
            });
            return Some(
                section.child(
                    div()
                        .id("continue-following-loading")
                        .flex()
                        .w_full()
                        .gap(px(gap))
                        .overflow_hidden()
                        .children(placeholders),
                ),
            );
        };
        let page = self.pgc_page()?;
        let rail = &self.pgc_library.rail;
        let content_width = count as f32 * width + (count - 1) as f32 * gap;
        let overflow = px(content_width - pane_width).max(px(0.));
        let posters: Rc<[RailPoster]> = recent
            .iter()
            .map(|item| RailPoster { id: item.id, url: item.card.cover.clone() })
            .collect();
        let prepared = Rc::new(OnceCell::new());
        let coordinate_row = canvas(
            {
                let visit = Rc::downgrade(page);
                let prepared = prepared.clone();
                move |bounds, window, cx| {
                    let Some(page) = visit.upgrade() else {
                        return;
                    };
                    let indices = visible_rail_posters(
                        bounds,
                        window.content_mask().bounds,
                        count,
                        px(width),
                        px(gap),
                    );
                    if indices.is_empty() {
                        return;
                    }
                    let state = page.pgc().borrow();
                    let mut rail = state.rail_reveal.borrow_mut();
                    rail.prepare(&posters);
                    let batch = rail.covers.prepare(
                        ui::reveal::CoverViewport {
                            positions: indices,
                            columns: count,
                            offset: bounds.left(),
                        },
                        style.cover_style(),
                        |index| (index, posters[index].url.as_ref()),
                        window,
                        cx,
                    );
                    let _ = prepared.set(batch);
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .w(px(content_width))
        .h(style.layout.cover);
        let offset = -rail.offset().x;
        let arrows = [
            ("向左翻页", IconName::ChevronLeft, 1., offset > px(0.5)),
            ("向右翻页", IconName::ChevronRight, -1., overflow - offset > px(0.5)),
        ]
        .into_iter()
        .filter(|(_, _, _, available)| *available)
        .map(|(label, icon, direction, _)| {
            let rail = rail.clone();
            let size = px(28. * scale);
            div()
                .id(label)
                .absolute()
                .top((style.layout.cover - size) / 2.)
                .when(direction > 0., |arrow| arrow.left_2())
                .when(direction < 0., |arrow| arrow.right_2())
                .opacity(0.)
                .group_hover("continue-following", |arrow| arrow.opacity(1.))
                .child(
                    ui::page::icon_button("page", icon, label)
                        .outline()
                        .rounded_full()
                        .p_0()
                        .size(size)
                        .bg(rgb(palette.popover))
                        .border_color(palette.panel_border())
                        .text_color(rgb(palette.ink))
                        .tab_stop(false)
                        .on_click(move |_, window, _| {
                            scroll_by(&rail, rail.bounds().size.width * (direction * 0.75), window);
                        }),
                )
        });
        let row = div()
            .gap(px(gap))
            .child(coordinate_row)
            .children(recent.into_iter().enumerate().map(|(index, item)| {
                let tile = div()
                    .id(("continue-card", item.id.get()))
                    .flex_none()
                    .w(px(width))
                    .child(Self::pgc_card(
                        page,
                        ("continue-following-card", item.id.get()),
                        &PgcCardPreview::Following(item, FollowCardPresentation::Compact),
                        super::PgcPoster::Rail { batch: prepared.clone(), index },
                        style,
                        palette,
                        cx,
                    ));
                self.follow_tile(tile, page, item, BrowseKind::Anime, false, cx)
            }));
        Some(section.child(continue_following_rail(rail, row).children(arrows)))
    }

    pub(super) fn follow_menu(
        &self,
        item: &FollowedSeason,
        kind: BrowseKind,
        cx: &Context<Self>,
    ) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + use<> {
        let id = item.id;
        let status = item.status;
        let target = item.card.target;
        let copy_link = copy_link_menu(move || target.address());
        let pending = self.pgc_library.list(kind).writes.contains_key(&id);
        let label = item.position().map_or_else(
            || "继续观看".to_owned(),
            |position| format!("继续观看（第{}{}）", position.episode, episode_unit(kind)),
        );
        let view = cx.weak_entity();
        let visit = self.pgc_page().map(Rc::downgrade);
        move |menu, window, cx| {
            let view = view.clone();
            let visit = visit.clone();
            let item = move |label: String, action| {
                let view = view.clone();
                let visit = visit.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    let _ = view.update(cx, |view, cx| {
                        if visit.as_ref().and_then(|visit| view.active_page(visit)).is_some() {
                            view.activate_follow(kind, id, action, window, cx);
                        }
                    });
                })
            };
            let status_item = item.clone();
            let menu = menu
                .item(item(label.clone(), FollowAction::Resume))
                .item(item("查看选集".into(), FollowAction::Episodes))
                .separator()
                .submenu("标记为", window, cx, move |mut menu, _, _| {
                    for next in FollowStatus::FOLLOWING {
                        menu = menu.item(
                            status_item(status_label(next).into(), FollowAction::SetStatus(next))
                                .checked(next == status)
                                .disabled(pending),
                        );
                    }
                    menu
                })
                .item(
                    item(
                        format!("取消{}", follow_label(kind)),
                        FollowAction::SetStatus(FollowStatus::Unfollowed),
                    )
                    .danger()
                    .disabled(pending),
                )
                .separator();
            copy_link(menu, window, cx)
        }
    }
}

pub(super) fn episode_unit(kind: BrowseKind) -> &'static str {
    match kind {
        BrowseKind::Anime => "话",
        BrowseKind::Film => "集",
    }
}

pub(super) fn follow_details(
    item: &FollowedSeason,
    kind: BrowseKind,
    presentation: FollowCardPresentation,
) -> String {
    let unit = episode_unit(kind);
    if let FollowCardPresentation::Compact = presentation {
        if item.is_complete() {
            return "已看完".into();
        }
        return match (item.position(), item.total) {
            (Some(position), Some(total)) => {
                format!("第{}{unit} / 共{total}{unit}", position.episode)
            }
            (Some(position), None) => format!("第{}{unit}", position.episode),
            (None, Some(total)) => format!("共{total}{unit}"),
            (None, None) => String::new(),
        };
    }
    let total = item.total.map(|total| format!("全{total}{unit}"));
    if item.is_complete() {
        return total.map_or_else(|| "已看完".into(), |total| format!("已看完 · {total}"));
    }
    if let Some(position) = item.position() {
        let mut label = format!("看到第{}{unit}", position.episode);
        if let Some(time) = position.elapsed.filter(|time| !time.is_zero()) {
            let seconds = time.as_secs();
            label.push_str(&format!(" {:02}:{:02}", seconds / 60, seconds % 60));
        }
        if let Some(total) = total {
            label.push_str(&format!(" / {total}"));
        }
        return label;
    }
    total.or_else(|| item.card.details.first().cloned()).unwrap_or_default()
}

fn status_label(status: FollowStatus) -> &'static str {
    match status {
        FollowStatus::Finished => "看过",
        _ => status.label(),
    }
}

fn follow_label(kind: BrowseKind) -> &'static str {
    match kind {
        BrowseKind::Anime => "追番",
        BrowseKind::Film => "追剧",
    }
}

fn sort_label(sort: FollowSort) -> &'static str {
    match sort {
        FollowSort::LastWatched => "最近观看",
        FollowSort::LastUpdated => "最近更新",
        FollowSort::FollowedAt => "追番时间",
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use app_core::{
        list::HistoryPosition,
        pgc_browse::{
            AirDay, CardPage, FollowPage, FollowPosition, IndexCategory, IndexFilters, PgcCard,
            PgcWatch, PgcWatchPage, SeasonDirectory,
        },
    };
    use chrono::{DateTime, Utc};
    use http::HeaderValue;

    use super::*;

    struct History(Result<Vec<PgcWatch>, RequestError>);

    impl SeasonDirectory for History {
        fn pgc_watch_page(
            &self,
            _: Option<HistoryPosition>,
            _: &HeaderValue,
        ) -> Result<PgcWatchPage, RequestError> {
            self.0.clone().map(|items| PgcWatchPage { items, next: None })
        }

        fn pgc_recommendations(
            &self,
            _: BrowseKind,
            _: NonZeroU32,
            _: Option<&HeaderValue>,
        ) -> Result<CardPage, RequestError> {
            unreachable!()
        }

        fn pgc_index_filters(
            &self,
            _: IndexCategory,
            _: Option<&HeaderValue>,
        ) -> Result<IndexFilters, RequestError> {
            unreachable!()
        }

        fn pgc_index_page(
            &self,
            _: IndexCategory,
            _: &IndexFilters,
            _: NonZeroU32,
            _: Option<&HeaderValue>,
        ) -> Result<CardPage, RequestError> {
            unreachable!()
        }

        fn pgc_follows(
            &self,
            _: BrowseKind,
            _: u64,
            _: NonZeroU64,
            _: &HeaderValue,
            _: Option<FollowStatus>,
        ) -> Result<FollowPage, RequestError> {
            unreachable!()
        }

        fn pgc_schedule(&self, _: Option<&HeaderValue>) -> Result<Vec<AirDay>, RequestError> {
            unreachable!()
        }
    }

    fn library(ids: &[u64]) -> FollowLibrary {
        FollowLibrary {
            account: NonZeroU64::MIN,
            items: ids
                .iter()
                .map(|&id| {
                    let id = NonZeroU64::new(id).unwrap();
                    FollowedSeason {
                        id,
                        card: PgcCard {
                            target: SeasonLink::Season(id),
                            season_id: Some(id),
                            title: id.to_string(),
                            cover: None,
                            badge: None,
                            details: Vec::new(),
                        },
                        status: FollowStatus::Watching,
                        total: None,
                        latest: None,
                        ongoing: true,
                        unread: false,
                        updated_at: None,
                        position: Some(FollowPosition { episode: NonZeroU32::MIN, elapsed: None }),
                        watch: None,
                    }
                })
                .collect(),
            history_error: None,
        }
    }

    fn history(results: Result<&[(u64, i64)], RequestError>, ids: &[u64]) -> FollowWatchHistory {
        let watches = results.map(|watches| {
            watches
                .iter()
                .map(|&(id, timestamp)| PgcWatch {
                    season: NonZeroU64::new(id).unwrap(),
                    episode: NonZeroU64::MIN,
                    number: Some(NonZeroU32::MIN),
                    viewed_at: DateTime::<Utc>::from_timestamp(timestamp, 0).unwrap(),
                    progress: None,
                    duration: None,
                })
                .collect()
        });
        FollowLibrary::watch_history(
            &History(watches),
            &HeaderValue::from_static("test"),
            ids.iter().map(|&id| NonZeroU64::new(id).unwrap()).collect(),
            || false,
        )
    }

    fn continue_ids(list: &FollowList) -> Vec<u64> {
        match list.continue_watching_state(false, true) {
            ContinueWatching::Ready(items) => items.iter().map(|item| item.id.get()).collect(),
            ContinueWatching::Loading(_) | ContinueWatching::Hidden => Vec::new(),
        }
    }

    #[test]
    fn continue_rail_reserves_skeleton_while_loading_for_signed_in_users() {
        let mut list = FollowList::default();
        assert!(matches!(list.continue_watching_state(true, false), ContinueWatching::Hidden));
        assert!(matches!(
            list.continue_watching_state(true, true),
            ContinueWatching::Loading(8)
        ));

        let pending = list.stage(library(&[1, 2]));
        assert!(matches!(
            list.continue_watching_state(true, true),
            ContinueWatching::Loading(2)
        ));
        assert!(matches!(list.continue_watching_state(false, true), ContinueWatching::Hidden));

        list.finish_history(BrowseKind::Anime, pending, history(Ok(&[(1, 10), (2, 20)]), &[1, 2]));
        assert_eq!(continue_ids(&list), [2, 1]);
    }

    #[test]
    fn follows_can_render_before_history_but_continue_waits_for_the_merged_order() {
        let mut list = FollowList::default();
        let pending = list.stage(library(&[1, 2]));
        assert!(list.library().is_some());
        assert!(continue_ids(&list).is_empty());

        list.finish_history(BrowseKind::Anime, pending, history(Ok(&[(1, 10), (2, 20)]), &[1, 2]));
        assert_eq!(continue_ids(&list), [2, 1]);
    }

    #[test]
    fn refresh_keeps_the_previous_merged_order_until_the_new_history_is_ready() {
        let mut list = FollowList::default();
        let pending = list.stage(library(&[1, 2]));
        list.finish_history(BrowseKind::Anime, pending, history(Ok(&[(1, 10), (2, 20)]), &[1, 2]));

        let pending = list.stage(library(&[2, 3]));
        assert_eq!(continue_ids(&list), [2, 1]);

        list.finish_history(BrowseKind::Anime, pending, history(Ok(&[(2, 20), (3, 30)]), &[2, 3]));
        assert_eq!(continue_ids(&list), [3, 2]);
    }

    #[test]
    fn a_failed_history_refresh_preserves_the_last_merged_rail() {
        let mut list = FollowList::default();
        let pending = list.stage(library(&[1, 2]));
        list.finish_history(BrowseKind::Anime, pending, history(Ok(&[(1, 10), (2, 20)]), &[1, 2]));

        let pending = list.stage(library(&[2, 3]));
        let error = RequestError::InvalidResponse("history unavailable".into());
        list.finish_history(BrowseKind::Anime, pending, history(Err(error), &[2, 3]));
        assert_eq!(continue_ids(&list), [2, 1]);
        assert!(list.library().unwrap().history_error.is_none());
    }

    #[test]
    fn merged_snapshots_restore_the_continue_order_and_only_change_revision_for_new_data() {
        use ui_core::snapshot::fixtures::Snapshots;

        let kind = BrowseKind::Anime;
        let store = Snapshots::stale();
        let mut original = FollowList::default();
        let pending = original.stage(library(&[1, 2]));
        original.finish_history(kind, pending, history(Ok(&[(1, 10), (2, 20)]), &[1, 2]));
        original.cache_revision = Some(0);
        original.persist(&store, kind, 0);

        let mut reopened = FollowList::default();
        assert_eq!(reopened.begin(&store, kind, library(&[]).account, false), (true, true));
        assert!(matches!(reopened.snapshot, Some(FollowSnapshot::HistoryReady(_))));
        assert_eq!(continue_ids(&reopened), [2, 1]);
        let revision = reopened.cover_revision;
        let next = reopened.stage(library(&[1, 2]));
        assert!(!reopened.finish_history(kind, next, history(Ok(&[(1, 10), (2, 20)]), &[1, 2])));
        assert_eq!(reopened.cover_revision, revision);

        let next = reopened.stage(library(&[1, 2]));
        assert!(reopened.finish_history(kind, next, history(Ok(&[(1, 30), (2, 20)]), &[1, 2])));
        assert_eq!(reopened.cover_revision, revision + 1);
        assert_eq!(continue_ids(&reopened), [1, 2]);
    }

    #[test]
    fn a_confirmed_local_follow_edit_writes_through_without_disturbing_other_follow_progress() {
        use ui_core::snapshot::fixtures::Snapshots;

        let kind = BrowseKind::Anime;
        let store = Snapshots::default();
        let mut list = FollowList::default();
        let pending = list.stage(library(&[1, 2]));
        list.finish_history(kind, pending, history(Ok(&[(1, 10), (2, 20)]), &[1, 2]));
        list.cache_revision = Some(0);
        list.persist(&store, kind, 0);
        let change =
            FollowChange::new(library(&[]).account, NonZeroU64::MIN, FollowStatus::Plan, Some(kind));
        change.write_through(&store, 0);
        let mut reopened = FollowList::default();
        assert_eq!(reopened.begin(&store, kind, change.account, false), (true, false));
        assert_eq!(reopened.library().unwrap().items[0].status, FollowStatus::Plan);
        assert_eq!(continue_ids(&reopened), [2]);

        FollowChange::new(change.account, change.id, FollowStatus::Watching, Some(kind))
            .write_through(&store, 0);
        let mut again = FollowList::default();
        assert_eq!(again.begin(&store, kind, change.account, false), (true, false));
        assert_eq!(continue_ids(&again), [2, 1]);
    }

    #[test]
    fn continue_following_scrolls_with_the_wheel_and_preserves_trackpad_direction() {
        use gpui_kit::{ScrollDelta, ScrollEvent, ScrollSource, TestAppContext, TestDispatcher, TouchPhase};

        struct Page(ScrollHandle, ScrollHandle);
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let row = div().child(div().flex_none().w(px(900.)).h(px(180.)));
                div()
                    .id("page")
                    .w(px(400.))
                    .h(px(300.))
                    .overflow_y_scroll()
                    .track_scroll(&self.0)
                    .child(continue_following_rail(&self.1, row))
                    .child(div().h(px(600.)))
            }
        }

        let mut app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(gpui_kit::init);
        let page = ScrollHandle::new();
        let rail = ScrollHandle::new();
        let (_, cx) = app.add_window_view(|_, _| Page(page.clone(), rail.clone()));
        cx.run_until_parked();
        let mut scroll = |source, delta| {
            cx.simulate_event(ScrollEvent {
                position: point(px(50.), px(60.)),
                source,
                delta,
                touch_phase: TouchPhase::Moved,
                ..Default::default()
            });
            cx.run_until_parked();
        };
        scroll(ScrollSource::Wheel, ScrollDelta::Lines(point(0., -1.)));
        let left = rail.offset().x;
        assert!(left < px(0.));
        assert_eq!(page.offset().y, px(0.));
        scroll(ScrollSource::Trackpad, ScrollDelta::Pixels(point(px(-30.), px(-3.))));
        assert_eq!(rail.offset().x, left - px(30.));
        assert_eq!(page.offset().y, px(0.));
        scroll(ScrollSource::Trackpad, ScrollDelta::Pixels(point(px(-1.), px(-25.))));
        assert_eq!(rail.offset().x, left - px(30.));
        assert!(page.offset().y < px(0.));
        let top = page.offset().y;
        scroll(ScrollSource::Wheel, ScrollDelta::Lines(point(-1000., 0.)));
        assert_eq!(rail.offset().x, -rail.max_offset().x);
        scroll(ScrollSource::Wheel, ScrollDelta::Lines(point(-1., 0.)));
        assert_eq!(page.offset().y, top);
        scroll(ScrollSource::Wheel, ScrollDelta::Lines(point(0., -1.)));
        assert!(page.offset().y < top);
        assert_eq!(rail.offset().x, -rail.max_offset().x);
    }

    #[test]
    fn a_scrolled_rail_reveals_only_the_posters_intersecting_the_viewport() {
        let rail = Bounds::new(point(px(-135.), px(0.)), size(px(506.), px(160.)));
        let viewport = Bounds::new(point(px(0.), px(10.)), size(px(240.), px(300.)));
        let visible = visible_rail_posters(rail, viewport, 4, px(120.), px(10.));
        assert_eq!(visible, 1..3);
    }
}
