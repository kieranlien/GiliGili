use std::{
    collections::{BTreeMap, HashSet},
    io::{self, Read},
    num::NonZeroU64,
    time::{Duration, Instant},
};

pub(super) use app_core::streams::*;
use media_core::source::{AudioResourceKey, Media, MediaCandidate};
use reqwest::{
    StatusCode,
    header::{self, HeaderValue},
};
use serde::Deserialize;

use super::{
    Api, LIVE_API, LIVE_SITE, RequestError,
    download::{
        Playback, PlaybackFormat, PlaybackId, WireQuality, audio_label, playback_referer,
        public_https_url, video_label,
    },
    http_error, image_url,
    links::Bvid,
    network::{HttpError, Request},
    pgc::PlaybackEpisode,
};

impl StreamsPort for Api {
    fn stream_catalog(
        &self,
        bvid: &Bvid,
        cid: NonZeroU64,
        episode: Option<PlaybackEpisode>,
        options: StreamOptions<'_>,
    ) -> Result<StreamCatalog, RequestError> {
        let StreamOptions { guest_1080, authenticated, cookie, translation } = options;
        let id = PlaybackId { bvid, cid, episode, translation };
        let guest_ugc = !authenticated && episode.is_none();
        let try_look = !authenticated && guest_1080;
        let guest_target = if guest_1080 {
            VideoQuality::P1080
        } else {
            VideoQuality::P720
        }
        .code();
        let max_quality = if guest_ugc { guest_target } else { u32::MAX };
        let mut playback = self.request_online_playback(
            id,
            VideoQuality::HdrVivid.code(),
            PlaybackFormat::Dash { try_look },
            cookie,
        )?;
        let access = playback.online_access(episode)?;
        let current_translation = AudioTranslation::from_code(playback.cur_language.take());
        if translation.is_some_and(|expected| *expected != current_translation) {
            return Err(RequestError::Unavailable("哔哩哔哩未返回所选的原声翻译。".into()));
        }
        let mut catalog = StreamCatalog {
            volume: None,
            video: Vec::new(),
            audio: Vec::new(),
            translations: playback
                .language
                .take()
                .map_or_else(Vec::new, WireTranslations::languages),
            translation: current_translation,
            access,
            advertised_formats: Vec::new(),
            account_uid: None,
            resume_position: authenticated.then(|| playback.resume_position(cid)).flatten(),
            pgc_segments: Vec::new(),
            referer: playback_referer(bvid, episode),
        };
        let mut formats = BTreeMap::new();
        merge_formats(&mut formats, &playback);
        add_playback(&mut catalog, playback, max_quality, id);
        let follow_up = if catalog.video.is_empty()
            || guest_ugc
                && catalog.access == PlaybackAccess::Full
                && !catalog.video.iter().any(|track| track.quality >= guest_target)
        {
            let quality = if guest_ugc {
                guest_target
            } else {
                VideoQuality::HdrVivid.code()
            };
            Some((quality, PlaybackFormat::Progressive))
        } else if authenticated && episode.is_none() && catalog.access == PlaybackAccess::Full {
            missing_standard_quality(&catalog, &formats)
                .map(|quality| (quality, PlaybackFormat::Dash { try_look: false }))
        } else {
            None
        };
        if let Some((quality, format)) = follow_up {
            let result =
                self.request_online_playback(id, quality, format, cookie)
                    .and_then(|mut playback| {
                        let access = playback.online_access(episode)?;
                        if AudioTranslation::from_code(playback.cur_language.take())
                            != catalog.translation
                        {
                            return Err(RequestError::Unavailable(
                                "哔哩哔哩未返回当前语言的流。".into(),
                            ));
                        }
                        Ok((playback, access))
                    });
            match result {
                Ok((mut playback, access)) if catalog.video.is_empty() || catalog.access == access => {
                    if catalog.video.is_empty() && access != catalog.access {
                        catalog.access = access;
                        catalog.audio.clear();
                        catalog.pgc_segments.clear();
                        catalog.resume_position = None;
                    }
                    if authenticated && catalog.resume_position.is_none() {
                        catalog.resume_position = playback.resume_position(cid);
                    }
                    if catalog.translations.is_empty() {
                        catalog.translations = playback
                            .language
                            .take()
                            .map_or_else(Vec::new, WireTranslations::languages);
                    }
                    merge_formats(&mut formats, &playback);
                    add_playback(&mut catalog, playback, max_quality, id);
                }
                Ok(_) => {}
                Err(error) if catalog.video.is_empty() => return Err(error),
                Err(_) => {}
            }
        }
        if catalog.video.is_empty() {
            return Err(RequestError::Unavailable("哔哩哔哩未提供可播放的视频流。".into()));
        }
        catalog.advertised_formats = formats
            .into_values()
            .map(|format| video_format(format, episode.is_none(), authenticated))
            .collect();
        catalog.video.sort_by_key(|track| std::cmp::Reverse(track.quality));
        catalog
            .audio
            .sort_by_key(|track| std::cmp::Reverse(audio_rank(track.quality)));
        catalog
            .pgc_segments
            .sort_by(|left, right| left.interval.start().total_cmp(&right.interval.start()));
        Ok(catalog)
    }

    fn probe_cdn(&self, endpoint: &CdnEndpoint) -> Result<CdnMeasurement, RequestError> {
        const SAMPLE_BYTES: u64 = 256 * 1024;
        let start = Instant::now();
        let response = self
            .cdn_request(endpoint)
            .no_redirect()
            .header(header::RANGE, format!("bytes=0-{}", SAMPLE_BYTES - 1))
            .call()
            .map_err(http_error)?;
        let latency = start.elapsed();
        if response.status() != StatusCode::PARTIAL_CONTENT {
            return Err(RequestError::Retryable("此 CDN 未返回请求的媒体字节范围。".into()));
        }
        let bytes = io::copy(&mut response.take(SAMPLE_BYTES), &mut io::sink())
            .map_err(|error| http_error(error.into()))?;
        if bytes == 0 {
            return Err(RequestError::Retryable("此 CDN 未返回媒体数据。".into()));
        }
        Ok(CdnMeasurement {
            latency,
            bytes_per_second: (bytes as f64 / start.elapsed().as_secs_f64()) as u64,
        })
    }

    fn cdn_latency(&self, endpoint: &CdnEndpoint) -> Result<Duration, RequestError> {
        let start = Instant::now();
        let response = self
            .cdn_request(endpoint)
            .header(header::RANGE, "bytes=0-0")
            .call()
            .map_err(http_error)?;
        let elapsed = start.elapsed();
        match response.status() {
            StatusCode::OK | StatusCode::PARTIAL_CONTENT => Ok(elapsed),
            status => Err(http_error(HttpError::StatusCode(status.as_u16()))),
        }
    }

    fn live_room(
        &self,
        room: NonZeroU64,
        quality: Option<u32>,
        audio_only: bool,
        cookie: Option<&HeaderValue>,
    ) -> Result<LiveRoom, RequestError> {
        let referer = format!("{LIVE_SITE}/{room}");
        let mut params = vec![
            ("room_id", room.to_string()),
            ("protocol", "0,1".into()),
            ("format", "0,1,2".into()),
            ("codec", "0,1,2".into()),
            ("qn", quality.unwrap_or(LiveQuality::Dolby.code()).to_string()),
            ("platform", "web".into()),
            ("ptype", "8".into()),
            ("dolby", "5".into()),
            ("panorama", "1".into()),
            ("web_location", "444.8".into()),
        ];
        if audio_only {
            params.push(("only_audio", "1".into()));
        }
        let query = self.sign_wbi_query(params, cookie)?;
        let data: LivePlayback = self.authenticated_get(
            LIVE_API,
            "/xlive/web-room/v2/index/getRoomPlayInfo",
            &referer,
            &query
                .iter()
                .map(|(&name, value)| (name, value.as_str()))
                .collect::<Vec<_>>(),
            cookie,
        )?;
        if data.encrypted && !data.pwd_verified {
            return Err(RequestError::Unavailable("此直播间需要密码。".into()));
        }
        if data.is_hidden || data.is_locked {
            return Err(RequestError::Unavailable("此直播间暂时不可访问。".into()));
        }
        let room = data.room_id;
        let anchor = data.uid.and_then(NonZeroU64::new);
        let area = live_area(data.parent_area_id, data.area_id);
        let stream = if data.live_status == 1 {
            Some(data.stream(quality, referer.clone())?)
        } else {
            None
        };
        let info = self
            .authenticated_get::<WireRoomInfo>(
                LIVE_API,
                "/room/v1/Room/get_info",
                &referer,
                &[("room_id", &room.to_string())],
                cookie,
            )
            .unwrap_or_default();
        let title = info
            .title
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| format!("直播间 {room}"));
        Ok(LiveRoom {
            info: LiveRoomInfo {
                id: room,
                title,
                anchor: info.uid.and_then(NonZeroU64::new).or(anchor),
                area: live_area(info.parent_area_id, info.area_id).or(area),
                area_name: info.area_name.filter(|name| !name.trim().is_empty()),
                popularity: info.online,
                cover: info.user_cover.as_deref().and_then(image_url).map(Into::into),
            },
            stream,
        })
    }
}

impl Api {
    fn cdn_request(&self, endpoint: &CdnEndpoint) -> Request<'_> {
        self.transport
            .get(&endpoint.url)
            .independent()
            .timeout(Duration::from_secs(4))
            .no_retry()
            .header(header::REFERER, &endpoint.referer)
    }
}

fn codec_from_representation(code: Option<u32>, codecs: Option<&str>) -> Option<Codec> {
    code.and_then(Codec::from_code)
        .or_else(|| match codecs?.split('.').next()? {
            "avc" | "avc1" | "avc3" => Some(Codec::Avc),
            "hevc" | "hvc1" | "hev1" | "dvhe" | "dvh1" => Some(Codec::Hevc),
            "av1" | "av01" => Some(Codec::Av1),
            _ => None,
        })
}

#[derive(Deserialize)]
pub(super) struct WireTranslations {
    support: Option<bool>,
    items: Option<Vec<WireTranslation>>,
}

#[derive(Deserialize)]
struct WireTranslation {
    lang: Option<TranslationCode>,
    title: Option<String>,
    production_type: Option<u8>,
}

impl WireTranslations {
    fn languages(self) -> Vec<TranslationLanguage> {
        if self.support == Some(false) {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        self.items
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let code = item
                    .lang
                    .filter(|code| !code.as_str().is_empty() && seen.insert(code.as_str().to_owned()))?;
                let label = item
                    .title
                    .filter(|title| !title.trim().is_empty())
                    .unwrap_or_else(|| code.as_str().to_owned());
                Some(TranslationLanguage {
                    code,
                    label,
                    automatic: item.production_type == Some(2),
                })
            })
            .collect()
    }
}

fn missing_standard_quality(
    catalog: &StreamCatalog,
    formats: &BTreeMap<u32, WireQuality>,
) -> Option<u32> {
    let standard = VideoQuality::P1080.code();
    if catalog.video.iter().any(|track| track.quality <= standard) {
        return None;
    }
    formats.range(..=standard).next_back().map(|(&quality, _)| quality)
}

fn merge_formats(formats: &mut BTreeMap<u32, WireQuality>, playback: &Playback) {
    for format in playback.formats().filter(|format| format.quality > 0) {
        match formats.entry(format.quality) {
            std::collections::btree_map::Entry::Occupied(mut slot) => slot.get_mut().merge(format),
            std::collections::btree_map::Entry::Vacant(slot) => {
                slot.insert(format);
            }
        }
    }
}

fn video_format(format: WireQuality, ugc: bool, authenticated: bool) -> VideoFormat {
    let quality = format.quality;
    let availability = match format.need_vip() {
        Some(true) => QualityAvailability::Membership,
        _ if !authenticated && format.need_login() => QualityAvailability::SignIn,
        None if ugc
            && matches!(
                VideoQuality::from_code(quality),
                Some(
                    VideoQuality::P1080High
                        | VideoQuality::P1080p60
                        | VideoQuality::P4k
                        | VideoQuality::P8k
                        | VideoQuality::Hdr
                        | VideoQuality::DolbyVision
                )
            ) =>
        {
            QualityAvailability::Membership
        }
        _ => QualityAvailability::Unavailable,
    };
    VideoFormat {
        quality,
        label: format
            .new_description
            .filter(|label| !label.trim().is_empty())
            .unwrap_or_else(|| video_label(&BTreeMap::new(), quality)),
        availability,
    }
}

fn add_playback(
    catalog: &mut StreamCatalog,
    mut playback: Playback,
    max_video_quality: u32,
    id: PlaybackId<'_>,
) {
    if catalog.volume.is_none() {
        catalog.volume = playback.volume.take();
    }
    for segment in playback.pgc_segments() {
        if !catalog.pgc_segments.contains(&segment) {
            catalog.pgc_segments.push(segment);
        }
    }
    let labels = playback.labels();
    let progressive_codec = playback.video_codecid.and_then(Codec::from_code);
    if let Some(mut dash) = playback.dash.take() {
        for mut representation in dash.video.take().into_iter().flatten() {
            if representation.id > max_video_quality {
                continue;
            }
            let urls = representation.urls();
            if !urls.is_empty() {
                let codec =
                    codec_from_representation(representation.codecid, representation.codecs.as_deref());
                catalog.add_video(
                    representation.id,
                    video_label(&labels, representation.id),
                    codec,
                    VideoSource { segments: vec![urls], separate_audio: true },
                );
            }
        }
        let mut seen = HashSet::new();
        for mut representation in dash.audio_tracks() {
            let urls = representation.urls();
            if !urls.is_empty() {
                let quality = representation.id;
                let key = representation
                    .codecs
                    .as_deref()
                    .map(str::trim)
                    .filter(|codec| {
                        !codec.is_empty() && quality != 0 && catalog.access == PlaybackAccess::Full
                    })
                    .map(|codec| AudioResourceKey {
                        video: id.bvid.as_str().to_owned(),
                        part: id.cid,
                        quality,
                        codec: codec.to_owned(),
                        codec_id: representation.codecid,
                        language: catalog.translation.query_value().to_owned(),
                    });
                let unique = seen.insert(quality);
                match catalog.audio.iter_mut().find(|track| track.quality == quality) {
                    Some(track) => {
                        if !unique || track.key != key {
                            track.key = None;
                        }
                        append_urls(&mut track.urls, urls);
                    }
                    None => catalog.audio.push(AudioTrack {
                        key,
                        quality,
                        label: audio_label(quality),
                        bitrate_bps: representation.bitrate_bps(),
                        urls,
                    }),
                }
            }
        }
    }
    for quality in playback
        .progressive()
        .filter_map(|item| item.into_quality("progressive", &labels))
    {
        if quality.id <= max_video_quality {
            let segments = quality.tracks.into_iter().map(|track| track.urls).collect();
            catalog.add_video(
                quality.id,
                quality.label,
                progressive_codec,
                VideoSource { segments, separate_audio: false },
            );
        }
    }
}

fn append_urls(current: &mut Vec<String>, incoming: Vec<String>) {
    for url in incoming {
        if !current.contains(&url) {
            current.push(url);
        }
    }
}

fn live_area(parent: Option<u64>, id: Option<u64>) -> Option<LiveArea> {
    Some(LiveArea {
        parent_id: NonZeroU64::new(parent?)?,
        id: NonZeroU64::new(id?)?,
    })
}

#[derive(Deserialize)]
struct LivePlayback {
    room_id: NonZeroU64,
    uid: Option<u64>,
    parent_area_id: Option<u64>,
    area_id: Option<u64>,
    live_status: u32,
    #[serde(default)]
    encrypted: bool,
    #[serde(default)]
    pwd_verified: bool,
    #[serde(default)]
    is_hidden: bool,
    #[serde(default)]
    is_locked: bool,
    playurl_info: Option<LivePlaybackInfo>,
}

#[derive(Deserialize)]
struct LivePlaybackInfo {
    playurl: LivePlayUrl,
}

#[derive(Deserialize)]
struct LivePlayUrl {
    #[serde(default)]
    g_qn_desc: Vec<LiveDescription>,
    #[serde(default)]
    stream: Vec<LiveProtocol>,
}

#[derive(Deserialize)]
struct LiveDescription {
    qn: u32,
    desc: String,
}

#[derive(Deserialize)]
struct LiveProtocol {
    #[serde(default)]
    format: Vec<LiveFormat>,
}

#[derive(Deserialize)]
struct LiveFormat {
    #[serde(default)]
    codec: Vec<LiveRepresentation>,
}

#[derive(Deserialize)]
struct LiveRepresentation {
    current_qn: u32,
    accept_qn: Vec<u32>,
    base_url: String,
    url_info: Vec<LiveUrl>,
}

#[derive(Deserialize)]
struct LiveUrl {
    host: String,
    extra: String,
}

#[derive(Default, Deserialize)]
struct WireRoomInfo {
    uid: Option<u64>,
    parent_area_id: Option<u64>,
    area_id: Option<u64>,
    area_name: Option<String>,
    online: Option<u64>,
    title: Option<String>,
    user_cover: Option<String>,
}

impl LivePlayback {
    fn stream(self, requested: Option<u32>, referer: String) -> Result<LiveStream, RequestError> {
        let unavailable = || RequestError::Unavailable("哔哩哔哩未提供此直播间的播放地址。".into());
        let playurl = self.playurl_info.ok_or_else(unavailable)?.playurl;
        let labels: BTreeMap<_, _> =
            playurl.g_qn_desc.into_iter().map(|desc| (desc.qn, desc.desc)).collect();
        let mut qualities = HashSet::new();
        let mut streams = BTreeMap::<u32, Vec<String>>::new();
        for codec in playurl
            .stream
            .into_iter()
            .flat_map(|protocol| protocol.format)
            .flat_map(|format| format.codec)
        {
            let urls: Vec<_> = codec
                .url_info
                .into_iter()
                .filter_map(|info| {
                    public_https_url(&format!("{}{}{}", info.host, codec.base_url, info.extra))
                        .map(String::from)
                })
                .collect();
            if !urls.is_empty() {
                qualities.insert(codec.current_qn);
                qualities.extend(codec.accept_qn);
                append_urls(streams.entry(codec.current_qn).or_default(), urls);
            }
        }
        let (quality, urls) = match requested {
            Some(requested) => streams
                .into_iter()
                .min_by_key(|(quality, _)| quality_distance(*quality, requested)),
            None => streams.pop_last(),
        }
        .ok_or_else(unavailable)?;
        let mut qualities: Vec<_> = qualities
            .into_iter()
            .map(|quality| {
                let label = labels
                    .get(&quality)
                    .cloned()
                    .or_else(|| {
                        LiveQuality::from_code(quality).map(|quality| quality.label().to_owned())
                    })
                    .unwrap_or_else(|| format!("画质 {quality}"));
                (quality, label)
            })
            .collect();
        qualities.sort_by_key(|&(quality, _)| std::cmp::Reverse(quality));
        let candidates = urls
            .into_iter()
            .map(|url| MediaCandidate { url, audio: None })
            .collect();
        Ok(LiveStream::new(
            quality,
            qualities,
            Media { audio_key: None, volume: None, candidates, referer },
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authorized_legacy_pgc_preview_is_playable() {
        let mut playback: Playback = serde_json::from_value(serde_json::json!({
            "is_preview": 1,
            "is_drm": false,
            "error_code": -10403,
            "status": 13,
            "timelength": 1425214,
            "quality": 64,
            "durl": [{"order": 1, "length": 180179, "url": "https://cdn.example/trial.mp4"}]
        }))
        .unwrap();

        let episode = PlaybackEpisode::Bangumi(NonZeroU64::MIN);
        assert_eq!(
            playback.online_access(Some(episode)).expect("authorized PGC trial"),
            PlaybackAccess::Preview {
                restriction: PlaybackRestriction::Unspecified,
                limit: Some(Duration::from_millis(180179)),
            }
        );
        let mut catalog = StreamCatalog {
            volume: None,
            video: Vec::new(),
            audio: Vec::new(),
            translations: Vec::new(),
            translation: AudioTranslation::Off,
            access: PlaybackAccess::Full,
            advertised_formats: Vec::new(),
            account_uid: None,
            pgc_segments: Vec::new(),
            resume_position: None,
            referer: episode.referer(),
        };
        add_test_playback(&mut catalog, playback, u32::MAX);
        let media = catalog.media(Selection { video: 0, audio: None }, None, false);
        assert_eq!(media.candidates[0].url, "https://cdn.example/trial.mp4");
        assert!(
            catalog
                .media(Selection { video: 0, audio: None }, None, true)
                .audio_key
                .is_none()
        );
    }

    #[test]
    fn a_denied_pgc_response_only_plays_its_explicit_valid_unprotected_preview() {
        let episode = Some(PlaybackEpisode::Bangumi(NonZeroU64::MIN));
        let response = serde_json::json!({
            "is_preview": 1,
            "is_drm": false,
            "error_code": -10403,
            "timelength": 1425214,
            "quality": 64,
            "durl": [{"length": 180179, "url": "https://cdn.example/trial.mp4"}]
        });
        let mut playback: Playback = serde_json::from_value(response.clone()).unwrap();
        assert!(playback.check_access().is_err());
        assert!(playback.online_access(None).is_err());
        assert!(
            playback
                .online_access(Some(PlaybackEpisode::Course {
                    id: NonZeroU64::MIN,
                    aid: NonZeroU64::MIN,
                }))
                .is_err()
        );

        for (field, value) in [
            ("is_preview", serde_json::json!(0)),
            ("is_drm", serde_json::json!(true)),
            ("is_drm", serde_json::Value::Null),
            ("need_pay", serde_json::json!(true)),
            ("area_limit", serde_json::json!(1)),
            ("timelength", serde_json::json!(180179)),
            ("timelength", serde_json::Value::Null),
            ("error_code", serde_json::json!(-403)),
            ("code", serde_json::json!(-403)),
            ("durl", serde_json::json!([{"length": 180179, "url": "file:///trial.mp4"}])),
            ("durl", serde_json::json!([{"url": "https://cdn.example/trial.mp4"}])),
        ] {
            let mut invalid = response.clone();
            invalid[field] = value;
            let mut playback: Playback = serde_json::from_value(invalid).unwrap();
            assert!(playback.online_access(episode).is_err(), "{field}");
        }
    }

    #[test]
    fn only_advertised_ugc_vip_tiers_use_legacy_membership_rules() {
        let response: Playback = serde_json::from_value(serde_json::json!({
            "support_formats": [
                {"quality": 120}, {"quality": 116, "need_vip": false},
                {"quality": 80, "need_login": 1}, {"quality": 64, "need_vip": 1}
            ]
        }))
        .unwrap();
        let availability = |ugc, authenticated| {
            response
                .formats()
                .map(|format| video_format(format, ugc, authenticated).availability)
                .collect::<Vec<_>>()
        };
        use QualityAvailability::*;
        assert_eq!(availability(true, false), [Membership, Unavailable, SignIn, Membership]);
        assert_eq!(availability(false, true), [Unavailable, Unavailable, Unavailable, Membership]);
    }

    #[test]
    fn live_probes_keep_the_first_signed_url_for_each_host() {
        let referer = "https://live.bilibili.com/42";
        let playback: LivePlayback = serde_json::from_value(serde_json::json!({
            "room_id": 42,
            "live_status": 1,
            "playurl_info": {"playurl": {"stream": [{"format": [{"codec": [{
                "current_qn": 10000,
                "accept_qn": [10000],
                "base_url": "/live.flv",
                "url_info": [
                    {"host": "https://primary.example", "extra": "?sign=a%2Fb&expires=123"},
                    {"host": "https://mirror.example", "extra": "?sign=mirror"},
                    {"host": "https://primary.example", "extra": "?sign=duplicate"}
                ]
            }]}]}]}}
        }))
        .unwrap();
        let stream = playback
            .stream(Some(LiveQuality::Original.code()), referer.into())
            .unwrap();
        let probes = stream.cdn_probes();

        assert_eq!(stream.cdn_hosts(), ["primary.example", "mirror.example"]);
        assert_eq!(probes.len(), 2);
        assert_eq!(probes[0].url, "https://primary.example/live.flv?sign=a%2Fb&expires=123");
        assert_eq!(probes[1].url, "https://mirror.example/live.flv?sign=mirror");
        assert!(probes.iter().all(|probe| probe.referer == referer));
    }

    #[test]
    fn live_automatic_picks_the_highest_playable_returned_quality() {
        let response = serde_json::json!({
            "room_id": 42,
            "live_status": 1,
            "playurl_info": {"playurl": {"stream": [{"format": [{"codec": [
                {
                    "current_qn": 150,
                    "accept_qn": [30000, 10000, 400, 150],
                    "base_url": "/hd.flv",
                    "url_info": [{"host": "https://cdn.example", "extra": "?sign=hd"}]
                },
                {
                    "current_qn": 10000,
                    "accept_qn": [30000, 10000, 400, 150],
                    "base_url": "/original.flv",
                    "url_info": [{"host": "file://cdn.example", "extra": ""}]
                },
                {
                    "current_qn": 400,
                    "accept_qn": [30000, 10000, 400, 150],
                    "base_url": "/bluray.flv",
                    "url_info": [{"host": "https://cdn.example", "extra": "?sign=bluray"}]
                }
            ]}]}]}}
        });
        let stream = |quality| {
            serde_json::from_value::<LivePlayback>(response.clone())
                .unwrap()
                .stream(quality, "https://live.bilibili.com/42".into())
                .unwrap()
        };

        let automatic = stream(None);
        assert_eq!(automatic.quality, LiveQuality::BluRay.code());
        assert_eq!(
            automatic.into_media(None).candidates[0].url,
            "https://cdn.example/bluray.flv?sign=bluray"
        );
        let fixed = stream(Some(LiveQuality::UltraHd.code()));
        assert_eq!(fixed.quality, LiveQuality::Hd.code());
        let fluent = stream(Some(LiveQuality::Fluent.code()));
        assert_eq!(fluent.quality, LiveQuality::Hd.code());
        assert_eq!(
            fluent.into_media(None).candidates[0].url,
            "https://cdn.example/hd.flv?sign=hd"
        );
    }

    fn add_test_playback(catalog: &mut StreamCatalog, playback: Playback, max_quality: u32) {
        let id = PlaybackId {
            bvid: &Bvid::from_aid(NonZeroU64::MIN).unwrap(),
            cid: NonZeroU64::MIN,
            episode: None,
            translation: None,
        };
        add_playback(catalog, playback, max_quality, id);
    }

    fn empty_catalog() -> StreamCatalog {
        StreamCatalog {
            volume: None,
            resume_position: None,
            video: Vec::new(),
            audio: Vec::new(),
            translations: Vec::new(),
            translation: AudioTranslation::Off,
            access: PlaybackAccess::Full,
            advertised_formats: Vec::new(),
            account_uid: None,
            pgc_segments: Vec::new(),
            referer: "https://www.bilibili.com/".to_owned(),
        }
    }

    #[test]
    fn high_bitrate_only_dash_needs_one_standard_quality_request() {
        let mut catalog = empty_catalog();
        let mut formats = BTreeMap::new();
        let high = serde_json::from_value(serde_json::json!({
            "support_formats": [{"quality":112}, {"quality":80}, {"quality":32}],
            "dash": {"video": [{"id":112, "baseUrl":"https://cdn.example/high"}]}
        }))
        .unwrap();
        merge_formats(&mut formats, &high);
        add_test_playback(&mut catalog, high, u32::MAX);
        assert_eq!(missing_standard_quality(&catalog, &formats), Some(80));

        let standard = serde_json::from_value(serde_json::json!({
            "dash": {"video": [
                {"id":80, "baseUrl":"https://cdn.example/standard"},
                {"id":32, "baseUrl":"https://cdn.example/low"}
            ]}
        }))
        .unwrap();
        add_test_playback(&mut catalog, standard, u32::MAX);
        assert_eq!(missing_standard_quality(&catalog, &formats), None);
        assert_eq!(
            catalog.video.iter().map(|track| track.quality).collect::<Vec<_>>(),
            [112, 80, 32]
        );
    }

    #[test]
    fn dash_audio_identity_follows_the_selected_resource_independently_of_video_quality() {
        let mut catalog = empty_catalog();
        catalog.translation = AudioTranslation::Language(serde_json::from_str(r#""en""#).unwrap());
        let bvid = Bvid::from_aid(NonZeroU64::MIN).unwrap();
        let cid = NonZeroU64::new(42).unwrap();
        let id = PlaybackId { bvid: &bvid, cid, episode: None, translation: None };
        let playback = serde_json::from_value(serde_json::json!({
            "dash": {
                "video": [{"id":80,"baseUrl":"https://cdn.example/high"},{"id":64,"baseUrl":"https://cdn.example/low"}],
                "audio": [
                    {"id":30232,"codecs":"mp4a.40.2","baseUrl":"https://cdn.example/audio"},
                    {"id":30216,"codecs":"mp4a.40.2","baseUrl":"https://cdn.example/audio"},
                    {"id":30250,"baseUrl":"https://cdn.example/audio"}
                ]
            }
        })).unwrap();
        add_playback(&mut catalog, playback, u32::MAX, id);
        let key = |video, audio| {
            catalog
                .media(Selection { video, audio: Some(audio) }, None, false)
                .audio_key
        };
        let expected = AudioResourceKey {
            video: bvid.as_str().to_owned(),
            part: cid,
            quality: 30232,
            codec: "mp4a.40.2".into(),
            codec_id: None,
            language: "en".into(),
        };
        assert_eq!(key(0, 0), Some(expected));
        assert_eq!(key(0, 0), key(1, 0));
        assert_ne!(key(0, 0), key(0, 1));
        assert!(key(0, 2).is_none());
        let other = serde_json::from_value(serde_json::json!({
            "dash":{"audio":[{"id":30232,"codecs":"other","baseUrl":"https://cdn.example/audio"}]}
        }))
        .unwrap();
        add_playback(&mut catalog, other, u32::MAX, id);
        assert!(catalog.audio[0].key.is_none());
    }

    #[test]
    fn prefers_the_selected_video_cdn_without_rewriting_audio_urls() {
        let video = "https://primary.example/video?sign=video";
        let mirror = "https://mirror.example/video?sign=mirror-video";
        let audio = "https://audio.example/audio?sign=audio";
        let mirror_audio = "https://mirror.example/audio?sign=mirror-audio";
        let mut catalog = empty_catalog();
        let playback = serde_json::from_value(serde_json::json!({
            "volume": {"measured_i": -21., "target_i": -14., "measured_tp": -3., "target_tp": -1.},
            "dash": {
                "video": [{"id": 80, "codecid": 7, "baseUrl": video, "backupUrl": [mirror]}],
                "audio": [
                    {"id": 30232, "codecs": "mp4a.40.2", "bandwidth": 131_072, "baseUrl": audio, "backupUrl": [mirror_audio]},
                    {"id": 30216, "bandwidth": 0, "baseUrl": "https://audio.example/low"}
                ],
                "dolby": {"audio": [{"id": 30250, "baseUrl": "https://audio.example/dolby"}]},
                "flac": {"audio": {"id": 30251, "bandwidth": 984_000, "baseUrl": "https://audio.example/flac"}}
            }
        }))
        .unwrap();
        add_test_playback(&mut catalog, playback, VideoQuality::P1080.code());
        assert_eq!(
            catalog
                .audio
                .iter()
                .map(|track| (track.quality, track.bitrate_bps.map(NonZeroU64::get)))
                .collect::<Vec<_>>(),
            [
                (AudioQuality::Kbps132.code(), Some(131_072)),
                (AudioQuality::Kbps64.code(), None),
                (AudioQuality::Dolby.code(), None),
                (AudioQuality::HiRes.code(), Some(984_000)),
            ]
        );
        let selected = catalog.default_selection(
            VideoQualityPreference::Fixed(VideoQuality::P1080),
            AudioQualityPreference::Fixed(AudioQuality::Kbps132.code()),
            &[],
        );

        let follows = catalog.media(selected, Some("mirror.example"), false);
        assert_eq!(
            follows
                .candidates
                .iter()
                .map(|candidate| candidate.url.as_str())
                .collect::<Vec<_>>(),
            [mirror, video]
        );
        for candidate in &follows.candidates {
            let audio_candidates = candidate.audio.as_ref().unwrap();
            assert_eq!(audio_candidates.primary, mirror_audio);
            assert_eq!(audio_candidates.backups, [audio]);
        }

        let audio_only = catalog.media(selected, Some("mirror.example"), true);
        assert!(follows.audio_key.is_some());
        assert_eq!(follows.audio_key, audio_only.audio_key);
        assert_eq!(follows.audio_key, catalog.media(selected, None, false).audio_key);
        assert_eq!(audio_only.volume.as_ref().unwrap().gain(), 2.);
        assert_eq!(catalog.media(selected, None, false).volume.unwrap().gain(), 2.);
        assert_eq!(audio_only.candidates.len(), 2);
        assert_eq!(audio_only.candidates[0].url, mirror_audio);
        assert_eq!(audio_only.candidates[1].url, audio);
        assert!(audio_only.candidates.iter().all(|candidate| candidate.audio.is_none()));
    }
}
