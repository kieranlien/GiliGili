use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use video_frame::{Presentation, VideoRange};

use super::PlaybackStats;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EnhancementTier {
    Performance,
    Quality,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnhancementPreset {
    Original,
    Anime(EnhancementTier),
    General(EnhancementTier),
}

impl EnhancementPreset {
    pub fn mode(self) -> SuperResolution {
        use EnhancementTier::*;
        match self {
            Self::Original => SuperResolution::Off,
            Self::Anime(Quality) => SuperResolution::Anime4kM,
            Self::Anime(Performance) => SuperResolution::Anime4kS,
            Self::General(Performance) => SuperResolution::Fsrcnnx,
            Self::General(Quality) => SuperResolution::ArtCnnC4F16,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HdrOutput {
    Off,
    #[default]
    Auto,
    Expand,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SuperResolution {
    #[default]
    Off,
    Automatic,
    Apple,
    Fsr,
    Fsrcnnx,
    Eco,
    ArtCnnC4F16,
    Anime4kS,
    Anime4kM,
}

impl SuperResolution {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "原画",
            Self::Automatic => "自动",
            Self::Apple => "Apple 低延迟",
            Self::Fsr => "AMD FSR 1.0",
            Self::Fsrcnnx => "通用 · 性能",
            Self::Eco => "省电",
            Self::ArtCnnC4F16 => "通用 · 质量",
            Self::Anime4kS => "番剧 · 性能",
            Self::Anime4kM => "番剧 · 质量",
        }
    }

    pub fn lighter(self) -> Self {
        match self {
            Self::Anime4kM => Self::Anime4kS,
            Self::ArtCnnC4F16 => Self::Fsrcnnx,
            Self::Fsrcnnx => Self::Off,
            Self::Automatic | Self::Fsr => Self::Eco,
            Self::Apple | Self::Anime4kS | Self::Eco | Self::Off => Self::Off,
        }
    }

    pub fn fits(self, source: [u32; 2], output: [u32; 2], limit: u32) -> bool {
        if output.into_iter().any(|axis| axis > limit) {
            return false;
        }
        let doubled =
            matches!(self, Self::Anime4kS | Self::Anime4kM | Self::Fsrcnnx | Self::ArtCnnC4F16);
        !doubled || source.into_iter().all(|axis| axis <= limit / 2)
    }

    pub fn needs_upscale(self, source: [u32; 2], output: [u32; 2]) -> bool {
        let threshold = match self {
            Self::Off => return false,
            Self::Automatic | Self::Apple | Self::Eco | Self::Fsr => 10,
            Self::Anime4kS | Self::Anime4kM => 12,
            Self::Fsrcnnx | Self::ArtCnnC4F16 => 13,
        };
        source
            .into_iter()
            .zip(output)
            .all(|(input, target)| input > 0 && u64::from(target) * 10 > u64::from(input) * threshold)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EnhancementPipeline {
    D3d11,
    Bilinear,
    Preset(SuperResolution),
    FsrcnnxCfl,
    ArtCnnCfl,
    Anime4kSCfl,
    Anime4kMCfl,
    MetalFsrcnnx,
    MetalArtCnn,
    MetalFsr,
    MetalAnime4kS,
    MetalAnime4kM,
    Spatial([u32; 2]),
}

impl EnhancementPipeline {
    pub fn adaptive(source: [u32; 2], target: [u32; 2]) -> Option<Self> {
        if source.into_iter().zip(target).any(|(s, t)| s == 0 || t <= s) {
            return None;
        }
        let short = source[0].min(source[1]);
        let long = source[0].max(source[1]);
        if long > 1920 || short > 1080 {
            return None;
        }
        if short <= 540 && long <= 960 {
            return Some(Self::Preset(SuperResolution::Apple));
        }
        if short <= 720 {
            let [w, h] = source.map(|v| v * 3 / 2);
            return Some(Self::Spatial([target[0].min(w), target[1].min(h)]));
        }
        Some(Self::Spatial(target))
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Preset(SuperResolution::Fsrcnnx) => "FSRCNNX 8",
            Self::D3d11 => "D3D11 自适应锐化",
            Self::Bilinear => "双线性缩放",
            Self::Preset(SuperResolution::Anime4kM) => "Anime4K ×2 M",
            Self::Preset(SuperResolution::Anime4kS) => "Anime4K ×2 S",
            Self::Preset(SuperResolution::ArtCnnC4F16) => "ArtCNN C4F16",
            Self::Preset(mode) => mode.label(),
            Self::MetalFsr => "Metal FSR 1.0",
            Self::MetalFsrcnnx | Self::FsrcnnxCfl => "FSRCNNX 8 + CfL",
            Self::MetalArtCnn | Self::ArtCnnCfl => "ArtCNN C4F16 + CfL",
            Self::MetalAnime4kS | Self::Anime4kSCfl => "Anime4K ×2 S + CfL",
            Self::Spatial(_) => "Metal 空间缩放",
            Self::MetalAnime4kM | Self::Anime4kMCfl => "Anime4K ×2 M + CfL",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameBackend {
    #[default]
    Pixels,
    CoreVideo,
    D3d11,
    DmaBuf,
}

#[derive(Clone, Copy, Default)]
pub struct VideoCapabilities {
    pub backend: FrameBackend,
    pub native_filters: bool,
    pub apple_unavailable: bool,
    pub chroma: bool,
    pub rgb: bool,
    pub bit_depth: Option<u8>,
    pub range: Option<super::DynamicRange>,
}

impl VideoCapabilities {
    pub fn presentation(self, hdr: HdrOutput, pipeline: Option<EnhancementPipeline>) -> Presentation {
        use super::DynamicRange::*;
        let range = match (self.backend, hdr, self.range) {
            (FrameBackend::Pixels, _, _) | (_, HdrOutput::Off, _) => VideoRange::Sdr,
            (FrameBackend::CoreVideo, _, Some(DolbyVision { .. })) => VideoRange::Pq,
            (_, _, Some(Pq | Hdr10 | Hlg)) => VideoRange::Pq,
            (_, HdrOutput::Expand, Some(Sdr)) => VideoRange::Expand,
            _ => VideoRange::Sdr,
        };
        Presentation {
            range,
            sharpen: matches!(pipeline, Some(EnhancementPipeline::D3d11)),
        }
    }

    pub fn render_size(
        self,
        pipeline: Option<EnhancementPipeline>,
        source: Option<[u32; 2]>,
        size: [u32; 2],
    ) -> [u32; 2] {
        let Some([w, h]) = source else {
            return size;
        };
        if self.backend == FrameBackend::Pixels || w == 0 || h == 0 {
            return size;
        }
        let [width, height] = size;
        let aspect_error = (u64::from(w) * u64::from(height)).abs_diff(u64::from(h) * u64::from(width));
        if matches!(
            pipeline,
            None | Some(EnhancementPipeline::D3d11 | EnhancementPipeline::Bilinear)
        ) && w <= width
            && h <= height
            && aspect_error <= u64::from(w.max(h))
        {
            [w, h]
        } else {
            size
        }
    }

    pub fn pipeline(self, mode: SuperResolution) -> EnhancementPipeline {
        use EnhancementPipeline::*;
        use SuperResolution::*;
        match mode {
            Automatic => match self.backend {
                FrameBackend::D3d11 => D3d11,
                FrameBackend::CoreVideo | FrameBackend::DmaBuf | FrameBackend::Pixels => Preset(Fsr),
            },
            Eco => Bilinear,
            ArtCnnC4F16 if self.chroma => ArtCnnCfl,
            Fsrcnnx if self.chroma => FsrcnnxCfl,
            Anime4kS if self.chroma => Anime4kSCfl,
            Anime4kM if self.chroma => Anime4kMCfl,
            _ => Preset(mode),
        }
    }

    pub fn select(
        self,
        mode: SuperResolution,
        source: Option<[u32; 2]>,
        size: [u32; 2],
        limit: u32,
    ) -> (EnhancementState, Option<EnhancementPipeline>) {
        use EnhancementState::*;
        use SuperResolution as Mode;
        if mode == Mode::Off {
            return (Off, None);
        }
        let Some(source) = source else {
            return (Pending, None);
        };
        if !mode.needs_upscale(source, size) {
            return (Bypassed, None);
        }
        if !mode.fits(source, size, limit)
            || self.rgb && matches!(mode, Mode::ArtCnnC4F16 | Mode::Fsrcnnx)
        {
            return (Unavailable, None);
        }
        if self.backend == FrameBackend::CoreVideo {
            use super::DynamicRange::{DolbyVision, Hdr10, Pq};
            use EnhancementPipeline as Pipeline;
            if mode == Mode::Eco {
                return (Submitted, Some(Pipeline::Bilinear));
            }
            if !self.native_filters {
                return (Unavailable, None);
            }
            if mode == Mode::Automatic && matches!(self.range, Some(Pq | Hdr10 | DolbyVision { .. })) {
                return (Direct, None);
            }
            if self.bit_depth.is_some_and(|depth| depth != 8)
                || !matches!(self.range, None | Some(super::DynamicRange::Sdr))
            {
                return (Unavailable, None);
            }
            let pipeline = match mode {
                Mode::Automatic => match Pipeline::adaptive(source, size) {
                    Some(Pipeline::Preset(Mode::Apple)) if self.apple_unavailable => {
                        Pipeline::Spatial(size)
                    }
                    Some(pipeline) => pipeline,
                    None => return (Bypassed, None),
                },
                Mode::Apple => Pipeline::Preset(Mode::Apple),
                Mode::Fsr => Pipeline::MetalFsr,
                _ if source[0].max(source[1]) > 4096
                    || u64::from(source[0]) * u64::from(source[1]) > 1920 * 1080 =>
                {
                    return (Recovered, Some(Pipeline::Spatial(size)));
                }
                Mode::Fsrcnnx => Pipeline::MetalFsrcnnx,
                Mode::ArtCnnC4F16 => Pipeline::MetalArtCnn,
                Mode::Anime4kS => Pipeline::MetalAnime4kS,
                Mode::Anime4kM => Pipeline::MetalAnime4kM,
                Mode::Off | Mode::Eco => return (Bypassed, None),
            };
            return (Submitted, Some(pipeline));
        }
        let mode = match mode {
            Mode::Apple => return (Unavailable, None),
            Mode::Automatic
                if self.backend == FrameBackend::D3d11
                    && !self.rgb
                    && Mode::Fsrcnnx.fits(source, size, limit)
                    && source.into_iter().zip(size).all(|(n, out)| out >= n.saturating_mul(2)) =>
            {
                Mode::Fsrcnnx
            }
            other => other,
        };
        (Submitted, Some(self.pipeline(mode)))
    }
}

impl EnhancementPipeline {
    pub fn basic(self) -> Option<Self> {
        use SuperResolution::*;
        match self {
            Self::FsrcnnxCfl | Self::ArtCnnCfl | Self::Preset(ArtCnnC4F16) => {
                Some(Self::Preset(Fsrcnnx))
            }
            Self::MetalAnime4kS | Self::Anime4kSCfl => Some(Self::Preset(Anime4kS)),
            Self::MetalAnime4kM | Self::Anime4kMCfl => Some(Self::Preset(Anime4kM)),
            _ => None,
        }
    }

    pub fn uses_mpv(self) -> bool {
        !matches!(
            self,
            Self::D3d11
                | Self::Bilinear
                | Self::Spatial(_)
                | Self::MetalFsr
                | Self::MetalFsrcnnx
                | Self::MetalArtCnn
                | Self::MetalAnime4kM
                | Self::MetalAnime4kS
                | Self::Preset(SuperResolution::Apple)
        )
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Enhancement {
    pub requested: SuperResolution,
    pub selected: SuperResolution,
    pub state: EnhancementState,
    pub pipeline: Option<EnhancementPipeline>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum EnhancementState {
    #[default]
    Off,
    Pending,
    Submitted,
    Recovered,
    Bypassed,
    Direct,
    Unavailable,
    Failed,
}

#[derive(Default)]
pub struct PerformanceMonitor {
    previous: Option<(Instant, Option<u64>)>,
    slow: u8,
}

impl PerformanceMonitor {
    pub fn overloaded(&mut self, now: Instant, stats: &PlaybackStats, fps: Option<f64>) -> bool {
        let drops = stats.output_dropped_frames;
        let Some((last, previous)) = self.previous else {
            self.previous = Some((now, drops));
            return false;
        };
        let elapsed = now.saturating_duration_since(last);
        if elapsed < Duration::from_secs(1) {
            return false;
        }
        self.previous = Some((now, drops));
        if elapsed > Duration::from_secs(3) || drops < previous {
            self.slow = 0;
            return false;
        }
        let expected = fps.filter(|v| v.is_finite() && *v > 0.);
        let missed = drops.zip(previous).map_or(0, |(n, old)| n.saturating_sub(old));
        let dropping =
            missed >= 2 && missed as f64 >= expected.unwrap_or(30.) * elapsed.as_secs_f64() * 0.05;
        let slow = stats
            .render_fps
            .zip(expected)
            .is_some_and(|(actual, target)| actual > 0. && actual < target * 0.85);
        self.slow = if dropping || slow { self.slow + 1 } else { 0 };
        if self.slow < 3 {
            return false;
        }
        *self = Self::default();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_matches_frame_transport_and_texture_limits() {
        use EnhancementPipeline::*;
        use FrameBackend::{CoreVideo, DmaBuf};
        use SuperResolution::*;
        for (backend, native_filters, expected) in [
            (CoreVideo, true, Preset(Apple)),
            (FrameBackend::D3d11, false, D3d11),
            (DmaBuf, false, Preset(Fsr)),
        ] {
            let caps = VideoCapabilities { backend, native_filters, ..Default::default() };
            let select = |mode, size| caps.select(mode, Some([640, 360]), size, 4096).1;
            assert_eq!(select(Automatic, [960, 540]), Some(expected));
            assert_eq!(select(Automatic, [640, 360]), None);
            assert_eq!(select(Off, [1280, 720]), None);
            assert_eq!(select(Eco, [1280, 720]), Some(Bilinear));
            assert_eq!(
                select(Fsrcnnx, [1280, 720]),
                Some(if native_filters {
                    MetalFsrcnnx
                } else {
                    Preset(Fsrcnnx)
                })
            );
            assert_eq!(
                select(Anime4kM, [1280, 720]),
                Some(if native_filters {
                    MetalAnime4kM
                } else {
                    Preset(Anime4kM)
                })
            );
        }
        let caps = VideoCapabilities {
            backend: FrameBackend::D3d11,
            chroma: true,
            ..Default::default()
        };
        assert_eq!(
            caps.select(Automatic, Some([640, 360]), [1280, 720], 4096).1,
            Some(FsrcnnxCfl)
        );
        assert_eq!(caps.select(Eco, Some([3000, 1500]), [4000, 2000], 4096).1, Some(Bilinear));
        assert_eq!(
            caps.select(Fsrcnnx, Some([3000, 1500]), [4000, 2000], 4096).0,
            EnhancementState::Unavailable
        );
    }

    #[test]
    fn automatic_keeps_pq_native_and_uses_metal_if_the_apple_scaler_is_unavailable() {
        use super::super::DynamicRange::Pq;
        let mut caps = VideoCapabilities {
            backend: FrameBackend::CoreVideo,
            native_filters: true,
            apple_unavailable: true,
            ..Default::default()
        };
        let input = Some([640, 360]);
        let output = [1280, 720];
        let select =
            |caps: VideoCapabilities| caps.select(SuperResolution::Automatic, input, output, 4096);
        assert_eq!(select(caps).1, Some(EnhancementPipeline::Spatial(output)));
        assert_eq!(
            select(VideoCapabilities { native_filters: false, ..caps }),
            (EnhancementState::Unavailable, None)
        );
        caps.range = Some(Pq);
        assert_eq!(select(caps), (EnhancementState::Direct, None));
        let anime =
            |caps: VideoCapabilities| caps.select(SuperResolution::Anime4kM, input, output, 4096).1;
        assert_eq!(anime(caps), None);
        caps.range = Some(super::super::DynamicRange::Sdr);
        caps.bit_depth = Some(10);
        assert_eq!(anime(caps), None);
        caps.bit_depth = Some(8);
        assert_eq!(anime(caps), Some(EnhancementPipeline::MetalAnime4kM));
        assert_eq!(
            caps.render_size(Some(EnhancementPipeline::Bilinear), input, output),
            [640, 360]
        );
        caps.backend = FrameBackend::Pixels;
        assert_eq!(caps.render_size(Some(EnhancementPipeline::Bilinear), input, output), output);
    }

    #[test]
    fn shared_frames_skip_redundant_upscaling_but_keep_filters_and_pixel_aspect() {
        let source = Some([1280, 720]);
        let full = [3840, 2160];
        for backend in [FrameBackend::D3d11, FrameBackend::DmaBuf, FrameBackend::CoreVideo] {
            let caps = VideoCapabilities { backend, ..Default::default() };
            assert_eq!(caps.render_size(None, source, full), [1280, 720]);
            assert_eq!(caps.render_size(None, source, [640, 360]), [640, 360]);
            assert_eq!(caps.render_size(None, Some([720, 576]), full), full);
            assert_eq!(
                caps.render_size(Some(EnhancementPipeline::Preset(SuperResolution::Fsr)), source, full),
                full
            );
        }
        assert_eq!(VideoCapabilities::default().render_size(None, source, full), full);
    }

    #[test]
    fn expansion_only_applies_to_known_sdr_on_shared_surfaces() {
        use super::super::DynamicRange::*;
        for backend in [FrameBackend::CoreVideo, FrameBackend::D3d11, FrameBackend::DmaBuf] {
            let range = |source, hdr| {
                VideoCapabilities { backend, range: source, ..Default::default() }
                    .presentation(hdr, None)
                    .range
            };
            assert_eq!(range(Some(Sdr), HdrOutput::Auto), VideoRange::Sdr);
            assert_eq!(range(Some(Sdr), HdrOutput::Expand), VideoRange::Expand);
            assert_eq!(range(None, HdrOutput::Expand), VideoRange::Sdr);
            if backend == FrameBackend::CoreVideo {
                let dv = Some(DolbyVision { profile: 8, level: Some(10) });
                assert_eq!(range(dv, HdrOutput::Auto), VideoRange::Pq);
                assert_eq!(range(dv, HdrOutput::Expand), VideoRange::Pq);
                assert_eq!(range(dv, HdrOutput::Off), VideoRange::Sdr);
            }
            for source in [Pq, Hdr10, Hlg] {
                assert_eq!(range(Some(source), HdrOutput::Expand), VideoRange::Pq);
                assert_eq!(range(Some(source), HdrOutput::Auto), VideoRange::Pq);
                assert_eq!(range(Some(source), HdrOutput::Off), VideoRange::Sdr);
            }
        }
        let fallback = VideoCapabilities { range: Some(Pq), ..Default::default() };
        assert_eq!(fallback.presentation(HdrOutput::Expand, None).range, VideoRange::Sdr);
    }

    #[test]
    fn adaptive_scaling_uses_source_and_physical_target_dimensions() {
        use EnhancementPipeline::*;
        for (source, target, expected) in [
            ([640, 360], [1280, 720], Some(Preset(SuperResolution::Apple))),
            ([854, 480], [1708, 960], Some(Preset(SuperResolution::Apple))),
            ([960, 540], [1920, 1080], Some(Preset(SuperResolution::Apple))),
            ([1280, 720], [1920, 1080], Some(Spatial([1920, 1080]))),
            ([1280, 720], [3840, 2160], Some(Spatial([1920, 1080]))),
            ([1280, 720], [1600, 900], Some(Spatial([1600, 900]))),
            ([1920, 1080], [2560, 1440], Some(Spatial([2560, 1440]))),
            ([1920, 1080], [3840, 2160], Some(Spatial([3840, 2160]))),
            ([3840, 2160], [3840, 2160], None),
            ([3840, 2160], [7680, 4320], None),
            ([1920, 1080], [1280, 720], None),
        ] {
            assert_eq!(EnhancementPipeline::adaptive(source, target), expected);
            assert_eq!(
                EnhancementPipeline::adaptive([source[1], source[0]], [target[1], target[0]]),
                match expected {
                    Some(Spatial([w, h])) => Some(Spatial([h, w])),
                    other => other,
                }
            );
        }
    }

    #[test]
    fn performance_fallback_preserves_the_preset_family() {
        use SuperResolution::*;
        assert_eq!(Anime4kM.lighter(), Anime4kS);
        assert_eq!(Anime4kS.lighter(), Off);
        assert_eq!(ArtCnnC4F16.lighter(), Fsrcnnx);
        assert_eq!(Fsrcnnx.lighter(), Off);
        assert_eq!(Automatic.lighter(), Eco);
        assert_eq!(Fsr.lighter(), Eco);
        assert_eq!(Eco.lighter(), Off);
        assert_eq!(Off.lighter(), Off);
    }

    #[test]
    fn only_consecutive_slow_windows_trigger_a_downgrade() {
        let mut monitor = PerformanceMonitor::default();
        let start = Instant::now();
        let mut sample = |second, fps, drops| {
            monitor.overloaded(
                start + Duration::from_secs(second),
                &PlaybackStats {
                    render_fps: Some(fps),
                    output_dropped_frames: Some(drops),
                    ..Default::default()
                },
                Some(60.),
            )
        };
        assert!(!sample(0, 60., 100));
        assert!(!sample(1, 60., 104));
        assert!(!sample(1, 60., 104));
        assert!(!sample(2, 60., 108));
        assert!(!sample(3, 60., 108));
        assert!(!sample(4, 60., 112));
        assert!(!sample(5, 60., 116));
        assert!(sample(6, 60., 120));
        assert!(!sample(7, 40., 120));
        assert!(!sample(8, 40., 120));
        assert!(!sample(9, 40., 120));
        assert!(!sample(13, 40., 120));
        assert!(!sample(14, 40., 120));
        assert!(!sample(15, 40., 120));
        assert!(sample(16, 40., 120));
    }
}
