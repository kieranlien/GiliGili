use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::{DynamicRange, PerformanceMonitor, PlaybackStats, VideoStreamInfo};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct Interpolation {
    pub enabled: bool,
    pub engine: Engine,
    pub quality: Quality,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    #[default]
    Auto,
    VideoToolbox,
    Rife,
}

impl Interpolation {
    pub fn for_video(mut self, video: &VideoStreamInfo) -> Self {
        let engine = self.engine.resolve();
        self.quality = match (engine, self.quality) {
            (Engine::Rife, Quality::Adaptive) => {
                if video.resolution.is_some_and(|[w, h]| w.max(h) >= 1280) {
                    Quality::Performance
                } else {
                    Quality::Balanced
                }
            }
            (Engine::VideoToolbox, Quality::Adaptive | Quality::Balanced) => {
                if video.resolution.is_some_and(|[w, h]| w.max(h) > 1280)
                    || video.source_fps.is_some_and(|fps| fps > 25.)
                {
                    Quality::Performance
                } else {
                    Quality::High
                }
            }
            _ => self.quality,
        };
        self
    }
}

impl Engine {
    pub fn resolve(self) -> Self {
        match self {
            Self::Auto if cfg!(target_os = "macos") => Self::VideoToolbox,
            Self::Auto => Self::Rife,
            other => other,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "自动",
            Self::VideoToolbox => "VideoToolbox",
            Self::Rife => "RIFE 4.6",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    #[default]
    Adaptive,
    Performance,
    Balanced,
    High,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum State {
    #[default]
    Off,
    Waiting,
    Warming,
    Active,
    Static,
    Cut,
    Speed,
    Resolution,
    Rate,
    Color,
    Unsupported,
    Missing,
    VulkanUnavailable,
    Failed,
    Overloaded,
    Late,
    Discontinuity,
}

impl State {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::Waiting => "等待连续帧",
            Self::Warming => "预热中",
            Self::Active => "2×",
            Self::Static => "静止 · 复用原帧",
            Self::Cut => "切镜 · 复用原帧",
            Self::Speed => "仅支持正常倍速",
            Self::Resolution => "分辨率超出范围",
            Self::Rate => "仅支持 15–30 fps",
            Self::Color => "仅支持 8 位 SDR",
            Self::Unsupported => "设备或帧格式不支持",
            Self::Missing => "需要安装组件",
            Self::VulkanUnavailable => "Vulkan 不可用 · 请检查显卡驱动",
            Self::Failed => "引擎异常 · 稍后重试",
            Self::Overloaded => "负载过高 · 冷却中",
            Self::Late => "推理超时",
            Self::Discontinuity => "时间戳不连续",
        }
    }

    pub fn doubled(self) -> bool {
        matches!(self, Self::Active | Self::Static | Self::Cut)
    }

    pub fn requires_restart(self) -> bool {
        matches!(
            self,
            Self::Failed | Self::Missing | Self::Unsupported | Self::VulkanUnavailable
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub state: State,
    pub engine: Engine,
    pub quality: Quality,
    pub inference: Option<Duration>,
}

pub fn eligible(video: &VideoStreamInfo, speed: f64) -> Result<f64, State> {
    if speed != 1. {
        return Err(State::Speed);
    }
    let [w, h] = video.resolution.ok_or(State::Waiting)?;
    if w.min(h) == 0 || w.max(h) > 1920 || w.min(h) > 1080 {
        return Err(State::Resolution);
    }
    if video.color.dynamic_range != Some(DynamicRange::Sdr) || video.color.bit_depth != Some(8) {
        return Err(State::Color);
    }
    video
        .source_fps
        .filter(|fps| (15.0..=30.01).contains(fps))
        .ok_or(State::Rate)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Timing {
    pub midpoint: f64,
    pub budget: Duration,
}

impl Timing {
    pub fn between(previous: f64, current: f64, fps: f64) -> Option<Self> {
        let gap = current - previous;
        if !(0.0..=i32::MAX as f64).contains(&previous)
            || !(15.0..=30.01).contains(&fps)
            || !(0.75..=1.25).contains(&(gap * fps))
        {
            return None;
        }
        Some(Self {
            midpoint: previous + gap * 0.5,
            budget: Duration::from_secs_f64((gap * 0.48).min(0.020)),
        })
    }
}

pub fn classify(mean_difference: f32, changed_fraction: f32) -> State {
    if mean_difference < 0.6 && changed_fraction < 0.002 {
        State::Static
    } else if mean_difference > 42. && changed_fraction > 0.65 {
        State::Cut
    } else {
        State::Active
    }
}

#[derive(Default)]
pub struct Load {
    monitor: PerformanceMonitor,
    misses: u8,
    light_until: Option<Instant>,
    cooldown: Option<(Instant, State)>,
}

impl Load {
    pub fn quality(&mut self, now: Instant, requested: Quality) -> Result<Quality, State> {
        if let Some((until, state)) = self.cooldown {
            if now < until {
                return Err(state);
            }
            self.cooldown = None;
        }
        Ok(if self.light_until.is_some_and(|until| now < until) {
            Quality::Performance
        } else if requested == Quality::Adaptive {
            Quality::High
        } else {
            requested
        })
    }

    pub fn sample(&mut self, now: Instant, stats: &PlaybackStats, fps: f64, quality: Quality) {
        if self.monitor.overloaded(now, stats, Some(fps * 2.)) {
            self.reduce(now, quality);
        }
    }

    pub fn outcome(&mut self, now: Instant, quality: Quality, state: State) {
        match state {
            state if state.requires_restart() => {
                self.cooldown = Some((now + Duration::from_secs(15), state));
            }
            State::Late => {
                self.misses += 1;
                if self.misses >= 3 {
                    self.reduce(now, quality);
                }
            }
            State::Active | State::Static | State::Cut => self.misses = 0,
            _ => {}
        }
    }

    fn reduce(&mut self, now: Instant, quality: Quality) {
        self.misses = 0;
        self.monitor = PerformanceMonitor::default();
        if quality == Quality::Performance {
            self.cooldown = Some((now + Duration::from_secs(8), State::Overloaded));
        }
        self.light_until = Some(now + Duration::from_secs(30));
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Components {
    pub native: bool,
    pub downloadable: bool,
    pub installed: bool,
    pub package_present: bool,
    pub lossless_scaling: bool,
    pub lsfg_settings: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ComponentAction {
    Inspect,
    Install,
    Uninstall,
    ClearCache,
    ConfigureLosslessScaling,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_requires_known_low_rate_sdr_at_normal_speed() {
        let mut video = VideoStreamInfo {
            resolution: Some([1080, 1920]),
            source_fps: Some(23.976),
            ..Default::default()
        };
        video.color.bit_depth = Some(8);
        video.color.dynamic_range = Some(DynamicRange::Sdr);
        assert_eq!(eligible(&video, 1.), Ok(23.976));
        assert_eq!(eligible(&video, 1.25), Err(State::Speed));
        video.color.dynamic_range = Some(DynamicRange::Hlg);
        assert_eq!(eligible(&video, 1.), Err(State::Color));
        video.color.dynamic_range = Some(DynamicRange::Sdr);
        video.source_fps = Some(60.);
        assert_eq!(eligible(&video, 1.), Err(State::Rate));
        video.resolution = Some([3840, 2160]);
        assert_eq!(eligible(&video, 1.), Err(State::Resolution));
    }

    #[test]
    fn automatic_quality_depends_on_engine_and_source_without_replacing_manual_preferences() {
        let video = VideoStreamInfo {
            resolution: Some([1280, 720]),
            source_fps: Some(24.),
            ..Default::default()
        };
        let mut prefs = Interpolation {
            enabled: true,
            engine: Engine::Rife,
            quality: Quality::Adaptive,
        };
        assert_eq!(prefs.for_video(&video).quality, Quality::Performance);
        prefs.engine = Engine::VideoToolbox;
        assert_eq!(prefs.for_video(&video).quality, Quality::High);
        let fast = VideoStreamInfo { source_fps: Some(30.), ..video };
        assert_eq!(prefs.for_video(&fast).quality, Quality::Performance);
        prefs.quality = Quality::High;
        assert_eq!(prefs.for_video(&fast), prefs);
    }

    #[test]
    fn only_adjacent_pts_produce_a_midpoint() {
        let timing = Timing::between(10., 10.041, 24.).unwrap();
        assert!((timing.midpoint - 10.0205).abs() < 1e-8);
        for pts in [9.96, 10., 10.01, 10.09, f64::NAN, f64::INFINITY] {
            assert_eq!(Timing::between(10., pts, 24.), None);
        }
        assert_eq!(classify(0.1, 0.), State::Static);
        assert_eq!(classify(80., 0.8), State::Cut);
        assert_eq!(classify(1., 0.01), State::Active);
    }

    #[test]
    fn overload_steps_down_pauses_and_recovers_after_cooldown() {
        let mut load = Load::default();
        let start = Instant::now();
        for quality in [Quality::High, Quality::Performance] {
            assert_eq!(load.quality(start, Quality::Adaptive), Ok(quality));
            for _ in 0..3 {
                load.outcome(start, quality, State::Late);
            }
        }
        let mut after = |seconds| load.quality(start + Duration::from_secs(seconds), Quality::Adaptive);
        assert_eq!(after(7), Err(State::Overloaded));
        assert_eq!(after(9), Ok(Quality::Performance));
        assert_eq!(after(31), Ok(Quality::High));
    }
}
