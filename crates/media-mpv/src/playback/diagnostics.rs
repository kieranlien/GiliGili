use std::{
    ffi::CStr,
    time::{Duration, Instant},
};

use libmpv2::{Format, GetData, Mpv};
use libmpv2_sys as sys;
use media_core::{
    playback::{
        AudioStreamInfo, CdnEndpoint, DynamicRange, FrameTimings, HardwareDecoder, PlaybackInfo,
        PlaybackStats, VideoColor, VideoStreamInfo,
    },
    source::MediaCandidate,
};
use url::Url;

use super::external_audio_selected;

const STATS_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Measurements {
    online: bool,
    next_sample: Option<Instant>,
    stats: PlaybackStats,
    render: RenderRate,
}

impl Measurements {
    pub(super) fn new(online: bool) -> Self {
        Self { online, ..Self::default() }
    }

    pub(super) fn read(
        &mut self,
        mpv: &Mpv,
        now: Instant,
        info: &PlaybackInfo,
        rendering: bool,
    ) -> PlaybackStats {
        if self.next_sample.is_none_or(|next| now >= next) {
            self.next_sample = Some(now + STATS_INTERVAL);
            self.stats = playback_stats(mpv, info.video.is_some(), info.audio.is_some(), self.online);
        }
        self.stats.render_fps = self.render.sample(now, rendering && info.video.is_some());
        self.stats.render_call = self.render.calls.summary;
        self.stats.delivery_interval = self.render.intervals.summary;
        self.stats.clone()
    }

    pub(super) fn render_call(&mut self, elapsed: Duration) {
        if self.render.window.is_some() {
            self.render.calls.push(elapsed);
        }
    }

    pub(super) fn frame(&mut self) {
        self.delivered(Instant::now());
    }

    fn delivered(&mut self, now: Instant) {
        if let Some(window) = &mut self.render.window {
            window.frames += 1;
            if let Some(previous) = window.last_frame.replace(now) {
                self.render.intervals.push(now.saturating_duration_since(previous));
            }
        }
    }

    pub(super) fn invalidate_sample(&mut self) {
        self.next_sample = None;
    }

    pub(super) fn reset_render(&mut self) {
        self.render = RenderRate::default();
    }

    pub(super) fn reset_timings(&mut self) {
        if let Some(window) = &mut self.render.window {
            window.last_frame = None;
        }
        for timings in [&mut self.render.calls, &mut self.render.intervals] {
            timings.samples.clear();
            timings.summary = None;
        }
    }
}

#[derive(Default)]
struct RenderRate {
    window: Option<RenderWindow>,
    fps: Option<f64>,
    calls: Timings,
    intervals: Timings,
}

struct RenderWindow {
    started: Instant,
    frames: u32,
    last_frame: Option<Instant>,
}

#[derive(Default)]
struct Timings {
    samples: Vec<Duration>,
    summary: Option<FrameTimings>,
}

impl Timings {
    fn push(&mut self, elapsed: Duration) {
        if self.samples.len() < 512 {
            self.samples.push(elapsed);
        }
    }

    fn finish(&mut self) {
        let samples = self.samples.len();
        self.summary = (samples > 0).then(|| {
            self.samples.sort_unstable();
            FrameTimings {
                samples,
                p50: self.samples[(samples - 1) / 2],
                p95: self.samples[(samples * 95).div_ceil(100) - 1],
            }
        });
        self.samples.clear();
    }
}

impl RenderRate {
    fn sample(&mut self, now: Instant, rendering: bool) -> Option<f64> {
        if !rendering {
            *self = Self::default();
            return None;
        }
        let window =
            self.window
                .get_or_insert(RenderWindow { started: now, frames: 0, last_frame: None });
        let elapsed = now.duration_since(window.started);
        if elapsed >= STATS_INTERVAL {
            self.fps = Some(f64::from(window.frames) / elapsed.as_secs_f64());
            self.calls.finish();
            self.intervals.finish();
            window.started = now;
            window.frames = 0;
        }
        self.fps
    }
}

pub(super) fn playback_info(mpv: &Mpv, source: Option<&MediaCandidate>) -> PlaybackInfo {
    let video = unsigned::<u32>(mpv, "current-tracks/video/id").map(|_| video_info(mpv));
    let audio = unsigned::<u32>(mpv, "current-tracks/audio/id").map(|_| audio_info(mpv));
    let primary_cdn = source.and_then(|source| cdn_endpoint(&source.url));
    let (video_cdn, main_audio_cdn) = if video.is_some() {
        (primary_cdn, None)
    } else {
        (None, primary_cdn)
    };
    let audio_cdn = audio.as_ref().and_then(|_| {
        if external_audio_selected(mpv) {
            source?;
            let actual_url = mpv
                .get_property::<String>("current-tracks/audio/external-filename")
                .ok()?;
            cdn_endpoint(&actual_url)
        } else {
            main_audio_cdn
        }
    });
    PlaybackInfo { video, audio, video_cdn, audio_cdn }
}

pub(super) fn video_info(mpv: &Mpv) -> VideoStreamInfo {
    let primaries = named(mpv, "video-dec-params/primaries");
    let transfer = named(mpv, "video-dec-params/gamma").or_else(|| named(mpv, "video-params/gamma"));
    let matrix = named(mpv, "video-dec-params/colormatrix");
    let pixel_format = named(mpv, "video-dec-params/hw-pixelformat")
        .or_else(|| named(mpv, "video-dec-params/pixelformat"));
    let bit_depth = pixel_format.as_deref().and_then(pixel_depth);
    let dynamic_range = if let Some(profile) = positive(mpv, "current-tracks/video/dolby-vision-profile")
    {
        Some(DynamicRange::DolbyVision {
            profile,
            level: positive(mpv, "current-tracks/video/dolby-vision-level"),
        })
    } else if matrix.as_deref() == Some("dolbyvision") {
        None
    } else {
        dynamic_range(
            primaries.as_deref(),
            transfer.as_deref(),
            bit_depth,
            finite(mpv, "video-dec-params/max-luma").is_some_and(|value| value > 0.),
        )
    };
    let dimensions = |w, h| positive(mpv, w).zip(positive(mpv, h)).map(|(w, h)| [w, h]);
    VideoStreamInfo {
        resolution: dimensions("video-dec-params/w", "video-dec-params/h")
            .or_else(|| dimensions("current-tracks/video/demux-w", "current-tracks/video/demux-h")),
        codec: named(mpv, "current-tracks/video/codec"),
        source_fps: finite(mpv, "current-tracks/video/demux-fps").filter(|fps| *fps > 0.),
        color: VideoColor {
            primaries,
            transfer,
            matrix,
            pixel_format,
            bit_depth,
            dynamic_range,
        },
        decoder: named(mpv, "current-tracks/video/decoder"),
        hardware_decoder: named(mpv, "hwdec-current").map(|decoder| match decoder.as_str() {
            "no" => HardwareDecoder::Software,
            _ => HardwareDecoder::Hardware(decoder),
        }),
        hardware_decoder_mode: mpv.get_property::<String>("hwdec").ok().filter(|mode| !mode.is_empty()),
    }
}

fn audio_info(mpv: &Mpv) -> AudioStreamInfo {
    AudioStreamInfo {
        codec: named(mpv, "current-tracks/audio/codec"),
        sample_rate: positive(mpv, "audio-params/samplerate")
            .or_else(|| positive(mpv, "current-tracks/audio/demux-samplerate")),
        channels: named(mpv, "audio-params/hr-channels")
            .or_else(|| named(mpv, "current-tracks/audio/demux-channels")),
        channel_count: positive(mpv, "audio-params/channel-count")
            .or_else(|| positive(mpv, "current-tracks/audio/demux-channel-count")),
    }
}

fn dynamic_range(
    primaries: Option<&str>,
    transfer: Option<&str>,
    bit_depth: Option<u8>,
    mastering_luminance: bool,
) -> Option<DynamicRange> {
    match transfer? {
        "pq" if primaries == Some("bt.2020") && bit_depth == Some(10) && mastering_luminance => {
            Some(DynamicRange::Hdr10)
        }
        "pq" => Some(DynamicRange::Pq),
        "hlg" => Some(DynamicRange::Hlg),
        "bt.1886" | "srgb" | "gamma1.8" | "gamma2.0" | "gamma2.2" | "gamma2.4" | "gamma2.6"
        | "gamma2.8" | "prophoto" | "st428" => Some(DynamicRange::Sdr),
        _ => None,
    }
}

fn pixel_depth(format: &str) -> Option<u8> {
    let format = format
        .strip_suffix("le")
        .or_else(|| format.strip_suffix("be"))
        .unwrap_or(format);
    match format {
        "nv12" | "nv21" | "nv16" | "nv24" | "nv42" | "uyvy422" | "yuyv422" | "rgb24" | "bgr24"
        | "rgba" | "bgra" | "argb" | "abgr" | "rgb0" | "bgr0" | "0rgb" | "0bgr" => Some(8),
        "p010" | "p210" | "p410" => Some(10),
        "p012" | "p212" | "p412" => Some(12),
        "p016" | "p216" | "p416" | "rgb48" | "bgr48" | "rgba64" | "bgra64" => Some(16),
        format => {
            let bits = [
                "yuv420p", "yuv422p", "yuv444p", "yuv440p", "yuv411p", "yuv410p", "yuva420p",
                "yuva422p", "yuva444p", "yuvj420p", "yuvj422p", "yuvj444p", "yuvj440p", "gbrp", "gbrap",
                "gray",
            ]
            .into_iter()
            .find_map(|family| format.strip_prefix(family))?;
            match bits {
                "" => Some(8),
                "9" | "10" | "12" | "14" | "16" => bits.parse().ok(),
                _ => None,
            }
        }
    }
}

pub(super) fn cdn_endpoint(source: &str) -> Option<CdnEndpoint> {
    let source = if let Some(edl) = source.strip_prefix("edl://") {
        if let Some(length) = edl.strip_prefix('%') {
            let (length, entries) = length.split_once('%')?;
            entries.get(..length.parse::<usize>().ok()?)?
        } else {
            edl.split([',', ';', '\n']).next()?
        }
    } else {
        source
    };
    let (scheme, rest) = source.split_once("://")?;
    if !(scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
        || rest.starts_with('/')
        || source.bytes().any(|b| b.is_ascii_control() || b == b'\\')
    {
        return None;
    }
    let url = Url::parse(source).ok()?;
    Some(CdnEndpoint {
        host: url.host_str()?.to_owned(),
        url: format!("{}{}", url.origin().ascii_serialization(), url.path()),
    })
}

pub(super) fn av_offset(mpv: &Mpv) -> Option<f64> {
    finite(mpv, "avsync")
}

fn playback_stats(mpv: &Mpv, video: bool, audio: bool, online: bool) -> PlaybackStats {
    let cache = mpv.get_property::<MpvNode>("demuxer-cache-state").ok();
    PlaybackStats {
        decoder_dropped_frames: video.then(|| unsigned(mpv, "decoder-frame-drop-count")).flatten(),
        output_dropped_frames: video.then(|| unsigned(mpv, "frame-drop-count")).flatten(),
        video_bitrate: video.then(|| unsigned(mpv, "video-bitrate")).flatten(),
        audio_bitrate: audio.then(|| unsigned(mpv, "audio-bitrate")).flatten(),
        av_offset_seconds: (video && audio).then(|| av_offset(mpv)).flatten(),
        buffer_seconds: cache.as_ref().and_then(|cache| cache.nonnegative(c"cache-duration")),
        buffer_end_seconds: cache.as_ref().and_then(|cache| cache.nonnegative(c"cache-end")),
        buffer_bytes: cache.as_ref().and_then(|cache| cache.unsigned(c"fw-bytes")),
        input_bytes_per_second: cache
            .as_ref()
            .filter(|_| online)
            .and_then(|cache| cache.unsigned(c"raw-input-rate")),
        ..PlaybackStats::default()
    }
}

fn named(mpv: &Mpv, property: &str) -> Option<String> {
    mpv.get_property::<String>(property)
        .ok()
        .filter(|value| !matches!(value.as_str(), "" | "auto" | "unknown" | "unspecified"))
}

fn finite(mpv: &Mpv, property: &str) -> Option<f64> {
    mpv.get_property::<f64>(property).ok().filter(|value| value.is_finite())
}

fn unsigned<T: TryFrom<i64>>(mpv: &Mpv, property: &str) -> Option<T> {
    T::try_from(mpv.get_property::<i64>(property).ok()?).ok()
}

fn positive<T: TryFrom<i64>>(mpv: &Mpv, property: &str) -> Option<T> {
    let value = mpv.get_property::<i64>(property).ok()?;
    (value > 0).then(|| T::try_from(value).ok()).flatten()
}

#[repr(transparent)]
struct MpvNode(sys::mpv_node);

unsafe impl GetData for MpvNode {
    fn get_format() -> Format {
        Format::Node
    }
}

impl Drop for MpvNode {
    fn drop(&mut self) {
        unsafe { sys::mpv_free_node_contents(&mut self.0) }
    }
}

impl MpvNode {
    fn field(&self, key: &CStr) -> Option<&sys::mpv_node> {
        if self.0.format != sys::mpv_format_MPV_FORMAT_NODE_MAP {
            return None;
        }
        let map = unsafe { self.0.u.list.as_ref()? };
        (0..usize::try_from(map.num).ok()?).find_map(|index| unsafe {
            (CStr::from_ptr(*map.keys.add(index)) == key).then(|| &*map.values.add(index))
        })
    }

    fn unsigned(&self, key: &CStr) -> Option<u64> {
        let field = self.field(key)?;
        if field.format != sys::mpv_format_MPV_FORMAT_INT64 {
            return None;
        }
        u64::try_from(unsafe { field.u.int64 }).ok()
    }

    fn nonnegative(&self, key: &CStr) -> Option<f64> {
        let field = self.field(key)?;
        if field.format != sys::mpv_format_MPV_FORMAT_DOUBLE {
            return None;
        }
        let value = unsafe { field.u.double_ };
        (value.is_finite() && value >= 0.).then_some(value)
    }
}

#[cfg(test)]
mod tests;
