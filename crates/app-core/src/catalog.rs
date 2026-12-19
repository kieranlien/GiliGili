use crate::{
    cache::CacheStats,
    links::{Bvid, VideoId, VideoLink},
    video::{Staff, VideoStats, VideoTarget},
};
use http::HeaderValue;
use std::{
    fmt,
    sync::Arc,
    num::{NonZeroU16, NonZeroU32, NonZeroU64},
    time::Duration,
};
use url::Url;
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct VideoCard {
    pub bvid: Bvid,
    pub title: String,
    pub owner: String,
    pub owner_id: Option<NonZeroU64>,
    pub cover: Option<String>,
    pub duration: Option<Duration>,
    pub views: Option<u64>,
}

#[derive(Clone)]
pub struct VideoDetail {
    pub bvid: Bvid,
    pub aid: Option<NonZeroU64>,
    pub title: String,
    pub owner: String,
    pub owner_id: Option<NonZeroU64>,
    pub owner_avatar: Option<String>,
    pub published_at: Option<u64>,
    pub stats: Option<VideoStats>,
    pub staff: Vec<Staff>,
    pub warning: Option<String>,
    pub description: String,
    pub cover: Option<String>,
    pub collection: Option<Collection>,
    pub interactive: bool,
    pub redirected_episode: Option<NonZeroU64>,
    pub parts: Vec<VideoPart>,
    pub playback: Result<(), &'static str>,
}

#[derive(Clone)]
pub struct VideoPart {
    pub number: NonZeroU32,
    pub cid: NonZeroU64,
    pub title: String,
    pub duration: Option<Duration>,
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Episode {
    pub cover: Option<String>,
    pub link: VideoLink,
    pub cid: Option<NonZeroU64>,
    pub title: String,
    pub duration: Option<Duration>,
}

impl Episode {
    pub fn playback_link(&self, from_beginning: bool) -> VideoLink {
        let mut link = self.link.clone();
        if from_beginning {
            link.start = Some(std::time::Duration::ZERO);
        }
        link
    }
}

#[derive(Clone)]
pub struct Collection {
    pub id: Option<NonZeroU64>,
    pub owner: Option<NonZeroU64>,
    pub title: String,
    pub episodes: Vec<Episode>,
}

impl VideoDetail {
    pub fn aid(&self) -> Option<NonZeroU64> {
        self.aid
    }

    pub fn target(&self) -> Option<VideoTarget> {
        Some(VideoTarget { aid: self.aid()?, bvid: self.bvid.clone() })
    }

    pub fn matches_id(&self, id: &VideoId) -> bool {
        match id {
            VideoId::Bv(bvid) => bvid == &self.bvid,
            VideoId::Av(aid) => Some(*aid) == self.aid,
        }
    }

    pub fn parts(&self) -> &[VideoPart] {
        &self.parts
    }

    pub fn part(&self, requested: Option<NonZeroU32>) -> Result<&VideoPart, String> {
        self.playback.map_err(str::to_owned)?;
        let number = requested.unwrap_or(NonZeroU32::MIN);
        self.parts
            .iter()
            .find(|part| part.number == number)
            .ok_or_else(|| match requested {
                Some(number) => format!("此视频没有可播放的第 {number} P。"),
                None => "哔哩哔哩未提供可播放的分 P。".into(),
            })
    }
}

#[derive(Clone, Debug)]
pub enum RequestError {
    Network(crate::network::NetworkFailure),
    PermissionDenied,
    RiskControl,
    Retryable(String),
    InvalidResponse(String),
    Unavailable(String),
    SignIn(String),
    PlaybackRestricted(crate::streams::PlaybackRestriction),
}

impl RequestError {
    pub fn diagnostic(&self) -> &'static str {
        match self {
            Self::Network(reason) => reason.explanation(),
            Self::PermissionDenied => "权限不足",
            Self::RiskControl => "请求被风控拦截",
            Self::Retryable(_) => "请求失败",
            Self::InvalidResponse(_) => "响应格式有误",
            Self::Unavailable(_) | Self::PlaybackRestricted(_) => "内容不可用",
            Self::SignIn(_) => "需要登录",
        }
    }

    pub fn can_retry(&self) -> bool {
        matches!(self, Self::Network(_) | Self::Retryable(_) | Self::InvalidResponse(_))
    }

    pub fn needs_sign_in(&self) -> bool {
        matches!(self, Self::SignIn(_))
    }
}

impl fmt::Display for RequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Network(failure) => f.write_str(failure.explanation()),
            Self::RiskControl => f.write_str("B 站拦截了本次请求，可能需要安全验证。"),
            Self::PermissionDenied => f.write_str("没有权限访问此内容。"),
            Self::Retryable(message)
            | Self::InvalidResponse(message)
            | Self::Unavailable(message)
            | Self::SignIn(message) => f.write_str(message),
            Self::PlaybackRestricted(restriction) => f.write_str(restriction.explanation()),
        }
    }
}

impl std::error::Error for RequestError {}

pub fn https_url(url: &str) -> Option<Url> {
    let url = Url::parse(url).ok()?;
    (url.scheme() == "https"
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

pub fn image_url(url: &str) -> Option<Url> {
    if url.starts_with("//") {
        https_url(&format!("https:{url}"))
    } else if let Some(path) = url.strip_prefix("http://") {
        https_url(&format!("https://{path}"))
    } else {
        https_url(url)
    }
}

pub fn original_image_url(address: &str) -> Option<Url> {
    let mut url = image_url(address)?;
    if bili_image_host(&url)
        && url.query().is_none()
        && let Some((path, _)) = url.path().split_once('@')
    {
        let path = path.to_owned();
        url.set_path(&path);
    }
    Some(url)
}

pub fn bili_image_host(url: &Url) -> bool {
    url.host_str()
        .is_some_and(|host| host == "hdslb.com" || host.ends_with(".hdslb.com"))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CoverSize {
    pub width: NonZeroU16,
    pub height: NonZeroU16,
}

impl CoverSize {
    pub const VIDEO: Self = Self {
        width: NonZeroU16::new(640).unwrap(),
        height: NonZeroU16::new(360).unwrap(),
    };

    pub fn is_video(self) -> bool {
        let width = u32::from(self.width.get());
        let height = u32::from(self.height.get());
        (width * 9).abs_diff(height * 16) <= 16
    }

    pub fn rgba_bytes(self) -> usize {
        usize::from(self.width.get())
            .saturating_mul(usize::from(self.height.get()))
            .saturating_mul(4)
    }

    pub fn satisfies(self, requested: Self) -> bool {
        let matches = |cached: NonZeroU16, requested: NonZeroU16| {
            (requested.get()..=requested.get().saturating_add(1)).contains(&cached.get())
        };
        matches(self.width, requested.width) && matches(self.height, requested.height)
    }
}

pub trait Assets {
    fn cover(&self, url: &str) -> Result<Arc<[u8]>, RequestError>;
    fn sized_cover(&self, url: &str, size: CoverSize) -> Result<Arc<[u8]>, RequestError>;
    fn width_cover(&self, url: &str, width: NonZeroU16) -> Result<Arc<[u8]>, RequestError>;
    fn original_cover(&self, url: &str) -> Result<Arc<[u8]>, RequestError>;
    fn write_live_photo(&self, url: &Url, output: &mut dyn std::io::Write) -> Result<(), RequestError>;
}

pub trait Catalog: Assets {
    fn detail_for_playback(
        &self,
        id: &VideoId,
        cookie: Option<&HeaderValue>,
        authenticated: bool,
    ) -> Result<VideoDetail, RequestError>;
    fn cache_stats(&self) -> CacheStats;
    fn cache_generation(&self) -> u64;
    fn clear_cache(&self);
    fn release_disk_backed_cache(&self);
    fn set_cache_max_bytes(&self, max_bytes: u64);
    fn set_persist_enabled(&self, enabled: bool);
    fn user_agent(&self) -> &'static str;
}
