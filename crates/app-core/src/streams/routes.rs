use std::time::{Duration, Instant};

use media_core::{
    playback::{CdnEndpoint, PlaybackInfo},
    source::Media,
};
use url::{Origin, Url};

use super::{Selection, StreamCatalog};
use crate::Application;

const ROUTE_MEMORY: Duration = Duration::from_secs(120);

#[derive(Default)]
pub(crate) struct RouteHistory {
    video: Option<RouteSuccess>,
    audio: Option<RouteSuccess>,
}

struct RouteSuccess {
    endpoint: String,
    origin: Origin,
    confirmed: Instant,
}

#[derive(Default)]
pub(super) struct RecentRoutes<'a> {
    pub(super) video: Option<&'a Origin>,
    pub(super) audio: Option<&'a Origin>,
}

#[derive(Default)]
pub(super) struct RouteOrder<'a> {
    pub(super) preferred: Option<&'a str>,
    pub(super) recent: Option<&'a Origin>,
    pub(super) affinity: Option<&'a str>,
}

impl Application {
    pub fn vod_media(
        &self,
        catalog: &StreamCatalog,
        selection: Selection,
        host: Option<&str>,
        audio_only: bool,
    ) -> Media {
        let Ok(routes) = self.vod_routes.lock() else {
            return catalog.media(selection, host, audio_only);
        };
        catalog.media_with_routes(selection, host, audio_only, routes.recent(Instant::now()))
    }

    pub fn remember_vod_routes(&self, info: &PlaybackInfo) {
        if let Ok(mut routes) = self.vod_routes.lock() {
            routes.observe(info, Instant::now());
        }
    }
}

impl RouteHistory {
    fn observe(&mut self, info: &PlaybackInfo, now: Instant) {
        RouteSuccess::record(&mut self.video, info.video_cdn.as_ref(), now);
        RouteSuccess::record(&mut self.audio, info.audio_cdn.as_ref(), now);
    }

    fn recent(&self, now: Instant) -> RecentRoutes<'_> {
        RecentRoutes {
            video: self.video.as_ref().and_then(|route| route.recent(now)),
            audio: self.audio.as_ref().and_then(|route| route.recent(now)),
        }
    }
}

impl RouteSuccess {
    fn recent(&self, now: Instant) -> Option<&Origin> {
        (now.saturating_duration_since(self.confirmed) < ROUTE_MEMORY).then_some(&self.origin)
    }

    fn record(slot: &mut Option<Self>, endpoint: Option<&CdnEndpoint>, now: Instant) {
        let Some(endpoint) = endpoint else { return };
        if let Some(current) = slot.as_mut().filter(|current| current.endpoint == endpoint.url) {
            current.confirmed = now;
            return;
        }
        if let Ok(url) = Url::parse(&endpoint.url)
            && matches!(url.scheme(), "http" | "https")
            && url.has_host()
        {
            *slot = Some(Self {
                endpoint: endpoint.url.clone(),
                origin: url.origin(),
                confirmed: now,
            });
        }
    }
}

pub fn is_pcdn_host(host: &str) -> bool {
    host.starts_with("xy") || host.contains("mcdn") || host.starts_with("b-")
}

impl RouteOrder<'_> {
    pub(super) fn key(&self, url: &str) -> (bool, bool, bool, bool) {
        let url = Url::parse(url).ok();
        let host = url.as_ref().and_then(Url::host_str);
        (
            self.preferred.is_some_and(|preferred| host != Some(preferred)),
            host.is_some_and(is_pcdn_host),
            self.recent
                .is_some_and(|recent| url.as_ref().is_none_or(|url| &url.origin() != recent)),
            self.affinity.is_some_and(|affinity| host != Some(affinity)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streams::{
        AudioQuality, AudioTrack, AudioTranslation, PlaybackAccess, VideoQuality, VideoSource,
    };

    #[test]
    fn automatic_routes_keep_edge_nodes_last_even_after_success() {
        let edge = "https://xy123.mcdn.bilivideo.cn/v";
        let peer = "https://b-peer.bilivideo.com/v";
        let cloud = "https://upos-sz-mirrorali.bilivideo.com/v";
        let ordinary = "https://cn-example.bilivideo.com/v";
        let recent = Url::parse(edge).unwrap().origin();
        let mut urls = [edge, ordinary, peer, cloud];
        let order = RouteOrder {
            recent: Some(&recent),
            affinity: Some("b-peer.bilivideo.com"),
            ..Default::default()
        };
        urls.sort_by_cached_key(|url| order.key(url));
        assert_eq!(urls, [ordinary, cloud, edge, peer]);
        let manual = RouteOrder { preferred: Some("b-peer.bilivideo.com"), ..order };
        urls.sort_by_cached_key(|url| manual.key(url));
        assert_eq!(urls, [peer, ordinary, cloud, edge]);
    }

    #[test]
    fn promotes_recent_video_and_audio_origins_independently() {
        let video = "https://video.example/video";
        let other_port = "https://backup.example/video";
        let video_backup = "https://backup.example:8443/video";
        let audio = "https://video.example/audio";
        let audio_backup = "https://audio.example/audio";
        let endpoint = |host: &str, url: &str| CdnEndpoint { host: host.into(), url: url.into() };
        let mut catalog = StreamCatalog {
            volume: None,
            video: Vec::new(),
            audio: vec![AudioTrack {
                key: None,
                quality: AudioQuality::Kbps192.code(),
                label: String::new(),
                bitrate_bps: None,
                urls: vec![audio.into(), audio_backup.into()],
            }],
            translations: Vec::new(),
            translation: AudioTranslation::Off,
            access: PlaybackAccess::Full,
            advertised_formats: Vec::new(),
            account_uid: None,
            pgc_segments: Vec::new(),
            resume_position: None,
            referer: crate::SITE.into(),
        };
        catalog.add_video(
            VideoQuality::P1080.code(),
            String::new(),
            None,
            VideoSource {
                segments: vec![vec![video.into(), other_port.into(), video_backup.into()]],
                separate_audio: true,
            },
        );
        let now = Instant::now();
        let mut history = RouteHistory::default();
        history.observe(
            &PlaybackInfo {
                video_cdn: Some(endpoint("backup.example", video_backup)),
                audio_cdn: Some(endpoint("audio.example", audio_backup)),
                ..PlaybackInfo::default()
            },
            now,
        );
        let selection = Selection { video: 0, audio: Some(0) };
        let recent = catalog.media_with_routes(selection, None, false, history.recent(now));
        assert_eq!(recent.candidates[0].url, video_backup);
        assert_eq!(recent.candidates[0].audio.as_ref().unwrap().primary, audio_backup);
        let manual =
            catalog.media_with_routes(selection, Some("video.example"), false, history.recent(now));
        assert_eq!(manual.candidates[0].url, video);
        assert_eq!(manual.candidates[0].audio.as_ref().unwrap().primary, audio_backup);
        let expired =
            catalog.media_with_routes(selection, None, false, history.recent(now + ROUTE_MEMORY));
        assert_eq!(expired.candidates[0].url, video);
        assert_eq!(expired.candidates[0].audio.as_ref().unwrap().primary, audio);
    }
}
