pub mod accounts;
pub mod article;
pub mod backup;
pub mod cache;
pub mod cast;
mod catalog;
pub mod comments;
pub mod danmaku;
pub mod download;
pub mod dynamics;
pub mod favorites;
pub mod feed;
pub mod history;
pub mod interactive;
pub mod links;
pub mod list;
pub mod live_browse;
pub mod live_events;
pub mod live_interaction;
pub mod messages;
pub mod network;
pub mod offline;
pub mod pgc;
pub mod pgc_browse;
pub mod pgc_reviews;
pub mod search;
pub mod segments;
pub mod sessions;
pub mod snapshots;
pub mod space;
pub mod streams;
pub mod subtitles;
pub mod system_media;
pub mod timeline;
pub mod updates;
pub mod video;
pub mod watch_sync;

pub use catalog::{
    Assets, Catalog, Collection, CoverSize, Episode, RequestError, VideoCard, VideoDetail, VideoPart,
    bili_image_host, https_url, image_url, original_image_url,
};
pub use network::{NetworkPrefs, ProxyUrl};
pub use sessions::Sessions;

pub const SITE: &str = "https://www.bilibili.com/";

use std::sync::{Arc, Mutex};

pub trait Remote:
    catalog::Catalog
    + article::Articles
    + comments::Comments
    + download::OfflineDownloads
    + dynamics::DynamicRead
    + dynamics::DynamicWrite
    + dynamics::DynamicReactions
    + dynamics::DynamicAttachments
    + favorites::Favorites
    + favorites::FavoriteCategories
    + feed::Feeds
    + feed::FeedActions
    + links::LinkResolver
    + list::Library
    + live_browse::LiveDirectory
    + live_events::LiveEvents
    + pgc::Seasons
    + pgc_browse::SeasonDirectory
    + pgc_reviews::Reviews
    + search::Search
    + segments::Segments
    + streams::StreamsPort
    + subtitles::Subtitles
    + timeline::Timeline
    + video::VideoActions
    + video::VideoInsights
    + watch_sync::WatchRemote
    + accounts::auth::Authentication
    + danmaku::DanmakuService
    + interactive::InteractiveVideo
    + sessions::Sessions
    + cast::Casting
    + updates::Updates
    + Send
    + Sync
{
    fn set_network(&self, prefs: &NetworkPrefs);
    fn configure_guest(&mut self, repositories: Arc<dyn Repositories>);
}

pub trait Repositories: Send + Sync {
    fn accounts(&self) -> Result<Box<dyn accounts::Accounts>, String>;
    fn history(&self) -> Result<Box<dyn history::History>, String>;
}

#[derive(Clone)]
pub struct Application {
    remote: Arc<dyn Remote>,
    repositories: Arc<dyn Repositories>,
    backup: Arc<dyn backup::BackupTransfer>,
    offline: Arc<dyn offline::OfflineFiles>,
    bandwidth: Arc<offline::DownloadBandwidth>,
    snapshots: Arc<dyn snapshots::SnapshotStore>,
    vod_routes: Arc<Mutex<streams::RouteHistory>>,
    watch_later_toggle: Arc<Mutex<()>>,
    library_pages: Arc<list::FirstPages>,
}

impl Application {
    pub fn new(
        mut remote: impl Remote + 'static,
        repositories: impl Repositories + 'static,
        backup: impl backup::BackupTransfer + 'static,
        offline: impl offline::OfflineFiles + 'static,
    ) -> Self {
        let repositories = Arc::new(repositories);
        remote.configure_guest(repositories.clone());
        Self {
            remote: Arc::new(remote),
            repositories,
            backup: Arc::new(backup),
            offline: Arc::new(offline),
            bandwidth: Arc::default(),
            snapshots: Arc::new(snapshots::NoSnapshots),
            vod_routes: Arc::default(),
            watch_later_toggle: Arc::default(),
            library_pages: Arc::default(),
        }
    }

    pub fn with_snapshots(mut self, snapshots: impl snapshots::SnapshotStore + 'static) -> Self {
        self.snapshots = Arc::new(snapshots);
        self
    }

    pub fn snapshots(&self) -> &dyn snapshots::SnapshotStore {
        self.snapshots.as_ref()
    }

    pub fn accounts(&self) -> Result<Box<dyn accounts::Accounts>, String> {
        self.repositories.accounts()
    }

    pub fn history(&self) -> Result<Box<dyn history::History>, String> {
        self.repositories.history()
    }

    pub fn catalog(&self) -> &dyn catalog::Catalog {
        self.remote.as_ref()
    }

    pub fn articles(&self) -> &dyn article::Articles {
        self.remote.as_ref()
    }

    pub fn comments(&self) -> &dyn comments::Comments {
        self.remote.as_ref()
    }

    pub fn downloads(&self) -> &dyn download::Downloads {
        self.remote.as_ref()
    }

    pub fn dynamic_feed(&self) -> &dyn dynamics::DynamicRead {
        self.remote.as_ref()
    }

    pub fn dynamic_write(&self) -> &dyn dynamics::DynamicWrite {
        self.remote.as_ref()
    }

    pub fn dynamic_reactions(&self) -> &dyn dynamics::DynamicReactions {
        self.remote.as_ref()
    }

    pub fn dynamic_attachments(&self) -> &dyn dynamics::DynamicAttachments {
        self.remote.as_ref()
    }

    pub fn favorites(&self) -> &dyn favorites::Favorites {
        self.remote.as_ref()
    }

    pub fn favorite_categories(&self) -> &dyn favorites::FavoriteCategories {
        self.remote.as_ref()
    }

    pub fn feeds(&self) -> &dyn feed::Feeds {
        self.remote.as_ref()
    }

    pub fn feed_actions(&self) -> &dyn feed::FeedActions {
        self.remote.as_ref()
    }

    pub fn links(&self) -> &dyn links::LinkResolver {
        self.remote.as_ref()
    }

    pub fn library(&self) -> &dyn list::Library {
        self.remote.as_ref()
    }

    pub fn live_directory(&self) -> &dyn live_browse::LiveDirectory {
        self.remote.as_ref()
    }

    pub fn live_events(&self) -> &dyn live_events::LiveEvents {
        self.remote.as_ref()
    }

    pub fn seasons(&self) -> &dyn pgc::Seasons {
        self.remote.as_ref()
    }

    pub fn season_directory(&self) -> &dyn pgc_browse::SeasonDirectory {
        self.remote.as_ref()
    }

    pub fn reviews(&self) -> &dyn pgc_reviews::Reviews {
        self.remote.as_ref()
    }

    pub fn search(&self) -> &dyn search::Search {
        self.remote.as_ref()
    }

    pub fn segments(&self) -> &dyn segments::Segments {
        self.remote.as_ref()
    }

    pub fn streams(&self) -> &dyn streams::StreamsPort {
        self.remote.as_ref()
    }

    pub fn subtitles(&self) -> &dyn subtitles::Subtitles {
        self.remote.as_ref()
    }

    pub fn timeline(&self) -> &dyn timeline::Timeline {
        self.remote.as_ref()
    }

    pub fn video_actions(&self) -> &dyn video::VideoActions {
        self.remote.as_ref()
    }

    pub fn video_insights(&self) -> &dyn video::VideoInsights {
        self.remote.as_ref()
    }

    pub fn authentication(&self) -> &dyn accounts::auth::Authentication {
        self.remote.as_ref()
    }

    pub fn danmaku(&self) -> &dyn danmaku::DanmakuService {
        self.remote.as_ref()
    }

    pub fn interactive(&self) -> &dyn interactive::InteractiveVideo {
        self.remote.as_ref()
    }

    pub fn casting(&self) -> &dyn cast::Casting {
        self.remote.as_ref()
    }

    pub fn set_network(&self, prefs: &NetworkPrefs) {
        self.remote.set_network(prefs);
    }

    pub fn updates(&self) -> &dyn updates::Updates {
        self.remote.as_ref()
    }
}
