use std::{collections::BTreeSet, future::Future, num::NonZeroU64};

use app_core::{
    Application, RequestError,
    favorites::Folder,
    list::{
        HistoryKey, List, ListAction, ListItem, ListKey, Progress, WatchLaterCleanup, WatchLaterTransfer,
    },
};
use gpui_kit::{Context, SharedString, Task, Window, component::WindowExt};

use ui_core::{accounts::AccountChanges, feed::WatchLater, watch_sync};
use ui_kit::ui::{ConfirmAction, confirm};

use super::{LibraryAccount, LibraryEvent, LibraryList, LibraryView};

#[derive(Default)]
pub(super) struct Actions {
    work: Option<Task<()>>,
    pub(super) transfer: Option<TransferFolders>,
}

impl Actions {
    pub(super) fn working(&self) -> bool {
        self.work.is_some()
    }
}

pub(super) struct TransferFolders {
    pub(super) operation: WatchLaterTransfer,
    pub(super) folders: Vec<Folder>,
}

#[derive(Clone)]
pub(super) enum Change {
    RemoveLater(Vec<NonZeroU64>),
    ClearLater(WatchLaterCleanup),
    TransferLater(Vec<NonZeroU64>, Folder, WatchLaterTransfer),
    RemoveHistory(Vec<HistoryKey>),
    ClearHistory,
    PauseHistory(bool),
}

impl Change {
    fn confirm(&self) -> Option<(String, Option<SharedString>, ConfirmAction)> {
        let (title, detail, action) = match self {
            Self::RemoveLater(aids) => (
                format!("从稍后再看删除 {} 项？", aids.len()),
                None,
                ConfirmAction::Danger("删除"),
            ),
            Self::ClearLater(cleanup) => {
                let title = match cleanup {
                    WatchLaterCleanup::Invalid => "清空稍后再看中的失效视频？",
                    WatchLaterCleanup::Completed => "清空稍后再看中已看完的视频？",
                    WatchLaterCleanup::All => "清空整个稍后再看列表？",
                };
                (title.into(), None, ConfirmAction::Danger("清空"))
            }
            Self::TransferLater(aids, folder, WatchLaterTransfer::Move) => (
                format!("将 {} 项移动到「{}」？", aids.len(), folder.title),
                Some("这些视频将从稍后再看移除。".into()),
                ConfirmAction::Primary("移动"),
            ),
            Self::RemoveHistory(keys) => (
                format!("删除 {} 条观看记录？", keys.len()),
                None,
                ConfirmAction::Danger("删除"),
            ),
            Self::ClearHistory => {
                ("清空账号的全部观看记录？".into(), None, ConfirmAction::Danger("清空"))
            }
            Self::PauseHistory(_) | Self::TransferLater(_, _, WatchLaterTransfer::Copy) => {
                return None;
            }
        };
        Some((title, detail, action))
    }

    fn submit(&self, api: &Application, account: &LibraryAccount) -> Result<(), RequestError> {
        let cookie = &account.cookie;
        let csrf = account
            .csrf
            .as_deref()
            .ok_or_else(|| RequestError::Unavailable("当前登录缺少操作凭据，请重新登录。".into()))?;
        match self {
            Self::RemoveLater(aids) => api.library().delete_watch_later(cookie, csrf, aids),
            Self::ClearLater(cleanup) => api.library().clear_watch_later(cookie, csrf, *cleanup),
            Self::TransferLater(aids, folder, operation) => {
                api.library().transfer_watch_later(
                    cookie,
                    csrf,
                    aids,
                    folder.id,
                    *operation,
                    account.uid,
                )?;
                api.invalidate_folders(account.uid, &[folder.id]);
                Ok(())
            }
            Self::RemoveHistory(keys) => api.library().delete_history(cookie, csrf, keys),
            Self::ClearHistory => api.library().clear_history(cookie, csrf),
            Self::PauseHistory(paused) => api.library().set_history_paused(cookie, csrf, *paused),
        }
    }

    fn receipt(&self) -> String {
        match self {
            Self::RemoveLater(aids) => {
                format!("已从稍后再看删除 {} 项", aids.len())
            }
            Self::ClearLater(cleanup) => match cleanup {
                WatchLaterCleanup::Invalid => "已清空稍后再看中的失效视频".into(),
                WatchLaterCleanup::Completed => "已清空稍后再看中已看完的视频".into(),
                WatchLaterCleanup::All => "已清空稍后再看".into(),
            },
            Self::TransferLater(aids, folder, operation) => {
                let action = match operation {
                    WatchLaterTransfer::Copy => "复制",
                    WatchLaterTransfer::Move => "移动",
                };
                format!("已{action} {} 项到「{}」", aids.len(), folder.title)
            }
            Self::RemoveHistory(keys) => {
                format!("已删除 {} 条观看记录", keys.len())
            }
            Self::ClearHistory => "已清空观看记录".into(),
            Self::PauseHistory(true) => "已暂停观看记录".into(),
            Self::PauseHistory(false) => "已恢复观看记录".into(),
        }
    }
}

impl LibraryView {
    fn can_act(&mut self, cx: &mut Context<Self>) -> bool {
        if self.account_revision != AccountChanges::revision(cx, self.list.purpose()) {
            self.refresh_account(cx);
            return false;
        }
        !self.actions.working()
    }

    fn action_account(&mut self, cx: &mut Context<Self>) -> Option<LibraryAccount> {
        if !self.can_act(cx) {
            return None;
        }
        self.account.clone()
    }

    fn run_action<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: impl FnOnce(Application) -> Result<T, RequestError> + Send + 'static,
        complete: impl FnOnce(&mut Self, Result<T, RequestError>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let api = ui_core::services::application(cx);
        let task = cx.background_executor().spawn(async move { request(api) });
        self.track_action(window, cx, task, complete);
    }

    fn track_action<T: 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        request: impl Future<Output = Result<T, RequestError>> + 'static,
        complete: impl FnOnce(&mut Self, Result<T, RequestError>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let revision = self.account_revision;
        self.actions.work = Some(cx.spawn_in(window, async move |view, cx| {
            let result = request.await;
            let _ = view.update_in(cx, |view, window, cx| {
                if revision != AccountChanges::revision(cx, view.list.purpose()) {
                    view.refresh_account(cx);
                    return;
                }
                view.actions.work = None;
                complete(view, result, window, cx);
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn refresh_history_status(&mut self, cx: &mut Context<Self>) {
        if matches!(self.list, LibraryList::History) && !self.actions.working() {
            watch_sync::refresh(true, cx);
        }
    }

    pub(super) fn set_selected(&mut self, key: &ListKey, checked: bool, cx: &mut Context<Self>) {
        if self.action_account(cx).is_none() {
            return;
        }
        let Some(selection) = &mut self.selection else {
            return;
        };
        if checked {
            selection.insert(key.clone());
        } else {
            selection.remove(key);
        }
        self.actions.transfer = None;
        cx.notify();
    }

    pub(super) fn set_selection_mode(&mut self, selecting: bool, cx: &mut Context<Self>) {
        if self.selection.is_some() != selecting && self.action_account(cx).is_some() {
            self.selection = selecting.then(BTreeSet::new);
            self.actions.transfer = None;
            cx.notify();
        }
    }

    pub(super) fn select_loaded(&mut self, cx: &mut Context<Self>) {
        if self.action_account(cx).is_none() {
            return;
        }
        let keys = self.loaded_keys().cloned().collect::<BTreeSet<_>>();
        if let Some(selection) = &mut self.selection {
            if keys.is_subset(selection) {
                selection.clear();
            } else {
                *selection = keys;
            }
            self.actions.transfer = None;
            cx.notify();
        }
    }

    pub(super) fn loaded_keys(&self) -> impl Iterator<Item = &ListKey> {
        self.entries()
            .into_iter()
            .flat_map(|entries| entries.items.iter().filter_map(|item| item.key.as_ref()))
    }

    pub(super) fn completed_history(&self) -> impl Iterator<Item = &HistoryKey> {
        self.entries().into_iter().flat_map(|entries| {
            entries
                .items
                .iter()
                .filter_map(|item| match (&item.key, item.progress) {
                    (Some(ListKey::History(key)), Some(Progress::Completed)) => Some(key),
                    _ => None,
                })
        })
    }

    fn selected_aids(&self) -> Vec<NonZeroU64> {
        self.selection
            .iter()
            .flatten()
            .filter_map(|key| match key {
                ListKey::WatchLater(aid) => Some(*aid),
                ListKey::History(_) => None,
            })
            .collect()
    }

    pub(super) fn delete_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let change = match self.list {
            LibraryList::WatchLater => Change::RemoveLater(self.selected_aids()),
            LibraryList::History => Change::RemoveHistory(
                self.selection
                    .iter()
                    .flatten()
                    .filter_map(|key| match key {
                        ListKey::History(key) => Some(key.clone()),
                        ListKey::WatchLater(_) => None,
                    })
                    .collect(),
            ),
        };
        self.change(change, window, cx);
    }

    pub(super) fn delete_completed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.change(Change::RemoveHistory(self.completed_history().cloned().collect()), window, cx);
    }

    pub(super) fn choose_transfer(
        &mut self,
        operation: WatchLaterTransfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self.action_account(cx) else {
            return;
        };
        if self.selection.as_ref().is_none_or(BTreeSet::is_empty) {
            return;
        }
        self.actions.transfer = None;
        self.run_action(
            window,
            cx,
            move |api| api.favorites().favorite_folders(account.uid, &account.cookie),
            move |view, result, window, cx| match result {
                Ok(folders) if folders.is_empty() => window.push_notification("当前账号没有收藏夹", cx),
                Ok(folders) => {
                    view.actions.transfer = Some(TransferFolders { operation, folders });
                    window.push_notification("已加载收藏夹，请再次点击选择目标", cx);
                }
                Err(error) => window.push_notification(format!("无法加载收藏夹。{error}"), cx),
            },
        );
    }

    pub(super) fn transfer_to(
        &mut self,
        folder: Folder,
        operation: WatchLaterTransfer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change(Change::TransferLater(self.selected_aids(), folder, operation), window, cx);
    }

    pub(super) fn change(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        if !self.can_act(cx) {
            return;
        }
        let account = self.account.clone();
        if account.is_none()
            && (!self.local_history()
                || !matches!(change, Change::ClearHistory | Change::RemoveHistory(_)))
        {
            return;
        }
        match &change {
            Change::RemoveLater(aids) | Change::TransferLater(aids, _, _) if aids.is_empty() => {
                return;
            }
            Change::RemoveHistory(keys) if keys.is_empty() => return,
            _ => {}
        }
        let Some((title, detail, action)) = change.confirm() else {
            if let Some(account) = account {
                self.submit_change(change, account, window, cx);
            }
            return;
        };
        let revision = self.account_revision;
        let title = if account.is_none() && matches!(change, Change::ClearHistory) {
            "清空本机全部游客观看记录和续播进度？".into()
        } else {
            title
        };
        let answer = confirm(window, cx, title, detail, action);
        self.actions.work = Some(cx.spawn_in(window, async move |view, cx| {
            let confirmed = answer.recv().await == Ok(true);
            let _ = view.update_in(cx, |view, window, cx| {
                if revision != AccountChanges::revision(cx, view.list.purpose()) {
                    view.refresh_account(cx);
                    return;
                }
                view.actions.work = None;
                if confirmed {
                    if let Some(account) = account {
                        view.submit_change(change, account, window, cx);
                    } else {
                        let operation = change.clone();
                        view.run_action(
                            window,
                            cx,
                            move |api| {
                                let keys = match &operation {
                                    Change::RemoveHistory(keys) => Some(keys.as_slice()),
                                    Change::ClearHistory => None,
                                    _ => return Err(RequestError::Unavailable("不支持此操作".into())),
                                };
                                api.history()
                                    .map_err(RequestError::Unavailable)?
                                    .delete_guest_history(keys)
                                    .map_err(|_| RequestError::Unavailable("无法删除本机记录".into()))
                            },
                            move |view, result, window, cx| {
                                view.complete_change(change, result, window, cx)
                            },
                        );
                    }
                } else {
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    fn submit_change(
        &mut self,
        change: Change,
        account: LibraryAccount,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let operation = change.clone();
        let complete = move |view: &mut Self, result, window: &mut Window, cx: &mut Context<Self>| {
            view.complete_change(change, result, window, cx);
        };
        if matches!(self.list, LibraryList::History) {
            let refresh_shadow = matches!(operation, Change::PauseHistory(_));
            let response = watch_sync::mutate_history(
                account.uid,
                refresh_shadow,
                move |api| {
                    operation.submit(&api, &account)?;
                    api.invalidate_history(account.uid);
                    Ok(())
                },
                cx,
            );
            self.track_action(
                window,
                cx,
                async move {
                    response?
                        .recv()
                        .await
                        .map_err(|_| RequestError::Unavailable("观看记录操作未完成。".into()))?
                },
                complete,
            );
        } else {
            self.run_action(
                window,
                cx,
                move |api| {
                    operation.submit(&api, &account)?;
                    api.invalidate_watch_later(account.uid);
                    Ok(())
                },
                complete,
            );
        }
    }

    fn complete_change(
        &mut self,
        change: Change,
        result: Result<(), RequestError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(()) => {
                window.push_notification(change.receipt(), cx);
                match change {
                    Change::TransferLater(_, _, WatchLaterTransfer::Copy) => {
                        if let Some(selection) = &mut self.selection {
                            selection.clear();
                        }
                        self.actions.transfer = None;
                    }
                    Change::RemoveLater(aids)
                    | Change::TransferLater(aids, _, WatchLaterTransfer::Move) => {
                        WatchLater::removed(&aids, cx);
                        self.first_page(&aids, cx);
                    }
                    Change::ClearLater(WatchLaterCleanup::All) => {
                        WatchLater::clear(cx);
                        self.first_page(&[], cx);
                    }
                    Change::PauseHistory(_) => {}
                    _ => self.first_page(&[], cx),
                }
            }
            Err(error) => window.push_notification(format!("操作失败。{error}"), cx),
        }
    }

    pub(super) fn play_list(&mut self, action: ListAction, window: &mut Window, cx: &mut Context<Self>) {
        let Some(account) = self.action_account(cx) else {
            return;
        };
        let query = self.watch_later;
        let keyword = self.keyword.clone();
        self.run_action(
            window,
            cx,
            move |api| {
                let mut episodes = Vec::new();
                let mut cursor = None;
                loop {
                    let page = api.library().content_list(
                        List::WatchLater(query),
                        &keyword,
                        cursor.as_ref(),
                        &account.cookie,
                    )?;
                    episodes.extend(page.items.into_iter().filter_map(ListItem::into_queued_episode));
                    let Some(next) = page.next else {
                        break;
                    };
                    cursor = Some(next);
                }
                Ok(episodes)
            },
            move |_, result, window, cx| match result {
                Ok(episodes) => match ui_core::playback::ListPlayback::new(episodes, action, cx) {
                    Some(playback) => cx.emit(LibraryEvent::Playlist(playback)),
                    None => window.push_notification("当前列表没有可连续播放的普通视频。", cx),
                },
                Err(error) => window.push_notification(error.to_string(), cx),
            },
        );
    }

    pub(super) fn open_item(&mut self, action: LibraryEvent, cx: &mut Context<Self>) {
        if self.selection.is_none() && self.can_act(cx) && self.entries().is_some() {
            cx.emit(action);
        }
    }
}
