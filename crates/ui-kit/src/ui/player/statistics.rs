use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use gpui_kit::{
    App, ClickEvent, Div, Window,
    component::{Disableable, Icon, Sizable, Size, button::ButtonVariants},
    div,
    prelude::*,
    px, rgb,
};
use media_core::playback::{
    AudioStreamInfo, DynamicRange, EnhancementState, HardwareDecoder, Mode, PlaybackInfo, PlaybackStats,
    Status, VideoColor,
};

use crate::ui::{Palette, quality::enhancement_status, tabular_numbers};

pub const WIDTH: f32 = 306.;
pub const AUDIO_TITLE: &str = "音频统计信息";
const KEY_WIDTH: f32 = 84.;
const UNKNOWN: &str = "未报告";

pub fn title(audio_only: bool) -> &'static str {
    if audio_only {
        AUDIO_TITLE
    } else {
        "视频统计信息"
    }
}

#[derive(Clone, Copy, Default)]
pub struct ViewRates {
    pub(super) interval: Option<Duration>,
    pub(super) ui: Option<f64>,
    pub(super) danmaku: Option<f64>,
}

#[derive(Default)]
pub(super) struct PaintRate {
    start: Option<Instant>,
    last: Option<Instant>,
    count: u32,
    rate: Option<f64>,
}

impl PaintRate {
    pub(super) fn record(&mut self, now: Instant) {
        if self.last.is_some_and(|last| now <= last) {
            return;
        }
        if self.last.is_some_and(|last| now - last > Duration::from_secs(1)) {
            *self = Self::default();
        }
        self.last = Some(now);
        let elapsed = now - *self.start.get_or_insert(now);
        if elapsed >= Duration::from_secs(1) {
            self.rate = Some(f64::from(self.count) / elapsed.as_secs_f64());
            self.start = Some(now);
            self.count = 0;
        }
        self.count += 1;
    }

    pub(super) fn fps(&self) -> Option<f64> {
        self.rate
            .filter(|_| self.last.is_some_and(|at| at.elapsed() < Duration::from_secs(1)))
    }
}

pub struct Panel<'a> {
    pub status: Option<&'a Status>,
    pub media_id: Option<String>,
    pub mode: Mode,
    pub rates: ViewRates,
}

impl Panel<'_> {
    pub fn render(
        self,
        palette: Palette,
        back: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        reload: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Div {
        let audio = self.mode.audio_only();
        let groups = report(self.status, self.media_id, self.rates, audio);
        let copy = groups
            .as_ref()
            .and_then(|groups| copy_text(self.status?, groups, audio));
        let disabled = copy.is_none();
        let action = |id, label, icon, tooltip| {
            super::text_button(id, label, cx)
                .small()
                .h(px(26.))
                .px_1()
                .icon(Icon::empty().path(format!("iconoir/{icon}.svg")))
                .tooltip(tooltip)
        };
        let (title, back_tip) = if audio {
            (AUDIO_TITLE, "返回播放设置")
        } else {
            ("统计信息", "返回本场播放工具")
        };
        let reload_tip = match self.mode {
            Mode::Video => "重新加载视频",
            Mode::Audio => "重新加载音频",
            Mode::Live { .. } => "重新连接直播",
        };
        div()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_1()
                    .pb_1()
                    .child(
                        action("tools-back", title, "arrow-left", back_tip)
                            .with_size(Size::Size(px(26.)))
                            .on_click(back),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .child(crate::ui::feedback::copy_button(
                                "copy-playback-info",
                                "复制",
                                copy.unwrap_or_default(),
                                move |button| {
                                    button
                                        .ghost()
                                        .small()
                                        .h(px(26.))
                                        .px_1()
                                        .icon(Icon::empty().path("iconoir/copy.svg"))
                                        .tooltip("复制完整播放统计")
                                        .disabled(disabled)
                                },
                            ))
                            .child(
                                action("reload-playback", "重载", "refresh", reload_tip)
                                    .on_click(reload),
                            ),
                    ),
            )
            .child(render_groups(self.status, groups, palette))
    }
}

type Groups = [Vec<Row>; 3];

pub fn body(status: Option<&Status>, rates: ViewRates, palette: Palette) -> Div {
    render_groups(status, report(status, None, rates, false), palette)
}

fn render_groups(status: Option<&Status>, groups: Option<Groups>, palette: Palette) -> Div {
    let body = div().text_size(px(12.)).line_height(px(18.));
    match groups {
        Some(groups) => {
            body.children(groups.into_iter().filter(|group| !group.is_empty()).map(|group| {
                div()
                    .px_2()
                    .py_1()
                    .border_t_1()
                    .border_color(rgb(palette.border))
                    .children(group.into_iter().map(|row| row.render(palette)))
            }))
        }
        None => body.px_2().py_1().text_color(rgb(palette.muted)).child(
            if status.is_some_and(|status| matches!(status.phase, media_core::playback::Phase::Loading))
            {
                "正在读取播放信息…"
            } else {
                "暂无播放统计"
            },
        ),
    }
}

pub fn changed(previous: &Status, current: &Status) -> bool {
    report(Some(previous), None, ViewRates::default(), false)
        != report(Some(current), None, ViewRates::default(), false)
}

fn copy_text(status: &Status, groups: &Groups, audio_only: bool) -> Option<String> {
    let info = status.info.as_deref()?;
    let mut text = String::from(title(audio_only));
    text.push('\n');
    for row in groups.iter().flatten() {
        let _ = write!(text, "\n{}  {}", row.key, row.value);
        if let Some(drops) = &row.drops {
            let _ = write!(text, " · {}", drops.label);
        }
    }

    if !audio_only {
        write_field(&mut text, "视频 CDN URL", info.video_cdn.as_ref().map(|cdn| cdn.url.as_str()));
    }
    write_field(&mut text, "音频 CDN URL", info.audio_cdn.as_ref().map(|cdn| cdn.url.as_str()));
    if !audio_only && let Some(video) = &info.video {
        write_field(&mut text, "视频编码标识", video.codec.as_deref());
        write_field(&mut text, "视频解码器", video.decoder.as_deref());
        write_field(&mut text, "硬解配置", video.hardware_decoder_mode.as_deref());
        write_field(&mut text, "源像素格式", video.color.pixel_format.as_deref());
        write_field(&mut text, "色彩矩阵", video.color.matrix.as_deref());
        write_field(&mut text, "传递函数", video.color.transfer.as_deref());
        if let Some(DynamicRange::DolbyVision { level: Some(level), .. }) = video.color.dynamic_range {
            let _ = write!(text, "\nDolby Vision Level  {level}");
        }
        for (label, count) in [
            ("mpv 解码丢帧", status.stats.decoder_dropped_frames),
            ("mpv 输出丢帧", status.stats.output_dropped_frames),
        ] {
            write_field(&mut text, label, count.map(|value| value.to_string()).as_deref());
        }
        if let Some(call) = status.stats.render_call {
            let _ = write!(text, "\n渲染调用样本  {} 次 libmpv 调用，不含交付调度", call.samples);
        }
        if let Some(interval) = status.stats.delivery_interval {
            let _ = write!(
                text,
                "\n交付间隔样本  {} 次 · 中位 {:.2} ms",
                interval.samples,
                interval.p50.as_secs_f64() * 1000.
            );
        }
    }
    if let Some(audio) = &info.audio {
        write_field(&mut text, "音频声道布局", audio.channels.as_deref());
    }
    Some(text)
}

fn write_field(text: &mut String, label: &str, field: Option<&str>) {
    if let Some(value) = field {
        let _ = write!(text, "\n{label}  {value}");
    }
}

fn report(
    status: Option<&Status>,
    media_id: Option<String>,
    rates: ViewRates,
    audio_only: bool,
) -> Option<Groups> {
    let status = status?;
    let info = status.info.as_deref()?;
    let stats = &status.stats;
    let stream = info.video.as_ref().filter(|_| !audio_only);
    let video = stream.map_or_else(Vec::new, |video| {
        let mut rows = vec![
            Row::new(
                "视频流",
                join([
                    video.resolution.map(|[width, height]| format!("{width}×{height}")),
                    video.codec.as_deref().map(codec_name).map(str::to_owned),
                    stats
                        .video_bitrate
                        .map(|bps| format!("{:.1} Mbps", bps as f64 / 1_000_000.)),
                ]),
            ),
            Row {
                key: "交付 / 片源",
                value: frame_rate(stats.render_fps, video.source_fps),
                drops: drop_count(stats),
            },
            Row::new(
                "显示器",
                rates.interval.filter(|i| !i.is_zero()).map_or_else(
                    || UNKNOWN.to_owned(),
                    |interval| format!("{:.2} Hz", 1. / interval.as_secs_f64()),
                ),
            ),
            Row::new("重绘帧率", {
                let rate =
                    |fps: Option<f64>| fps.map_or_else(|| "—".to_owned(), |fps| format!("{fps:.1}"));
                format!("界面 {} · 弹幕 {} fps", rate(rates.ui), rate(rates.danmaku))
            }),
            Row::new("色彩空间", color_summary(&video.color)),
            Row::new(
                "解码方式",
                video.hardware_decoder.as_ref().map_or_else(
                    || UNKNOWN.to_owned(),
                    |decoder| match decoder {
                        HardwareDecoder::Software => "软解 (lavc)".to_owned(),
                        HardwareDecoder::Hardware(name) => format!("{} (硬解)", decoder_name(name)),
                    },
                ),
            ),
        ];
        let interpolation = status.interpolation;
        if interpolation.state != media_core::playback::interpolation::State::Off {
            let mut value =
                format!("{} · {}", interpolation.engine.label(), interpolation.state.label());
            if interpolation.state.doubled() {
                let mode = match interpolation.quality {
                    media_core::playback::interpolation::Quality::Performance => "性能",
                    media_core::playback::interpolation::Quality::Balanced => "均衡",
                    _ => "画质",
                };
                let _ = write!(value, " · {mode}");
            }
            rows.push(Row::new("实时插帧", value));
            if let Some(elapsed) = interpolation.inference
                && interpolation.state.doubled()
            {
                rows.push(Row::new("最近推理", format!("{:.2} ms", elapsed.as_secs_f64() * 1000.)));
            }
        }
        let enhancement = status.super_resolution;
        let preset = enhancement.selected.label();
        let requested = enhancement.requested.label();
        let downgraded = enhancement.requested != enhancement.selected;
        if downgraded && enhancement.state != EnhancementState::Off {
            rows.push(Row::new("性能降级", format!("{requested} → {preset}")));
        }
        let value = if downgraded && enhancement.state == EnhancementState::Off {
            format!("{requested} · 已自动关闭")
        } else if enhancement.state == EnhancementState::Recovered
            && let Some(pipeline) = enhancement.pipeline
        {
            format!("{preset} · 已改用 {}", pipeline.label())
        } else if let Some(state) = enhancement_status(enhancement.state) {
            format!("{preset} · {state}")
        } else {
            match enhancement.pipeline {
                Some(p) if p.label() != preset => format!("{preset} · {}", p.label()),
                _ => preset.to_owned(),
            }
        };
        rows.push(Row::new("画面增强", value));
        if let Some(call) = stats.render_call {
            rows.push(Row::new(
                "渲染调用",
                format!(
                    "中位 {:.2} · P95 {:.2} ms",
                    call.p50.as_secs_f64() * 1000.,
                    call.p95.as_secs_f64() * 1000.
                ),
            ));
        }
        if let Some(interval) = stats.delivery_interval {
            let mut value = format!("P95 {:.2} ms", interval.p95.as_secs_f64() * 1000.);
            if let Some(fps) = video.source_fps.map(|fps| fps * status.speed)
                && fps.is_finite()
                && fps > 0.
            {
                let _ = write!(
                    value,
                    " · 预算 {:.2} ms",
                    1000. / fps / if interpolation.state.doubled() { 2. } else { 1. }
                );
            }
            rows.push(Row::new("交付间隔", value));
        }
        rows
    });
    let audio = info.audio.as_ref().map_or_else(Vec::new, |audio| {
        let mut rows = vec![Row::new(
            "音频流",
            join([
                audio.codec.as_deref().map(codec_name).map(str::to_owned),
                audio.sample_rate.map(sample_rate),
                channels(audio),
                stats
                    .audio_bitrate
                    .map(|bps| format!("{:.0} kbps", bps as f64 / 1_000.)),
            ]),
        )];
        if stream.is_some() {
            rows.push(Row::new(
                "音画偏移",
                stats.av_offset_seconds.map_or_else(
                    || UNKNOWN.to_owned(),
                    |seconds| format!("{:+.1} ms", seconds * 1_000.),
                ),
            ));
        }
        rows
    });
    let mut source = vec![Row::new("实时缓冲", buffer_summary(stats))];
    source.extend(cdn_rows(info, audio_only));
    source.extend(media_id.map(|id| Row::new("媒体标识", id)));
    Some([video, audio, source])
}

#[derive(PartialEq, Eq)]
struct Row {
    key: &'static str,
    value: String,
    drops: Option<Drops>,
}

impl Row {
    fn new(key: &'static str, value: impl Into<String>) -> Self {
        Self { key, value: value.into(), drops: None }
    }

    fn render(self, palette: Palette) -> Div {
        div()
            .flex()
            .items_center()
            .min_w_0()
            .h(px(22.))
            .child(
                div()
                    .w(px(KEY_WIDTH))
                    .flex_none()
                    .truncate()
                    .text_color(rgb(palette.muted))
                    .child(self.key),
            )
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .gap_1()
                    .font_features(tabular_numbers())
                    .text_color(rgb(palette.ink))
                    .child(div().min_w_0().truncate().child(self.value))
                    .children(self.drops.map(|drops| {
                        div()
                            .min_w_0()
                            .truncate()
                            .when(drops.count > 0, |value| value.text_color(rgb(palette.warning.ink)))
                            .child(format!("· {}", drops.label))
                    })),
            )
    }
}

#[derive(PartialEq, Eq)]
struct Drops {
    count: u64,
    label: String,
}

fn drop_count(stats: &PlaybackStats) -> Option<Drops> {
    let (key, count) = match (stats.decoder_dropped_frames, stats.output_dropped_frames) {
        (Some(decoder), Some(output)) => ("丢帧", decoder.saturating_add(output)),
        (Some(decoder), None) => ("解码丢帧", decoder),
        (None, Some(output)) => ("输出丢帧", output),
        (None, None) => return None,
    };
    Some(Drops { count, label: format!("{key} {count}") })
}

fn frame_rate(render: Option<f64>, source: Option<f64>) -> String {
    if render.is_none() && source.is_none() {
        return UNKNOWN.to_owned();
    }
    let render = render.map_or_else(|| "—".to_owned(), |fps| format!("{fps:.1}"));
    let source = source.map_or_else(|| "—".to_owned(), source_fps);
    format!("{render} / {source} fps")
}

pub fn source_fps(fps: f64) -> String {
    format!("{fps:.3}")
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned()
}

fn color_summary(color: &VideoColor) -> String {
    join([
        color
            .primaries
            .as_deref()
            .map(|value| match value {
                "bt.709" => "BT.709",
                "bt.2020" => "BT.2020",
                "dci-p3" => "DCI-P3",
                "display-p3" => "Display P3",
                other => other,
            })
            .map(str::to_owned),
        color.bit_depth.map(|bits| format!("{bits}-bit")),
        color.dynamic_range.as_ref().map(|range| match range {
            DynamicRange::Sdr => "SDR".to_owned(),
            DynamicRange::Pq => "HDR (PQ)".to_owned(),
            DynamicRange::Hlg => "HLG".to_owned(),
            DynamicRange::Hdr10 => "HDR10".to_owned(),
            DynamicRange::DolbyVision { profile, .. } => format!("Dolby Vision P{profile}"),
        }),
    ])
}

fn codec_name(codec: &str) -> &str {
    match codec {
        "h264" => "H.264 (AVC)",
        "hevc" => "H.265 (HEVC)",
        "av1" => "AV1",
        "vp9" => "VP9",
        "aac" => "AAC",
        "ac3" => "AC-3",
        "eac3" => "E-AC-3",
        "flac" => "FLAC",
        "opus" => "Opus",
        other => other,
    }
}

fn decoder_name(decoder: &str) -> String {
    match decoder.strip_suffix("-copy").unwrap_or(decoder) {
        "videotoolbox" => "VideoToolbox",
        "d3d11va" => "D3D11VA",
        "dxva2" => "DXVA2",
        "vaapi" => "VA-API",
        "nvdec" => "NVDEC",
        "vulkan" => "Vulkan",
        other => other,
    }
    .to_owned()
        + if decoder.ends_with("-copy") { "-copy" } else { "" }
}

fn sample_rate(hz: u32) -> String {
    let khz = f64::from(hz) / 1_000.;
    format!("{khz} kHz")
}

fn channels(audio: &AudioStreamInfo) -> Option<String> {
    if let Some(layout) = audio.channels.as_deref() {
        let layout = layout.split_once('(').map_or(layout, |(base, _)| base);
        match layout {
            "mono" => return Some("1.0ch".to_owned()),
            "stereo" => return Some("2.0ch".to_owned()),
            layout
                if layout.split_once('.').is_some_and(|(main, lfe)| {
                    main.parse::<u8>().is_ok() && lfe.parse::<u8>().is_ok()
                }) =>
            {
                return Some(format!("{layout}ch"));
            }
            _ => {}
        }
    }
    audio.channel_count.map(|count| format!("{count}ch"))
}

fn buffer_summary(stats: &PlaybackStats) -> String {
    let buffer = match (stats.buffer_seconds, stats.buffer_bytes) {
        (Some(seconds), Some(bytes)) => {
            Some(format!("{seconds:.1} 秒 ({:.1} MiB)", bytes as f64 / 1_048_576.))
        }
        (Some(seconds), None) => Some(format!("{seconds:.1} 秒")),
        (None, Some(bytes)) => Some(format!("{:.1} MiB", bytes as f64 / 1_048_576.)),
        (None, None) => None,
    };
    join([
        buffer,
        stats.input_bytes_per_second.map(|bytes| {
            if (1..100_000).contains(&bytes) {
                format!("{:.1} kB/s", bytes as f64 / 1_000.)
            } else {
                format!("{:.1} MB/s", bytes as f64 / 1_000_000.)
            }
        }),
    ])
}

fn cdn_rows(info: &PlaybackInfo, audio_only: bool) -> Vec<Row> {
    match (info.video_cdn.as_ref().filter(|_| !audio_only), info.audio_cdn.as_ref()) {
        (Some(video), Some(audio)) if video.host != audio.host => vec![
            Row::new("视频 CDN", video.host.clone()),
            Row::new("音频 CDN", audio.host.clone()),
        ],
        (Some(endpoint), _) | (_, Some(endpoint)) => vec![Row::new("CDN", endpoint.host.clone())],
        (None, None) => Vec::new(),
    }
}

fn join(parts: impl IntoIterator<Item = Option<String>>) -> String {
    let parts = parts.into_iter().flatten().collect::<Vec<_>>();
    if parts.is_empty() {
        UNKNOWN.to_owned()
    } else {
        parts.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use media_core::playback::{
        CdnEndpoint, Enhancement, EnhancementPipeline, FrameTimings, SuperResolution, VideoStreamInfo,
    };

    use super::*;

    fn video_text(status: &Status, media_id: Option<String>, rates: ViewRates) -> Option<String> {
        let groups = report(Some(status), media_id, rates, false)?;
        copy_text(status, &groups, false)
    }

    #[test]
    fn audio_statistics_exclude_video_even_during_a_track_switch() {
        let status = Status {
            info: Some(Arc::new(PlaybackInfo {
                video: Some(VideoStreamInfo::default()),
                audio: Some(AudioStreamInfo { sample_rate: Some(48_000), ..Default::default() }),
                video_cdn: Some(CdnEndpoint {
                    host: "v.example".into(),
                    url: "https://v.example/video".into(),
                }),
                audio_cdn: Some(CdnEndpoint {
                    host: "a.example".into(),
                    url: "https://a.example/audio".into(),
                }),
            })),
            ..Default::default()
        };
        let groups = report(Some(&status), Some("CID 1".into()), ViewRates::default(), true).unwrap();
        let text = copy_text(&status, &groups, true).unwrap();
        assert!(text.starts_with("音频统计信息\n"));
        assert!(text.contains("音频流  48 kHz"));
        assert!(text.contains("媒体标识  CID 1"));
        assert!(text.contains("音频 CDN URL  https://a.example/audio"));
        assert!(!text.contains("视频") && !text.contains("音画偏移") && !text.contains("v.example"));
    }

    #[test]
    fn video_delivery_and_overlay_paints_have_independent_rates() {
        let mut overlay = PaintRate::default();
        let start = Instant::now();
        for n in 0..=120 {
            let now = start + Duration::from_secs_f64(f64::from(n) / 120.);
            overlay.record(now);
            overlay.record(now);
        }
        let status = Status {
            info: Some(Arc::new(PlaybackInfo {
                video: Some(VideoStreamInfo {
                    source_fps: Some(24_000. / 1001.),
                    ..Default::default()
                }),
                ..Default::default()
            })),
            stats: PlaybackStats { render_fps: Some(24.), ..Default::default() },
            ..Status::default()
        };
        let rates = ViewRates {
            interval: Some(Duration::from_secs_f64(1. / 120.)),
            ui: Some(3.),
            danmaku: overlay.fps(),
        };
        let text = video_text(&status, None, rates).unwrap_or_default();
        assert!(text.contains("24.0 / 23.976 fps"));
        assert!(text.contains("120.00 Hz"));
        assert!(text.contains("界面 3.0 · 弹幕 120.0 fps"));
    }

    #[test]
    fn profiler_uses_playback_rate_and_distinguishes_delivery_from_render_calls() {
        use std::time::Duration;
        let mut status = Status {
            speed: 2.,
            info: Some(Arc::new(PlaybackInfo {
                video: Some(VideoStreamInfo { source_fps: Some(30.), ..Default::default() }),
                ..Default::default()
            })),
            ..Default::default()
        };
        status.stats.delivery_interval = Some(FrameTimings {
            samples: 59,
            p50: Duration::from_millis(16),
            p95: Duration::from_millis(18),
        });
        let direct = video_text(&status, None, ViewRates::default()).unwrap_or_default();
        assert!(direct.contains("交付间隔  P95 18.00 ms · 预算 16.67 ms"));
        assert!(!direct.contains("渲染调用"));
        status.stats.render_call = Some(FrameTimings {
            samples: 60,
            p50: Duration::from_micros(1500),
            p95: Duration::from_millis(7),
        });
        status.speed = 0.;
        let copied = video_text(&status, None, ViewRates::default()).unwrap_or_default();
        assert!(!copied.contains("预算"));
        assert!(copied.contains("渲染调用  中位 1.50 · P95 7.00 ms"));
        assert!(copied.contains("60 次 libmpv 调用，不含交付调度"));
        assert!(copied.contains("59 次 · 中位 16.00 ms"));
    }

    #[test]
    fn video_statistics_distinguish_bypass_direct_output_failure_and_automatic_shutdown() {
        let mut status = Status {
            info: Some(Arc::new(PlaybackInfo {
                video: Some(VideoStreamInfo::default()),
                ..Default::default()
            })),
            ..Default::default()
        };
        let copied =
            |status: &Status| video_text(status, None, ViewRates::default()).unwrap_or_default();
        assert!(copied(&status).contains("\n画面增强  原画\n"));
        status.super_resolution = Enhancement {
            requested: SuperResolution::Automatic,
            selected: SuperResolution::Automatic,
            pipeline: Some(EnhancementPipeline::Preset(SuperResolution::Apple)),
            state: EnhancementState::Submitted,
        };
        assert!(copied(&status).contains("画面增强  自动 · Apple 低延迟"));
        status.super_resolution = Enhancement {
            requested: SuperResolution::ArtCnnC4F16,
            selected: SuperResolution::ArtCnnC4F16,
            pipeline: Some(EnhancementPipeline::ArtCnnCfl),
            state: EnhancementState::Submitted,
        };
        let text = copied(&status);
        assert!(text.contains("画面增强  通用 · 质量 · ArtCNN C4F16 + CfL"));
        assert!(!text.contains("性能降级"));
        status.super_resolution.state = EnhancementState::Recovered;
        status.super_resolution.pipeline = Some(EnhancementPipeline::Preset(SuperResolution::Fsrcnnx));
        let text = copied(&status);
        assert!(text.contains("通用 · 质量 · 已改用 FSRCNNX 8"));
        assert!(!text.contains("ArtCNN"));
        for (state, expected) in [
            (EnhancementState::Pending, "准备中"),
            (EnhancementState::Bypassed, "放大倍率不足"),
            (EnhancementState::Direct, "原画直出"),
            (EnhancementState::Unavailable, "当前不可用"),
            (EnhancementState::Failed, "加载失败，使用原画"),
        ] {
            let previous = status.clone();
            status.super_resolution = Enhancement {
                pipeline: None,
                requested: SuperResolution::Fsrcnnx,
                selected: SuperResolution::Fsrcnnx,
                state,
            };
            assert!(changed(&previous, &status));
            let text = copied(&status);
            assert!(text.contains(&format!("画面增强  通用 · 性能 · {expected}")));
        }
        status.super_resolution.selected = SuperResolution::Off;
        status.super_resolution.state = EnhancementState::Off;
        let text = copied(&status);
        assert!(text.contains("画面增强  通用 · 性能 · 已自动关闭"));
        assert!(!text.contains("性能降级"));
    }

    #[test]
    fn shared_cdn_has_one_row_and_two_clipboard_urls() {
        let endpoint = |host, url: &str| CdnEndpoint { host: String::from(host), url: url.to_owned() };
        let mut info = PlaybackInfo {
            video_cdn: Some(endpoint("media.example", "https://media.example/video.m4s")),
            audio_cdn: Some(endpoint("media.example", "https://media.example/audio.m4s")),
            ..PlaybackInfo::default()
        };
        let status = Status {
            info: Some(Arc::new(info.clone())),
            ..Status::default()
        };
        let copied = video_text(&status, Some("BV1xx411c7mD · CID 1".to_owned()), ViewRates::default())
            .unwrap_or_default();
        assert!(copied.contains("\nCDN  media.example\n"));
        assert!(copied.contains("\n视频 CDN URL  https://media.example/video.m4s"));
        assert!(copied.contains("\n音频 CDN URL  https://media.example/audio.m4s"));
        assert!(copied.contains("\n媒体标识  BV1xx411c7mD · CID 1"));
        assert_eq!(cdn_rows(&info, false).len(), 1);

        info.audio_cdn = Some(endpoint("audio.example", "https://audio.example/audio.m4s"));
        let keys: Vec<_> = cdn_rows(&info, false).into_iter().map(|row| row.key).collect();
        assert_eq!(keys, ["视频 CDN", "音频 CDN"]);
    }

    #[test]
    fn copied_stats_report_current_values_and_skip_control_bar_settings() {
        let info = PlaybackInfo {
            video: Some(VideoStreamInfo {
                source_fps: Some(60.),
                hardware_decoder: Some(HardwareDecoder::Hardware("videotoolbox".to_owned())),
                ..VideoStreamInfo::default()
            }),
            audio: Some(AudioStreamInfo {
                codec: Some("eac3".to_owned()),
                sample_rate: Some(48_000),
                channels: Some("5.1(side)".to_owned()),
                ..AudioStreamInfo::default()
            }),
            ..PlaybackInfo::default()
        };
        let mut status = Status {
            speed: 1.5,
            volume: Some(90),
            info: Some(Arc::new(info)),
            stats: PlaybackStats {
                render_fps: Some(59.9),
                decoder_dropped_frames: Some(0),
                output_dropped_frames: Some(0),
                audio_bitrate: Some(192_000),
                buffer_seconds: Some(24.5),
                input_bytes_per_second: Some(3_400_000),
                ..PlaybackStats::default()
            },
            ..Status::default()
        };
        let initial = video_text(&status, None, ViewRates::default()).unwrap_or_default();
        assert!(initial.contains("交付 / 片源  59.9 / 60 fps · 丢帧 0"));
        assert!(initial.contains("mpv 解码丢帧  0"));
        assert!(initial.contains("mpv 输出丢帧  0"));
        assert!(initial.contains("解码方式  VideoToolbox (硬解)"));
        assert!(initial.contains("音频流  E-AC-3 · 48 kHz · 5.1ch · 192 kbps"));
        assert!(initial.contains("音画偏移  未报告"));
        assert!(initial.contains("实时缓冲  24.5 秒 · 3.4 MB/s"));
        assert!(!initial.contains("倍速"));
        assert!(!initial.contains("音量"));

        status.super_resolution = Enhancement {
            pipeline: Some(EnhancementPipeline::MetalAnime4kS),
            requested: SuperResolution::Anime4kM,
            selected: SuperResolution::Anime4kS,
            state: EnhancementState::Submitted,
        };
        status.stats.av_offset_seconds = Some(0.0012);
        status.stats.buffer_seconds = Some(4.5);
        let next = video_text(&status, None, ViewRates::default()).unwrap_or_default();
        assert!(next.contains("性能降级  番剧 · 质量 → 番剧 · 性能"));
        assert!(next.contains("画面增强  番剧 · 性能 · Anime4K ×2 S + CfL"));
        assert!(next.contains("音画偏移  +1.2 ms"));
        assert!(next.contains("实时缓冲  4.5 秒 · 3.4 MB/s"));
    }
}
