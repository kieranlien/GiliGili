use crate::{
    accounts::Identity,
    comments::{Source, Subject, SubjectKind},
    links::{Bvid, CommentAnchor, VideoId, VideoLink},
    messages::ConversationId,
};
use chrono::{DateTime, Utc};
use media_core::playback::{PlayerOptions, SEEK_SECONDS};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::{
    num::{NonZeroU32, NonZeroU64},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use url::Url;

mod watched;
mod sent;
pub use sent::SentComments;

pub use watched::{
    LocalFileVersion, WatchedCoverage, WatchedHistory, WatchedKey, WatchedMedia, WatchedRevision,
    WatchedSave,
};

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct PlaybackSettings {
    pub seek_seconds: i32,
}

impl Default for PlaybackSettings {
    fn default() -> Self {
        Self { seek_seconds: SEEK_SECONDS }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResumePoint {
    pub cid: NonZeroU64,
    pub part: NonZeroU32,
    pub position: Duration,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WatchProgress {
    At(Duration),
    Completed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PlaybackActivity {
    pub part: NonZeroU32,
    pub cid: Option<NonZeroU64>,
    pub recency: i64,
    pub watched_at: Option<DateTime<Utc>>,
    pub progress: WatchProgress,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemotePlaybackActivity {
    pub bvid: Bvid,
    pub part: Option<NonZeroU32>,
    pub cid: Option<NonZeroU64>,
    pub watched_at: DateTime<Utc>,
    pub progress: WatchProgress,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WatchPoint {
    pub cid: NonZeroU64,
    pub progress: WatchProgress,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalWatch {
    pub point: WatchPoint,
    pub part: NonZeroU32,
}

impl LocalWatch {
    pub fn resume_point(self) -> Option<ResumePoint> {
        let WatchProgress::At(position) = self.point.progress else {
            return None;
        };
        (!position.is_zero()).then_some(ResumePoint { cid: self.point.cid, part: self.part, position })
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AccountResume {
    pub local: Option<LocalWatch>,
    pub last_synced: Option<WatchPoint>,
}

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchHint {
    Suggestions,
    Hot,
    Discovery,
    Default,
}

impl SearchHint {
    pub const ALL: [Self; 4] = [Self::Suggestions, Self::Hot, Self::Discovery, Self::Default];
}

#[derive(Deserialize, Serialize)]
pub struct SentComment {
    pub id: NonZeroU64,
    pub link: String,
    pub message: String,
    pub created_at: u64,
}

pub fn sent_comment_anchors(
    links: &[String],
    subject: Subject,
    content_url: &Url,
) -> Vec<CommentAnchor> {
    let source = Source::from_url(content_url);
    let video = VideoLink::parse(content_url.as_str()).map(|link| link.id);
    let canonical_bvid = Bvid::from_aid(subject.oid).map(VideoId::Bv);
    links
        .iter()
        .filter_map(|link| {
            let url = Url::parse(link).ok()?;
            let same = (url.host_str() == content_url.host_str()
                && url.path().trim_end_matches('/') == content_url.path().trim_end_matches('/'))
                || source.is_some_and(|source| Source::from_url(&url) == Some(source))
                || (subject.kind == SubjectKind::Video
                    && VideoLink::parse(link).is_some_and(|link| {
                        video.as_ref() == Some(&link.id)
                            || canonical_bvid.as_ref() == Some(&link.id)
                            || link.id == VideoId::Av(subject.oid)
                    }));
            same.then(|| CommentAnchor::parse(&url)).flatten()
        })
        .collect()
}

#[derive(Deserialize, Serialize)]
pub struct BlockedAuthor {
    pub uid: NonZeroU64,
    name: String,
}

impl BlockedAuthor {
    pub fn new(uid: NonZeroU64, name: String) -> Self {
        Self { uid, name }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn label(&self) -> String {
        if self.name.is_empty() {
            format!("UID {}", self.uid)
        } else {
            format!("{} · UID {}", self.name, self.uid)
        }
    }
}

pub type HistoryResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

pub trait CommentHistory {
    fn record_sent_comment(&self, account: NonZeroU64, entry: &SentComment) -> HistoryResult<()>;
    fn sent_comment_links(&self, account: NonZeroU64) -> HistoryResult<Vec<String>>;
    fn blocked_authors(&self) -> HistoryResult<Vec<BlockedAuthor>>;
    fn block_author(&self, uid: NonZeroU64, name: &str) -> HistoryResult<()>;
    fn import_blocked_authors(&self, uids: &BTreeSet<NonZeroU64>) -> HistoryResult<usize>;
    fn unblock_author(&self, uid: NonZeroU64) -> HistoryResult<()>;
    fn unblock_authors(&self, uids: &BTreeSet<NonZeroU64>) -> HistoryResult<usize>;
}

pub trait PlayerPreferences {
    fn player_options(&self) -> HistoryResult<PlayerOptions>;
    fn set_player_options(&self, options: &PlayerOptions) -> HistoryResult<()>;
}

pub trait PlaybackHistory {
    fn save_metadata(&self, detail: &crate::VideoDetail, part: NonZeroU32) -> HistoryResult<()>;
    fn guest_history(
        &self,
        keyword: &str,
        before: Option<NonZeroU64>,
    ) -> HistoryResult<crate::list::ListPage>;
    fn delete_guest_history(&self, keys: Option<&[crate::list::HistoryKey]>) -> HistoryResult<()>;
    fn playback_settings(&self) -> HistoryResult<PlaybackSettings>;
    fn set_playback_settings(&self, settings: PlaybackSettings) -> HistoryResult<()>;
    fn resume(&self, identity: Identity, bvid: &Bvid) -> HistoryResult<Option<(i64, ResumePoint)>>;
    fn playback_activity(
        &self,
        identity: Identity,
        bvids: &[Bvid],
    ) -> HistoryResult<HashMap<Bvid, Vec<PlaybackActivity>>>;
    fn save_resume(&self, bvid: &Bvid, point: ResumePoint) -> HistoryResult<()>;
    fn save_guest_completion(&self, bvid: &Bvid, cid: NonZeroU64, part: NonZeroU32)
    -> HistoryResult<()>;
    fn clear_resume(&self, bvid: &Bvid, cid: NonZeroU64) -> HistoryResult<()>;
    fn account_resume(&self, uid: NonZeroU64, bvid: &Bvid) -> HistoryResult<AccountResume>;
    fn save_account_resume(&self, uid: NonZeroU64, bvid: &Bvid, watch: LocalWatch) -> HistoryResult<()>;
    fn save_synced_resume(&self, uid: NonZeroU64, bvid: &Bvid, point: WatchPoint) -> HistoryResult<()>;
}

pub trait SearchRecords {
    fn search_history(&self, limit: u32) -> HistoryResult<Vec<String>>;
    fn record_search(&self, term: &str) -> HistoryResult<()>;
    fn remove_search(&self, term: &str) -> HistoryResult<()>;
    fn clear_search_history(&self) -> HistoryResult<()>;
    fn search_recording_enabled(&self) -> HistoryResult<bool>;
    fn set_search_recording_enabled(&self, enabled: bool) -> HistoryResult<()>;
    fn search_hint_visible(&self, hint: SearchHint) -> HistoryResult<bool>;
    fn set_search_hint_visible(&self, hint: SearchHint, visible: bool) -> HistoryResult<()>;
    fn search_blocked_users(&self) -> HistoryResult<Vec<NonZeroU64>>;
    fn set_search_user_blocked(&self, uid: NonZeroU64, blocked: bool) -> HistoryResult<()>;
}

pub trait MessageHistory {
    fn deleted_messages(
        &self,
        account: NonZeroU64,
        conversation: ConversationId,
    ) -> HistoryResult<HashSet<NonZeroU64>>;

    fn delete_message(
        &self,
        account: NonZeroU64,
        conversation: ConversationId,
        key: NonZeroU64,
    ) -> HistoryResult<()>;
}

pub trait History:
    CommentHistory
    + PlayerPreferences
    + PlaybackHistory
    + WatchedHistory
    + SearchRecords
    + MessageHistory
    + Send
{
}
