use std::{
    collections::{HashSet, VecDeque},
    num::NonZeroU64,
    rc::Rc,
};

use app_core::{
    Application, RequestError,
    accounts::Purpose,
    feed::{AppFeedback, CardTarget, FeedbackReason, Source},
    links::VideoId,
};
use gpui_kit::{
    Context, Task, Window,
    component::{
        Disableable, Sizable, WindowExt,
        button::{Button, ButtonVariants},
        notification::{Notification, NotificationDelivery},
    },
};

use ui_core::accounts::VideoIdentity;

use crate::{
    LocalHistory, MainView,
    ui::{ConfirmAction, confirm},
};

use super::{AccountRevision, Feed, Reader};

#[derive(Clone)]
pub(super) enum Feedback {
    App(AppFeedback, FeedbackReason),
    Dislike(NonZeroU64),
}

impl Feedback {
    fn purpose(&self) -> Purpose {
        match self {
            Self::App(..) => Purpose::Recommendations,
            Self::Dislike(_) => Purpose::Main,
        }
    }

    fn submit(&self, api: &Application, reader: &Reader, undo: bool) -> Result<(), RequestError> {
        let key = reader.access_key()?;
        match self {
            Self::App(menu, reason) => api.feed_actions().app_feedback(key, menu, reason, undo),
            Self::Dislike(aid) => api.feed_actions().web_dislike(key, *aid, undo),
        }
    }
}

struct Receipt {
    source: Source,
    target: CardTarget,
    uid: NonZeroU64,
    feedback: Feedback,
}

#[derive(Default)]
pub(super) struct CardActions {
    pub(super) later: WatchLater,
    work: Option<Task<()>>,
    undo: Vec<Rc<Receipt>>,
}

#[derive(Default)]
pub(super) struct WatchLater {
    added: VecDeque<VideoId>,
    pending: HashSet<VideoId>,
}

impl WatchLater {
    pub(super) fn added(&self, id: &VideoId) -> bool {
        self.added.contains(id)
    }

    pub(super) fn pending(&self, id: &VideoId) -> bool {
        self.pending.contains(id)
    }

    fn begin(&mut self, id: &VideoId, add: bool) -> bool {
        self.added(id) != add && self.pending.insert(id.clone())
    }

    fn finish(&mut self, id: VideoId, add: bool, success: bool) {
        self.pending.remove(&id);
        if !success {
            return;
        }
        if add {
            if self.added.len() == super::MAX_FEED_CARDS {
                self.added.pop_front();
            }
            self.added.push_back(id);
        } else {
            self.added.retain(|saved| *saved != id);
        }
    }
}

impl CardActions {
    pub(super) fn pending(&self) -> bool {
        self.work.is_some()
    }

    pub(super) fn hidden(&self, feed: Feed, target: &CardTarget, uid: Option<NonZeroU64>) -> bool {
        self.undo.iter().any(|receipt| {
            feed == Feed::Recommended(receipt.source)
                && uid == Some(receipt.uid)
                && *target == receipt.target
        })
    }
}

impl MainView {
    pub(super) fn card_accounts_current(
        &mut self,
        revision: AccountRevision,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if revision == AccountRevision::read(cx) {
            return true;
        }
        window.push_notification("账号已切换，请重新打开卡片菜单。", cx);
        false
    }

    pub(super) fn set_feed_watch_later(
        &mut self,
        id: VideoId,
        aid: Option<NonZeroU64>,
        add: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let api = crate::application(cx);
        let identity = match VideoIdentity::required(&api) {
            Ok(identity) => identity,
            Err(error) => {
                window.push_notification(error.to_string(), cx);
                return;
            }
        };
        if !self.home_feeds.actions.later.begin(&id, add) {
            return;
        }
        let revision = AccountRevision::read(cx).main;
        cx.spawn_in(window, async move |view, cx| {
            let video = id.clone();
            let result = cx
                .background_executor()
                .spawn(async move { api.set_watch_later(&video, aid, &identity.account(), add) })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                if revision != AccountRevision::read(cx).main {
                    return;
                }
                view.home_feeds.actions.later.finish(id, add, result.is_ok());
                match result {
                    Ok(()) => window.push_notification(
                        Notification::success(if add { "已加入" } else { "已移除" }).id::<WatchLater>(),
                        cx,
                    ),
                    Err(error) => window.push_notification(error.to_string(), cx),
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn hide_creator(
        &mut self,
        uid: NonZeroU64,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = cx
            .global::<LocalHistory>()
            .store()
            .and_then(|store| store.block_author(uid, name).map_err(|error| error.to_string()));
        match result {
            Ok(()) => {
                self.refresh_local_blocks(cx);
                window.push_notification(format!("已在本地屏蔽 {name}"), cx);
            }
            Err(error) => window.push_notification(error, cx),
        }
        cx.notify();
    }

    pub(super) fn confirm_creator_block(
        &mut self,
        uid: NonZeroU64,
        name: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let revision = AccountRevision::read(cx);
        let response = confirm(
            window,
            cx,
            format!("在哔哩哔哩拉黑 {name}？"),
            Some("此操作会更新当前主账号的平台黑名单。".into()),
            ConfirmAction::Primary("拉黑"),
        );
        let name = name.to_owned();
        cx.spawn_in(window, async move |view, cx| {
            if response.recv().await == Ok(true) {
                let _ = view.update_in(cx, |view, window, cx| {
                    if view.card_accounts_current(revision, window, cx) {
                        view.platform_block_creator(uid, name, window, cx);
                    }
                });
            }
        })
        .detach();
    }

    fn platform_block_creator(
        &mut self,
        uid: NonZeroU64,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let revision = AccountRevision::read(cx).main;
        self.request_card(
            window,
            cx,
            Purpose::Main,
            move |api, reader| {
                let (cookie, csrf) = reader.write_credentials()?;
                api.feed_actions().block_creator(&cookie, csrf, uid)?;
                Ok(reader.uid())
            },
            move |view, owner, window, cx| {
                view.home_feeds.platform_request = None;
                if view.home_feeds.platform_owner == owner {
                    let mut blocks = view.home_feeds.platform_blocks.clone();
                    std::sync::Arc::make_mut(&mut blocks.0).insert(uid);
                    view.publish_blocks(blocks, cx);
                } else {
                    view.refresh_platform_blocks(cx);
                }
                if revision == AccountRevision::read(cx).main {
                    window.push_notification(format!("已在哔哩哔哩拉黑 {name}"), cx);
                }
            },
        );
    }

    pub(super) fn submit_feedback(
        &mut self,
        source: Source,
        target: CardTarget,
        feedback: Feedback,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.request_card(
            window,
            cx,
            feedback.purpose(),
            move |api, reader| {
                let uid = reader
                    .uid()
                    .ok_or_else(|| RequestError::Unavailable("请先登录并选择对应账号用途。".into()))?;
                feedback.submit(&api, &reader, false)?;
                Ok(Receipt { source, target, uid, feedback })
            },
            |view, receipt, window, cx| {
                let message = match receipt.feedback {
                    Feedback::App(..) => "已提交不感兴趣",
                    Feedback::Dislike(_) => "已点踩",
                };
                let receipt = Rc::new(receipt);
                view.home_feeds.actions.undo.push(receipt.clone());
                if view.home_feeds.feedback_uid(Feed::Recommended(receipt.source)) != Some(receipt.uid) {
                    return;
                }
                let view = cx.weak_entity();
                window.push_notification(
                    Notification::success(message)
                        .id::<Receipt>()
                        .delivery(NotificationDelivery::InApp)
                        .action(move |_, _, cx| {
                            let view = view.clone();
                            let receipt = receipt.clone();
                            Button::new("undo-feed-feedback-toast")
                                .small()
                                .ghost()
                                .label("撤销反馈")
                                .disabled(
                                    view.upgrade()
                                        .is_none_or(|view| view.read(cx).home_feeds.actions.pending()),
                                )
                                .on_click(cx.listener(move |note, _, window, cx| {
                                    let started = view
                                        .update(cx, |view, cx| view.undo_receipt(&receipt, window, cx));
                                    if matches!(started, Ok(true)) {
                                        note.dismiss(window, cx);
                                    }
                                }))
                        })
                        .autohide(true),
                    cx,
                );
            },
        );
    }

    fn undo_receipt(
        &mut self,
        receipt: &Rc<Receipt>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.home_feeds.actions.pending() {
            return false;
        }
        if !self
            .home_feeds
            .actions
            .undo
            .iter()
            .any(|saved| Rc::ptr_eq(saved, receipt))
        {
            return false;
        }
        let receipt = receipt.clone();
        let uid = receipt.uid;
        let feedback = receipt.feedback.clone();
        self.request_card(
            window,
            cx,
            feedback.purpose(),
            move |api, reader| {
                if reader.uid() != Some(uid) {
                    return Err(RequestError::Unavailable("请切回提交反馈时使用的账号。".into()));
                }
                feedback.submit(&api, &reader, true)
            },
            move |view, _, window, cx| {
                window.push_notification("已撤销反馈", cx);
                view.home_feeds
                    .actions
                    .undo
                    .retain(|saved| !Rc::ptr_eq(saved, &receipt));
            },
        );
        self.home_feeds.actions.pending()
    }

    fn request_card<R: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        purpose: Purpose,
        run: impl FnOnce(Application, Reader) -> Result<R, RequestError> + Send + 'static,
        finish: impl FnOnce(&mut Self, R, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if self.home_feeds.actions.pending() {
            return;
        }
        let reader = match Reader::selected(&crate::application(cx), purpose) {
            Ok(reader) => reader,
            Err(error) => {
                window.push_notification(error.to_string(), cx);
                return;
            }
        };
        let api = crate::application(cx);
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = cx.background_executor().spawn(async move { run(api, reader) }).await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.home_feeds.actions.work = None;
                match result {
                    Ok(result) => finish(view, result, window, cx),
                    Err(error) => window.push_notification(error.to_string(), cx),
                }
                cx.notify();
            });
        });
        self.home_feeds.actions.work = Some(task);
        cx.notify();
    }
}

#[test]
fn watch_later_changes_only_after_success_and_ignores_duplicate_clicks() {
    let mut actions = CardActions::default();
    let id = VideoId::Av(NonZeroU64::MIN);
    assert!(actions.later.begin(&id, true));
    assert!(!actions.pending());
    assert!(actions.later.pending(&id));
    assert!(!actions.later.begin(&id, true));
    actions.later.finish(id.clone(), true, false);
    assert!(!actions.later.added(&id));

    assert!(actions.later.begin(&id, true));
    actions.later.finish(id.clone(), true, true);
    assert!(actions.later.added(&id));
    assert!(!actions.later.pending(&id));
    assert!(!actions.later.begin(&id, true));

    assert!(actions.later.begin(&id, false));
    assert!(!actions.later.begin(&id, false));
    actions.later.finish(id.clone(), false, false);
    assert!(actions.later.added(&id));

    assert!(actions.later.begin(&id, false));
    actions.later.finish(id.clone(), false, true);
    assert!(!actions.later.added(&id));
}
