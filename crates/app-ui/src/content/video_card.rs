use app_core::{
    RequestError,
    accounts::{LoginTarget, Purpose},
};
use gpui_kit::{App, Context, WeakEntity, Window, component::WindowExt};
use ui_core::{
    accounts::{AccountChanges, VideoIdentity},
    feed::WatchLater,
};
use ui_kit::{
    gallery::{VideoCardAction, VideoCardWrite, VideoCreator, WriteResult},
    ui::feedback::Feedback,
};

use crate::{MainView, VideoOpen, account_view::offer_login, navigation::Route};

impl MainView {
    pub(crate) fn run_video_card_action(
        &mut self,
        action: &VideoCardAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            VideoCardAction::Play(link, anchor) => {
                self.open_detail(
                    link.clone(),
                    VideoOpen {
                        anchor: *anchor,
                        play_now: true,
                        ..Default::default()
                    },
                    window,
                    cx,
                );
            }
            VideoCardAction::Login => crate::account_view::open_guest_login(Purpose::Main, window, cx),
            VideoCardAction::Write(action, revision, feedback) => {
                if video_card_account_current(*revision, window, cx) {
                    self.run_video_card_write(action.clone(), feedback.clone(), window, cx);
                }
            }
            VideoCardAction::Block(id, creator) => {
                if let Some(creator) = creator {
                    self.block_video_creator(creator, window, cx);
                    return;
                }
                let id = id.clone();
                let identity = ui_core::feed::BrowseIdentity::playback(cx);
                let api = crate::application(cx);
                cx.spawn_in(window, async move |view, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            let detail = identity.detail(&api, &id)?;
                            VideoCreator::known(detail.owner_id, &detail.owner).ok_or_else(|| {
                                RequestError::Unavailable("无法识别该视频的 UP 主。".into())
                            })
                        })
                        .await;
                    let _ = view.update_in(cx, |view, window, cx| match result {
                        Ok(creator) => view.block_video_creator(&creator, window, cx),
                        Err(error) => window.push_notification(error.to_string(), cx),
                    });
                })
                .detach();
            }
        }
    }

    fn run_video_card_write(
        &mut self,
        action: VideoCardWrite,
        feedback: Option<WeakEntity<Feedback>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let identity = match VideoIdentity::required(&crate::application(cx)) {
            Ok(identity) => identity,
            Err(error) if error.needs_sign_in() => {
                offer_login(
                    LoginTarget::for_account(Purpose::Main, None),
                    window,
                    cx,
                    move |view, window, cx| {
                        view.run_video_card_write(action, feedback, window, cx);
                    },
                );
                return;
            }
            Err(error) => {
                window.push_notification(error.to_string(), cx);
                return;
            }
        };
        let api = crate::application(cx);
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let target = LoginTarget::for_account(Purpose::Main, Some(identity.mid()));
        if let VideoCardWrite::WatchLater { id, .. } = &action
            && !WatchLater::begin(id, cx)
        {
            return;
        }
        let retry = action.clone();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { action.submit(&api, &identity) })
                .await;
            if let VideoCardWrite::WatchLater { id, add, .. } = &retry {
                gpui_kit::AsyncApp::update(cx, |cx| {
                    WatchLater::finish(id, revision, *add, result.is_ok(), cx)
                });
            }
            let _ = view.update_in(cx, |_, window, cx| {
                if !video_card_account_current(revision, window, cx) {
                    return;
                }
                match result {
                    Ok(WriteResult::WatchLater(add)) => window.push_notification(
                        if add {
                            "已加入稍后再看"
                        } else {
                            "已移出稍后再看"
                        },
                        cx,
                    ),
                    Ok(WriteResult::Favorited) => {
                        if let Some(feedback) = feedback {
                            let _ = feedback.update(cx, |state, cx| state.show(cx));
                        }
                    }
                    Err(error) if error.needs_sign_in() => {
                        offer_login(target, window, cx, move |view, window, cx| {
                            view.run_video_card_write(retry, feedback, window, cx);
                        });
                    }
                    Err(error) => window.push_notification(error.to_string(), cx),
                }
            });
        })
        .detach();
    }

    fn block_video_creator(
        &mut self,
        creator: &VideoCreator,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let result = cx.global::<crate::LocalHistory>().store().and_then(|store| {
            store
                .block_author(creator.id, &creator.name)
                .map_err(|error| error.to_string())
        });
        match result {
            Ok(()) => {
                self.refresh_local_blocks(cx);
                if let Some(search) = self.current_search() {
                    search.update(cx, |search, cx| search.refresh_local_blocks(cx));
                }
                match self.history.current() {
                    Route::Dynamics { view, .. } => view.update(cx, |dynamics, cx| {
                        dynamics.refresh_local_blocks(cx);
                        cx.notify();
                    }),
                    Route::Detail { view, .. } => view.update(cx, |detail, cx| {
                        detail.hide_blocked_related_creator(creator.id, cx);
                    }),
                    _ => {}
                }
                window.push_notification("已在本地屏蔽该 UP 主", cx);
            }
            Err(error) => window.push_notification(error, cx),
        }
    }
}

fn video_card_account_current(revision: u64, window: &mut Window, cx: &mut App) -> bool {
    if AccountChanges::revision(cx, Purpose::Main) == revision {
        return true;
    }
    window.push_notification("账号已切换，请重新操作", cx);
    false
}
