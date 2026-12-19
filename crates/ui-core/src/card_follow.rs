use std::{collections::HashMap, num::NonZeroU64};

use app_core::{
    Application, RequestError,
    accounts::Purpose,
    links::LinkTarget,
    pgc::{FollowStatus, SeasonLink},
    pgc_browse::{BrowseKind, FollowChange, PgcCard},
    space::relations::{RelationEdit, RelationshipChange},
};
use gpui_kit::{App, Global, Task};
use crate::{
    accounts::{AccountChanges, VideoIdentity},
    snapshot::publish_follow_change,
};

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum FollowTarget {
    User(NonZeroU64),
    Season(NonZeroU64, BrowseKind),
}

impl FollowTarget {
    pub fn season(target: &LinkTarget, kind: BrowseKind) -> Option<Self> {
        match target {
            LinkTarget::Page(url) => match SeasonLink::from_url(url)? {
                SeasonLink::Season(id) => Some(Self::Season(id, kind)),
                _ => None,
            },
            _ => None,
        }
    }

    fn apply(
        self,
        intent: FollowIntent,
        api: &Application,
        identity: &VideoIdentity,
        card: Option<PgcCard>,
    ) -> Result<Option<FollowChange>, RequestError> {
        match self {
            Self::User(uid) => {
                let client = api.space_client()?;
                let owner = identity.mid();
                if client.uid() != Some(owner) {
                    return Err(RequestError::SignIn("主账号已切换，请重试。".into()));
                }
                if uid == owner {
                    return Err(RequestError::Unavailable("无法关注自己。".into()));
                }
                let relation = client.relationship(owner, uid)?;
                if relation.blocked() {
                    return Err(RequestError::Unavailable("请先在用户主页解除拉黑。".into()));
                }
                if relation.follows() != intent.followed() {
                    let change = match intent {
                        FollowIntent::Follow => RelationshipChange::Follow,
                        FollowIntent::Unfollow => RelationshipChange::Unfollow,
                    };
                    client.edit_relations(owner, RelationEdit::Relationship(uid, change))?;
                }
            }
            Self::Season(id, kind) => {
                let account = identity.account();
                let seasons = api.seasons();
                let previous = seasons.season_follow(id, &account)?;
                let mut status = previous;
                if (previous != FollowStatus::Unfollowed) != intent.followed() {
                    status = match intent {
                        FollowIntent::Follow => FollowStatus::Watching,
                        FollowIntent::Unfollow => FollowStatus::Unfollowed,
                    };
                    seasons.set_season_follow(id, previous, status, &account)?;
                }
                return Ok(Some(match card {
                    Some(card) => FollowChange::with_card(account.mid, id, status, kind, card),
                    None => FollowChange::new(account.mid, id, status, Some(kind)),
                }));
            }
        }
        Ok(None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FollowIntent {
    Follow,
    Unfollow,
}

impl FollowIntent {
    fn followed(self) -> bool {
        self == Self::Follow
    }
}

pub enum FollowState {
    Confirmed(bool),
    Saving,
    Failed {
        followed: bool,
        intent: FollowIntent,
        error: RequestError,
    },
}

impl FollowState {
    pub fn followed(&self) -> bool {
        matches!(self, Self::Confirmed(true) | Self::Failed { followed: true, .. })
    }

    fn intent(state: Option<&Self>) -> Option<FollowIntent> {
        match state {
            Some(Self::Saving) => None,
            Some(Self::Confirmed(true)) => Some(FollowIntent::Unfollow),
            Some(Self::Failed { intent, .. }) => Some(*intent),
            _ => Some(FollowIntent::Follow),
        }
    }
}

#[derive(Default)]
pub struct CardFollows {
    revision: u64,
    states: HashMap<FollowTarget, FollowState>,
}

impl Global for CardFollows {}

impl CardFollows {
    pub fn state(target: FollowTarget, cx: &App) -> Option<&FollowState> {
        let follows = cx.try_global::<Self>()?;
        if follows.revision == AccountChanges::revision(cx, Purpose::Main) {
            follows.states.get(&target)
        } else {
            None
        }
    }

    fn current(cx: &mut App) -> &mut Self {
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let follows = cx.default_global::<Self>();
        if follows.revision != revision {
            follows.revision = revision;
            follows.states.clear();
        }
        follows
    }

    pub fn apply_change(change: &FollowChange, cx: &mut App) {
        for kind in [BrowseKind::Anime, BrowseKind::Film] {
            let target = FollowTarget::Season(change.id, kind);
            let state = Self::state(target, cx);
            if change.kind.map_or(state.is_none(), |other| other != kind) {
                continue;
            }
            if !matches!(state, Some(FollowState::Saving)) {
                Self::current(cx)
                    .states
                    .insert(target, FollowState::Confirmed(change.status != FollowStatus::Unfollowed));
            }
        }
    }

    pub fn toggle(
        target: FollowTarget,
        card: Option<PgcCard>,
        known_followed: bool,
        cx: &mut App,
    ) -> Task<Option<Result<(), RequestError>>> {
        let known = FollowState::Confirmed(known_followed);
        let state = Self::state(target, cx).or(Some(&known));
        let Some(intent) = FollowState::intent(state) else {
            return Task::ready(None);
        };
        let followed = state.is_some_and(FollowState::followed);
        let api = crate::services::application(cx);
        let revision = AccountChanges::revision(cx, Purpose::Main);
        let snapshot_revision = api.snapshots().revision();
        let identity = VideoIdentity::required(&api);
        Self::current(cx).states.insert(target, FollowState::Saving);
        cx.spawn(async move |cx| {
            let result = match identity {
                Ok(identity) => {
                    cx.background_executor()
                        .spawn(async move { target.apply(intent, &api, &identity, card) })
                        .await
                }
                Err(error) => Err(error),
            };
            cx.update(|cx| {
                if let Ok(Some(change)) = &result {
                    publish_follow_change(cx, change.clone(), snapshot_revision);
                }
                if revision != AccountChanges::revision(cx, Purpose::Main) {
                    return None;
                }
                let state = match &result {
                    Ok(_) => FollowState::Confirmed(intent.followed()),
                    Err(error) => FollowState::Failed { followed, intent, error: error.clone() },
                };
                cx.global_mut::<CardFollows>().states.insert(target, state);
                Some(result.map(|_| ()))
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn season_changes_follow_the_main_account_and_preserve_pending_writes() {
        use gpui_kit::{TestAppContext, TestDispatcher};
        let app = TestAppContext::build(TestDispatcher::new(0), None);
        app.update(|cx| {
            let id = NonZeroU64::MIN;
            let anime = FollowTarget::Season(id, BrowseKind::Anime);
            let film = FollowTarget::Season(id, BrowseKind::Film);
            let change = FollowChange::new(id, id, FollowStatus::Plan, Some(BrowseKind::Anime));
            CardFollows::apply_change(&change, cx);
            assert!(CardFollows::state(anime, cx).is_some_and(FollowState::followed));
            assert!(CardFollows::state(film, cx).is_none());
            CardFollows::current(cx).states.insert(anime, FollowState::Saving);
            CardFollows::apply_change(&change, cx);
            assert!(matches!(CardFollows::state(anime, cx), Some(FollowState::Saving)));
            AccountChanges::notify(cx, Some(Purpose::Main));
            assert!(CardFollows::state(anime, cx).is_none());
        });
    }

    #[test]
    fn a_confirmed_follow_can_be_undone() {
        assert_eq!(FollowState::intent(None), Some(FollowIntent::Follow));
        assert_eq!(
            FollowState::intent(Some(&FollowState::Confirmed(true))),
            Some(FollowIntent::Unfollow)
        );
        assert_eq!(
            FollowState::intent(Some(&FollowState::Confirmed(false))),
            Some(FollowIntent::Follow)
        );
        assert_eq!(FollowState::intent(Some(&FollowState::Saving)), None);
    }

    #[test]
    fn a_failed_write_keeps_the_previous_label_and_retries_the_same_intent() {
        for (followed, intent) in [(false, FollowIntent::Follow), (true, FollowIntent::Unfollow)] {
            let state = FollowState::Failed {
                followed,
                intent,
                error: RequestError::Unavailable("暂时无法处理。".into()),
            };

            assert_eq!(state.followed(), followed);
            assert_eq!(FollowState::intent(Some(&state)), Some(intent));
        }
    }
}
