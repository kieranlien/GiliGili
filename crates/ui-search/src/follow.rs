use ui_core::network::{Priority, ReadExecutor};
use app_core::{
    accounts::Purpose,
    search::{SearchItem, SearchKind},
};
use gpui_kit::{
    App, Context, Div,
    assets::IconName,
    component::{
        Disableable, Sizable,
        button::{Button, ButtonCustomVariant, ButtonVariants},
    },
    div,
    prelude::*,
    px, rgb,
};

use ui_core::accounts::VideoIdentity;

use ui_core::accounts::AccountChanges;
use ui_core::card_follow::{CardFollows, FollowTarget, FollowState};
use ui_kit::ui::page::soft_accent_colors;

use super::{LiveFollowing, SearchAccount, SearchView};

impl LiveFollowing {
    pub(super) fn contains(&self, item: &SearchItem, cx: &App) -> bool {
        if self.revision != AccountChanges::revision(cx, Purpose::Main) {
            return false;
        }
        if let Some(uid) = item.uid
            && let Some(FollowState::Confirmed(followed)) =
                CardFollows::state(FollowTarget::User(uid), cx)
        {
            return *followed;
        }
        matches!(&item.kind, SearchKind::Live(live) if self.rooms.contains(&live.room))
    }
}

impl SearchView {
    pub(super) fn load_live_following(&mut self, cx: &mut Context<Self>) {
        let Some(results) = &mut self.results else { return };
        let revision = AccountChanges::revision(cx, Purpose::Main);
        if results.key.account == SearchAccount::Incognito
            || results
                .ready
                .following
                .as_ref()
                .is_some_and(|state| state.revision == revision)
            || !results.has_live_preview()
        {
            return;
        }
        let api = ui_core::services::application(cx);
        let task = cx.spawn(async move |view, cx| {
            let identity = cx
                .background_executor()
                .spawn(async move { VideoIdentity::selected(&api).map(|identity| (api, identity)) })
                .await;
            let Ok((api, Some(identity))) = identity else {
                return;
            };
            let mut rooms = std::collections::HashSet::new();
            let mut page = std::num::NonZeroU32::MIN;
            loop {
                let api = api.clone();
                let cookie = identity.account().cookie.clone();
                let result = cx
                    .background_executor()
                    .spawn_read(Priority::Background, async move {
                        api.live_directory().live_following(page, &cookie)
                    })
                    .await;
                let Ok(batch) = result else {
                    eprintln!("Search live following: failed to load page {page}");
                    break;
                };
                let previous = rooms.len();
                rooms.extend(batch.rooms.into_iter().map(|room| room.room));
                if !batch.has_next || rooms.len() == previous {
                    break;
                }
                let Some(next) = page.checked_add(1) else { break };
                page = next;
            }
            let _ = view.update(cx, |view, cx| {
                if revision == AccountChanges::revision(cx, Purpose::Main)
                    && let Some(state) = view.results.as_mut().and_then(|r| r.ready.following.as_mut())
                {
                    state.rooms = rooms;
                    cx.notify();
                }
            });
        });
        results.ready.following =
            Some(LiveFollowing { revision, rooms: Default::default(), _task: task });
        cx.notify();
    }

    pub(super) fn follow_control(
        &self,
        target: FollowTarget,
        label: &'static str,
        cx: &Context<Self>,
    ) -> Div {
        let state = CardFollows::state(target, cx);
        let saving = matches!(state, Some(FollowState::Saving));
        let followed = state.is_some_and(FollowState::followed);
        let colors = if !saving && !followed {
            const FOLLOW_PRESSED_OPACITY: f32 = 0.28;
            soft_accent_colors(self.palette, cx)
                .active(rgb(self.palette.accent).opacity(FOLLOW_PRESSED_OPACITY).into())
        } else {
            ButtonCustomVariant::new(cx)
                .color(self.palette.subtle_fill().into())
                .foreground(rgb(self.palette.muted).into())
                .hover(self.palette.pressed_fill().into())
                .active(self.palette.pressed_fill().into())
        };

        let button = Button::new("follow-search-result")
            .small()
            .custom(colors)
            .h(px(26.))
            .px_2p5()
            .rounded(px(6.))
            .disabled(saving)
            .when(!saving && !followed, |button| button.icon(IconName::Plus).label(label))
            .when(saving, |button| button.label("处理中"))
            .when(!saving && followed, |button| {
                button
                    .icon(IconName::Check)
                    .label(format!("已{label}"))
                    .tooltip(format!("取消{label}"))
                    .accessibility_label(format!("已{label}，点击取消{label}"))
            })
            .on_click(move |_, _, cx| CardFollows::toggle(target, None, followed, cx).detach());
        div()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_1()
            .items_start()
            .child(button)
            .when_some(
                match state {
                    Some(FollowState::Failed { error, .. }) => Some(error.to_string()),
                    _ => None,
                },
                |control, error| {
                    control.child(
                        div()
                            .text_xs()
                            .max_w_40()
                            .text_color(rgb(self.palette.danger.ink))
                            .child(error),
                    )
                },
            )
    }
}
