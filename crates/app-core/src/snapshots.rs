use std::{borrow::Cow, marker::PhantomData, num::NonZeroU64, time::Duration};

use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

use crate::{
    dynamics::{FollowedAuthor, Page as DynamicsPage},
    favorites::Folder,
    feed::{Page as FeedPage, RankCategory, WeeklyIssue},
    live_browse::LiveArea,
    pgc_browse::{
        AirDay, BrowseKind, CardPage, FilmCategory, FollowLibrary, IndexCategory, IndexFilters,
        IndexPageSnapshot,
    },
    space::account::ProfileSummary,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapshotScope {
    Public,
    Account(NonZeroU64),
}

#[derive(Clone, Copy)]
pub struct SnapshotPolicy {
    pub fresh_for: Duration,
    pub max_stale: Duration,
}

impl SnapshotPolicy {
    const fn new(fresh_for: Duration, max_stale: Duration) -> Self {
        Self { fresh_for, max_stale }
    }

    pub fn classify<T>(self, age: Duration, value: T) -> SnapshotLookup<T> {
        if age >= self.max_stale {
            SnapshotLookup::Miss
        } else if age < self.fresh_for {
            SnapshotLookup::Fresh(value)
        } else {
            SnapshotLookup::Stale(value)
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum SnapshotLookup<T> {
    Fresh(T),
    Stale(T),
    Miss,
}

impl<T> SnapshotLookup<T> {
    pub fn and_then<U>(self, decode: impl FnOnce(T) -> Option<U>) -> SnapshotLookup<U> {
        match self {
            Self::Fresh(value) => decode(value).map_or(SnapshotLookup::Miss, SnapshotLookup::Fresh),
            Self::Stale(value) => decode(value).map_or(SnapshotLookup::Miss, SnapshotLookup::Stale),
            Self::Miss => SnapshotLookup::Miss,
        }
    }

    pub fn into_value(self) -> Option<T> {
        match self {
            Self::Fresh(value) | Self::Stale(value) => Some(value),
            Self::Miss => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SnapshotLoad {
    Open,
    Refresh,
}

impl SnapshotLoad {
    pub fn plan<T>(self, lookup: impl FnOnce() -> SnapshotLookup<T>) -> (Option<T>, bool) {
        match self {
            Self::Refresh => (None, true),
            Self::Open => match lookup() {
                SnapshotLookup::Fresh(value) => (Some(value), false),
                SnapshotLookup::Stale(value) => (Some(value), true),
                SnapshotLookup::Miss => (None, true),
            },
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotWrite {
    Updated,
    Unchanged,
    Skipped,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotStats {
    pub bytes: u64,
    pub entries: u64,
}

pub trait SnapshotStore: Send + Sync {
    fn read(
        &self,
        scope: SnapshotScope,
        key: &str,
        schema_version: u32,
        policy: SnapshotPolicy,
    ) -> SnapshotLookup<Vec<u8>>;

    fn write(
        &self,
        scope: SnapshotScope,
        key: &str,
        schema_version: u32,
        bytes: &[u8],
        max_stale: Duration,
    ) -> SnapshotWrite;

    fn write_at(
        &self,
        revision: u64,
        scope: SnapshotScope,
        key: &str,
        schema_version: u32,
        bytes: &[u8],
        max_stale: Duration,
    ) -> SnapshotWrite {
        if self.revision() != revision {
            return SnapshotWrite::Skipped;
        }
        self.write(scope, key, schema_version, bytes, max_stale)
    }

    fn remove_entry(&self, scope: SnapshotScope, key: &str);
    fn remove_account(&self, uid: NonZeroU64);
    fn clear(&self);
    fn stats(&self) -> SnapshotStats;
    fn set_persist_enabled(&self, enabled: bool);
    fn revision(&self) -> u64;
}

pub fn fingerprint(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn read_json<T: DeserializeOwned>(
    store: &dyn SnapshotStore,
    scope: SnapshotScope,
    key: &str,
    schema_version: u32,
    policy: SnapshotPolicy,
) -> SnapshotLookup<T> {
    store
        .read(scope, key, schema_version, policy)
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

pub fn write_json<T: Serialize>(
    store: &dyn SnapshotStore,
    scope: SnapshotScope,
    key: &str,
    schema_version: u32,
    value: &T,
    max_stale: Duration,
) -> SnapshotWrite {
    serde_json::to_vec(value).map_or(SnapshotWrite::Skipped, |bytes| {
        store.write(scope, key, schema_version, &bytes, max_stale)
    })
}

pub(crate) struct NoSnapshots;

impl SnapshotStore for NoSnapshots {
    fn read(&self, _: SnapshotScope, _: &str, _: u32, _: SnapshotPolicy) -> SnapshotLookup<Vec<u8>> {
        SnapshotLookup::Miss
    }

    fn write(&self, _: SnapshotScope, _: &str, _: u32, _: &[u8], _: Duration) -> SnapshotWrite {
        SnapshotWrite::Skipped
    }

    fn remove_entry(&self, _: SnapshotScope, _: &str) {}
    fn remove_account(&self, _: NonZeroU64) {}
    fn clear(&self) {}
    fn stats(&self) -> SnapshotStats {
        SnapshotStats::default()
    }
    fn set_persist_enabled(&self, _: bool) {}
    fn revision(&self) -> u64 {
        0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SnapshotKey {
    Fixed(&'static str),
    Weekly(u32),
    Folder(NonZeroU64),
}

impl SnapshotKey {
    fn name(self) -> Cow<'static, str> {
        match self {
            Self::Fixed(key) => Cow::Borrowed(key),
            Self::Folder(id) => Cow::Owned(format!("favorite-folder-{id}")),
            Self::Weekly(number) => Cow::Owned(format!("weekly-{number}")),
        }
    }
}

pub struct Snapshot<T> {
    scope: SnapshotScope,
    key: SnapshotKey,
    schema_version: u32,
    policy: SnapshotPolicy,
    value: PhantomData<fn() -> T>,
}

impl<T> Copy for Snapshot<T> {}
impl<T> Clone for Snapshot<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Snapshot<T> {
    const fn new(
        scope: SnapshotScope,
        key: &'static str,
        schema_version: u32,
        policy: SnapshotPolicy,
    ) -> Self {
        Self {
            scope,
            key: SnapshotKey::Fixed(key),
            schema_version,
            policy,
            value: PhantomData,
        }
    }

    pub fn remove(self, store: &dyn SnapshotStore) {
        store.remove_entry(self.scope, &self.key.name());
    }

    pub fn for_reader(mut self, uid: Option<NonZeroU64>) -> Self {
        if self.scope == SnapshotScope::Public {
            self.scope = reader_scope(uid);
        }
        self
    }

    const fn public(key: &'static str, schema_version: u32, policy: SnapshotPolicy) -> Self {
        Self::new(SnapshotScope::Public, key, schema_version, policy)
    }
}

impl<T: DeserializeOwned> Snapshot<T> {
    pub fn read(self, store: &dyn SnapshotStore) -> SnapshotLookup<T> {
        read_json(store, self.scope, &self.key.name(), self.schema_version, self.policy)
    }
}

impl<T: Serialize> Snapshot<T> {
    pub fn write(self, store: &dyn SnapshotStore, value: &T) -> SnapshotWrite {
        write_json(
            store,
            self.scope,
            &self.key.name(),
            self.schema_version,
            value,
            self.policy.max_stale,
        )
    }

    pub fn write_at(self, store: &dyn SnapshotStore, revision: u64, value: &T) -> SnapshotWrite {
        serde_json::to_vec(value).map_or(SnapshotWrite::Skipped, |bytes| {
            store.write_at(
                revision,
                self.scope,
                &self.key.name(),
                self.schema_version,
                &bytes,
                self.policy.max_stale,
            )
        })
    }
}

const DAY: Duration = Duration::from_hours(24);
const WEEK: Duration = Duration::from_hours(7 * 24);
const FEATURED: SnapshotPolicy = SnapshotPolicy::new(Duration::from_mins(20), DAY);
const DIRECTORY: SnapshotPolicy = SnapshotPolicy::new(Duration::from_mins(30), DAY);
pub const FOLLOW_POLICY: SnapshotPolicy = SnapshotPolicy::new(Duration::from_mins(5), WEEK);

pub const fn featured(kind: BrowseKind) -> Snapshot<CardPage> {
    Snapshot::public(
        match kind {
            BrowseKind::Anime => "anime-featured",
            BrowseKind::Film => "film-featured",
        },
        1,
        FEATURED,
    )
}

pub const SCHEDULE: Snapshot<Vec<AirDay>> = Snapshot::public("anime-schedule", 1, DIRECTORY);
pub const LIVE_AREAS: Snapshot<Vec<LiveArea>> =
    Snapshot::public("live-areas", 1, SnapshotPolicy::new(Duration::from_hours(6), WEEK));

fn reader_scope(uid: Option<NonZeroU64>) -> SnapshotScope {
    uid.map_or(SnapshotScope::Public, SnapshotScope::Account)
}

pub fn danmaku_rules(uid: NonZeroU64) -> Snapshot<crate::danmaku::BlockRules> {
    Snapshot::new(
        SnapshotScope::Account(uid),
        "danmaku-rules",
        2,
        SnapshotPolicy::new(DAY, DAY * 30),
    )
}

pub fn weekly_issues(uid: Option<NonZeroU64>) -> Snapshot<Vec<WeeklyIssue>> {
    Snapshot::new(
        reader_scope(uid),
        "weekly-issues",
        2,
        SnapshotPolicy::new(Duration::from_hours(2), WEEK),
    )
}

pub fn weekly(number: u32, uid: Option<NonZeroU64>) -> Snapshot<FeedPage> {
    Snapshot {
        scope: reader_scope(uid),
        key: SnapshotKey::Weekly(number),
        schema_version: 1,
        policy: SnapshotPolicy::new(DAY, DAY * 30),
        value: PhantomData,
    }
}

pub const fn index_filters(category: IndexCategory) -> Snapshot<IndexFilters> {
    Snapshot::public(
        match category {
            IndexCategory::Anime => "anime-index-filters",
            IndexCategory::Film(FilmCategory::All) => "film-index-filters",
            IndexCategory::Film(FilmCategory::Movie) => "movie-index-filters",
            IndexCategory::Film(FilmCategory::Series) => "series-index-filters",
            IndexCategory::Film(FilmCategory::Documentary) => "documentary-index-filters",
            IndexCategory::Film(FilmCategory::Variety) => "variety-index-filters",
        },
        1,
        DIRECTORY,
    )
}

pub const fn index_page(category: IndexCategory) -> Snapshot<IndexPageSnapshot> {
    Snapshot::public(
        match category {
            IndexCategory::Anime => "anime-index-page",
            IndexCategory::Film(FilmCategory::All) => "film-index-page",
            IndexCategory::Film(FilmCategory::Movie) => "movie-index-page",
            IndexCategory::Film(FilmCategory::Series) => "series-index-page",
            IndexCategory::Film(FilmCategory::Documentary) => "documentary-index-page",
            IndexCategory::Film(FilmCategory::Variety) => "variety-index-page",
        },
        1,
        DIRECTORY,
    )
}

pub const fn follows(kind: BrowseKind, uid: NonZeroU64) -> Snapshot<FollowLibrary> {
    Snapshot::new(
        SnapshotScope::Account(uid),
        match kind {
            BrowseKind::Anime => "anime-follows",
            BrowseKind::Film => "film-follows",
        },
        1,
        FOLLOW_POLICY,
    )
}

pub const fn ranking(category: RankCategory) -> Snapshot<FeedPage> {
    Snapshot::public(
        match category {
            RankCategory::All => "ranking-all",
            RankCategory::Anime => "ranking-anime",
            RankCategory::Guochuang => "ranking-guochuang",
            RankCategory::Douga => "ranking-douga",
            RankCategory::Music => "ranking-music",
            RankCategory::Dance => "ranking-dance",
            RankCategory::Game => "ranking-game",
            RankCategory::Knowledge => "ranking-knowledge",
            RankCategory::Tech => "ranking-tech",
            RankCategory::Sports => "ranking-sports",
            RankCategory::Car => "ranking-car",
            RankCategory::Food => "ranking-food",
            RankCategory::Animal => "ranking-animal",
            RankCategory::Kichiku => "ranking-kichiku",
            RankCategory::Fashion => "ranking-fashion",
            RankCategory::Ent => "ranking-ent",
            RankCategory::Cinephile => "ranking-cinephile",
            RankCategory::Documentary => "ranking-documentary",
            RankCategory::Movie => "ranking-movie",
            RankCategory::Tv => "ranking-tv",
            RankCategory::Variety => "ranking-variety",
        },
        1,
        SnapshotPolicy::new(Duration::from_mins(15), DAY),
    )
}

pub const fn classics() -> Snapshot<FeedPage> {
    Snapshot::public("classics", 1, SnapshotPolicy::new(Duration::from_hours(6), DAY))
}

pub const fn followed_authors(uid: NonZeroU64) -> Snapshot<DynamicsPage<FollowedAuthor>> {
    Snapshot::new(
        SnapshotScope::Account(uid),
        "followed-authors",
        1,
        SnapshotPolicy::new(Duration::from_mins(5), WEEK),
    )
}

pub fn session<T>(uid: Option<NonZeroU64>) -> Snapshot<T> {
    Snapshot::new(reader_scope(uid), "last-session", 1, SnapshotPolicy::new(WEEK, WEEK))
}

pub const fn favorite_page(uid: NonZeroU64, id: NonZeroU64) -> Snapshot<crate::favorites::FavoritePage> {
    Snapshot {
        scope: SnapshotScope::Account(uid),
        key: SnapshotKey::Folder(id),
        schema_version: 1,
        policy: LIBRARY,
        value: PhantomData,
    }
}

pub fn dynamic_feed(
    uid: NonZeroU64,
    source: crate::dynamics::Source,
) -> Option<Snapshot<crate::dynamics::FeedPage>> {
    use crate::dynamics::Source;
    let key = match source {
        Source::All => "dynamics-all",
        Source::Video => "dynamics-video",
        Source::TextAndImage => "dynamics-text-image",
        Source::Forward => "dynamics-forward",
        Source::Pgc => "dynamics-pgc",
        _ => return None,
    };
    Some(Snapshot::new(
        SnapshotScope::Account(uid),
        key,
        1,
        SnapshotPolicy::new(Duration::from_mins(3), WEEK),
    ))
}

pub const fn home_feed(source: Option<crate::feed::Source>) -> Snapshot<FeedPage> {
    use crate::feed::Source;
    let key = match source {
        Some(Source::Web) => "recommend-web",
        Some(Source::App) => "recommend-app",
        Some(Source::Desktop) => "recommend-desktop",
        None => "popular",
    };
    Snapshot::public(key, 1, SnapshotPolicy::new(Duration::from_mins(3), WEEK))
}

pub const fn favorite_folders(uid: NonZeroU64) -> Snapshot<Vec<Folder>> {
    Snapshot::new(
        SnapshotScope::Account(uid),
        "favorite-folders",
        1,
        SnapshotPolicy::new(Duration::from_mins(10), WEEK),
    )
}

pub const LIBRARY_FRESH: Duration = Duration::from_secs(30);
const LIBRARY: SnapshotPolicy = SnapshotPolicy::new(LIBRARY_FRESH, WEEK);

pub const fn history(uid: NonZeroU64) -> Snapshot<crate::list::ListPage> {
    Snapshot::new(SnapshotScope::Account(uid), "history", 1, LIBRARY)
}

pub const fn watch_later(uid: NonZeroU64) -> Snapshot<crate::list::ListPage> {
    Snapshot::new(SnapshotScope::Account(uid), "watch-later", 1, LIBRARY)
}

const MINE: SnapshotPolicy = SnapshotPolicy::new(Duration::from_mins(5), DAY);

pub const fn mine_profile(uid: NonZeroU64) -> Snapshot<crate::space::content::Profile> {
    Snapshot::new(SnapshotScope::Account(uid), "mine-profile", 4, MINE)
}

pub const fn mine_dynamic_count(uid: NonZeroU64) -> Snapshot<u64> {
    Snapshot::new(SnapshotScope::Account(uid), "mine-dynamic-count", 1, MINE)
}

pub const fn account_profile(uid: NonZeroU64) -> Snapshot<ProfileSummary> {
    Snapshot::new(
        SnapshotScope::Account(uid),
        "account-profile",
        1,
        SnapshotPolicy::new(Duration::from_mins(30), WEEK),
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    fn assert_policy<T>(snapshot: Snapshot<T>, scope: SnapshotScope, mins: u64, max: Duration) {
        let fresh = Duration::from_mins(mins);
        let tick = Duration::from_secs(1);
        assert_eq!(snapshot.scope, scope);
        assert_eq!(snapshot.policy.classify(fresh - tick, ()), SnapshotLookup::Fresh(()));
        assert_eq!(snapshot.policy.classify(fresh, ()), SnapshotLookup::Stale(()));
        assert_eq!(snapshot.policy.classify(max - tick, ()), SnapshotLookup::Stale(()));
        assert_eq!(snapshot.policy.classify(max, ()), SnapshotLookup::Miss);
    }

    #[test]
    fn browse_snapshots_keep_guest_and_selected_accounts_separate() {
        let uid = NonZeroU64::MIN;
        let other = NonZeroU64::new(2).unwrap();
        fn check<T>(snapshot: Snapshot<T>, uid: NonZeroU64, other: NonZeroU64) {
            assert_eq!(snapshot.for_reader(None).scope, SnapshotScope::Public);
            assert_eq!(snapshot.for_reader(Some(uid)).scope, SnapshotScope::Account(uid));
            assert_eq!(snapshot.for_reader(Some(other)).scope, SnapshotScope::Account(other));
        }
        check(ranking(RankCategory::All), uid, other);
        check(classics(), uid, other);
        check(featured(BrowseKind::Film), uid, other);
        check(index_filters(IndexCategory::Anime), uid, other);
        check(index_page(IndexCategory::Anime), uid, other);
        check(SCHEDULE, uid, other);
        check(LIVE_AREAS, uid, other);
        assert_eq!(
            account_profile(uid).for_reader(Some(other)).scope,
            SnapshotScope::Account(uid)
        );
    }

    #[test]
    fn phase_three_policies_isolate_accounts_and_ranking_categories() {
        let mut keys = HashSet::new();
        for category in RankCategory::ALL {
            let snapshot = ranking(category);
            assert_policy(snapshot, SnapshotScope::Public, 15, DAY);
            assert!(keys.insert(snapshot.key));
        }
        assert!(keys.insert(classics().key));
        assert_policy(classics(), SnapshotScope::Public, 360, DAY);

        for uid in [NonZeroU64::MIN, NonZeroU64::new(2).unwrap()] {
            let scope = SnapshotScope::Account(uid);
            assert_policy(followed_authors(uid), scope, 5, WEEK);
            assert_policy(favorite_folders(uid), scope, 10, WEEK);
            assert_policy(account_profile(uid), scope, 30, WEEK);
            assert_policy(mine_profile(uid), scope, 5, DAY);
            assert_policy(mine_dynamic_count(uid), scope, 5, DAY);
        }
    }
}
