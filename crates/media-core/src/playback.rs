mod enhancement;
pub mod interpolation;
mod presentation;
mod startup;
pub mod stream;

use std::{
    io,
    path::{Path, PathBuf},
    pin::{Pin, pin},
    sync::{
        Arc, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::Thread,
    time::{Duration, Instant},
};

use async_io::Timer;
use futures_util::future::{Either, select};
use serde::{Deserialize, Serialize};

pub use enhancement::{
    Enhancement, EnhancementPipeline, EnhancementPreset, EnhancementState, EnhancementTier,
    FrameBackend, HdrOutput, PerformanceMonitor, SuperResolution, VideoCapabilities,
};
pub use interpolation::Interpolation;
pub use presentation::{DisplayTiming, FramePacer};
pub use startup::{StartupStage, StartupTrace};
pub use video_frame::{BgraImage, SharedFrame, Target};

use crate::{playlist::EndBehavior, source::Source};

const START_WATCHDOG: Duration = stream::START_TIMEOUT.saturating_add(Duration::from_secs(3));

pub const SEEK_SECONDS: i32 = 5;
pub const NORMAL_RATE: u16 = 100;
pub const DEFAULT_RATES: &[u16] = &[50, 75, NORMAL_RATE, 125, 150, 175, 200, 250, 300];

pub trait Backend: Send + Sync {
    fn interpolation_components(
        &self,
        _action: interpolation::ComponentAction,
    ) -> Result<interpolation::Components, String> {
        Ok(Default::default())
    }

    fn warm_up(&self) -> io::Result<()> {
        Ok(())
    }

    fn prepare_video(&self, _options: Options, _user_agent: &'static str) -> io::Result<()> {
        Ok(())
    }

    fn start(
        &self,
        media: Source,
        title: String,
        options: Options,
        user_agent: &'static str,
    ) -> io::Result<(Box<dyn Player>, Updates)>;

    fn start_preview(
        &self,
        media: Source,
        title: String,
        options: Options,
        user_agent: &'static str,
    ) -> io::Result<(Box<dyn Player>, Updates)>;

    fn prepare_vtt(&self, text: &str) -> io::Result<SubtitleFile>;
    fn wait_for_stopped_players(&self);
}

pub trait Player {
    fn switch_audio_only(&self, _enabled: bool) -> bool {
        false
    }

    fn is_running(&self) -> bool {
        true
    }

    fn output_gate(&self) -> OutputGate;
    fn send(&self, command: Command);
    fn resize(&self, width: f32, height: f32, scale: f32);
    fn capture(
        &self,
        frame: SharedFrame,
    ) -> Pin<Box<dyn std::future::Future<Output = Result<BgraImage, String>> + Send>> {
        let (reply, captured) = async_channel::bounded(1);
        self.send(Command::CaptureFrame { frame, reply });
        Box::pin(async move { captured.recv().await.map_err(|_| "播放器已关闭。")? })
    }
}

#[derive(Clone, Default)]
pub struct OutputGate(Arc<OutputGateState>);

#[derive(Default)]
struct OutputGateState {
    levels: Mutex<Option<async_channel::Sender<f32>>>,
    muted: AtomicBool,
    video_hidden: AtomicBool,
    worker: OnceLock<Thread>,
}

impl OutputGate {
    fn set(&self, flag: &AtomicBool, value: bool) {
        if flag.swap(value, Ordering::Release) != value
            && let Some(worker) = self.0.worker.get()
        {
            worker.unpark();
        }
    }

    pub fn subscribe_levels(&self) -> async_channel::Receiver<f32> {
        let (tx, rx) = async_channel::bounded(1);
        *self.0.levels.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        if let Some(worker) = self.0.worker.get() {
            worker.unpark();
        }
        rx
    }

    pub fn levels_requested(&self) -> bool {
        self.0
            .levels
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|tx| !tx.is_closed())
    }

    pub fn publish_level(&self, level: f32) {
        if let Some(tx) = self.0.levels.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let _ = tx.try_send(level);
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.set(&self.0.muted, muted);
    }

    pub fn set_video_visible(&self, visible: bool) {
        self.set(&self.0.video_hidden, !visible);
    }

    pub fn video_visible(&self) -> bool {
        !self.0.video_hidden.load(Ordering::Acquire)
    }

    pub fn same_player(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub fn muted(&self) -> bool {
        self.0.muted.load(Ordering::Acquire)
    }

    pub fn wake_worker_on_change(&self, worker: Thread) {
        let _ = self.0.worker.set(worker);
    }
}

pub enum Frame {
    Pixels(BgraImage),
    Shared(SharedFrame),
}

#[derive(Default)]
pub struct Update {
    pub status: Option<Status>,
    pub frame: Option<Frame>,
}

#[derive(Default)]
struct PendingUpdate {
    update: Update,
    attempt: Option<Instant>,
}

enum Startup {
    Waiting,
    Watching(Timer),
    Finished,
}

pub struct Updates {
    changed: Option<async_channel::Receiver<()>>,
    latest: Arc<Mutex<PendingUpdate>>,
    startup: Startup,
    wake_on_close: Option<Thread>,
}

#[derive(Clone)]
pub struct Reporter {
    changed: async_channel::Sender<()>,
    latest: Arc<Mutex<PendingUpdate>>,
}

impl Updates {
    pub fn channel() -> (Self, Reporter) {
        let (sender, changed) = async_channel::bounded(1);
        let latest = Arc::new(Mutex::new(PendingUpdate::default()));
        let reporter = Reporter { changed: sender, latest: latest.clone() };
        (
            Self {
                changed: Some(changed),
                latest,
                startup: Startup::Waiting,
                wake_on_close: None,
            },
            reporter,
        )
    }

    pub fn wake_worker_on_close(&mut self, worker: Thread) {
        self.wake_on_close = Some(worker);
    }

    fn close(&mut self) {
        self.changed = None;
        if let Some(worker) = self.wake_on_close.take() {
            worker.unpark();
        }
    }

    pub async fn next(&mut self) -> Option<Update> {
        loop {
            let changed = self.changed.as_ref()?.recv();
            let received = match &mut self.startup {
                Startup::Watching(deadline) => match select(pin!(changed), deadline).await {
                    Either::Left((result, _)) => Some(result),
                    Either::Right(_) => None,
                },
                Startup::Waiting | Startup::Finished => Some(changed.await),
            };
            let Some(received) = received else {
                self.close();
                self.startup = Startup::Finished;
                return Some(Update {
                    status: Some(Status {
                        phase: Phase::Failed(stream::StreamError::Timeout.to_string()),
                        ..Status::default()
                    }),
                    frame: None,
                });
            };
            received.ok()?;
            let PendingUpdate { update, attempt } =
                std::mem::take(&mut *self.latest.lock().unwrap_or_else(PoisonError::into_inner));
            if let Some(status) = &update.status
                && status.phase != Phase::Loading
            {
                self.startup = Startup::Finished;
            } else if let Some(attempt) = attempt {
                let expires = attempt + START_WATCHDOG;
                match &mut self.startup {
                    Startup::Waiting => self.startup = Startup::Watching(Timer::at(expires)),
                    Startup::Watching(deadline) => deadline.set_at(expires),
                    Startup::Finished => {}
                }
            }
            if update.status.is_some() || update.frame.is_some() {
                return Some(update);
            }
        }
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        self.close();
    }
}

impl Reporter {
    pub fn is_closed(&self) -> bool {
        self.changed.is_closed()
    }

    pub fn close(&self) {
        self.changed.close();
    }

    pub fn discard(&self) {
        let pending = {
            let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
            self.close();
            std::mem::take(&mut *latest)
        };
        drop(pending);
    }

    pub fn begin_attempt(&self) {
        let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_closed() {
            return;
        }
        latest.attempt = Some(Instant::now());
        let _ = self.changed.try_send(());
    }

    pub fn discard_frame(&self) {
        let frame = self
            .latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .update
            .frame
            .take();
        drop(frame);
    }

    pub fn publish(&self, status: Option<Status>, frame: Option<Frame>) {
        if status.is_none() && frame.is_none() {
            return;
        }
        let previous_frame = {
            let mut latest = self.latest.lock().unwrap_or_else(PoisonError::into_inner);
            if self.is_closed() {
                return;
            }
            if status.is_some() {
                latest.update.status = status;
            }
            frame.and_then(|frame| latest.update.frame.replace(frame))
        };
        let _ = self.changed.try_send(());
        drop(previous_frame);
    }
}

#[cfg(test)]
mod tests {
    use futures_util::FutureExt;

    use super::*;

    #[test]
    fn watchdog_arms_only_after_the_worker_begins_an_attempt() {
        let (mut updates, reporter) = Updates::channel();
        assert!(updates.next().now_or_never().is_none());
        assert!(matches!(updates.startup, Startup::Waiting));

        reporter.begin_attempt();

        assert!(updates.next().now_or_never().is_none());
        assert!(matches!(updates.startup, Startup::Watching(_)));
    }

    #[test]
    fn stalled_start_reports_one_failure_and_closes_the_reporter() {
        let (mut updates, reporter) = Updates::channel();
        updates.startup = Startup::Watching(Timer::at(Instant::now()));

        let update = updates.next().now_or_never().unwrap().unwrap();
        assert!(matches!(
            update.status.unwrap().phase,
            Phase::Failed(message) if message == stream::StreamError::Timeout.to_string()
        ));
        assert!(reporter.is_closed());
        assert!(updates.next().now_or_never().unwrap().is_none());
    }

    #[test]
    fn discarding_a_reporter_removes_queued_and_future_updates() {
        let (mut updates, reporter) = Updates::channel();
        let status = Status { phase: Phase::Playing, ..Status::default() };

        reporter.publish(Some(status.clone()), None);
        reporter.discard();
        reporter.begin_attempt();
        reporter.publish(Some(status), None);

        assert!(updates.next().now_or_never().unwrap().is_none());
        assert!(reporter.latest.lock().unwrap().attempt.is_none());
        assert!(reporter.latest.lock().unwrap().update.status.is_none());
    }

    #[test]
    fn new_candidate_renews_startup_and_a_ready_status_disarms_it() {
        let (mut updates, reporter) = Updates::channel();
        updates.startup = Startup::Watching(Timer::at(Instant::now()));

        reporter.begin_attempt();
        assert!(updates.next().now_or_never().is_none());
        reporter.publish(Some(Status { phase: Phase::Playing, ..Status::default() }), None);

        let update = updates.next().now_or_never().unwrap().unwrap();
        assert!(matches!(update.status.unwrap().phase, Phase::Playing));
        assert!(matches!(updates.startup, Startup::Finished));
        assert!(!reporter.is_closed());
    }
}

pub enum Command {
    SetAudioOnly(bool),
    TogglePause,
    SetPaused(bool),
    Suspend,
    Resume {
        paused: bool,
    },
    SetSpeed(f64),
    SetVolume(u16),
    SetSegmentMute(bool),
    SetSuperResolution(SuperResolution),
    SetHdrOutput(HdrOutput),
    SetInterpolation(Interpolation),
    Resize([u32; 2]),
    SetDisplay(Option<DisplayTiming>),
    CaptureFrame {
        frame: SharedFrame,
        reply: async_channel::Sender<Result<BgraImage, String>>,
    },
    Rotate(u16),
    SetMirror(bool),
    SetSubtitle {
        file: Option<SubtitleFile>,
        revision: u64,
    },
    SeekTo {
        position: f64,
        revision: u64,
    },
    Replay {
        revision: u64,
    },
}

#[derive(Clone)]
pub enum SubtitleFile {
    Local(PathBuf),
    Vtt(Arc<dyn AsRef<Path> + Send + Sync>),
}

impl SubtitleFile {
    pub fn path(&self) -> &Path {
        match self {
            Self::Local(path) => path,
            Self::Vtt(path) => path.as_ref().as_ref(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Video,
    Audio,
    Live { audio_only: bool },
}

impl Mode {
    pub fn vod(audio_only: bool) -> Self {
        if audio_only { Self::Audio } else { Self::Video }
    }

    pub fn audio_only(self) -> bool {
        matches!(self, Self::Audio | Self::Live { audio_only: true })
    }
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize)]
pub struct Start {
    pub position: Option<Duration>,
    pub paused: bool,
}

pub struct Options {
    pub start: Start,
    pub mode: Mode,
    pub video: VideoOptions,
    pub output: OutputOptions,
    pub target: Option<Target>,
    pub mode_switch: bool,
    pub startup_trace: Option<StartupTrace>,
}

#[derive(Clone, Default, PartialEq)]
pub enum Phase {
    #[default]
    Loading,
    Playing,
    Paused,
    Buffering,
    Ended,
    Failed(String),
}

#[derive(Clone, Default, PartialEq)]
pub struct Status {
    pub phase: Phase,
    pub video_routes_exhausted: bool,
    pub position: f64,
    pub duration: f64,
    pub seekable: bool,
    pub seek_revision: u64,
    pub confirmed_position: Option<Duration>,
    pub danmaku_clock: crate::danmaku::Clock,
    pub display_size: Option<[u32; 2]>,
    pub info: Option<Arc<PlaybackInfo>>,
    pub stats: PlaybackStats,
    pub subtitle_revision: u64,
    pub subtitle_text: Option<String>,
    pub subtitle_error: Option<String>,
    pub speed: f64,
    pub volume: Option<u16>,
    pub super_resolution: Enhancement,
    pub interpolation: interpolation::Report,
    pub supports_super_resolution: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackInfo {
    pub video: Option<VideoStreamInfo>,
    pub audio: Option<AudioStreamInfo>,
    pub video_cdn: Option<CdnEndpoint>,
    pub audio_cdn: Option<CdnEndpoint>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdnEndpoint {
    pub host: String,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VideoStreamInfo {
    pub resolution: Option<[u32; 2]>,
    pub codec: Option<String>,
    pub source_fps: Option<f64>,
    pub color: VideoColor,
    pub decoder: Option<String>,
    pub hardware_decoder: Option<HardwareDecoder>,
    pub hardware_decoder_mode: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HardwareDecoder {
    Software,
    Hardware(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VideoColor {
    pub primaries: Option<String>,
    pub transfer: Option<String>,
    pub matrix: Option<String>,
    pub pixel_format: Option<String>,
    pub bit_depth: Option<u8>,
    pub dynamic_range: Option<DynamicRange>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DynamicRange {
    Sdr,
    Pq,
    Hlg,
    Hdr10,
    DolbyVision { profile: u8, level: Option<u8> },
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioStreamInfo {
    pub codec: Option<String>,
    pub sample_rate: Option<u32>,
    pub channels: Option<String>,
    pub channel_count: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameTimings {
    pub samples: usize,
    pub p50: Duration,
    pub p95: Duration,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackStats {
    pub render_fps: Option<f64>,
    pub render_call: Option<FrameTimings>,
    pub delivery_interval: Option<FrameTimings>,
    pub decoder_dropped_frames: Option<u64>,
    pub output_dropped_frames: Option<u64>,
    pub video_bitrate: Option<u64>,
    pub audio_bitrate: Option<u64>,
    pub av_offset_seconds: Option<f64>,
    pub buffer_seconds: Option<f64>,
    pub buffer_end_seconds: Option<f64>,
    pub buffer_bytes: Option<u64>,
    pub input_bytes_per_second: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Buffer {
    pub mib: u16,
    pub seconds: u16,
}

impl Buffer {
    pub const VOD: Self = Self { mib: 32, seconds: 16 };
    pub const LIVE: Self = Self { mib: 32, seconds: 5 };
    pub const MIB_RANGE: (u16, u16, u16) = (8, 512, 8);
    pub const SECONDS_RANGE: (u16, u16, u16) = (1, 300, 1);

    pub fn normalize(&mut self) {
        self.mib = self.mib.clamp(Self::MIB_RANGE.0, Self::MIB_RANGE.1);
        self.seconds = self.seconds.clamp(Self::SECONDS_RANGE.0, Self::SECONDS_RANGE.1);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default)]
pub struct Volume {
    pub balance: bool,
    pub level: u16,
    pub limit: u16,
}

impl Default for Volume {
    fn default() -> Self {
        Self { balance: true, level: 100, limit: 100 }
    }
}

impl Volume {
    pub const LIMIT_RANGE: (u16, u16, u16) = (100, 300, 10);

    pub fn normalize(&mut self) {
        self.limit = self.limit.clamp(Self::LIMIT_RANGE.0, Self::LIMIT_RANGE.1);
        self.level = self.level.min(self.limit);
    }
}

#[derive(Clone, Copy)]
pub struct OutputOptions {
    pub hardware: HardwareDecode,
    pub super_resolution: SuperResolution,
    pub hdr: HdrOutput,
    pub interpolation: Interpolation,
    pub buffer: Buffer,
    pub volume: Volume,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HardwareDecode {
    Off,
    #[default]
    Auto,
    AutoCopy,
}

impl HardwareDecode {
    pub const ALL: [Self; 3] = [Self::Off, Self::Auto, Self::AutoCopy];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "关闭",
            Self::Auto => "自动",
            Self::AutoCopy => "兼容模式",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PictureFit {
    #[default]
    Auto,
    Stretch,
    Crop,
    Width,
    Height,
    Original,
    ScaleDown,
    FourThree,
    SixteenNine,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProgressStyle {
    #[default]
    Standard,
    Thin,
    Hidden,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HoldRate {
    Fixed(u16),
    Double,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct VideoOptions {
    pub rate: u16,
    #[serde(skip)]
    pub fit: PictureFit,
    #[serde(skip)]
    pub rotation: u16,
    #[serde(skip)]
    pub mirrored: bool,
}

impl Default for VideoOptions {
    fn default() -> Self {
        Self {
            rate: NORMAL_RATE,
            fit: PictureFit::Auto,
            rotation: 0,
            mirrored: false,
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct PlayerOptions {
    pub video: VideoOptions,
    pub subtitles: SubtitleOptions,
    pub rates: Vec<u16>,
    pub hold_rate: HoldRate,
    pub end_behavior: Option<EndBehavior>,
    pub autoplay: bool,
    pub enter_fullscreen: bool,
    pub exit_fullscreen: bool,
    pub show_interactions: bool,
    pub show_screenshot: bool,
    pub progress_style: ProgressStyle,
    pub pause_hidden: bool,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            video: VideoOptions::default(),
            subtitles: SubtitleOptions::default(),
            rates: DEFAULT_RATES.to_vec(),
            hold_rate: HoldRate::Fixed(200),
            end_behavior: None,
            autoplay: true,
            enter_fullscreen: false,
            exit_fullscreen: true,
            show_interactions: true,
            show_screenshot: true,
            progress_style: ProgressStyle::Standard,
            pause_hidden: false,
        }
    }
}

impl PlayerOptions {
    pub fn normalize(&mut self) {
        self.subtitles.normalize();
        self.rates.retain(|rate| (25..=400).contains(rate));
        self.rates.push(NORMAL_RATE);
        self.rates.sort_unstable();
        self.rates.dedup();
        if !self.rates.contains(&self.video.rate) {
            self.video.rate = NORMAL_RATE;
        }
        if let HoldRate::Fixed(rate) = self.hold_rate
            && !self.rates.contains(&rate)
        {
            self.hold_rate = HoldRate::Fixed(self.video.rate);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SubtitlePolicy {
    #[default]
    Off,
    PreferManual,
    SkipAutomatic,
    WhenMuted,
}

impl SubtitlePolicy {
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::Off, "默认关闭"),
        (Self::PreferManual, "优先非 AI"),
        (Self::SkipAutomatic, "跳过 AI"),
        (Self::WhenMuted, "仅静音 AI"),
    ];

    pub fn select(self, automatic: impl IntoIterator<Item = bool>, muted: bool) -> Option<usize> {
        if self == Self::Off {
            return None;
        }
        let mut tracks = automatic.into_iter();
        let first = tracks.next()?;
        if !first {
            return Some(0);
        }
        tracks
            .position(|automatic| !automatic)
            .map(|index| index + 1)
            .or_else(|| (self == Self::PreferManual || self == Self::WhenMuted && muted).then_some(0))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct SubtitleOptions {
    pub policy: SubtitlePolicy,
    pub window_size: u16,
    pub fullscreen_size: u16,
    pub weight: u16,
    pub outline: u16,
    pub opacity: u16,
    pub side_margin: u16,
    pub bottom_margin: u16,
    pub draggable: bool,
}

impl Default for SubtitleOptions {
    fn default() -> Self {
        Self {
            policy: SubtitlePolicy::Off,
            window_size: 20,
            fullscreen_size: 32,
            weight: 600,
            outline: 1,
            opacity: 35,
            side_margin: 30,
            bottom_margin: 24,
            draggable: false,
        }
    }
}

impl SubtitleOptions {
    pub const MAX_MARGIN: u16 = 200;
    pub const WINDOW_SIZE_RANGE: (u16, u16) = (10, 64);
    pub const FULLSCREEN_SIZE_RANGE: (u16, u16) = (10, 96);
    pub const WEIGHT_RANGE: (u16, u16) = (100, 900);
    pub const MAX_OUTLINE: u16 = 4;
    pub const MAX_OPACITY: u16 = 100;

    fn normalize(&mut self) {
        self.window_size = self
            .window_size
            .clamp(Self::WINDOW_SIZE_RANGE.0, Self::WINDOW_SIZE_RANGE.1);
        self.fullscreen_size = self
            .fullscreen_size
            .clamp(Self::FULLSCREEN_SIZE_RANGE.0, Self::FULLSCREEN_SIZE_RANGE.1);
        self.weight = self.weight.clamp(Self::WEIGHT_RANGE.0, Self::WEIGHT_RANGE.1);
        self.outline = self.outline.min(Self::MAX_OUTLINE);
        self.opacity = self.opacity.min(Self::MAX_OPACITY);
        self.side_margin = self.side_margin.min(Self::MAX_MARGIN);
        self.bottom_margin = self.bottom_margin.min(Self::MAX_MARGIN);
    }
}
