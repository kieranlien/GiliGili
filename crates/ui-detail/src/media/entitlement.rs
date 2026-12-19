use std::{num::NonZeroU64, time::Duration};

use app_core::{
    accounts::{Identity, Purpose},
    pgc::{SeasonKind, SeasonLink},
    space::account::Membership,
    streams::{PlaybackAccess, PlaybackRestriction},
};
use gpui_kit::{
    App, Context, Div, Entity, Subscription, Window,
    component::button::{Button, ButtonVariants},
    div,
    prelude::*,
    rgb,
};
use media_core::playback::{Phase, Start};

use ui_core::accounts::AccountChanges;
use ui_account::{AccountView, membership_status};
use ui_kit::ui::{self, theme::player as player_color};

use super::{DetailView, Load, Playback};
use crate::PlaybackLoad;

pub(super) struct PlaybackAccounts {
    view: Entity<AccountView>,
    _subscription: Subscription,
}

impl DetailView {
    pub fn set_accounts(&mut self, view: Entity<AccountView>, cx: &mut Context<Self>) {
        let subscription = cx.observe(&view, |_, _, cx| cx.notify());
        self.media.accounts = Some(PlaybackAccounts { view, _subscription: subscription });
    }

    fn playback_accounts<'a>(&self, cx: &'a App) -> Option<&'a AccountView> {
        self.media.accounts.as_ref().map(|accounts| accounts.view.read(cx))
    }

    pub(crate) fn refresh_playback_memberships(&self, cx: &mut Context<Self>) {
        if let Some(accounts) = &self.media.accounts {
            accounts.view.update(cx, AccountView::refresh_memberships);
        }
    }

    fn catalog_identity(&self) -> Option<Identity> {
        self.media
            .streams
            .as_ref()
            .map(|streams| streams.catalog.account_uid.map_or(Identity::Guest, Identity::Saved))
    }

    pub(super) fn catalog_membership(&self, cx: &App) -> Membership {
        membership_status(self.catalog_identity().and_then(|identity| {
            self.playback_accounts(cx)
                .and_then(|accounts| accounts.summary(identity))
        }))
    }

    pub(super) fn vip_playback_choices(&self, cx: &App) -> Vec<(NonZeroU64, String)> {
        if !self.playback_kind().is_online() || self.interaction.active_cid().is_some() {
            return Vec::new();
        }
        let Some(accounts) = self.playback_accounts(cx) else {
            return Vec::new();
        };
        let Ok(saved) = accounts.snapshot() else {
            return Vec::new();
        };
        let current = if matches!(self.playback, Playback::Active { .. }) {
            self.catalog_identity()
                .unwrap_or_else(|| saved.selected(Purpose::Playback))
        } else {
            saved.selected(Purpose::Playback)
        };
        if matches!(membership_status(accounts.summary(current)), Membership::Active { .. }) {
            return Vec::new();
        }
        saved
            .accounts
            .iter()
            .filter_map(|account| {
                let identity = Identity::Saved(account.mid);
                (identity != current
                    && matches!(
                        membership_status(accounts.summary(identity)),
                        Membership::Active { .. }
                    ))
                .then(|| (account.mid, account.name.clone()))
            })
            .collect()
    }

    pub(super) fn switch_playback_account(
        &mut self,
        uid: NonZeroU64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self
            .vip_playback_choices(cx)
            .iter()
            .any(|(candidate, _)| *candidate == uid)
        {
            return;
        }
        let Load::Ready(video) = &self.detail else {
            return;
        };
        let Ok(selection) = video.start else { return };
        let bvid = video.detail.bvid.clone();
        let mut start = self
            .selection_start()
            .unwrap_or_else(|| Start { position: selection.position.time(), paused: false });
        if self.media.is_preview()
            && matches!(&self.playback, Playback::Active { status, .. } if status.phase == Phase::Ended)
        {
            start.paused = false;
        }
        if let Some(duration) = video
            .detail
            .part(Some(selection.part))
            .ok()
            .and_then(|part| part.duration)
        {
            start.position = start.position.filter(|&position| position < duration);
        }
        start.position = Some(start.position.unwrap_or(Duration::ZERO));

        if let Err(error) = self.api.accounts().and_then(|store| {
            AccountChanges::switch(store.as_ref(), Some(Purpose::Playback), Identity::Saved(uid), cx)
        }) {
            self.player_hint(format!("无法切换取流账号。{error}"), window, cx);
            return;
        }
        self.close_control_panel();
        self.load_media(bvid, selection.cid, PlaybackLoad::AccountSwitch(start), window, cx);
    }

    pub(crate) fn episode_restriction(&self, restriction: PlaybackRestriction) -> PlaybackRestriction {
        restriction.specific_or(self.mode.season().and_then(|season| season.episode().restriction))
    }

    pub(crate) fn official_episode_button(&self) -> Option<Button> {
        let season = self.mode.season()?;
        let id = season.episode().id;
        let address = match season.work.kind {
            SeasonKind::Course => SeasonLink::Lesson(id),
            _ => SeasonLink::Episode(id),
        }
        .address();
        Some(
            ui::button("check-playback-on-bilibili", "在 B 站查看", false)
                .on_click(move |_, _, cx| ui_core::browser::open(&address, cx)),
        )
    }

    pub(crate) fn preview_account_action(
        &self,
        restriction: PlaybackRestriction,
        cx: &Context<Self>,
    ) -> Option<Button> {
        if !matches!(
            restriction,
            PlaybackRestriction::Membership | PlaybackRestriction::EarlyAccess
        ) {
            return None;
        }
        let (uid, name) = self.vip_playback_choices(cx).into_iter().next()?;
        Some(
            ui::button("switch-trial-account", &format!("仅切换取流 · {name}"), false).on_click(
                cx.listener(move |view, _, window, cx| view.switch_playback_account(uid, window, cx)),
            ),
        )
    }

    pub(crate) fn preview_banner(&self, cx: &Context<Self>) -> Option<Div> {
        if !matches!(self.playback, Playback::Active { .. }) {
            return None;
        }
        let PlaybackAccess::Preview { restriction, .. } = self.media.access() else {
            return None;
        };
        let notice = match restriction {
            PlaybackRestriction::Unspecified => "当前仅提供试看".to_owned(),
            reason => format!("试看 · {}", reason.explanation().trim_end_matches('。')),
        };
        Some(
            div().absolute().top_3().left_3().right_3().flex().child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .rounded_md()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .bg(gpui_kit::rgba(player_color::OVERLAY))
                    .text_color(rgb(player_color::INK))
                    .child(notice)
                    .children(self.preview_account_action(restriction, cx).map(ButtonVariants::ghost))
                    .children(self.official_episode_button().map(ButtonVariants::ghost)),
            ),
        )
    }
}
