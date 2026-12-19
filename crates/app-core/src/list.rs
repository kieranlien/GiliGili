use crate::{
    Application, Episode, RequestError,
    accounts::Identity,
    snapshots::{self, Snapshot, SnapshotLoad, SnapshotStore},
    history::{HistoryResult, PlaybackHistory, RemotePlaybackActivity, ResumePoint, WatchProgress},
    links::{Bvid, LinkTarget, VideoId},
    video::{VideoAccount, VideoTarget},
};
use chrono::{DateTime, Utc};
use http::HeaderValue;
use media_core::playlist::Order;
use std::{
    collections::HashMap,
    num::{NonZeroU32, NonZeroU64},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum List<'a> {
    WatchLater(WatchLaterQuery),
    History(Option<&'a HistoryCategory>),
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct WatchLaterQuery {
    pub filter: WatchLaterFilter,
    pub order: AddedOrder,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum WatchLaterFilter {
    #[default]
    All,
    Unfinished,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AddedOrder {
    #[default]
    Newest,
    Oldest,
}

#[derive(Clone, Copy)]
pub enum WatchLaterCleanup {
    Invalid,
    Completed,
    All,
}

#[derive(Clone, Copy)]
pub enum WatchLaterTransfer {
    Copy,
    Move,
}

pub enum WatchLaterChange {
    Added,
    Removed,
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct HistoryCategory {
    pub kind: String,
    pub name: String,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
pub struct HistoryKey {
    pub business: String,
    pub kid: NonZeroU64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize)]
pub enum ListKey {
    WatchLater(NonZeroU64),
    History(HistoryKey),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Progress {
    Completed,
    Elapsed(Duration),
}

impl Progress {
    pub fn start(self) -> Duration {
        match self {
            Self::Completed => Duration::ZERO,
            Self::Elapsed(time) => time,
        }
    }
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Cursor {
    Local(NonZeroU64),
    Page(NonZeroU32),
    History(HistoryPosition),
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ListPage {
    pub items: Vec<ListItem>,
    pub next: Option<Cursor>,
    pub categories: Option<Vec<HistoryCategory>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ListItem {
    pub title: String,
    pub subtitle: String,
    pub owner_id: Option<NonZeroU64>,
    pub cover: Option<String>,
    pub target: Option<LinkTarget>,
    pub key: Option<ListKey>,
    pub progress: Option<Progress>,
    pub duration: Option<Duration>,
    pub viewed_at: Option<DateTime<Utc>>,
    pub queueable: bool,
}

impl ListItem {
    pub fn into_queued_episode(self) -> Option<Episode> {
        if self.queueable
            && let Some(LinkTarget::Video(link)) = self.target
        {
            return Some(Episode {
                cover: self.cover,
                link,
                cid: None,
                title: self.title,
                duration: self.duration,
            });
        }
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct HistoryPosition {
    pub item_id: u64,
    pub viewed_at: NonZeroU64,
    pub business: Option<HistoryBusiness>,
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum HistoryBusiness {
    Video,
    Season,
    Live,
    Article,
    ArticleSeries,
}

pub trait Library {
    fn content_list(
        &self,
        list: List<'_>,
        keyword: &str,
        cursor: Option<&Cursor>,
        cookie: &HeaderValue,
    ) -> Result<ListPage, RequestError>;

    fn history_paused(&self, cookie: &HeaderValue) -> Result<bool, RequestError>;

    fn set_history_paused(
        &self,
        cookie: &HeaderValue,
        csrf: &str,
        paused: bool,
    ) -> Result<(), RequestError>;

    fn delete_history(
        &self,
        cookie: &HeaderValue,
        csrf: &str,
        keys: &[HistoryKey],
    ) -> Result<(), RequestError>;

    fn clear_history(&self, cookie: &HeaderValue, csrf: &str) -> Result<(), RequestError>;

    fn watch_later_contains(&self, cookie: &HeaderValue, aid: NonZeroU64) -> Result<bool, RequestError>;

    fn delete_watch_later(
        &self,
        cookie: &HeaderValue,
        csrf: &str,
        aids: &[NonZeroU64],
    ) -> Result<(), RequestError>;

    fn clear_watch_later(
        &self,
        cookie: &HeaderValue,
        csrf: &str,
        cleanup: WatchLaterCleanup,
    ) -> Result<(), RequestError>;

    fn transfer_watch_later(
        &self,
        cookie: &HeaderValue,
        csrf: &str,
        aids: &[NonZeroU64],
        destination: NonZeroU64,
        transfer: WatchLaterTransfer,
        uid: NonZeroU64,
    ) -> Result<(), RequestError>;
}

#[derive(Default)]
pub(crate) struct FirstPages {
    history: Mutex<u64>,
    later: Mutex<u64>,
    favorites: AtomicU64,
    folder_writes: Mutex<()>,
}

struct FirstPage<'a> {
    generation: &'a Mutex<u64>,
    snapshot: Snapshot<ListPage>,
    store: &'a dyn SnapshotStore,
}

impl FirstPage<'_> {
    fn invalidate(&self) {
        let mut generation = self.generation.lock().unwrap_or_else(|error| error.into_inner());
        *generation += 1;
        self.snapshot.remove(self.store);
    }

    fn load(
        &self,
        mode: SnapshotLoad,
        fetch: impl FnOnce() -> Result<ListPage, RequestError>,
    ) -> Result<(ListPage, bool), RequestError> {
        let revision = self.store.revision();
        let request = {
            let mut generation = self.generation.lock().unwrap_or_else(|error| error.into_inner());
            let (cached, refresh) = mode.plan(|| self.snapshot.read(self.store));
            if let Some(page) = cached {
                return Ok((page, refresh));
            }
            *generation += 1;
            *generation
        };
        let page = fetch()?;
        let generation = self.generation.lock().unwrap_or_else(|error| error.into_inner());
        if *generation == request {
            self.snapshot.write_at(self.store, revision, &page);
        }
        Ok((page, false))
    }
}

impl Application {
    pub fn favorites_revision(&self) -> u64 {
        self.library_pages.favorites.load(Ordering::Acquire)
    }

    pub fn invalidate_folders(&self, uid: NonZeroU64, folders: &[NonZeroU64]) {
        let _guard = self
            .library_pages
            .folder_writes
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.library_pages.favorites.fetch_add(1, Ordering::AcqRel);
        for &id in folders {
            snapshots::favorite_page(uid, id).remove(self.snapshots());
        }
    }

    pub fn set_video_folders(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
        add: &[NonZeroU64],
        remove: &[NonZeroU64],
    ) -> Result<(), RequestError> {
        self.video_actions().set_video_folders(target, account, add, remove)?;
        self.invalidate_folders(account.mid, &[add, remove].concat());
        Ok(())
    }

    pub fn favorite_folder_head(
        &self,
        account: &VideoAccount<'_>,
        id: NonZeroU64,
        mode: SnapshotLoad,
    ) -> Result<(crate::favorites::FavoritePage, bool), RequestError> {
        use crate::favorites::{FavoriteOrder, FavoriteScope};
        let generation = self.favorites_revision();
        let store = self.snapshots();
        let revision = store.revision();
        let snapshot = snapshots::favorite_page(account.mid, id);
        let (cached, refresh) = mode.plan(|| snapshot.read(store));
        if let Some(page) = cached {
            return Ok((page, refresh));
        }
        let page = self.favorites().favorite_page(
            FavoriteScope::Folder(id),
            "",
            FavoriteOrder::Added,
            1,
            Some(account.cookie),
        )?;
        let _guard = self
            .library_pages
            .folder_writes
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if self.favorites_revision() == generation {
            snapshot.write_at(store, revision, &page);
        }
        Ok((page, false))
    }

    fn history_page(&self, uid: NonZeroU64) -> FirstPage<'_> {
        FirstPage {
            generation: &self.library_pages.history,
            snapshot: snapshots::history(uid),
            store: self.snapshots(),
        }
    }

    fn later_page(&self, uid: NonZeroU64) -> FirstPage<'_> {
        FirstPage {
            generation: &self.library_pages.later,
            snapshot: snapshots::watch_later(uid),
            store: self.snapshots(),
        }
    }

    pub fn library_first_page(
        &self,
        list: List<'_>,
        keyword: &str,
        cookie: &HeaderValue,
        uid: NonZeroU64,
        mode: SnapshotLoad,
    ) -> Result<(ListPage, bool), RequestError> {
        let fetch = || self.library().content_list(list, keyword, None, cookie);
        let page = match list {
            List::History(None) if keyword.is_empty() => self.history_page(uid),
            List::WatchLater(query) if keyword.is_empty() && query == WatchLaterQuery::default() => {
                self.later_page(uid)
            }
            _ => return fetch().map(|page| (page, false)),
        };
        page.load(mode, fetch)
    }

    pub fn invalidate_watch_later(&self, uid: NonZeroU64) {
        self.later_page(uid).invalidate();
    }

    pub fn invalidate_history(&self, uid: NonZeroU64) {
        self.history_page(uid).invalidate();
    }

    pub fn add_watch_later(
        &self,
        uid: NonZeroU64,
        cookie: &HeaderValue,
        csrf: &str,
        id: &VideoId,
    ) -> Result<(), RequestError> {
        self.feed_actions().watch_later(cookie, csrf, id)?;
        self.invalidate_watch_later(uid);
        Ok(())
    }

    pub fn set_watch_later(
        &self,
        id: &crate::links::VideoId,
        aid: Option<NonZeroU64>,
        account: &VideoAccount<'_>,
        add: bool,
    ) -> Result<(), RequestError> {
        let csrf = account.csrf()?;
        let _guard = self
            .watch_later_toggle
            .lock()
            .map_err(|_| RequestError::Unavailable("稍后再看暂不可用。".into()))?;
        if add {
            return self.add_watch_later(account.mid, account.cookie, csrf, id);
        }
        let aid = match (id, aid) {
            (crate::links::VideoId::Av(aid), _) => *aid,
            (_, Some(aid)) => aid,
            _ => self
                .catalog()
                .detail_for_playback(id, Some(account.cookie), true)?
                .aid()
                .ok_or_else(|| RequestError::InvalidResponse("缺少视频编号。".into()))?,
        };
        self.library().delete_watch_later(account.cookie, csrf, &[aid])?;
        self.invalidate_watch_later(account.mid);
        Ok(())
    }

    pub fn toggle_watch_later(
        &self,
        target: &VideoTarget,
        account: &VideoAccount<'_>,
    ) -> Result<WatchLaterChange, RequestError> {
        let csrf = account.csrf()?;
        let _guard = self
            .watch_later_toggle
            .lock()
            .map_err(|_| RequestError::Unavailable("稍后再看暂不可用。".into()))?;
        let library = self.library();
        let change = if library.watch_later_contains(account.cookie, target.aid)? {
            library.delete_watch_later(account.cookie, csrf, &[target.aid])?;
            WatchLaterChange::Removed
        } else {
            self.video_actions().watch_video_later(target, account)?;
            WatchLaterChange::Added
        };
        self.invalidate_watch_later(account.mid);
        Ok(change)
    }
}

#[derive(Clone, Copy)]
pub struct PlaylistStart {
    pub index: usize,
    pub order: Order,
    pub from_beginning: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EpisodeWatchStatus {
    Watched,
    Completed,
}

#[derive(Debug, Default, Eq, PartialEq)]
pub struct EpisodeHistory {
    watched: Vec<Option<EpisodeWatchStatus>>,
    latest: Option<usize>,
}

impl EpisodeHistory {
    pub fn load(
        episodes: &[Episode],
        identity: Identity,
        history: &dyn PlaybackHistory,
        remote: &[RemotePlaybackActivity],
    ) -> HistoryResult<Self> {
        let videos: Vec<_> = episodes.iter().map(|episode| episode.link.id.bvid()).collect();
        let mut occurrences = HashMap::<_, usize>::new();
        for bvid in videos.iter().flatten().map(|id| id.as_ref()) {
            *occurrences.entry(bvid).or_default() += 1;
        }
        let bvids: Vec<_> = occurrences.keys().map(|&bvid| bvid.clone()).collect();
        let activity = history.playback_activity(identity, &bvids)?;
        let mut cloud = HashMap::<_, Vec<_>>::new();
        if matches!(identity, Identity::Saved(_)) {
            for entry in remote {
                cloud.entry(&entry.bvid).or_default().push(entry);
            }
        }
        let mut latest = None;
        let watched = episodes
            .iter()
            .zip(&videos)
            .enumerate()
            .map(|(index, (episode, bvid))| {
                let bvid = bvid.as_deref()?;
                let local = activity.get(bvid).into_iter().flatten().filter_map(|entry| {
                    let matched = match_episode(episode, Some(entry.part), entry.cid).or_else(|| {
                        (entry.cid.is_none()
                            && episode.link.part.is_none()
                            && occurrences.get(bvid) == Some(&1))
                        .then_some(EpisodeMatch::Video)
                    })?;
                    Some(Activity {
                        rank: (entry.watched_at, Some(entry.recency), matched),
                        completed: entry.progress == WatchProgress::Completed,
                    })
                });
                let remote = cloud.get(bvid).into_iter().flatten().filter_map(|entry| {
                    let matched = match_episode(episode, entry.part, entry.cid)?;
                    Some(Activity {
                        rank: (Some(entry.watched_at), None, matched),
                        completed: entry.progress == WatchProgress::Completed,
                    })
                });
                let mut observed = local.max().into_iter().chain(remote.max());
                let rank = observed.clone().map(|entry| entry.rank).max()?;
                if latest.is_none_or(|(previous, _)| rank > previous) {
                    latest = Some((rank, index));
                }
                Some(if observed.any(|entry| entry.completed) {
                    EpisodeWatchStatus::Completed
                } else {
                    EpisodeWatchStatus::Watched
                })
            })
            .collect();
        Ok(Self { watched, latest: latest.map(|(_, index)| index) })
    }

    pub fn latest(&self) -> Option<usize> {
        self.latest
    }

    pub fn status(&self, index: usize) -> Option<EpisodeWatchStatus> {
        self.watched.get(index).copied().flatten()
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
enum EpisodeMatch {
    Video,
    Part,
    Cid,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Activity {
    rank: (Option<DateTime<Utc>>, Option<i64>, EpisodeMatch),
    completed: bool,
}

fn match_episode(
    episode: &Episode,
    part: Option<NonZeroU32>,
    cid: Option<NonZeroU64>,
) -> Option<EpisodeMatch> {
    if let (Some(expected), Some(actual)) = (episode.cid, cid) {
        return (expected == actual).then_some(EpisodeMatch::Cid);
    }
    match (episode.link.part, part) {
        (Some(expected), Some(actual)) if expected == actual => Some(EpisodeMatch::Part),
        (None, _) if episode.cid.is_none() => Some(EpisodeMatch::Video),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ListAction {
    Audio,
    All,
    Continue,
    Reverse,
}

impl ListAction {
    pub fn start(
        self,
        entries: &[Episode],
        resume_with_recency: impl Fn(&Bvid) -> Option<(i64, ResumePoint)>,
    ) -> Option<PlaylistStart> {
        let last = entries.len().checked_sub(1)?;
        let recent = || {
            entries
                .iter()
                .enumerate()
                .filter_map(|(index, episode)| {
                    let (recency, point) = resume_with_recency(episode.link.id.bvid()?.as_ref())?;
                    episode.link.part.is_none_or(|part| part == point.part).then_some((
                        recency,
                        episode.link.part.is_some(),
                        index,
                    ))
                })
                .max_by_key(|&(recency, exact_part, _)| (recency, exact_part))
                .map(|(_, _, index)| index)
        };
        let (index, order, from_beginning) = match self {
            Self::All | Self::Audio => (0, Order::Forward, true),
            Self::Continue => {
                recent()
                    .map(|index| (index, Order::Forward, false))
                    .unwrap_or((0, Order::Forward, true))
            }
            Self::Reverse => (last, Order::Reverse, true),
        };
        Some(PlaylistStart { index, order, from_beginning })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::links::VideoLink;

    #[test]
    fn continue_matches_av_links_to_history_stored_by_bvid() {
        let episode = Episode {
            cover: None,
            link: VideoLink::parse("av170001").unwrap(),
            cid: None,
            title: String::new(),
            duration: None,
        };
        let start = ListAction::Continue
            .start(&[episode], |bvid| {
                (bvid.as_str() == "BV17x411w7KC").then_some((
                    1,
                    ResumePoint {
                        cid: NonZeroU64::MIN,
                        part: NonZeroU32::MIN,
                        position: Duration::from_secs(30),
                    },
                ))
            })
            .unwrap();
        assert!(!start.from_beginning);
    }

    #[test]
    fn reverse_starts_at_the_beginning_of_the_last_episode_without_resuming() {
        let entries = ["BV1xx411c7mD", "BV17x411w7KC"].map(|id| Episode {
            cover: None,
            link: VideoLink::parse(id).unwrap(),
            cid: None,
            title: id.to_owned(),
            duration: None,
        });
        let start = ListAction::Reverse
            .start(&entries, |_| panic!("unexpected history lookup"))
            .unwrap();
        assert_eq!(start.index, entries.len() - 1);
        assert_eq!(start.order, Order::Reverse);
        assert!(start.from_beginning);
        assert!(ListAction::Reverse.start(&[], |_| None).is_none());
    }
}
