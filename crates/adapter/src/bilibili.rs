pub mod accounts;
pub mod article;
mod cache;
pub mod comments;
pub mod danmaku;
pub mod download;
pub mod dynamics;
pub mod favorites;
pub mod feed;
pub mod interactive;
pub mod links;
pub mod list;
pub mod live_browse;
pub mod live_events;
pub mod live_interaction;
pub mod messages;
mod network;
#[cfg(feature = "memory-soak")]
pub(crate) mod soak;
pub mod pgc;
pub mod pgc_browse;
pub mod pgc_reviews;
pub mod search;
pub mod segments;
mod signing;
pub mod space;
pub mod streams;
pub mod subtitles;
pub mod timeline;
mod updates;
pub mod video;
mod watch_sync;

use std::{
    collections::HashSet,
    num::{NonZeroU32, NonZeroU64},
    sync::Arc,
    time::Duration,
};

use reqwest::{
    blocking::Response,
    header::{self, HeaderValue},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::value::RawValue;
use url::Url;

use app_core::CoverSize;
use app_core::network::{NetworkFailure, NetworkPrefs};
pub(crate) use app_core::{
    Collection, Episode, RequestError, SITE, VideoDetail, VideoPart, bili_image_host, https_url,
    image_url, original_image_url,
};

use self::links::{Bvid, VideoId, VideoLink};
use self::network::{HttpError, Request, ResponseRead, Transport};
use self::video::{WireStaff, WireVideoStats};
use app_core::cache::{CacheStats, Kind, ResponseCache};

pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const WEB_ORIGIN: &str = "https://www.bilibili.com";
const API: &str = "https://api.bilibili.com";
const SEARCH_SITE: &str = "https://search.bilibili.com";
const LIVE_SITE: &str = "https://live.bilibili.com";
const LIVE_API: &str = "https://api.live.bilibili.com";
const ALREADY_LIKED: i32 = 65006;

#[derive(Clone, Copy)]
enum Origin {
    Api,
    Web,
    Search,
    Manga,
}

impl Origin {
    fn with_path(self, path: &str) -> Url {
        let origin = match self {
            Self::Api => API,
            Self::Web => SITE,
            Self::Search => SEARCH_SITE,
            Self::Manga => "https://manga.bilibili.com/",
        };
        #[expect(clippy::expect_used, reason = "all origins are fixed, valid HTTPS URLs")]
        let mut url = Url::parse(origin).expect("Bilibili origin");
        url.set_path(path);
        url
    }
}

#[derive(Clone)]
pub(crate) struct Api {
    transport: Transport,
    cache: Arc<dyn ResponseCache>,
    recent_details: Arc<cache::RecentDetails>,
    wbi_keys: Arc<cache::CookieReads<[u8; 64], signing::WbiError>>,
    blocklists: Arc<cache::CookieReads<HashSet<NonZeroU64>, RequestError>>,
}

#[derive(Clone, Copy)]
enum PublicEndpoint {
    VideoDetail,
    Popular,
}

impl PublicEndpoint {
    fn path(self) -> &'static str {
        match self {
            Self::VideoDetail => "/x/web-interface/view",
            Self::Popular => "/x/web-interface/popular",
        }
    }
}

impl app_core::Remote for Api {
    fn configure_guest(&mut self, repositories: Arc<dyn app_core::Repositories>) {
        let api = self.clone();
        let bootstrap = app_core::accounts::GuestBootstrap::default();
        self.transport.guest = Some(Arc::new(move || {
            bootstrap
                .cookie(repositories.as_ref(), |id| api.bootstrap_guest(id))
                .inspect_err(|e| eprintln!("游客会话初始化失败：{e}"))
                .ok()
                .flatten()
        }));
    }

    fn set_network(&self, prefs: &NetworkPrefs) {
        self.transport.set_network(prefs);
    }
}

impl Api {
    pub(super) fn web_post(
        &self,
        endpoint: &str,
        cookie: &HeaderValue,
        csrf: &str,
        fields: impl IntoIterator<Item = (&'static str, String)>,
        params: impl IntoIterator<Item = (&'static str, &'static str)>,
    ) -> Result<(), RequestError> {
        self.web_post_envelope::<serde::de::IgnoredAny>(endpoint, cookie, csrf, fields, params)?
            .checked()
            .map(|_| ())
    }

    fn web_post_envelope<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &str,
        cookie: &HeaderValue,
        csrf: &str,
        fields: impl IntoIterator<Item = (&'static str, String)>,
        params: impl IntoIterator<Item = (&'static str, &'static str)>,
    ) -> Result<Envelope<T>, RequestError> {
        self.web_post_envelope_with_timeout(endpoint, cookie, csrf, fields, params, None)
    }

    fn web_post_envelope_with_timeout<T: serde::de::DeserializeOwned>(
        &self,
        endpoint: &str,
        cookie: &HeaderValue,
        csrf: &str,
        fields: impl IntoIterator<Item = (&'static str, String)>,
        params: impl IntoIterator<Item = (&'static str, &'static str)>,
        timeout: Option<Duration>,
    ) -> Result<Envelope<T>, RequestError> {
        if csrf.is_empty() {
            return Err(RequestError::SignIn("当前登录缺少 CSRF 凭据，请重新登录。".into()));
        }
        let mut request = self
            .transport
            .post(format!("{API}{endpoint}"))
            .header(header::ACCEPT, "application/json")
            .header(header::COOKIE, cookie)
            .header(header::ORIGIN, WEB_ORIGIN)
            .header(header::REFERER, SITE)
            .query_pairs(params);
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let response = request.send_form(fields.into_iter().chain([("csrf", csrf.to_owned())]));
        self.read_envelope(response.map_err(http_error)?)
    }

    pub(crate) fn with_network(prefs: &NetworkPrefs, cache: Arc<dyn ResponseCache>) -> Self {
        Self {
            transport: Transport::new(prefs),
            cache,
            recent_details: Arc::default(),
            wbi_keys: Arc::new(cache::CookieReads::new(signing::WBI_KEY_TTL)),
            blocklists: Arc::new(cache::CookieReads::new(Duration::from_secs(60))),
        }
    }

    fn fetch_cover(&self, url: Option<Url>, size_limit: u64) -> Result<Arc<[u8]>, RequestError> {
        let url = url.ok_or_else(|| RequestError::Unavailable("此视频没有可用的封面。".into()))?;
        self.fetch_asset(url, size_limit, Kind::Image)
    }

    fn fetch_asset(&self, url: Url, size_limit: u64, kind: Kind) -> Result<Arc<[u8]>, RequestError> {
        let public = bili_image_host(&url) && url.query().is_none() && network::public_url(&url);
        let key = cache::key(kind, &url, SITE);
        let generation = if public {
            let (generation, cached) = self.cache.lookup(key);
            if let Some(bytes) = cached
                && self.cache.generation() == generation
            {
                if bytes.len() as u64 > size_limit {
                    return Err(http_error(HttpError::InvalidResponse));
                }
                return Ok(bytes);
            }
            generation
        } else {
            self.cache.generation()
        };
        let (response, bytes) = self
            .transport
            .get(url.clone())
            .header(header::REFERER, SITE)
            .limit(size_limit)
            .asset(generation)
            .map_err(http_error)?;
        if public
            && let Some(expires) = cache::expiry(&response, &url, kind)
            && (kind == Kind::Network || image::guess_format(&bytes).is_ok())
        {
            self.cache.store(generation, key, bytes.clone(), expires);
        }
        Ok(bytes)
    }

    fn public_envelope<T: DeserializeOwned>(
        &self,
        endpoint: PublicEndpoint,
        query: impl IntoIterator<Item = (impl AsRef<str>, impl AsRef<str>)>,
    ) -> Result<Envelope<T>, RequestError> {
        let mut url = Origin::Api.with_path(endpoint.path());
        url.query_pairs_mut().extend_pairs(query);
        let key = cache::key(Kind::Network, &url, SITE);
        let (generation, cached) = self.cache.lookup(key);
        if let Some(bytes) = cached {
            let result = serde_json::from_slice(&bytes)
                .map_err(|error| http_error(error.into()))
                .and_then(Envelope::decode);
            if self.cache.generation() == generation {
                return result;
            }
        }
        let mut request = self
            .transport
            .get(url.clone())
            .header(header::REFERER, SITE)
            .header(header::ACCEPT, "application/json");
        if let PublicEndpoint::Popular = endpoint {
            request = request.no_redirect().header(header::ORIGIN, WEB_ORIGIN);
        }
        let (response, bytes) = request.bytes().map_err(http_error)?;
        if !response.status().is_success() {
            return Err(http_error(HttpError::StatusCode(response.status().as_u16())));
        }
        let expires = cache::expiry(&response, &url, Kind::Network);
        let wire = serde_json::from_slice(&bytes).map_err(|error| http_error(error.into()))?;
        let envelope = Envelope::decode(wire)?;
        self.transport.observe_api_code(response.url(), envelope.code);
        if let Some(expires) = expires
            && envelope.code == 0
            && envelope.data.is_some()
        {
            self.cache.store(generation, key, bytes, expires);
        }
        Ok(envelope)
    }

    fn get<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        referer: &str,
        query: &[(&str, &str)],
        cookie: Option<&HeaderValue>,
    ) -> Result<T, RequestError> {
        self.get_envelope(endpoint, referer, query.iter().copied(), cookie)?
            .into_data()
    }

    fn get_envelope<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        referer: &str,
        query: impl IntoIterator<Item = (impl AsRef<str>, impl AsRef<str>)>,
        cookie: Option<&HeaderValue>,
    ) -> Result<Envelope<T>, RequestError> {
        let request = self.envelope_request(endpoint, referer, query, cookie);
        self.read_envelope(request.call().map_err(http_error)?)
    }

    fn read_envelope<T: DeserializeOwned>(
        &self,
        response: Response,
    ) -> Result<Envelope<T>, RequestError> {
        let url = response.url().clone();
        let envelope = Envelope::read(response)?;
        self.transport.observe_api_code(&url, envelope.code);
        Ok(envelope)
    }

    fn envelope_request(
        &self,
        endpoint: &str,
        referer: &str,
        query: impl IntoIterator<Item = (impl AsRef<str>, impl AsRef<str>)>,
        cookie: Option<&HeaderValue>,
    ) -> Request<'_> {
        let mut request = self
            .transport
            .get(format!("{API}{endpoint}"))
            .query_pairs(query)
            .header("Referer", referer)
            .header("Accept", "application/json");
        if let Some(cookie) = cookie {
            request = request.no_redirect().header(header::COOKIE, cookie);
        }
        request
    }
}

impl app_core::Catalog for Api {
    fn user_agent(&self) -> &'static str {
        USER_AGENT
    }

    fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }

    fn cache_generation(&self) -> u64 {
        self.cache.generation()
    }

    fn clear_cache(&self) {
        self.cache.clear();
        self.transport.invalidate();
        self.recent_details.clear();
        self.wbi_keys.clear();
        self.blocklists.clear();
    }

    fn release_disk_backed_cache(&self) {
        self.cache.release_disk_backed();
    }

    fn set_cache_max_bytes(&self, max_bytes: u64) {
        self.cache.set_max_bytes(max_bytes);
        self.recent_details.clear();
    }

    fn set_persist_enabled(&self, enabled: bool) {
        self.cache.set_persist_enabled(enabled);
        self.transport.invalidate();
        self.recent_details.clear();
    }

    fn detail_for_playback(
        &self,
        id: &VideoId,
        cookie: Option<&HeaderValue>,
        authenticated: bool,
    ) -> Result<VideoDetail, RequestError> {
        self.video_detail(id, cookie, authenticated)?
            .into_video(id, authenticated)
    }
}

impl Api {
    fn video_detail(
        &self,
        id: &VideoId,
        cookie: Option<&HeaderValue>,
        authenticated: bool,
    ) -> Result<Detail, RequestError> {
        let aid;
        let query = match id {
            VideoId::Bv(bvid) => ("bvid", bvid.as_str()),
            VideoId::Av(id) => {
                aid = id.to_string();
                ("aid", aid.as_str())
            }
        };
        if cookie.is_none() && !authenticated {
            return self
                .public_envelope::<Detail>(PublicEndpoint::VideoDetail, [query])?
                .into_data()?
                .checked_id(id);
        }
        let key = cache::DetailKey::new(id, cookie, self.cache.generation(), self.transport.revision());
        let decode = |bytes: &[u8]| {
            let wire = serde_json::from_slice(bytes).map_err(|err| http_error(err.into()))?;
            Envelope::<Detail>::decode(wire)
        };
        if let Some(bytes) = self.recent_details.get(&key) {
            return decode(&bytes)?.into_data();
        }
        let request = self.envelope_request(PublicEndpoint::VideoDetail.path(), SITE, [query], cookie);
        let (response, bytes) = request.no_redirect().bytes().map_err(http_error)?;
        if !response.status().is_success() {
            return Err(http_error(HttpError::StatusCode(response.status().as_u16())));
        }
        let envelope = decode(&bytes)?;
        self.transport.observe_api_code(response.url(), envelope.code);
        let detail = envelope.into_data()?.checked_id(id)?;
        if let Some(expires) = cache::expiry(&response, response.url(), Kind::Network) {
            self.recent_details
                .store(key, expires, bytes, self.cache.stats().max_bytes);
        }
        Ok(detail)
    }
}

impl app_core::Assets for Api {
    fn cover(&self, url: &str) -> Result<Arc<[u8]>, RequestError> {
        self.fetch_cover(cover_url(url), 4 * 1024 * 1024)
    }

    fn sized_cover(&self, url: &str, size: CoverSize) -> Result<Arc<[u8]>, RequestError> {
        let request = sized_cover_url(url, size);
        let limit = 4 * 1024 * 1024;
        if size.is_video()
            && size.width < CoverSize::VIDEO.width
            && let Some(full) = cover_url(url)
            && request.as_ref() != Some(&full)
            && bili_image_host(&full)
            && full.query().is_none()
            && network::public_url(&full)
        {
            let (generation, bytes) = self.cache.lookup(cache::key(Kind::Image, &full, SITE));
            if let Some(bytes) = bytes
                && bytes.len() as u64 <= limit
                && generation == self.cache.generation()
            {
                return Ok(bytes);
            }
        }
        self.fetch_cover(request, limit)
    }

    fn width_cover(&self, url: &str, width: std::num::NonZeroU16) -> Result<Arc<[u8]>, RequestError> {
        let url = original_image_url(url);
        self.fetch_cover(url.map(|url| resize_cover_url(url, &format!("{width}w"))), 4 * 1024 * 1024)
    }

    fn original_cover(&self, url: &str) -> Result<Arc<[u8]>, RequestError> {
        self.fetch_cover(original_image_url(url), 32 * 1024 * 1024)
    }

    fn write_live_photo(&self, url: &Url, output: &mut dyn std::io::Write) -> Result<(), RequestError> {
        let url = https_url(url.as_str())
            .ok_or_else(|| RequestError::Unavailable("无效的 Live Photo 视频链接。".into()))?;
        let mut response = self
            .transport
            .get(url.as_str())
            .independent()
            .header("Referer", SITE)
            .call()
            .map_err(http_error)?;
        if !response.status().is_success() {
            return Err(http_error(HttpError::StatusCode(response.status().as_u16())));
        }
        std::io::copy(&mut response, output)
            .map_err(|error| RequestError::Retryable(error.to_string()))?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct Envelope<T> {
    code: i32,
    message: Option<String>,
    data: Option<T>,
}

impl<T> Envelope<T> {
    fn checked(self) -> Result<Option<T>, RequestError> {
        if self.code == 0 {
            Ok(self.data)
        } else {
            Err(api_error(self.code, self.message))
        }
    }

    fn into_data(self) -> Result<T, RequestError> {
        self.checked()?
            .ok_or_else(|| RequestError::InvalidResponse("哔哩哔哩未返回所需的数据。".into()))
    }
}

impl Envelope<Box<RawValue>> {
    fn read_raw(mut response: Response) -> Result<Self, RequestError> {
        if !response.status().is_success() {
            return Err(http_error(HttpError::StatusCode(response.status().as_u16())));
        }
        response.read_json().map_err(http_error)
    }
}

impl<T: DeserializeOwned> Envelope<T> {
    fn read(response: Response) -> Result<Self, RequestError> {
        Self::decode(Envelope::read_raw(response)?)
    }

    fn decode(Envelope { code, message, data }: Envelope<Box<RawValue>>) -> Result<Self, RequestError> {
        let data = if code == 0 {
            data.map(|data| serde_json::from_str(data.get()))
                .transpose()
                .map_err(|error| http_error(error.into()))?
        } else {
            None
        };
        Ok(Self { code, message, data })
    }
}

#[derive(Deserialize)]
struct Owner {
    name: String,
    mid: Option<NonZeroU64>,
    face: Option<String>,
}

#[derive(Deserialize)]
struct Detail {
    bvid: String,
    aid: Option<u64>,
    title: String,
    owner: Owner,
    pubdate: Option<u64>,
    stat: Option<WireVideoStats>,
    staff: Option<Vec<WireStaff>>,
    argue_info: Option<ArgueInfo>,
    desc: Option<String>,
    pic: Option<String>,
    cid: Option<u64>,
    pages: Option<Vec<Page>>,
    ugc_season: Option<Season>,
    redirect_url: Option<String>,
    rights: Option<Rights>,
    is_chargeable_season: Option<bool>,
    is_upower_exclusive: Option<bool>,
    is_upower_preview: Option<bool>,
}

impl Detail {
    fn checked_id(self, id: &VideoId) -> Result<Self, RequestError> {
        let matches = match id {
            VideoId::Bv(bvid) => self.bvid == bvid.as_str(),
            VideoId::Av(aid) => self.aid == Some(aid.get()),
        };
        matches
            .then_some(self)
            .ok_or_else(|| RequestError::InvalidResponse("哔哩哔哩返回了其他视频的详情。".into()))
    }

    fn into_video(self, id: &VideoId, authenticated: bool) -> Result<VideoDetail, RequestError> {
        let bvid = canonical_bvid(&self.bvid)
            .ok_or_else(|| RequestError::Retryable("哔哩哔哩未返回有效的 BV 号。".into()))?;
        let interactive = self.rights.as_ref().is_some_and(|rights| rights.is_stein_gate != 0);
        let redirected_episode = self.redirected_episode();
        let access = if authenticated {
            self.check_redirect()
        } else {
            self.check_playback()
        };
        let mut pages = self.pages.unwrap_or_default();
        pages.sort_unstable_by_key(|page| page.page);
        let parts = pages
            .chunk_by(|left, right| left.page == right.page)
            .filter_map(|pages| {
                let [page] = pages else { return None };
                let number = NonZeroU32::new(page.page?)?;
                if interactive && number != NonZeroU32::MIN {
                    return None;
                }
                let cid = NonZeroU64::new(page.cid?)?;
                (number != NonZeroU32::MIN || self.cid == page.cid).then(|| VideoPart {
                    number,
                    cid,
                    title: page.part.clone().unwrap_or_default(),
                    duration: page
                        .duration
                        .filter(|&seconds| seconds > 0)
                        .map(std::time::Duration::from_secs),
                })
            })
            .collect();
        let preview = self.is_upower_preview == Some(true)
            || self.rights.as_ref().is_some_and(|rights| rights.ugc_pay_preview != 0);
        let detail = VideoDetail {
            bvid,
            aid: self.aid.and_then(NonZeroU64::new),
            title: self.title,
            owner: self.owner.name,
            owner_id: self.owner.mid,
            owner_avatar: self.owner.face.as_deref().and_then(image_url).map(Into::into),
            published_at: self.pubdate.filter(|value| *value != 0),
            stats: self.stat.map(Into::into),
            staff: self.staff.into_iter().flatten().map(Into::into).collect(),
            warning: self
                .argue_info
                .and_then(|info| info.argue_msg)
                .filter(|message| !message.trim().is_empty())
                .or_else(|| preview.then(|| "该视频为专属视频，仅提供试看。".into())),
            description: self.desc.unwrap_or_default(),
            cover: self.pic.as_deref().and_then(image_url).map(Into::into),
            collection: self.ugc_season.and_then(Season::into_collection),
            interactive,
            redirected_episode,
            parts,
            playback: access,
        };
        if !detail.matches_id(id) {
            return Err(RequestError::Retryable("哔哩哔哩返回了其他视频的详情。".into()));
        }
        Ok(detail)
    }

    fn check_redirect(&self) -> Result<(), &'static str> {
        if self.redirect_url.as_ref().is_some_and(|url| !url.is_empty()) {
            return Err("此视频需要跳转到哔哩哔哩的其他页面。");
        }
        Ok(())
    }

    fn redirected_episode(&self) -> Option<NonZeroU64> {
        let url = https_url(self.redirect_url.as_deref()?)?;
        if url.host_str() != Some("www.bilibili.com") {
            return None;
        }
        url.path()
            .trim_end_matches('/')
            .strip_prefix("/bangumi/play/ep")?
            .parse()
            .ok()
    }

    fn check_playback(&self) -> Result<(), &'static str> {
        self.check_redirect()?;
        let rights = self.rights.as_ref();
        if self.is_upower_preview == Some(true)
            || rights.is_some_and(|rights| rights.ugc_pay_preview != 0)
        {
            return Ok(());
        }
        if self.is_upower_exclusive == Some(true) {
            return Err("此视频为充电专属。");
        }
        if self.is_chargeable_season == Some(true) || rights.is_some_and(Rights::requires_payment) {
            return Err("此视频需要购买或开通会员。");
        }

        Ok(())
    }
}

#[derive(Deserialize)]
struct ArgueInfo {
    argue_msg: Option<String>,
}

#[derive(Deserialize)]
struct Page {
    cid: Option<u64>,
    page: Option<u32>,
    part: Option<String>,
    duration: Option<u64>,
}

#[derive(Deserialize)]
struct Season {
    id: Option<u64>,
    mid: Option<u64>,
    title: Option<String>,
    sections: Option<Vec<Section>>,
}

impl Season {
    fn into_collection(self) -> Option<Collection> {
        let episodes: Vec<_> = self
            .sections?
            .into_iter()
            .flat_map(|section| section.episodes.into_iter().flatten())
            .filter_map(SeasonEpisode::into_episode)
            .collect();
        (!episodes.is_empty()).then(|| Collection {
            id: self.id.and_then(NonZeroU64::new),
            owner: self.mid.and_then(NonZeroU64::new),
            title: self.title.unwrap_or_default(),
            episodes,
        })
    }
}

#[derive(Deserialize)]
struct Section {
    title: Option<String>,
    episodes: Option<Vec<SeasonEpisode>>,
}

#[derive(Deserialize)]
struct SeasonEpisode {
    bvid: Option<String>,
    aid: Option<u64>,
    cid: Option<u64>,
    title: Option<String>,
    page: Option<Page>,
    pages: Option<Vec<Page>>,
    arc: Option<SeasonArchive>,
}

impl SeasonEpisode {
    fn into_episode(self) -> Option<Episode> {
        let id = self
            .bvid
            .as_deref()
            .and_then(canonical_bvid)
            .map(VideoId::Bv)
            .or_else(|| {
                self.aid
                    .and_then(NonZeroU64::new)
                    .or_else(|| self.arc.as_ref()?.aid.and_then(NonZeroU64::new))
                    .map(VideoId::Av)
            })?;
        let page = self
            .page
            .filter(|page| page.page.and_then(NonZeroU32::new).is_some())
            .or_else(|| {
                let cid = NonZeroU64::new(self.cid?)?;
                self.pages?.into_iter().find(|page| page.cid == Some(cid.get()))
            });
        let part = page.as_ref().and_then(|page| page.page).and_then(NonZeroU32::new);
        let cid = page
            .as_ref()
            .map_or(self.cid, |page| page.cid)
            .and_then(NonZeroU64::new);
        let duration = page
            .and_then(|page| page.duration)
            .or_else(|| self.arc.as_ref().and_then(|arc| arc.duration))
            .filter(|&seconds| seconds > 0)
            .map(std::time::Duration::from_secs);
        let cover = self
            .arc
            .as_ref()
            .and_then(|arc| arc.pic.as_deref())
            .and_then(image_url)
            .map(Into::into);
        let title = self
            .title
            .filter(|title| !title.trim().is_empty())
            .or_else(|| self.arc.and_then(|arc| arc.title))
            .unwrap_or_else(|| match &id {
                VideoId::Bv(bvid) => bvid.to_string(),
                VideoId::Av(aid) => format!("av{aid}"),
            });
        Some(Episode {
            cover,
            cid,
            link: VideoLink { id, part, start: None },
            title,
            duration,
        })
    }
}

#[derive(Deserialize)]
struct SeasonArchive {
    aid: Option<u64>,
    title: Option<String>,
    pic: Option<String>,
    duration: Option<u64>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Rights {
    download: Option<u8>,
    pay: u8,
    ugc_pay: u8,
    ugc_pay_preview: u8,
    arc_pay: u8,
    free_watch: u8,
    is_stein_gate: u8,
}

impl Rights {
    fn requires_payment(&self) -> bool {
        self.free_watch == 0 && (self.pay != 0 || self.ugc_pay != 0 || self.arc_pay != 0)
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(untagged)]
enum Flag {
    Boolean(bool),
    Number(u8),
}

impl Flag {
    fn enabled(self) -> bool {
        match self {
            Self::Boolean(value) => value,
            Self::Number(value) => value != 0,
        }
    }
}

fn canonical_bvid(bvid: &str) -> Option<Bvid> {
    Bvid::parse(bvid).filter(|parsed| parsed.as_str() == bvid)
}

fn cover_url(url: &str) -> Option<Url> {
    sized_cover_url(url, CoverSize::VIDEO)
}

fn cover_dimensions(size: CoverSize) -> (u16, u16) {
    const VIDEO_WIDTHS: &[u16] = &[
        96, 112, 128, 144, 160, 176, 192, 224, 256, 288, 320, 384, 448, 512, 576, 640, 704, 768, 864,
        960, 1088, 1216, 1360, 1536,
    ];
    const POSTER_WIDTHS: &[u16] = &[
        96, 108, 120, 144, 168, 192, 216, 240, 288, 336, 360, 432, 504, 576, 648, 720, 816, 912, 1020,
        1152, 1296, 1440, 1536,
    ];
    let (width, height) = (size.width.get(), size.height.get());
    if width < 96 {
        return (width, height);
    }
    let (widths, x, y) = if size.is_video() {
        (VIDEO_WIDTHS, 16, 9)
    } else if (u32::from(width) * 4).abs_diff(u32::from(height) * 3) <= 5 {
        (POSTER_WIDTHS, 3, 4)
    } else {
        return (width, height);
    };
    widths
        .iter()
        .map(|&w| (w, w / x * y))
        .find(|&(w, h)| w >= width && h >= height)
        .unwrap_or((width, height))
}

fn sized_cover_url(url: &str, size: CoverSize) -> Option<Url> {
    let (width, height) = cover_dimensions(size);
    Some(resize_cover_url(image_url(url)?, &format!("{width}w_{height}h_1c")))
}

fn resize_cover_url(mut url: Url, resize: &str) -> Url {
    let path = url.path();
    let path = path
        .split_once('@')
        .and_then(|(original, suffix)| {
            let dimensions = suffix.strip_suffix("_1c.webp")?;
            let (width, height) = dimensions.split_once("w_")?;
            width.parse::<std::num::NonZeroU16>().ok()?;
            height.strip_suffix('h')?.parse::<std::num::NonZeroU16>().ok()?;
            Some(original)
        })
        .unwrap_or(path);
    let is_image = path.ends_with(".jpg")
        || path.ends_with(".jpeg")
        || path.ends_with(".png")
        || path.ends_with(".webp");
    if bili_image_host(&url) && is_image && !path.contains('@') && url.query().is_none() {
        url.set_path(&format!("{path}@{resize}.webp"));
    }
    url
}

fn http_error(error: HttpError) -> RequestError {
    match error {
        HttpError::Cooldown(..) => RequestError::Retryable(error.to_string()),
        HttpError::StatusCode(401) => RequestError::SignIn("请登录或重新登录哔哩哔哩。".into()),
        HttpError::StatusCode(404 | 410 | 451) => {
            RequestError::Unavailable("此内容在哔哩哔哩上不可用。".into())
        }
        HttpError::StatusCode(403) => RequestError::PermissionDenied,
        HttpError::Timeout | HttpError::StatusCode(408 | 504) => {
            RequestError::Network(NetworkFailure::Timeout)
        }
        HttpError::Offline => RequestError::Network(NetworkFailure::Offline),
        HttpError::Transport => RequestError::Network(NetworkFailure::Unreachable),
        HttpError::Cancelled => RequestError::Unavailable(error.to_string()),
        HttpError::InvalidResponse | HttpError::InvalidJson { .. } => {
            RequestError::InvalidResponse("哔哩哔哩返回的数据不完整或格式有误。".into())
        }
        HttpError::StatusCode(_) => RequestError::Retryable("哔哩哔哩接口请求失败，请稍后重试。".into()),
    }
}

fn api_error(code: i32, message: Option<String>) -> RequestError {
    match code {
        -401 => return RequestError::RiskControl,
        -101 => return RequestError::SignIn("请登录或重新登录哔哩哔哩。".into()),
        -111 => return RequestError::Unavailable("操作未完成。".into()),
        -10403 => {
            return RequestError::Unavailable(
                "哔哩哔哩限制了此内容的播放，请在 B 站查看大会员或地区要求。".into(),
            );
        }
        ALREADY_LIKED => return RequestError::Unavailable("已经点过赞啦~".into()),
        -403 => return RequestError::PermissionDenied,
        -404 | 62002 | 62004 | 62012 => return RequestError::Unavailable("此内容不可用".into()),
        60004 => return RequestError::Unavailable("直播间不存在".into()),
        87008 => return RequestError::Unavailable("付费后可观看".into()),
        _ => {}
    }
    if let Some(reason) = network::CooldownReason::from_api_code(code) {
        return RequestError::Retryable(format!("{}，请稍后重试", reason.explanation()));
    }
    let reason = message
        .as_deref()
        .map(str::trim)
        .filter(|message| {
            !message.is_empty()
                && !message.eq_ignore_ascii_case("success")
                && !message.eq_ignore_ascii_case("ok")
        })
        .unwrap_or("请求失败");
    RequestError::Retryable(reason.into())
}

#[cfg(test)]
mod tests {
    use super::{
        CoverSize, Detail, Envelope, HttpError, RequestError, canonical_bvid, http_error,
        links::VideoLink, original_image_url, sized_cover_url,
    };

    #[test]
    fn required_data_distinguishes_invalid_responses_from_platform_rejection() {
        let decode = |json| Envelope::<u64>::decode(serde_json::from_str(json).unwrap());
        assert_eq!(decode(r#"{"code":0,"data":42}"#).unwrap().into_data().unwrap(), 42);
        assert!(
            decode(r#"{"code":0,"data":null}"#)
                .unwrap()
                .checked()
                .unwrap()
                .is_none()
        );
        let missing = decode(r#"{"code":0,"data":null}"#).unwrap().into_data().unwrap_err();
        let malformed = decode(r#"{"code":0,"data":[]}"#).err().unwrap();
        for error in [missing, malformed] {
            assert!(matches!(error, RequestError::InvalidResponse(_)));
            assert!(error.can_retry());
        }
        let denied = decode(r#"{"code":-101,"data":[]}"#).unwrap().into_data().unwrap_err();
        assert!(denied.needs_sign_in());
        assert!(!denied.can_retry());
    }

    #[test]
    fn risk_control_does_not_prompt_for_login() {
        let wire =
            serde_json::from_str(r#"{"code":-401,"message":"非法访问","data":{"v_voucher":"private"}}"#)
                .unwrap();
        let error = Envelope::<u64>::decode(wire).unwrap().into_data().unwrap_err();
        assert!(!error.needs_sign_in());
        assert!(!error.can_retry());
        assert!(error.to_string().contains("安全验证"));
    }

    #[test]
    fn network_failures_and_permission_denials_have_distinct_retry_paths() {
        use super::NetworkFailure;
        assert!(matches!(
            http_error(HttpError::Offline),
            RequestError::Network(NetworkFailure::Offline)
        ));
        assert!(matches!(
            http_error(HttpError::Timeout),
            RequestError::Network(NetworkFailure::Timeout)
        ));
        assert!(matches!(http_error(HttpError::StatusCode(503)), RequestError::Retryable(_)));
        assert!(http_error(HttpError::StatusCode(401)).needs_sign_in());
        for error in [http_error(HttpError::StatusCode(403)), super::api_error(-403, None)] {
            assert!(matches!(error, RequestError::PermissionDenied));
            assert!(!error.can_retry());
            assert!(!error.needs_sign_in());
        }
    }

    #[test]
    fn request_validation_rejection_does_not_require_sign_in() {
        let error = Envelope::<u64>::decode(
            serde_json::from_str(r#"{"code":-111,"message":"csrf check failed"}"#).unwrap(),
        )
        .unwrap()
        .checked()
        .unwrap_err();
        assert!(!error.needs_sign_in(), "{error:?}");
        assert!(!error.can_retry(), "{error:?}");
        assert_eq!(error.to_string(), "操作未完成。");
    }

    #[test]
    fn duplicate_like_shows_friendly_feedback_without_the_api_error_code() {
        let error = Envelope::<u64>::decode(
            serde_json::from_str(r#"{"code":65006,"message":"重复点赞（65006）"}"#).unwrap(),
        )
        .unwrap()
        .checked()
        .unwrap_err();
        assert_eq!(error.to_string(), "已经点过赞啦~");
    }

    #[test]
    fn request_errors_prefer_actionable_reasons() {
        for message in [None, Some(" "), Some("Success"), Some("OK")] {
            assert_eq!(super::api_error(12345, message.map(str::to_owned)).to_string(), "请求失败");
        }
        let paid = super::api_error(87008, Some("付费观看".into()));
        assert!(!paid.can_retry());
        assert_eq!(paid.to_string(), "付费后可观看");
        let limited = super::api_error(-429, Some("too many requests".into()));
        assert!(limited.can_retry());
        assert_eq!(limited.to_string(), "请求过于频繁，请稍后重试");
    }

    #[test]
    fn generic_request_errors_do_not_add_status_codes_to_user_messages() {
        let error = Envelope::<u64>::decode(
            serde_json::from_str(r#"{"code":12345,"message":"服务暂不可用"}"#).unwrap(),
        )
        .unwrap()
        .checked()
        .unwrap_err();
        assert_eq!(error.to_string(), "服务暂不可用");
        assert_eq!(
            http_error(HttpError::StatusCode(503)).to_string(),
            "哔哩哔哩接口请求失败，请稍后重试。"
        );
    }

    #[test]
    fn playback_restriction_shows_guidance_without_the_api_error_code() {
        for json in [
            r#"{"code":-10403}"#,
            r#"{"code":-10403,"message":"播放受限（-10403）"}"#,
        ] {
            let error = Envelope::<u64>::decode(serde_json::from_str(json).unwrap())
                .unwrap()
                .into_data()
                .unwrap_err();
            assert!(matches!(error, RequestError::Unavailable(_)), "{error:?}");
            assert_eq!(
                error.to_string(),
                "哔哩哔哩限制了此内容的播放，请在 B 站查看大会员或地区要求。"
            );
        }
    }

    fn cover_size(width: u16, height: u16) -> CoverSize {
        CoverSize {
            width: width.try_into().unwrap(),
            height: height.try_into().unwrap(),
        }
    }

    #[test]
    fn nearby_cover_sizes_share_cdn_requests_without_changing_crops() {
        let cover = "//i0.hdslb.com/cover.jpg";
        let request = |width, height| sized_cover_url(cover, cover_size(width, height)).unwrap();
        for (width, height) in [(384, 512), (398, 529), (423, 564), (432, 576)] {
            assert_eq!(request(width, height).path(), "/cover.jpg@432w_576h_1c.webp");
        }
        assert_ne!(request(433, 577), request(432, 576));
        assert_eq!(request(433, 244), request(434, 244));
        assert_eq!(request(192, 109), request(193, 109));
        assert_eq!(request(575, 323), request(576, 324));
        assert_eq!(request(612, 345), request(640, 360));
        assert_eq!(request(384, 384).path(), "/cover.jpg@384w_384h_1c.webp");
        assert_eq!(request(384, 480).path(), "/cover.jpg@384w_480h_1c.webp");
    }

    #[test]
    fn display_sizes_replace_prior_cover_crops_without_rewriting_other_transforms() {
        let cover = "//i0.hdslb.com/cover.jpg@300w_400h_1c.webp";
        assert_eq!(
            sized_cover_url(cover, cover_size(240, 320)).unwrap().as_str(),
            "https://i0.hdslb.com/cover.jpg@240w_320h_1c.webp"
        );
        for url in [
            "https://i0.hdslb.com/cover.jpg@300w_400h_1c.webp?token=fixture",
            "https://example.com/cover.jpg@300w_400h_1c.webp",
            "https://i0.hdslb.com/cover.jpg@other.webp",
        ] {
            assert_eq!(sized_cover_url(url, cover_size(240, 320)).unwrap().as_str(), url);
        }
    }

    #[test]
    fn uses_the_original_bilibili_image_for_cover_exports() {
        assert_eq!(
            original_image_url("//i0.hdslb.com/bfs/archive/cover.jpg@640w_360h_1c.webp")
                .unwrap()
                .as_str(),
            "https://i0.hdslb.com/bfs/archive/cover.jpg"
        );
        for url in [
            "https://i0.hdslb.com/bfs/archive/cover.jpg@640w.webp?token=fixture",
            "https://example.com/cover.jpg@640w.webp",
        ] {
            assert_eq!(original_image_url(url).unwrap().as_str(), url);
        }
    }

    fn detail() -> serde_json::Value {
        serde_json::json!({
            "aid": 64831882,
            "bvid": "BV1B7411m7LV",
            "title": "多 P 投稿",
            "owner": {"name": "UP 主"},
            "cid": 11,
            "pages": [{"page": 1, "cid": 11}, {"page": 2, "cid": 22}]
        })
    }

    #[test]
    fn api_requires_a_canonical_bvid() {
        assert!(canonical_bvid("BV1B7411m7LV").is_some());
        for invalid in ["bV1B7411m7LV", "BV1B7411m7L", "BV1B7411m7L-"] {
            assert!(canonical_bvid(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn matches_requested_ids_and_selects_the_requested_part() {
        let examples = [
            ("BV1B7411m7LV", 1, 11),
            ("https://www.bilibili.com/video/av64831882?p=2", 2, 22),
        ];
        for (link, number, cid) in examples {
            let link = VideoLink::parse(link).unwrap();
            let data: Detail = serde_json::from_value(detail()).unwrap();
            let video = data.into_video(&link.id, false).unwrap();
            assert_eq!(video.bvid.as_str(), "BV1B7411m7LV");
            let part = video.part(link.part).unwrap();
            assert_eq!(part.number.get(), number);
            assert_eq!(part.cid.get(), cid);
        }

        for link in ["av1", "BV1Q541167Qg"] {
            let link = VideoLink::parse(link).unwrap();
            let data: Detail = serde_json::from_value(detail()).unwrap();
            assert!(matches!(
                data.into_video(&link.id, false),
                Err(RequestError::Retryable(message)) if message.contains("其他视频")
            ));
        }
    }

    #[test]
    fn interactive_video_can_play_its_root() {
        let link = VideoLink::parse("BV1B7411m7LV").unwrap();
        let mut data = detail();
        data["rights"] = serde_json::json!({"is_stein_gate": 1});
        let data: Detail = serde_json::from_value(data).unwrap();
        let video = data.into_video(&link.id, false).unwrap();
        assert!(video.interactive);
        assert_eq!(video.part(link.part).unwrap().cid.get(), 11);
        assert_eq!(video.parts().len(), 1);
    }

    #[test]
    fn explicit_parts_respect_video_restrictions() {
        let link = VideoLink::parse("https://www.bilibili.com/video/BV1B7411m7LV?p=2").unwrap();
        let mut data = detail();
        data["rights"] = serde_json::json!({"ugc_pay": 1});
        let data: Detail = serde_json::from_value(data).unwrap();
        let video = data.into_video(&link.id, false).unwrap();
        assert!(matches!(video.part(link.part), Err(message) if message.contains("购买")));
        assert_eq!(video.parts().iter().map(|part| part.cid.get()).collect::<Vec<_>>(), [11, 22]);
    }

    #[test]
    fn unavailable_parts_do_not_fall_back_to_the_first_part() {
        let link = VideoLink::parse("https://www.bilibili.com/video/BV1B7411m7LV?p=3").unwrap();
        let data: Detail = serde_json::from_value(detail()).unwrap();
        let video = data.into_video(&link.id, false).unwrap();
        assert!(matches!(
            video.part(link.part),
            Err(message) if message.contains("第 3 P")
        ));
    }

    #[test]
    fn keeps_only_unambiguous_parts_in_part_number_order() {
        let link = VideoLink::parse("BV1B7411m7LV").unwrap();
        let mut data = detail();
        data["pages"] = serde_json::json!([
            {"page": 4, "cid": 44, "part": "结尾"},
            {"page": 1, "cid": 99},
            {"page": 3, "cid": 0},
            {"page": 2, "cid": 22},
            {"page": 3, "cid": 33}
        ]);
        let data: Detail = serde_json::from_value(data).unwrap();
        let video = data.into_video(&link.id, false).unwrap();

        assert!(video.part(None).is_err());
        assert_eq!(
            video
                .parts()
                .iter()
                .map(|part| (part.number.get(), part.cid.get()))
                .collect::<Vec<_>>(),
            [(2, 22), (4, 44)]
        );
        assert_eq!(video.parts()[1].title, "结尾");
    }

    #[test]
    fn flattens_collection_sections_and_preserves_the_target_part() {
        let link = VideoLink::parse("BV1B7411m7LV").unwrap();
        let mut data = detail();
        data["ugc_season"] = serde_json::json!({
            "title": "实况合集",
            "sections": [
                {"episodes": [
                    {"bvid": "BV1B7411m7LV", "title": "前篇", "cid": 22,
                     "page": {"page": 1}, "pages": [{"page": 2, "cid": 22}]},
                    {"bvid": "无效", "title": "失效"}
                ]},
                {"episodes": [
                    {"aid": 64831882, "title": "后篇", "cid": 22,
                     "pages": [{"page": 1, "cid": 11}, {"page": 2, "cid": 22}]},
                    {"bvid": "BV1Q541167Qg", "arc": {"title": "附录", "pic": "//i0.hdslb.com/bfs/archive/extra.jpg"}}
                ]}
            ]
        });
        let data: Detail = serde_json::from_value(data).unwrap();
        let collection = data.into_video(&link.id, false).unwrap().collection.unwrap();

        assert_eq!(collection.title, "实况合集");
        let episodes = collection.episodes;
        assert_eq!(
            episodes[2].cover.as_deref(),
            Some("https://i0.hdslb.com/bfs/archive/extra.jpg")
        );
        assert_eq!(
            episodes
                .iter()
                .map(|episode| episode.title.as_str())
                .collect::<Vec<_>>(),
            ["前篇", "后篇", "附录"]
        );
        assert_eq!(
            episodes[0].link,
            VideoLink::parse("https://www.bilibili.com/video/BV1B7411m7LV?p=1").unwrap()
        );
        assert_eq!(
            episodes[1].link,
            VideoLink::parse("https://www.bilibili.com/video/av64831882?p=2").unwrap()
        );
        assert_eq!(episodes[2].link, VideoLink::parse("BV1Q541167Qg").unwrap());
    }
}
