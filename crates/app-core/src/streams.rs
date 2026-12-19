mod live;
mod preview;
mod quality;
mod routes;

use std::{collections::HashSet, num::NonZeroU64, sync::Arc, time::Duration};

use http::HeaderValue;
use media_core::source::{AudioCandidates, AudioResourceKey, Media, MediaCandidate};
use serde::{Deserialize, Serialize};
use url::Url;

pub use live::{LiveArea, LiveRoom, LiveRoomInfo, LiveStream};
pub use preview::{VideoPreview, PreviewTarget, PreviewProgress};
pub use quality::{AudioQualityPreference, LiveQualityPreference, VideoQualityPreference};
pub use routes::is_pcdn_host;
pub(crate) use routes::RouteHistory;
use routes::{RecentRoutes, RouteOrder};

use crate::{
    RequestError, accounts::PlaybackAccount, links::Bvid, pgc::PlaybackEpisode, segments::PgcSegment,
};

macro_rules! qualities {
    ($name:ident, $default:ident, {$($variant:ident = $code:literal => $label:literal),+ $(,)?}) => {
        #[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
        #[repr(u32)]
        pub enum $name {
            $($variant = $code),+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub const fn code(self) -> u32 {
                self as u32
            }

            pub const fn label(self) -> &'static str {
                match self {
                    $(Self::$variant => $label),+
                }
            }

            pub const fn from_code(code: u32) -> Option<Self> {
                match code {
                    $($code => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::$default
            }
        }
    };
}

qualities!(VideoQuality, P720, {
    HdrVivid = 129 => "HDR Vivid",
    P8k = 127 => "8K 超高清",
    DolbyVision = 126 => "杜比视界",
    Hdr = 125 => "HDR 真彩",
    P4k = 120 => "4K 超清",
    P1080p60 = 116 => "1080P 60 帧",
    P1080High = 112 => "1080P 高码率",
    SuperResolution = 100 => "智能修复",
    P1080 = 80 => "1080P 高清",
    P720p60 = 74 => "720P 60 帧",
    P720 = 64 => "720P 准高清",
    P480 = 32 => "480P 标清",
    P360 = 16 => "360P 流畅",
    P240 = 6 => "240P 极速",
});

qualities!(AudioQuality, Kbps192, {
    HiRes = 30251 => "Hi-Res",
    Dolby30255 = 30255 => "杜比全景声",
    Dolby = 30250 => "杜比全景声",
    Kbps192 = 30280 => "192 kbps",
    Kbps132 = 30232 => "132 kbps",
    Kbps64 = 30216 => "64 kbps",
});

qualities!(Codec, Avc, {
    Avc = 7 => "AVC",
    Hevc = 12 => "HEVC",
    Av1 = 13 => "AV1",
});

impl Codec {
    pub const fn preference_order(self) -> [Self; 3] {
        match self {
            Self::Av1 => [Self::Av1, Self::Hevc, Self::Avc],
            Self::Hevc => [Self::Hevc, Self::Avc, Self::Av1],
            Self::Avc => [Self::Avc, Self::Hevc, Self::Av1],
        }
    }
}

qualities!(LiveQuality, Original, {
    Dolby = 30000 => "杜比",
    Original4k = 25000 => "4K 原画",
    Ultra4k = 20000 => "4K",
    Ultra2k = 15000 => "2K",
    Original = 10000 => "原画",
    BluRay = 400 => "蓝光",
    UltraHd = 250 => "超清",
    Hd = 150 => "高清",
    Fluent = 80 => "流畅",
});

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlaybackRestriction {
    Membership,
    EarlyAccess,
    Purchase,
    Region,
    Unspecified,
}

impl PlaybackRestriction {
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Membership => "此分集需要大会员。",
            Self::EarlyAccess => "此分集为大会员抢先看。",
            Self::Purchase => "此分集需要单独购买。",
            Self::Region => "此分集在当前地区不可播放。",
            Self::Unspecified => "哔哩哔哩限制了此内容的播放。",
        }
    }

    pub fn specific_or(self, fallback: Option<Self>) -> Self {
        match self {
            Self::Unspecified => fallback.unwrap_or(self),
            _ => self,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PlaybackAccess {
    #[default]
    Full,
    Preview {
        restriction: PlaybackRestriction,
        limit: Option<Duration>,
    },
}

impl PlaybackAccess {
    fn for_episode(self, known: Option<PlaybackRestriction>) -> Result<Self, RequestError> {
        let Self::Preview { restriction, limit } = self else {
            return Ok(self);
        };
        if restriction == PlaybackRestriction::Region || known == Some(PlaybackRestriction::Region) {
            return Err(RequestError::PlaybackRestricted(PlaybackRestriction::Region));
        }
        Ok(Self::Preview { restriction: restriction.specific_or(known), limit })
    }

    pub fn start_position(self, position: Option<Duration>) -> Option<Duration> {
        match self {
            Self::Preview { limit: Some(limit), .. } => position.filter(|&position| position < limit),
            _ => position,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum QualityAvailability {
    Playable,
    Membership,
    SignIn,
    Unavailable,
}

pub struct VideoFormat {
    pub quality: u32,
    pub label: String,
    pub availability: QualityAvailability,
}

pub struct QualityOption<'a> {
    pub quality: u32,
    pub label: &'a str,
    pub availability: QualityAvailability,
}

pub struct StreamCatalog {
    pub volume: Option<media_core::source::TrackVolume>,
    pub video: Vec<VideoTrack>,
    pub audio: Vec<AudioTrack>,
    pub translations: Vec<TranslationLanguage>,
    pub translation: AudioTranslation,
    pub access: PlaybackAccess,
    pub advertised_formats: Vec<VideoFormat>,
    pub account_uid: Option<NonZeroU64>,
    pub pgc_segments: Vec<PgcSegment>,
    pub resume_position: Option<std::time::Duration>,
    pub referer: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
#[serde(transparent)]
pub struct TranslationCode(String);

impl TranslationCode {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AudioTranslation {
    Off,
    Language(TranslationCode),
}

impl AudioTranslation {
    pub fn query_value(&self) -> &str {
        match self {
            Self::Off => "",
            Self::Language(code) => &code.0,
        }
    }

    pub fn from_code(code: Option<TranslationCode>) -> Self {
        code.filter(|code| !code.0.is_empty()).map_or(Self::Off, Self::Language)
    }
}

pub struct TranslationLanguage {
    pub code: TranslationCode,
    pub label: String,
    pub automatic: bool,
}

pub struct StreamOptions<'a> {
    pub guest_1080: bool,
    pub authenticated: bool,
    pub cookie: Option<&'a HeaderValue>,
    pub translation: Option<&'a AudioTranslation>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct CatalogRequest {
    pub bvid: Bvid,
    pub cid: NonZeroU64,
    pub episode: Option<PlaybackEpisode>,
    pub episode_restriction: Option<PlaybackRestriction>,
    pub account: PlaybackAccount,
    pub translation: Option<AudioTranslation>,
}

impl CatalogRequest {
    pub fn fetch(&self, streams: &dyn StreamsPort) -> Result<StreamCatalog, RequestError> {
        let mut catalog = streams.stream_catalog(
            &self.bvid,
            self.cid,
            self.episode,
            StreamOptions {
                guest_1080: true,
                authenticated: self.account.authenticated,
                cookie: self.account.cookie.as_ref(),
                translation: self.translation.as_ref(),
            },
        )?;
        catalog.access = catalog.access.for_episode(self.episode_restriction)?;
        catalog.account_uid = self.account.uid;
        Ok(catalog)
    }
}

pub struct VideoTrack {
    pub quality: u32,
    pub label: String,
    pub codec: Option<Codec>,
    pub separate_audio: bool,
    sources: Vec<VideoSource>,
}

pub struct AudioTrack {
    pub key: Option<AudioResourceKey>,
    pub quality: u32,
    pub label: String,
    pub bitrate_bps: Option<NonZeroU64>,
    pub urls: Vec<String>,
}

pub struct VideoSource {
    pub segments: Vec<Vec<String>>,
    pub separate_audio: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Selection {
    pub video: usize,
    pub audio: Option<usize>,
}

pub struct CdnMeasurement {
    pub latency: Duration,
    pub bytes_per_second: u64,
}

#[derive(Clone)]
pub struct CdnEndpoint {
    pub host: String,
    pub url: String,
    pub referer: String,
}

impl StreamCatalog {
    pub fn video_qualities(&self) -> Vec<QualityOption<'_>> {
        let mut seen = HashSet::new();
        let mut options: Vec<_> = self
            .video
            .iter()
            .filter(|track| seen.insert(track.quality))
            .map(|track| QualityOption {
                quality: track.quality,
                label: &track.label,
                availability: QualityAvailability::Playable,
            })
            .collect();
        options.extend(
            self.advertised_formats
                .iter()
                .filter(|format| seen.insert(format.quality))
                .map(|format| QualityOption {
                    quality: format.quality,
                    label: &format.label,
                    availability: format.availability,
                }),
        );
        options.sort_by_key(|option| std::cmp::Reverse(option.quality));
        options
    }

    pub fn default_selection(
        &self,
        video: VideoQualityPreference,
        audio: AudioQualityPreference,
        codecs: &[Codec],
    ) -> Selection {
        let video = match video {
            VideoQualityPreference::Automatic => self.highest_video(codecs),
            VideoQualityPreference::Fixed(video) => self
                .video
                .iter()
                .enumerate()
                .min_by_key(|(_, track)| {
                    (quality_distance(track.quality, video.code()), codec_rank(track.codec, codecs))
                })
                .map(|(index, _)| index),
        }
        .unwrap_or(0);
        Selection { video, audio: self.audio_selection(audio) }
    }

    pub fn audio_selection(&self, preference: AudioQualityPreference) -> Option<usize> {
        let tracks = self.audio.iter().enumerate();
        if let AudioQualityPreference::Fixed(quality) = preference {
            if let Some(index) = self.audio.iter().position(|track| track.quality == quality) {
                return Some(index);
            }
            let preferred = audio_rank(quality);
            if preferred != 0 {
                return tracks
                    .min_by_key(|(_, track)| {
                        let rank = audio_rank(track.quality);
                        (rank == 0, quality_distance(rank, preferred))
                    })
                    .map(|(index, _)| index);
            }
        }
        tracks
            .min_by_key(|(_, track)| std::cmp::Reverse(audio_rank(track.quality)))
            .map(|(index, _)| index)
    }

    pub fn highest_video(&self, codecs: &[Codec]) -> Option<usize> {
        let quality = self.video.iter().map(|track| track.quality).max()?;
        self.video_for_quality(quality, None, codecs)
    }

    pub fn lower_video(&self, selection: Selection, codecs: &[Codec]) -> Option<usize> {
        let current = self.video.get(selection.video)?;
        let quality = self
            .video
            .iter()
            .map(|track| track.quality)
            .filter(|&quality| quality < current.quality)
            .max()?;
        self.video_for_quality(quality, current.codec, codecs)
    }

    pub fn video_for_quality(
        &self,
        quality: u32,
        preferred_codec: Option<Codec>,
        codecs: &[Codec],
    ) -> Option<usize> {
        self.video
            .iter()
            .enumerate()
            .filter(|(_, track)| track.quality == quality)
            .min_by_key(|(_, track)| {
                (
                    preferred_codec.is_some() && track.codec != preferred_codec,
                    codec_rank(track.codec, codecs),
                )
            })
            .map(|(index, _)| index)
    }

    pub fn media(&self, selection: Selection, host: Option<&str>, audio_only: bool) -> Media {
        self.media_with_routes(selection, host, audio_only, RecentRoutes::default())
    }

    fn media_with_routes(
        &self,
        selection: Selection,
        host: Option<&str>,
        audio_only: bool,
        recent: RecentRoutes<'_>,
    ) -> Media {
        let audio = selection.audio.and_then(|index| self.audio.get(index));
        let mut candidates = Vec::new();
        if let Some(audio) = audio.filter(|_| audio_only) {
            let order = RouteOrder {
                preferred: host,
                recent: recent.audio,
                ..RouteOrder::default()
            };
            let mut urls = audio.urls.clone();
            urls.sort_by_cached_key(|url| order.key(url));
            candidates.extend(urls.into_iter().map(|url| MediaCandidate { url, audio: None }));
        } else if let Some(video) = self.video.get(selection.video) {
            let mut video_urls: Vec<_> = video
                .sources
                .iter()
                .flat_map(|source| source.urls().map(|(first, url)| (first, url, source.separate_audio)))
                .collect();
            let order = RouteOrder {
                preferred: host,
                recent: recent.video,
                ..RouteOrder::default()
            };
            video_urls.sort_by_cached_key(|(first, _, _)| order.key(first));
            let audio_host = video_urls
                .iter()
                .find(|(_, _, separate_audio)| *separate_audio)
                .and_then(|(first, _, _)| url_host(first));
            let audio = audio.and_then(|track| {
                let order = RouteOrder {
                    recent: recent.audio,
                    affinity: audio_host.as_deref(),
                    ..RouteOrder::default()
                };
                let mut urls = track.urls.clone();
                urls.sort_by_cached_key(|url| order.key(url));
                let mut urls = urls.into_iter();
                Some(Arc::new(AudioCandidates { primary: urls.next()?, backups: urls.collect() }))
            });
            candidates.extend(video_urls.into_iter().map(|(_, url, separate_audio)| MediaCandidate {
                url,
                audio: audio.as_ref().filter(|_| separate_audio).cloned(),
            }));
        }
        Media {
            audio_key: audio
                .filter(|_| audio_only || candidates.first().is_some_and(|c| c.audio.is_some()))
                .and_then(|track| track.key.clone()),
            volume: self.volume.clone(),
            candidates,
            referer: self.referer.clone(),
        }
    }

    pub fn cdn_hosts(&self, selection: Selection) -> Vec<String> {
        self.cdn_probes(selection)
            .into_iter()
            .map(|endpoint| endpoint.host)
            .collect()
    }

    pub fn cdn_probes(&self, selection: Selection) -> Vec<CdnEndpoint> {
        let mut endpoints = cdn_endpoints(
            self.video
                .get(selection.video)
                .into_iter()
                .flat_map(|track| &track.sources)
                .flat_map(|source| source.segments.first().into_iter().flatten()),
            &self.referer,
        );
        endpoints.sort_by_key(|endpoint| is_pcdn_host(&endpoint.host));
        endpoints
    }

    pub fn add_video(&mut self, quality: u32, label: String, codec: Option<Codec>, source: VideoSource) {
        if let Some(track) = self
            .video
            .iter_mut()
            .find(|track| track.quality == quality && track.codec == codec)
        {
            track.separate_audio |= source.separate_audio;
            if !track
                .sources
                .iter()
                .any(|existing| existing.segments == source.segments)
            {
                track.sources.push(source);
            }
        } else {
            self.video.push(VideoTrack {
                quality,
                label,
                codec,
                separate_audio: source.separate_audio,
                sources: vec![source],
            });
        }
    }
}

impl VideoSource {
    fn urls(&self) -> impl Iterator<Item = (&String, String)> {
        self.segments.first().into_iter().flatten().map(|first| {
            if self.segments.len() == 1 {
                return (first, first.clone());
            }
            let mut edl = String::from("edl://");
            let first_host = url_host(first);
            let order = RouteOrder {
                preferred: first_host.as_deref(),
                ..RouteOrder::default()
            };
            for (index, url) in std::iter::once(first)
                .chain(
                    self.segments
                        .iter()
                        .skip(1)
                        .filter_map(|segment| segment.iter().min_by_key(|url| order.key(url))),
                )
                .enumerate()
            {
                if index != 0 {
                    edl.push(';');
                }
                edl.push_str(&format!("%{}%{url}", url.len()));
            }
            (first, edl)
        })
    }
}

fn url_host(url: &str) -> Option<String> {
    Url::parse(url).ok()?.host_str().map(str::to_owned)
}

fn cdn_endpoints<'a>(urls: impl IntoIterator<Item = &'a String>, referer: &str) -> Vec<CdnEndpoint> {
    let mut seen = HashSet::new();
    urls.into_iter()
        .filter_map(|url| {
            let host = url_host(url)?;
            seen.insert(host.clone()).then(|| CdnEndpoint {
                host,
                url: url.clone(),
                referer: referer.to_owned(),
            })
        })
        .collect()
}

fn codec_rank(codec: Option<Codec>, codecs: &[Codec]) -> usize {
    codec
        .and_then(|codec| codecs.iter().position(|&item| item == codec))
        .unwrap_or(usize::MAX)
}

pub fn quality_distance(current: u32, preferred: u32) -> (bool, u32) {
    (current > preferred, current.abs_diff(preferred))
}

pub fn audio_rank(code: u32) -> u32 {
    AudioQuality::ALL
        .iter()
        .rev()
        .position(|quality| quality.code() == code)
        .map_or(0, |index| index as u32 + 1)
}

pub trait StreamsPort {
    fn stream_catalog(
        &self,
        bvid: &Bvid,
        cid: NonZeroU64,
        episode: Option<PlaybackEpisode>,
        options: StreamOptions<'_>,
    ) -> Result<StreamCatalog, RequestError>;

    fn probe_cdn(&self, endpoint: &CdnEndpoint) -> Result<CdnMeasurement, RequestError>;

    fn cdn_latency(&self, endpoint: &CdnEndpoint) -> Result<Duration, RequestError>;

    fn live_room(
        &self,
        room: NonZeroU64,
        quality: Option<u32>,
        audio_only: bool,
        cookie: Option<&HeaderValue>,
    ) -> Result<LiveRoom, RequestError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_authorized_track_overrides_the_same_advertised_format() {
        let mut catalog = StreamCatalog {
            volume: None,
            video: vec![],
            audio: vec![],
            translations: vec![],
            translation: AudioTranslation::Off,
            access: PlaybackAccess::Full,
            advertised_formats: vec![
                VideoFormat {
                    quality: 120,
                    label: "4K".into(),
                    availability: QualityAvailability::Membership,
                },
                VideoFormat {
                    quality: 116,
                    label: "1080P 60".into(),
                    availability: QualityAvailability::Membership,
                },
            ],
            account_uid: None,
            pgc_segments: vec![],
            resume_position: None,
            referer: String::new(),
        };
        catalog.add_video(
            120,
            "4K".into(),
            Some(Codec::Hevc),
            VideoSource {
                segments: vec![vec!["https://cdn.example/4k".into()]],
                separate_audio: false,
            },
        );
        let options = catalog.video_qualities();
        assert_eq!(
            options
                .iter()
                .map(|option| (option.quality, option.availability))
                .collect::<Vec<_>>(),
            [
                (120, QualityAvailability::Playable),
                (116, QualityAvailability::Membership)
            ]
        );
        assert!(catalog.video_for_quality(116, None, &[]).is_none());
    }

    #[test]
    fn a_preview_does_not_resume_at_or_beyond_its_cutoff() {
        let position = |seconds| Some(Duration::from_secs(seconds));
        let access = PlaybackAccess::Preview {
            restriction: PlaybackRestriction::Membership,
            limit: position(180),
        };
        assert_eq!(access.start_position(position(179)), position(179));
        assert_eq!(access.start_position(position(180)), None);
        assert_eq!(access.start_position(position(300)), None);
        assert_eq!(PlaybackAccess::Full.start_position(position(300)), position(300));
    }

    #[test]
    fn a_reported_region_block_rejects_an_ambiguous_episode_preview() {
        let preview = PlaybackAccess::Preview {
            restriction: PlaybackRestriction::Unspecified,
            limit: Some(Duration::from_secs(180)),
        };
        assert!(matches!(
            preview.for_episode(Some(PlaybackRestriction::Region)),
            Err(RequestError::PlaybackRestricted(PlaybackRestriction::Region))
        ));
        assert!(matches!(
            preview.for_episode(Some(PlaybackRestriction::EarlyAccess)),
            Ok(PlaybackAccess::Preview { restriction: PlaybackRestriction::EarlyAccess, .. })
        ));
    }

    #[test]
    fn default_audio_chooses_the_best_available_track() {
        let mut catalog = StreamCatalog {
            volume: None,
            video: vec![],
            audio: [
                AudioQuality::Kbps192.code(),
                AudioQuality::Dolby.code(),
                AudioQuality::Kbps64.code(),
                AudioQuality::HiRes.code(),
                u32::MAX,
            ]
            .into_iter()
            .map(|quality| AudioTrack {
                key: None,
                quality,
                label: String::new(),
                bitrate_bps: None,
                urls: vec![],
            })
            .collect(),
            translations: vec![],
            translation: AudioTranslation::Off,
            access: PlaybackAccess::Full,
            advertised_formats: vec![],
            account_uid: None,
            pgc_segments: vec![],
            resume_position: None,
            referer: String::new(),
        };
        let selected = |catalog: &StreamCatalog| {
            let index = catalog
                .default_selection(
                    VideoQualityPreference::Automatic,
                    AudioQualityPreference::default(),
                    &[],
                )
                .audio?;
            Some(catalog.audio[index].quality)
        };
        assert_eq!(selected(&catalog), Some(AudioQuality::HiRes.code()));
        assert_eq!(
            catalog.audio_selection(AudioQualityPreference::Fixed(AudioQuality::Kbps64.code())),
            Some(2),
        );
        assert_eq!(catalog.audio_selection(AudioQualityPreference::Fixed(u32::MAX)), Some(4),);
        catalog
            .audio
            .retain(|track| track.quality != AudioQuality::HiRes.code());
        assert_eq!(selected(&catalog), Some(AudioQuality::Dolby.code()));
        catalog
            .audio
            .retain(|track| track.quality == AudioQuality::Kbps64.code());
        assert_eq!(selected(&catalog), Some(AudioQuality::Kbps64.code()));
        catalog.audio.clear();
        assert_eq!(selected(&catalog), None);
    }

    #[test]
    fn codec_presets_rank_every_codec_with_the_preferred_one_first() {
        for codec in Codec::ALL {
            let order = codec.preference_order();
            assert_eq!(order.first(), Some(codec));
            assert_eq!(order.len(), Codec::ALL.len());
            assert!(Codec::ALL.iter().all(|item| order.contains(item)));
        }
    }

    #[test]
    fn automatic_selects_highest_quality_with_preferred_codec() {
        let catalog = StreamCatalog {
            volume: None,
            video: [
                (80, Some(Codec::Hevc)),
                (116, Some(Codec::Avc)),
                (112, Some(Codec::Avc)),
                (116, Some(Codec::Av1)),
                (112, Some(Codec::Hevc)),
                (64, None),
                (112, Some(Codec::Av1)),
                (80, Some(Codec::Avc)),
            ]
            .into_iter()
            .map(|(quality, codec)| VideoTrack {
                quality,
                codec,
                label: String::new(),
                separate_audio: false,
                sources: vec![],
            })
            .collect(),
            audio: vec![],
            translations: vec![],
            translation: AudioTranslation::Off,
            access: PlaybackAccess::Full,
            advertised_formats: vec![],
            account_uid: None,
            pgc_segments: vec![],
            resume_position: None,
            referer: String::new(),
        };
        let codecs = &[Codec::Hevc, Codec::Av1, Codec::Avc];
        let initial = catalog.default_selection(
            VideoQualityPreference::Automatic,
            AudioQualityPreference::default(),
            codecs,
        );
        assert_eq!(initial.video, 3);
        assert_eq!(catalog.lower_video(initial, codecs), Some(6));
        assert_eq!(catalog.lower_video(Selection { video: 6, ..initial }, codecs), Some(0),);
        assert_eq!(catalog.lower_video(Selection { video: 5, ..initial }, codecs), None,);
        assert_eq!(catalog.video_for_quality(120, None, codecs), None);
        assert_eq!(
            catalog
                .default_selection(
                    VideoQualityPreference::Fixed(VideoQuality::P1080p60),
                    AudioQualityPreference::default(),
                    codecs,
                )
                .video,
            initial.video,
        );
        assert_eq!(
            catalog
                .default_selection(
                    VideoQualityPreference::Fixed(VideoQuality::P720p60),
                    AudioQualityPreference::default(),
                    codecs,
                )
                .video,
            5,
        );
    }
}
