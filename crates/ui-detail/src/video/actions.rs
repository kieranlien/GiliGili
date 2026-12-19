mod reactions;

use ui_core::network::{Priority, ReadExecutor};
use gpui_kit::component::Disableable;
use std::num::NonZeroU64;

use app_core::{
    Application, RequestError,
    accounts::Purpose,
    favorites::SubscriptionId,
    list::WatchLaterChange,
    space::relations::{RelationEdit, RelationshipChange},
    video::{CoinAmount, Relation, VideoAccount, VideoStats, VideoTarget, Vote, VoteAction},
};
use gpui_kit::{
    Context, Task, Window,
    component::{
        ActiveTheme, WindowExt,
        button::Button,
        notification::{Notification, NotificationDelivery},
    },
    prelude::*,
};
use ui_core::accounts::VideoIdentity;

use ui_core::snapshot::Load;
use ui_core::accounts::AccountChanges;

use super::{ActionSite, DetailView, Panel, PanelOrigin};
pub(super) use reactions::Reaction;
use reactions::{ReactionEffect, ReactionState, TripleFeedback};

#[derive(Default)]
enum Viewer {
    #[default]
    Guest,
    Signed {
        mid: NonZeroU64,
        state: Load<Relation>,
    },
    Failed(RequestError),
}

#[derive(Default)]
pub(super) struct ActionState {
    viewer: Viewer,
    account_revision: u64,
    owner_follow: OwnerFollow,
    relation_request: Option<Task<()>>,
    change_request: Option<PendingChange>,
    reactions: ReactionState,
}

#[derive(Default)]
struct OwnerFollow {
    following: bool,
    request: OwnerFollowRequest,
}

impl OwnerFollow {
    fn account_changed(&mut self) {
        self.following = false;
        if matches!(self.request, OwnerFollowRequest::Reading { .. }) {
            self.request = OwnerFollowRequest::Idle;
        }
    }
}

#[derive(Default)]
enum OwnerFollowRequest {
    #[default]
    Idle,
    Reading {
        _task: Task<()>,
    },
    Writing {
        _task: Task<()>,
    },
}

struct PendingChange {
    reaction: Option<PendingReaction>,
    _task: Task<()>,
}

#[derive(Clone, Copy)]
enum PendingReaction {
    Like(Vote),
    Triple,
}

impl ActionState {
    pub(super) fn signed_in(&self) -> bool {
        matches!(self.viewer, Viewer::Signed { .. })
    }

    fn owner_follow_pending(&self) -> bool {
        matches!(self.owner_follow.request, OwnerFollowRequest::Writing { .. })
    }
}

pub(super) enum Change {
    ToggleLike,
    ToggleDislike,
    Coin {
        amount: CoinAmount,
        also_like: bool,
    },
    Triple,
    QuickFavorite(NonZeroU64),
    SeasonSubscription(NonZeroU64),
    Folders {
        mid: NonZeroU64,
        add: Vec<NonZeroU64>,
        remove: Vec<NonZeroU64>,
        favorited: bool,
        summary: String,
    },
    AddToWatchLater,
    ToggleWatchLater,
}

impl Change {
    fn feedback_target(&self) -> Option<Reaction> {
        match self {
            Self::ToggleLike | Self::Triple => Some(Reaction::Like),
            Self::Coin { .. } => Some(Reaction::Coin),
            Self::QuickFavorite(_) | Self::Folders { .. } => Some(Reaction::Favorite),
            _ => None,
        }
    }

    fn pending_reaction(&self, previous: Option<Relation>) -> Option<PendingReaction> {
        match self {
            Self::ToggleLike => {
                let vote = VoteAction::toggle_like(previous?.vote).vote();
                Some(PendingReaction::Like(vote))
            }
            Self::Triple => Some(PendingReaction::Triple),
            _ => None,
        }
    }

    fn needs_relation(&self) -> bool {
        matches!(
            self,
            Self::ToggleLike
                | Self::ToggleDislike
                | Self::Coin { .. }
                | Self::Triple
                | Self::SeasonSubscription(_)
        )
    }

    fn matches_account(&self, mid: NonZeroU64) -> bool {
        match self {
            Self::Folders { mid: expected, .. } => *expected == mid,
            _ => true,
        }
    }

    fn apply(
        self,
        api: &Application,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
        previous: Option<Relation>,
        episode: Option<NonZeroU64>,
    ) -> Result<Receipt, RequestError> {
        let mut relation = previous.unwrap_or_default();
        let mut close_panel = false;
        let feedback = match self {
            Self::ToggleLike | Self::ToggleDislike => {
                let action = match self {
                    Self::ToggleLike => VoteAction::toggle_like(relation.vote),
                    _ if relation.vote == Vote::Dislike => VoteAction::Undislike,
                    _ => VoteAction::Dislike,
                };
                api.video_actions().set_video_vote(target, account, action)?;
                relation.vote = action.vote();
                None
            }
            Self::Coin { amount, also_like } => {
                let liked = api.video_actions().coin_video(target, account, amount, also_like)?;
                relation.coins += amount.count();
                if also_like {
                    if let Some(true) = liked {
                        relation.vote = Vote::Like;
                    } else if let Ok(current) = episode_relation(api, target, account, episode) {
                        relation.vote = current.vote;
                    }
                }
                close_panel = true;
                Some(Feedback::Coin(amount))
            }
            Self::Triple => {
                let result = match episode {
                    Some(episode) => api.seasons().triple_season_episode(episode, account)?,
                    None => api.video_actions().triple_video(target, account)?,
                };
                let before = relation;
                if result.liked {
                    relation.vote = Vote::Like;
                }
                let coin_total = if !result.coined {
                    Some(relation.coins)
                } else if let Some(added) = result.coins_added {
                    Some(relation.coins.saturating_add(added))
                } else {
                    episode_relation(api, target, account, episode)
                        .ok()
                        .map(|current| current.coins)
                };
                if let Some(total) = coin_total {
                    relation.coins = total;
                }
                relation.favorited |= result.favorited;
                let feedback = TripleFeedback::new(before, relation, coin_total.is_none());
                if !feedback.changed() {
                    return Err(RequestError::Unavailable(
                        "未完成三连，请检查投币余额或稍后再试。".into(),
                    ));
                }
                Some(Feedback::Triple(feedback))
            }
            Self::QuickFavorite(default) => {
                let folders = api.video_actions().video_folders(target, account)?;
                let folder = folders
                    .iter()
                    .find(|folder| folder.id == default)
                    .ok_or_else(|| RequestError::Unavailable("默认收藏夹已移除，请重新选择。".into()))?;
                let message = if folder.contains_video {
                    api.set_video_folders(target, account, &[], &[default])?;
                    relation.favorited = folders
                        .iter()
                        .any(|folder| folder.id != default && folder.contains_video);
                    format!("已从 {} 取消收藏", folder.title)
                } else {
                    if folder.is_full() {
                        return Err(RequestError::Unavailable(format!(
                            "收藏夹「{}」已满。",
                            folder.title
                        )));
                    }
                    api.set_video_folders(target, account, &[default], &[])?;
                    relation.favorited = true;
                    format!("已收藏到 {}", folder.title)
                };
                Some(Feedback::Favorite(message))
            }
            Self::SeasonSubscription(season) => {
                let id = SubscriptionId::Season(season);
                let subscribed = !relation.season_favored.ok_or_else(|| {
                    RequestError::Retryable("无法确认合集订阅状态，请稍后重试。".into())
                })?;
                api.favorites().set_favorite_subscription(account, id, subscribed)?;
                relation.season_favored = Some(subscribed);
                None
            }
            Self::Folders { add, remove, favorited, summary, .. } => {
                api.set_video_folders(target, account, &add, &remove)?;
                relation.favorited = favorited;
                close_panel = true;
                Some(Feedback::Favorite(summary))
            }
            Self::AddToWatchLater => {
                api.video_actions().watch_video_later(target, account)?;
                api.invalidate_watch_later(account.mid);
                Some(Feedback::WatchLater(WatchLaterChange::Added))
            }
            Self::ToggleWatchLater => {
                Some(Feedback::WatchLater(api.toggle_watch_later(target, account)?))
            }
        };
        Ok(Receipt {
            relation: previous.map(|_| relation),
            feedback,
            close_panel,
        })
    }
}

fn episode_relation(
    api: &Application,
    target: &VideoTarget,
    account: &VideoAccount<'_>,
    episode: Option<NonZeroU64>,
) -> Result<Relation, RequestError> {
    match episode {
        Some(episode) => api.seasons().season_episode_relation(episode, account),
        None => api.video_actions().video_relation(target, account),
    }
}

struct Receipt {
    relation: Option<Relation>,
    feedback: Option<Feedback>,
    close_panel: bool,
}

enum Feedback {
    Coin(CoinAmount),
    Favorite(String),
    Triple(TripleFeedback),
    WatchLater(WatchLaterChange),
}

impl DetailView {
    pub fn video_account_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.history_pending {
            return;
        }
        self.refresh_season_follow(false, cx);
        if self.tools.actions.account_revision != AccountChanges::revision(cx, Purpose::Main) {
            self.cancel_triple_hold(cx);
            if matches!(self.tools.panel, Some(Panel::Folders(_) | Panel::Coins(_)))
                && self.video_panel_has_focus(window, cx)
            {
                self.dismiss_video_panel(window, cx);
            }
            self.refresh_video_relation(cx);
            if let Some(comments) = &self.comments {
                comments.update(cx, |comments, cx| comments.activate(cx));
            }
        }
    }

    pub(crate) fn refresh_video_relation(&mut self, cx: &mut Context<Self>) {
        let revision = AccountChanges::revision(cx, Purpose::Main);
        if self.tools.actions.account_revision != revision {
            self.tools.actions.account_revision = revision;
            self.tools.actions.relation_request = None;
            self.tools.actions.viewer = Viewer::Guest;
            self.tools.actions.owner_follow.account_changed();
            self.tools.actions.reactions = ReactionState::default();
            if let Some(change) = &mut self.tools.actions.change_request {
                change.reaction = None;
            }
            if matches!(self.tools.panel, Some(Panel::Folders(_) | Panel::Coins(_))) {
                self.tools.close_panel();
            }
            cx.notify();
        }
        if self.video_target().is_none() || self.tools.actions.change_request.is_some() {
            return;
        }
        self.tools.actions.relation_request = None;
        match VideoIdentity::selected(&self.api) {
            Ok(Some(identity)) => self.load_video_relation(identity, cx),
            Ok(None) => self.tools.actions.viewer = Viewer::Guest,
            Err(error) => self.tools.actions.viewer = Viewer::Failed(error),
        }
        cx.notify();
    }

    pub(super) fn refresh_coin_relation(&mut self, identity: VideoIdentity, cx: &mut Context<Self>) {
        if !matches!(self.tools.actions.viewer, Viewer::Signed { mid, state: Load::Loading } if mid == identity.mid())
        {
            self.load_video_relation(identity, cx);
        }
    }

    fn load_video_relation(&mut self, identity: VideoIdentity, cx: &mut Context<Self>) {
        let Some(target) = self.video_target() else {
            return;
        };
        let mid = identity.mid();
        self.tools.actions.viewer = Viewer::Signed { mid, state: Load::Loading };
        let api = self.api.clone();
        let episode = self.bangumi_episode();
        let collection = self.collection_id();
        self.load_owner_following(mid, cx);
        self.tools.actions.relation_request = Some(cx.spawn(async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn_read(Priority::Interactive, async move {
                    let account = identity.account();
                    let mut relation = episode_relation(&api, &target, &account, episode)?;
                    if let Some(season) = collection
                        && relation.season_favored.is_none()
                    {
                        relation.season_favored = api
                            .favorites()
                            .is_favorite_subscription(&account, SubscriptionId::Season(season))
                            .ok();
                    }
                    Ok::<_, RequestError>(relation)
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                view.tools.actions.relation_request = None;
                view.tools.actions.viewer = Viewer::Signed { mid, state: result.into() };
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub(super) fn relation(&self) -> Option<Relation> {
        match self.tools.actions.viewer {
            Viewer::Signed { state: Load::Ready(relation), .. } => Some(relation),
            _ => None,
        }
    }

    fn displayed_vote(&self, confirmed: Vote) -> Vote {
        self.tools
            .actions
            .change_request
            .as_ref()
            .and_then(|request| request.reaction)
            .map_or(confirmed, |reaction| match reaction {
                PendingReaction::Like(vote) => vote,
                PendingReaction::Triple => confirmed,
            })
    }

    pub(crate) fn video_shortcuts_available(&self) -> bool {
        self.video_target().is_some() && !self.video_busy()
    }

    pub(super) fn video_busy(&self) -> bool {
        self.tools.actions.change_request.is_some() || self.tools.folder_create_request.is_some()
    }

    pub(super) fn show_video_error(&mut self, error: impl ToString, cx: &mut Context<Self>) {
        self.tools.error = Some(error.to_string());
        cx.notify();
    }

    pub(super) fn reject_reaction(
        &mut self,
        reaction: Reaction,
        error: RequestError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.tools.actions.reactions.show(ReactionEffect::Rejected(reaction));
        let mut toast = Notification::error(error.to_string()).delivery(NotificationDelivery::InApp);
        if error.needs_sign_in() {
            toast = toast.action(|_, _, _| {
                Button::new("reaction-sign-in")
                    .child("去登录")
                    .on_click(|_, window, cx| {
                        match app_core::accounts::LoginTarget::selected(
                            &ui_core::services::application(cx),
                            Purpose::Main,
                        ) {
                            Ok(target) => ui_account::login_for_purpose(target, window, cx),
                            Err(error) => window.push_notification(error, cx),
                        }
                    })
            });
        } else if matches!(error, RequestError::RiskControl)
            && let Some(link) = self.share_link(self.selected_part(), None)
        {
            let url = link.to_url();
            toast = toast.action(move |_, _, _| {
                let url = url.clone();
                Button::new("reaction-open-web")
                    .child("打开网页版")
                    .on_click(move |_, _, cx| cx.open_url(url.as_str()))
            });
        }
        window.push_notification(toast, cx);
        cx.notify();
    }

    fn show_change_error(
        &mut self,
        reaction: Option<Reaction>,
        error: RequestError,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(reaction) = reaction {
            self.reject_reaction(reaction, error, window, cx);
        } else {
            self.show_video_error(error, cx);
        }
    }

    pub(super) fn run_video_change(
        &mut self,
        change: Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.video_busy() {
            return;
        }
        let Some(target) = self.video_target() else {
            return;
        };
        let feedback_target = change.feedback_target();
        let identity = match VideoIdentity::required(&self.api) {
            Ok(identity) => identity,
            Err(error) => return self.show_change_error(feedback_target, error, window, cx),
        };
        let mid = identity.mid();
        if !change.matches_account(mid) {
            self.dismiss_video_panel(window, cx);
            return self.show_video_error("主账号已切换，请重新选择。", cx);
        }
        let previous = match &self.tools.actions.viewer {
            Viewer::Signed { mid: loaded, state: Load::Ready(relation) } if *loaded == mid => {
                Some(*relation)
            }
            _ => None,
        };
        let season_change = matches!(change, Change::SeasonSubscription(_));
        if (previous.is_none() && change.needs_relation())
            || (season_change && previous.and_then(|relation| relation.season_favored).is_none())
        {
            if !matches!(self.tools.actions.viewer, Viewer::Signed { mid: loaded, state: Load::Loading } if loaded == mid)
            {
                self.load_video_relation(identity, cx);
            }
            return self.show_change_error(
                feedback_target,
                RequestError::Retryable("正在确认互动状态，请稍后重试。".into()),
                window,
                cx,
            );
        }
        if let Change::Coin { amount, .. } = &change
            && let Some(relation) = previous
            && !amount.fits(relation.coins)
        {
            if !CoinAmount::One.fits(relation.coins) {
                let site = self.shortcut_panel_origin(window).site;
                self.dismiss_video_panel(window, cx);
                self.show_coin_limit(site, cx);
            }
            return;
        }
        self.cancel_triple_hold(cx);
        self.tools.error = None;
        let api = self.api.clone();
        let episode = self.bangumi_episode();
        let account_revision = AccountChanges::revision(cx, Purpose::Main);
        let panel_revision = self.tools.panel_revision;
        let site = self.shortcut_panel_origin(window).site;
        let reaction = change.pending_reaction(previous);
        if let Some(PendingReaction::Like(vote)) = reaction {
            let previous_count = self.video().and_then(|video| video.stats.as_ref()?.likes);
            self.tools
                .actions
                .reactions
                .show(ReactionEffect::Like { selected: vote == Vote::Like, previous_count });
        }
        let confirmation = (season_change
            && previous.is_some_and(|relation| relation.season_favored == Some(true)))
        .then(|| ui_kit::ui::confirm_collection_unsubscribe(window, cx));
        let task = cx.spawn_in(window, async move |view, cx| {
            if let Some(answer) = confirmation {
                let confirmed = answer.recv().await == Ok(true);
                let proceed = view.update_in(cx, |view, _, cx| {
                    if confirmed && account_revision == AccountChanges::revision(cx, Purpose::Main)
                        && matches!(change, Change::SeasonSubscription(id) if view.collection_id() == Some(id))
                    {
                        return true;
                    }
                    view.tools.actions.change_request = None;
                    cx.notify();
                    false
                });
                if !matches!(proceed, Ok(true)) {
                    return;
                }
            }
            let result = cx
                .background_executor()
                .spawn(
                    async move { change.apply(&api, &target, &identity.account(), previous, episode) },
                )
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                view.tools.actions.change_request = None;
                let same_account = account_revision == AccountChanges::revision(cx, Purpose::Main);
                match result {
                    Ok(receipt) => {
                        if let Some(after) = receipt.relation {
                            if let Some(before) = previous
                                && let Load::Ready(video) = &mut view.detail
                                && let Some(stats) =
                                    std::sync::Arc::make_mut(&mut video.detail).stats.as_mut()
                            {
                                apply_stats(stats, before, after);
                            }
                            if same_account {
                                view.tools.actions.viewer =
                                    Viewer::Signed { mid, state: Load::Ready(after) };
                            }
                        }
                        if receipt.relation.is_none() || !same_account {
                            view.refresh_video_relation(cx);
                        }
                        if receipt.close_panel
                            && same_account
                            && view.tools.panel_revision == panel_revision
                        {
                            view.dismiss_video_panel(window, cx);
                        }
                        if same_account && let Some(feedback) = receipt.feedback {
                            match feedback {
                                Feedback::Coin(amount) => {
                                    if cx.reduce_motion() {
                                        view.show_reaction_notice(
                                            site,
                                            Reaction::Coin,
                                            format!("已投 {} 枚", amount.count()),
                                            cx,
                                        );
                                    } else {
                                        view.tools
                                            .actions
                                            .reactions
                                            .show(ReactionEffect::Coin(amount.count()));
                                    }
                                }
                                Feedback::Favorite(message) => {
                                    view.show_reaction_notice(site, Reaction::Favorite, message, cx);
                                }
                                Feedback::WatchLater(change) => {
                                    let message = match change {
                                        WatchLaterChange::Added => "已加入稍后再看",
                                        WatchLaterChange::Removed => "已从稍后再看移除",
                                    };
                                    window.push_notification(message, cx);
                                }
                                Feedback::Triple(feedback) => {
                                    view.show_reaction_notice(
                                        site,
                                        Reaction::Like,
                                        feedback.message(),
                                        cx,
                                    );
                                    view.tools.actions.reactions.show(ReactionEffect::Triple(feedback));
                                }
                            }
                        }
                    }
                    Err(error) => {
                        if !same_account {
                            view.refresh_video_relation(cx);
                        } else {
                            view.show_change_error(feedback_target, error, window, cx);
                        }
                    }
                }
                cx.notify();
            });
        });
        self.tools.actions.change_request = Some(PendingChange { reaction, _task: task });
        cx.notify();
    }

    pub(crate) fn dislike_button(&self, cx: &Context<Self>) -> Option<Button> {
        self.dislike_control(false, cx)
    }

    pub(crate) fn fullscreen_dislike_button(&self, cx: &Context<Self>) -> Option<Button> {
        self.dislike_control(true, cx)
    }

    fn dislike_control(&self, show_label: bool, cx: &Context<Self>) -> Option<Button> {
        self.video_target()?;
        if self.playback_kind() != crate::PlaybackKind::Vod {
            return None;
        }
        let confirmed = self.relation().unwrap_or_default();
        let disliked = self.displayed_vote(confirmed.vote) == Vote::Dislike;
        let busy = self.video_busy();
        let label = if disliked { "取消点踩" } else { "点踩" };
        Some(
            self.tool_button("video-dislike", "thumbs-down", label, disliked)
                .when(show_label, |button| button.label(label))
                .disabled(busy)
                .when(busy && !disliked, |button| button.text_color(cx.theme().secondary_foreground))
                .toggled(disliked)
                .on_click(cx.listener(|view, event, window, cx| {
                    ui_kit::ui::player::input::focus_after_pointer(event, &view.focus, window, cx);
                    view.run_video_change(Change::ToggleDislike, window, cx);
                })),
        )
    }

    pub(super) fn collection_subscription_option(&self) -> Option<(NonZeroU64, bool, &'static str)> {
        let season = self.collection_id()?;
        let subscribed = self.relation().and_then(|relation| relation.season_favored);
        let label = match subscribed {
            Some(true) => "取消合集订阅",
            Some(false) => "订阅合集",
            None => "合集订阅",
        };
        Some((season, subscribed == Some(true), label))
    }

    pub(crate) fn collection_subscription(&self, cx: &Context<Self>) -> Option<Button> {
        let (season, subscribed, label) = self.collection_subscription_option()?;
        Some(
            self.video_button("subscribe-video-collection", label, subscribed)
                .disabled(self.video_busy())
                .on_click(cx.listener(move |view, event, window, cx| {
                    ui_kit::ui::player::input::focus_after_pointer(event, &view.focus, window, cx);
                    view.run_video_change(Change::SeasonSubscription(season), window, cx);
                })),
        )
    }

    pub(crate) fn add_to_watch_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_video_change(Change::AddToWatchLater, window, cx);
    }

    pub(crate) fn toggle_watch_later(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.run_video_change(Change::ToggleWatchLater, window, cx);
    }

    fn load_owner_following(&mut self, mid: NonZeroU64, cx: &mut Context<Self>) {
        let Some(owner) = self.video().and_then(|video| video.owner_id) else {
            return;
        };
        if self.playback_kind() != crate::PlaybackKind::Vod
            || owner == mid
            || !matches!(self.tools.actions.owner_follow.request, OwnerFollowRequest::Idle)
        {
            return;
        }
        let api = self.api.clone();
        let account_revision = AccountChanges::revision(cx, Purpose::Main);
        let task = cx.spawn(async move |view, cx| {
            let following = cx
                .background_executor()
                .spawn_read(Priority::Background, async move {
                    let client = api.space_client().ok()?;
                    if client.uid() != Some(mid) {
                        return None;
                    }
                    client.relationship(mid, owner).ok().map(|relation| relation.follows())
                })
                .await;
            let _ = view.update(cx, |view, cx| {
                let follow = &mut view.tools.actions.owner_follow;
                follow.request = OwnerFollowRequest::Idle;
                if account_revision == AccountChanges::revision(cx, Purpose::Main)
                    && let Some(following) = following
                {
                    follow.following = following;
                }
                cx.notify();
            });
        });
        self.tools.actions.owner_follow.request = OwnerFollowRequest::Reading { _task: task };
    }

    pub(super) fn can_follow_owner(&self, owner: NonZeroU64) -> bool {
        self.playback_kind() == crate::PlaybackKind::Vod
            && !matches!(self.tools.actions.viewer, Viewer::Signed { mid, .. } if mid == owner)
    }

    pub(super) fn owner_following(&self) -> bool {
        self.tools.actions.owner_follow.following
    }

    pub(super) fn owner_follow_pending(&self) -> bool {
        self.tools.actions.owner_follow_pending()
    }

    pub(crate) fn toggle_owner_follow(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(owner) = self.video().and_then(|video| video.owner_id) else {
            return;
        };
        if !self.can_follow_owner(owner) || self.owner_follow_pending() {
            return;
        }
        let uid = match VideoIdentity::required(&self.api) {
            Ok(identity) => identity.mid(),
            Err(error) => {
                return window.push_notification(
                    Notification::error(error.to_string()).delivery(NotificationDelivery::InApp),
                    cx,
                );
            }
        };
        let api = self.api.clone();
        let account_revision = AccountChanges::revision(cx, Purpose::Main);
        let task = cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let client = api.space_client()?;
                    if client.uid() != Some(uid) {
                        return Err(RequestError::Unavailable("主账号已切换，请重试。".into()));
                    }
                    if uid == owner {
                        return Err(RequestError::Unavailable("无法关注自己。".into()));
                    }
                    let relationship = client.relationship(uid, owner)?;
                    if relationship.blocked() {
                        return Err(RequestError::Unavailable("请先在用户主页解除拉黑。".into()));
                    }
                    let change = if relationship.follows() {
                        RelationshipChange::Unfollow
                    } else {
                        RelationshipChange::Follow
                    };
                    client.edit_relations(uid, RelationEdit::Relationship(owner, change))?;
                    Ok(!relationship.follows())
                })
                .await;
            let _ = view.update_in(cx, |view, window, cx| {
                let actions = &mut view.tools.actions;
                actions.owner_follow.request = OwnerFollowRequest::Idle;
                let current_revision = AccountChanges::revision(cx, Purpose::Main);
                if account_revision == current_revision {
                    match result {
                        Ok(following) => {
                            actions.owner_follow.following = following;
                            if view.is_player_fullscreen(window) {
                                let message = if following {
                                    "已关注。"
                                } else {
                                    "已取消关注。"
                                };
                                window.push_notification(message, cx);
                            }
                        }
                        Err(error) => window.push_notification(
                            Notification::error(error.to_string()).delivery(NotificationDelivery::InApp),
                            cx,
                        ),
                    }
                } else if actions.account_revision == current_revision
                    && let Viewer::Signed { mid, .. } = actions.viewer
                {
                    view.load_owner_following(mid, cx);
                }
                cx.notify();
            });
        });
        self.tools.actions.owner_follow.request = OwnerFollowRequest::Writing { _task: task };
        cx.notify();
    }

    pub(crate) fn favorite_video(
        &mut self,
        origin: PanelOrigin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.video_busy() {
            return;
        }
        if self.video_prefs.quick_favorite {
            match VideoIdentity::required(&self.api) {
                Ok(identity) => {
                    if let Some(&folder) = self.video_prefs.default_folders.get(&identity.mid()) {
                        self.run_video_change(Change::QuickFavorite(folder), window, cx);
                        return;
                    }
                }
                Err(error) => return self.reject_reaction(Reaction::Favorite, error, window, cx),
            }
        }
        self.open_video_folders(origin, window, cx);
    }
}

fn apply_stats(stats: &mut VideoStats, from: Relation, to: Relation) {
    stats.likes = adjusted_count(
        stats.likes,
        u8::from(from.vote == Vote::Like),
        u8::from(to.vote == Vote::Like),
    );
    stats.coins = adjusted_count(stats.coins, from.coins, to.coins);
    stats.favorites = adjusted_count(stats.favorites, u8::from(from.favorited), u8::from(to.favorited));
}

fn adjusted_count(value: Option<u64>, from: u8, to: u8) -> Option<u64> {
    value.map(|value| {
        value
            .saturating_sub(u64::from(from.saturating_sub(to)))
            .saturating_add(u64::from(to.saturating_sub(from)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_in_flight_like_keeps_the_author_follow_available() {
        let actions = ActionState {
            change_request: Some(PendingChange {
                reaction: Some(PendingReaction::Like(Vote::Like)),
                _task: Task::ready(()),
            }),
            ..ActionState::default()
        };
        assert!(!actions.owner_follow_pending(), "点赞请求不应禁用关注");
    }

    #[test]
    fn triple_waits_for_confirmation_and_reports_errors_at_the_like_button() {
        let change = Change::Triple;
        assert!(matches!(
            change.pending_reaction(Some(Relation::default())),
            Some(PendingReaction::Triple)
        ));
        assert!(matches!(change.feedback_target(), Some(Reaction::Like)));
    }

    #[test]
    fn like_preview_uses_the_same_count_as_the_confirmed_change() {
        let before = Relation::default();
        let optimistic = VoteAction::toggle_like(before.vote).vote();
        let after = Relation { vote: optimistic, ..before };
        let mut stats = VideoStats {
            views: None,
            danmaku: None,
            replies: None,
            favorites: None,
            coins: None,
            shares: None,
            likes: Some(9_999),
        };
        let preview = adjusted_count(stats.likes, 0, u8::from(optimistic == Vote::Like));
        assert_eq!(stats.likes, Some(9_999));
        apply_stats(&mut stats, before, after);
        assert_eq!(stats.likes, Some(10_000));
        assert_eq!(stats.likes, preview);
        apply_stats(&mut stats, after, before);
        assert_eq!(stats.likes, Some(9_999));
    }
}
