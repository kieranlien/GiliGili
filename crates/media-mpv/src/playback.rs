mod audio_add;
mod diagnostics;
mod interpolation;
mod library;
mod load_file;
mod renderer;
mod session;
mod software;
#[cfg(test)]
mod tests;
mod wake;

use std::{
    cell::Cell,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use libmpv2::{
    Error as MpvError, Format, Mpv, MpvInitializer, events::Event, mpv_end_file_reason, mpv_error,
};
use media_core::{
    playback::{
        OutputGate, Backend, Command, Frame, FramePacer, Mode, Options, OutputOptions, Target, Phase,
        Player, Reporter, StartupStage, StartupTrace, Status, SubtitleFile, Updates,
        stream::{PositionSample, Retry, START_TIMEOUT, StreamError, StreamEvent, StreamState},
    },
    source::{
        AudioCandidates, LocalTracks, MediaCandidate, PlaybackRelay, RelayFactory, Source, TrackVolume,
    },
};

use audio_add::AudioAdd;
use diagnostics::{Measurements, playback_info};
use library::load_library;
use renderer::Renderer;
use session::SessionSlot;
use wake::{ClientWake, Wake};

const RENDER_RETRY: Duration = Duration::from_millis(2);
const VIDEO_RENDER_LEAD: Duration = Duration::from_millis(30);
const POSITION_INTERVAL: Duration = Duration::from_millis(100);
const POSITION_SLACK: Duration = Duration::from_millis(32);
const VIDEO_RESTORE_TIMEOUT: Duration = Duration::from_millis(250);
const STATUS_INTERVAL: Duration = Duration::from_secs(1);
const BACKWARD_CACHE_MIB: u16 = 8;
const PREVIEW_READ_AHEAD: Duration = Duration::from_secs(3);

const STATUS_PROPERTIES: &[(&str, Format)] = &[
    ("eof-reached", Format::Flag),
    ("pause", Format::Flag),
    ("paused-for-cache", Format::Flag),
    ("seeking", Format::Flag),
    ("seekable", Format::Flag),
    ("duration", Format::Double),
    ("speed", Format::Double),
    ("volume", Format::Double),
    ("sub-text", Format::String),
    ("dwidth", Format::Int64),
    ("dheight", Format::Int64),
    ("video-out-params/rotate", Format::Int64),
];

type ComponentDownload = dyn Fn(&str) -> Result<Box<dyn io::Read>, String> + Send + Sync;

#[derive(Default)]
pub struct MpvBackend {
    relay: Option<RelayFactory>,
    component_download: Option<Box<ComponentDownload>>,
    session: Arc<SessionSlot>,
    preview: Arc<SessionSlot>,
}

struct Job {
    relay: Option<RelayFactory>,
    media: Source,
    options: Options,
    initial_read_ahead: Option<Duration>,
    title: String,
    reporter: Arc<Reporter>,
    commands: mpsc::Receiver<Command>,
    gate: OutputGate,
}

#[derive(Clone)]
struct WorkerConfig {
    mode: Mode,
    output: OutputOptions,
    target: Option<Target>,
    user_agent: &'static str,
    online: bool,
    gain: f64,
    preview: bool,
    trace: Option<StartupTrace>,
}

impl WorkerConfig {
    fn online(options: &Options, user_agent: &'static str) -> Self {
        Self {
            mode: options.mode,
            output: options.output,
            target: options.target.clone(),
            user_agent,
            online: true,
            gain: 0.,
            preview: false,
            trace: options.startup_trace,
        }
    }

    fn reusable(&self) -> bool {
        #[cfg(windows)]
        if self.target.is_some() {
            return false;
        }
        matches!(self.mode, Mode::Video | Mode::Audio) && !self.preview
    }

    fn compatible(&self, other: &Self) -> bool {
        self.reusable()
            && other.reusable()
            && self.online == other.online
            && self.gain == other.gain
            && self.output.hardware == other.output.hardware
            && self.output.buffer == other.output.buffer
            && self.output.volume.limit == other.output.volume.limit
            && self.user_agent == other.user_agent
            && match (&self.target, &other.target) {
                (None, None) => true,
                #[cfg(target_os = "macos")]
                (Some(Target::CoreVideo), Some(Target::CoreVideo)) => true,
                #[cfg(target_os = "linux")]
                (Some(Target::DmaBuf(left)), Some(Target::DmaBuf(right))) => {
                    left.render_node == right.render_node && left.hdr == right.hdr
                }
                _ => false,
            }
    }
}

struct MpvPlayer {
    reporter: Arc<Reporter>,
    commands: mpsc::Sender<Command>,
    can_switch: bool,
    allow_interpolation: bool,
    gate: OutputGate,
    viewport: Cell<[u32; 2]>,
    worker: thread::Thread,
    session: Arc<SessionSlot>,
}

#[derive(Default)]
struct AudioMeter {
    requested: bool,
    next: Option<Instant>,
    level: f32,
}

impl AudioMeter {
    fn detach(&mut self, mpv: &Mpv) {
        if self.next.take().is_some() {
            let _ = mpv.command("af", &["remove", "@gili-level"]);
        }
        self.level = 0.;
        self.requested = false;
    }

    fn sample(&mut self, mpv: &Mpv, gate: &OutputGate, audible: bool) -> Option<Instant> {
        let requested = gate.levels_requested();
        if self.requested != requested {
            if !requested {
                self.detach(mpv);
                return None;
            }
            self.requested = true;
            const FILTER: &str = "@gili-level:lavfi=[astats=metadata=1:reset=1:measure_perchannel=none:measure_overall=RMS_level]";
            if mpv.command("af", &["add", FILTER]).is_ok() {
                self.next = Some(Instant::now());
            }
        }
        let now = Instant::now();
        if now >= self.next? {
            let db = audible
                .then(|| {
                    mpv.get_property::<String>(
                        "af-metadata/gili-level/by-key/lavfi.astats.Overall.RMS_level",
                    )
                    .ok()
                })
                .flatten()
                .and_then(|v| v.parse::<f32>().ok())
                .filter(|v| v.is_finite())
                .unwrap_or(-70.);
            self.smooth(db);
            gate.publish_level(self.level);
            self.next = Some(now + Duration::from_millis(42));
        }
        self.next
    }

    fn smooth(&mut self, db: f32) {
        let target = ((db + 60.) / 48.).clamp(0., 1.);
        self.level += (target - self.level) * if target > self.level { 0.72 } else { 0.32 };
        if self.level < 0.005 {
            self.level = 0.;
        }
    }
}

struct GainFade {
    gain: f64,
    level: f64,
    last: Option<Instant>,
}

impl GainFade {
    fn advance(&mut self, now: Instant, paused: bool) -> f64 {
        let elapsed = self
            .last
            .replace(now)
            .map_or(0., |last| now.duration_since(last).as_secs_f64());
        let step = elapsed / 0.15;
        self.level = (self.level + if paused { -step } else { step }).clamp(0., 1.);
        (self.gain + 20. * self.level.log10()).max(-96.)
    }
}

#[derive(Default)]
struct PlaybackPause {
    fade: Option<GainFade>,
    paused: bool,
    startup_hold: bool,
    suspended: Option<CacheReadAhead>,
    preload: Option<CacheReadAhead>,
}

impl PlaybackPause {
    fn is_suspended(&self) -> bool {
        self.suspended.is_some()
    }

    fn new(mpv: &Mpv, paused: bool, initial_read_ahead: Option<Duration>) -> Self {
        Self {
            paused,
            preload: initial_read_ahead.map(|limit| CacheReadAhead::limit(mpv, limit)),
            ..Self::default()
        }
    }

    fn begin_fade(&mut self, mpv: &Mpv, gain: f64, seamless: bool) {
        if mpv
            .set_property("volume-gain", if seamless { gain } else { -96. })
            .is_ok()
        {
            self.fade = Some(GainFade {
                gain,
                level: if seamless { 1. } else { 0. },
                last: None,
            });
        }
    }

    fn tick(&mut self, mpv: &Mpv, ready: bool) -> libmpv2::Result<Option<Instant>> {
        let Some(fade) = &mut self.fade else {
            return Ok(None);
        };
        if !ready || self.startup_hold || self.suspended.is_some() {
            fade.last = None;
            return Ok(None);
        }
        let target = if self.paused { 0. } else { 1. };
        if fade.level == target {
            return Ok(None);
        }
        let now = Instant::now();
        mpv.set_property("volume-gain", fade.advance(now, self.paused))?;
        if fade.level == target {
            fade.last = None;
            if self.paused {
                mpv.set_property("pause", true)?;
            }
            return Ok(None);
        }
        Ok(Some(now + Duration::from_millis(8)))
    }

    fn apply(&mut self, mpv: &Mpv) -> libmpv2::Result<()> {
        let paused = self.paused || self.startup_hold || self.is_suspended();
        if !paused && let Some(cache) = self.preload.take() {
            cache.restore(mpv);
        }
        if self.paused
            && !self.startup_hold
            && !self.is_suspended()
            && self.fade.as_ref().is_some_and(|fade| fade.level > 0.)
        {
            return Ok(());
        }
        mpv.set_property("pause", paused)
    }

    fn suspend(&mut self, mpv: &Mpv) -> libmpv2::Result<bool> {
        if self.is_suspended() {
            return Ok(false);
        }
        mpv.set_property("pause", true)?;
        self.suspended = Some(CacheReadAhead::limit(mpv, Duration::ZERO));
        Ok(true)
    }

    fn resume(&mut self, mpv: &Mpv, paused: bool) -> libmpv2::Result<()> {
        if let Some(cache) = self.suspended.take() {
            cache.restore(mpv);
        }
        self.paused = paused;
        self.apply(mpv)
    }

    fn set_startup_hold(&mut self, mpv: &Mpv, held: bool) -> libmpv2::Result<()> {
        if self.startup_hold != held {
            self.startup_hold = held;
            self.apply(mpv)?;
        }
        Ok(())
    }
}

struct CacheReadAhead([Option<f64>; 2]);

impl CacheReadAhead {
    const PROPERTIES: [&str; 2] = ["options/cache-secs", "options/demuxer-readahead-secs"];

    fn limit(mpv: &Mpv, limit: Duration) -> Self {
        Self(Self::PROPERTIES.map(|property| {
            let value: f64 = mpv.get_property(property).ok()?;
            mpv.set_property(property, value.min(limit.as_secs_f64())).ok()?;
            Some(value)
        }))
    }

    fn restore(&self, mpv: &Mpv) {
        for (property, value) in Self::PROPERTIES.into_iter().zip(self.0) {
            if let Some(value) = value
                && let Err(error) = mpv.set_property(property, value)
            {
                eprintln!("无法恢复播放缓冲设置（{property}：{error}）");
            }
        }
    }
}

#[derive(Default)]
struct SubtitlePlayback {
    file: Option<SubtitleFile>,
    revision: u64,
    error: Option<String>,
}

impl SubtitlePlayback {
    fn apply(&mut self, mpv: &Mpv) {
        self.error = (|| {
            if let Some(file) = &self.file {
                let path = local_path(file.path())?;
                mpv.command("sub-add", &[path, "select"])
                    .map_err(|error| error.to_string())?;
            } else {
                mpv.set_property("sid", "no").map_err(|error| error.to_string())?;
            }
            Ok::<_, String>(())
        })()
        .err();
        if self.error.is_some() {
            let _ = mpv.set_property("sid", "no");
        }
    }
}

impl MpvBackend {
    pub fn with_component_download(
        mut self,
        download: impl Fn(&str) -> Result<Box<dyn io::Read>, String> + Send + Sync + 'static,
    ) -> Self {
        self.component_download = Some(Box::new(download));
        self
    }

    pub fn with_relay(mut self, factory: RelayFactory) -> Self {
        self.relay = Some(factory);
        self
    }

    fn start_in(
        &self,
        slot: &Arc<SessionSlot>,
        preview: bool,
        media: Source,
        title: String,
        mut options: Options,
        user_agent: &'static str,
    ) -> io::Result<(Box<dyn Player>, Updates)> {
        if let Some(trace) = options.startup_trace {
            trace.mark(StartupStage::BackendStarted);
        }
        let allow_interpolation = !preview && options.mode == Mode::Video;
        if !allow_interpolation {
            options.output.interpolation = Default::default();
        }
        let (commands, receiver) = mpsc::channel();
        let (mut updates, reporter) = Updates::channel();
        let gate = OutputGate::default();
        reporter.begin_attempt();
        let reporter = Arc::new(reporter);
        let initial_read_ahead = (preview && options.start.paused).then_some(PREVIEW_READ_AHEAD);
        let config = WorkerConfig {
            online: matches!(media, Source::Online(_)),
            gain: match &media {
                _ if !options.output.volume.balance => 0.,
                Source::Online(media) => media.volume.as_ref().map_or(0., TrackVolume::gain),
                Source::Local(media) => media.volume.as_ref().map_or(0., TrackVolume::gain),
                _ => 0.,
            },
            preview,
            ..WorkerConfig::online(&options, user_agent)
        };
        let can_switch = !preview
            && options.mode == Mode::Video
            && match &media {
                Source::File(_) => true,
                Source::Local(local) => matches!(local.tracks, LocalTracks::Video { audio: None, .. }),
                Source::Online(media) => media.candidates.iter().all(|c| c.audio.is_none()),
            };
        let worker = slot.dispatch(
            config,
            Some(Job {
                relay: self
                    .relay
                    .filter(|_| !preview && !matches!(options.mode, Mode::Live { .. })),
                media,
                options,
                initial_read_ahead,
                title,
                reporter: reporter.clone(),
                commands: receiver,
                gate: gate.clone(),
            }),
        )?;
        updates.wake_worker_on_close(worker.clone());
        gate.wake_worker_on_change(worker.clone());
        Ok((
            Box::new(MpvPlayer {
                reporter,
                commands,
                can_switch,
                allow_interpolation,
                gate,
                viewport: Cell::default(),
                worker,
                session: slot.clone(),
            }),
            updates,
        ))
    }
}

impl Backend for MpvBackend {
    fn interpolation_components(
        &self,
        action: media_core::playback::interpolation::ComponentAction,
    ) -> Result<media_core::playback::interpolation::Components, String> {
        interpolation::components(action, self.component_download.as_deref())
    }

    fn warm_up(&self) -> io::Result<()> {
        load_library()
    }

    fn prepare_video(&self, options: Options, user_agent: &'static str) -> io::Result<()> {
        let config = WorkerConfig::online(&options, user_agent);
        if config.reusable() {
            self.session.dispatch(config, None)?;
        }
        Ok(())
    }

    fn start(
        &self,
        media: Source,
        title: String,
        options: Options,
        user_agent: &'static str,
    ) -> io::Result<(Box<dyn Player>, Updates)> {
        self.start_in(&self.session, false, media, title, options, user_agent)
    }

    fn start_preview(
        &self,
        media: Source,
        title: String,
        options: Options,
        user_agent: &'static str,
    ) -> io::Result<(Box<dyn Player>, Updates)> {
        self.start_in(&self.preview, true, media, title, options, user_agent)
    }

    fn prepare_vtt(&self, text: &str) -> io::Result<SubtitleFile> {
        let mut file = tempfile::Builder::new().suffix(".vtt").tempfile()?;
        file.write_all(text.as_bytes())?;
        Ok(SubtitleFile::Vtt(Arc::new(file.into_temp_path())))
    }

    fn wait_for_stopped_players(&self) {
        self.session.wait_for_stopped();
        self.preview.wait_for_stopped();
    }
}

impl MpvPlayer {
    fn enqueue(&self, command: Command) -> bool {
        if matches!(command, Command::SetAudioOnly(_)) && (!self.can_switch || !self.is_running())
            || matches!(command, Command::SetInterpolation(_)) && !self.allow_interpolation
            || self.commands.send(command).is_err()
        {
            return false;
        }
        self.worker.unpark();
        true
    }
}

impl Player for MpvPlayer {
    fn switch_audio_only(&self, enabled: bool) -> bool {
        self.enqueue(Command::SetAudioOnly(enabled))
    }

    fn is_running(&self) -> bool {
        self.session.is_running(&self.reporter)
    }

    fn output_gate(&self) -> OutputGate {
        self.gate.clone()
    }

    fn send(&self, command: Command) {
        self.enqueue(command);
    }

    fn resize(&self, width: f32, height: f32, scale: f32) {
        let size = [width, height].map(|side| (side * scale).ceil().max(1.) as u32);
        if self.viewport.replace(size) != size {
            self.send(Command::Resize(size));
        }
    }
}

impl Drop for MpvPlayer {
    fn drop(&mut self) {
        self.session.stop(&self.reporter);
    }
}

fn run(slot: &SessionSlot, config: WorkerConfig) -> Result<(), String> {
    let reusable = config.reusable();
    let WorkerConfig {
        mode,
        output,
        target,
        user_agent,
        online,
        gain,
        trace: startup_trace,
        ..
    } = config;
    if let Some(trace) = startup_trace {
        trace.mark(StartupStage::WorkerStarted);
    }
    let audio_only = mode.audio_only();
    let live = matches!(mode, Mode::Live { .. });
    if let Some(trace) = startup_trace {
        trace.mark(StartupStage::MpvConfigStarted);
    }
    let mut collect = CollectAfterPlayback::default();
    let (mpv, configured) = initialize_mpv(|init| {
        init.set_property("config", "no")?;
        if live && audio_only {
            init.set_option("vid", "no")?;
        } else {
            init.set_property("vo", "libmpv")?;
            init.set_option("hwdec-codecs", "all")?;
        }
        init.set_property("force-window", "no")?;
        init.set_property("osd-level", 0_i64)?;
        for name in [
            "osc",
            "ytdl",
            "load-scripts",
            "load-stats-overlay",
            "load-console",
            "load-auto-profiles",
            "load-select",
            "load-positioning",
            "load-commands",
            "load-context-menu",
            "input-default-bindings",
            "osd-bar",
        ] {
            match init.set_option(name, "no") {
                Ok(()) | Err(MpvError::Raw(mpv_error::OptionNotFound)) => {}
                Err(error) => return Err(error),
            }
        }
        init.set_option("sub-auto", "no")?;
        init.set_option("sub-visibility", false)?;
        init.set_option("sid", "no")?;
        #[cfg(target_os = "macos")]
        for name in ["secondary-sub-visibility", "secondary-sid"] {
            match init.set_option(name, "no") {
                Ok(()) | Err(MpvError::Raw(mpv_error::OptionNotFound)) => {}
                Err(error) => return Err(error),
            }
        }
        init.set_property("idle", "yes")?;
        init.set_property("keep-open", if live { "no" } else { "yes" })?;
        init.set_property("tls-verify", "yes")?;
        if online {
            init.set_option("stream-lavf-o", "http_proxy=")?;
            init.set_option("demuxer-lavf-o", "http_proxy=")?;
            match init.set_option("curl-enabled", "no") {
                Ok(()) | Err(MpvError::Raw(mpv_error::OptionNotFound)) => {}
                Err(error) => return Err(error),
            }
            #[cfg(target_os = "macos")]
            if let Some(file) = ["SSL_CERT_FILE", "CURL_CA_BUNDLE"]
                .into_iter()
                .filter_map(|key| std::env::var(key).ok())
                .find(|path| !path.is_empty())
            {
                init.set_option("tls-ca-file", file.as_str())?;
            } else if std::env::var_os("SSL_CERT_DIR").is_none()
                && std::path::Path::new("/etc/ssl/cert.pem").is_file()
            {
                init.set_option("tls-ca-file", "/etc/ssl/cert.pem")?;
            }
        }
        #[cfg(test)]
        if let Some(ca) = tests::network::TEST_CA.get() {
            init.set_option("tls-ca-file", ca.as_str())?;
        }
        init.set_property(
            "network-timeout",
            if live {
                8.0
            } else {
                media_core::playback::stream::VOD_TIMEOUT.as_secs_f64()
            },
        )?;
        init.set_property("audio-client-name", "GiliGili")?;
        init.set_property("user-agent", user_agent)?;
        init.set_option("volume-max", f64::from(output.volume.limit))?;
        init.set_property("video-sync", "audio")?;
        if !live || !audio_only {
            let lead = VIDEO_RENDER_LEAD;
            #[cfg(target_os = "macos")]
            let lead = if matches!(target, Some(Target::CoreVideo))
                && output.hardware == media_core::playback::HardwareDecode::Auto
            {
                Duration::from_millis(8)
            } else {
                lead
            };
            init.set_option("video-timing-offset", lead.as_secs_f64())?;
        }
        let size = format!("{}MiB", output.buffer.mib);
        init.set_option("demuxer-max-bytes", size.as_str())?;
        let backwards = format!("{}MiB", output.buffer.mib.min(BACKWARD_CACHE_MIB));
        init.set_option("demuxer-max-back-bytes", if live { "0" } else { backwards.as_str() })?;
        init.set_option("demuxer-donate-buffer", "no")?;
        init.set_option("cache-secs", f64::from(output.buffer.seconds))?;
        if online {
            init.set_option("cache", "yes")?;
            if !live && output.buffer.seconds >= 8 {
                let threshold = f64::from(output.buffer.seconds) * 0.75;
                match init.set_option("demuxer-hysteresis-secs", threshold) {
                    Ok(()) | Err(MpvError::Raw(mpv_error::OptionNotFound)) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        if gain != 0. {
            match init.set_option("volume-gain", gain) {
                Ok(()) => {}
                Err(MpvError::Raw(mpv_error::OptionNotFound)) => {
                    init.set_option("af", format!("volume={gain}dB").as_str())?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })?;
    collect.initialized = true;
    configured.map_err(|error| format!("无法启动播放器（{error}）。"))?;
    if let Some(trace) = startup_trace {
        trace.mark(StartupStage::MpvConfigured);
    }
    let wake = Wake::new();
    let _client_wake = ClientWake::new(&mpv, wake.clone());
    for (id, &(name, format)) in STATUS_PROPERTIES.iter().enumerate() {
        mpv.observe_property(name, format, id as u64)
            .map_err(|error| format!("无法读取播放器状态（{error}）。"))?;
    }
    let mut renderer = (!audio_only)
        .then(|| Renderer::new(&mpv, output.hardware, output.super_resolution, target.as_ref()))
        .transpose()
        .map_err(|error| format!("无法初始化视频画面（{error}）。"))?;
    if renderer.is_some()
        && let Some(trace) = startup_trace
    {
        trace.mark(StartupStage::RendererReady);
    }

    let mut replacement = None;
    let mut meter: Option<AudioMeter> = None;
    while let Some(mut job) = replacement.take().or_else(|| slot.next()) {
        if let Some(mut previous) = meter.take() {
            previous.detach(&mpv);
        }
        let audio_only = job.options.mode.audio_only();
        meter = audio_only.then(AudioMeter::default);
        if !live {
            mpv.set_property("vid", if audio_only { "no" } else { "auto" })
                .map_err(|e| e.to_string())?;
        }
        if !audio_only && renderer.is_none() {
            renderer = Some(Renderer::new(
                &mpv,
                output.hardware,
                output.super_resolution,
                target.as_ref(),
            )?);
        }
        let mut inactive = None;
        let renderer = if audio_only { &mut inactive } else { &mut renderer };
        if let Some(render) = renderer.as_mut() {
            render.set_wake(Some(wake.clone()));
        }
        let reporter = job.reporter.clone();
        let relay = match (&mut job.media, job.relay) {
            (Source::Online(media), Some(start)) => start(media).inspect(|relay| {
                media.candidates = vec![relay.candidate()];
            }),
            _ => None,
        };
        let result = play(&mpv, renderer, &wake, job, relay.as_deref(), gain, &mut meter);
        if let Err(message) = result {
            let video_routes_exhausted = !audio_only && relay.as_ref().is_some_and(|r| r.exhausted());
            reporter.publish(
                Some(Status {
                    phase: Phase::Failed(message),
                    video_routes_exhausted,
                    ..Status::default()
                }),
                None,
            );
        }
        reporter.close();
        if !reusable {
            break;
        }
        replacement = slot.take_mode_switch();
        if replacement.is_none() {
            mpv.command("stop", &[]).map_err(|error| error.to_string())?;
        }
        if let Some(renderer) = renderer {
            renderer.set_wake(None);
            renderer.trim();
            renderer.advance_frame()?;
        }
        while mpv.wait_event(0.).is_some() {}
    }
    Ok(())
}

fn play<'a>(
    mpv: &'a Mpv,
    renderer: &mut Option<Renderer<'a>>,
    wake: &Arc<Wake>,
    job: Job,
    relay: Option<&dyn PlaybackRelay>,
    gain: f64,
    meter: &mut Option<AudioMeter>,
) -> Result<(), String> {
    let Job {
        relay: _,
        media,
        options,
        initial_read_ahead,
        title,
        reporter,
        commands,
        gate,
    } = job;
    let reporter = reporter.as_ref();
    let Options { start, video, output, startup_trace, .. } = options;
    let (candidates, referer) = match media {
        Source::Online(media) => (media.candidates, Some(media.referer)),
        Source::Local(media) => {
            let (url, audio) = match media.tracks {
                LocalTracks::Video { audio: Some(path), .. } if options.mode == Mode::Audio => {
                    (local_path(&path)?.to_owned(), None)
                }
                LocalTracks::Video { parts, audio } => {
                    let audio = audio.as_deref().map(local_path).transpose()?.map(|primary| {
                        Arc::new(AudioCandidates { primary: primary.to_owned(), backups: Vec::new() })
                    });
                    (local_video(&parts)?, audio)
                }
                LocalTracks::Audio(path) => (local_path(&path)?.to_owned(), None),
            };
            (vec![MediaCandidate { url, audio }], None)
        }
        Source::File(path) => {
            let url = local_path(&path)?.to_owned();
            (vec![MediaCandidate { url, audio: None }], None)
        }
    };
    if reporter.is_closed() {
        return Ok(());
    }
    let configure = || -> libmpv2::Result<()> {
        mpv.set_property("force-media-title", title.as_str())?;
        mpv.set_property("pause", start.paused)?;
        mpv.set_property("speed", f64::from(video.rate) / 100.)?;
        mpv.set_property("video-rotate", i64::from(video.rotation))?;
        mpv.set_property("volume", f64::from(output.volume.level))?;
        mpv.set_property("mute", false)?;
        mpv.set_property("sid", "no")?;
        if let Some(referer) = &referer {
            mpv.set_property("options/referrer", referer.as_str())?;
        }
        Ok(())
    };
    configure().map_err(|error| format!("无法配置播放器（{error}）。"))?;
    if let Some(renderer) = renderer.as_mut() {
        renderer.super_resolution.hdr = output.hdr;
        renderer.set_super_resolution(output.super_resolution);
    }
    let mut last_error = "没有可用的播放地址。".to_string();
    let mut playback = Playback {
        relay,
        mpv,
        commands,
        queued: None,
        seeks: SeekQueue::default(),
        reporter,
        online: referer.is_some(),
        recover_stalls: referer.is_some() && !matches!(options.mode, Mode::Live { .. }),
        startup_trace,
        interpolation: interpolation::Session::new(mpv, output.interpolation),
        subtitle: SubtitlePlayback::default(),
        gate,
        segment_muted: false,
        muted: false,
        geometry: VideoOutput {
            viewport: [0, 0],
            mirrored: video.mirrored,
            pacer: FramePacer::default(),
        },
        pause: PlaybackPause::new(mpv, start.paused, initial_read_ahead),
        meter,
    };
    playback
        .pause
        .begin_fade(mpv, gain, options.mode_switch && !start.paused);
    let mut exhausted_audio = Vec::new();
    let mut candidates = candidates.into_iter().peekable();
    let video = renderer.is_some();
    let mut stream = StreamState::new(video, !video);
    let mut position = start.position;
    'candidates: while let Some(mut candidate) = candidates.next() {
        if reporter.is_closed() {
            return Ok(());
        }
        if candidate
            .audio
            .as_ref()
            .is_some_and(|audio| exhausted_audio.iter().any(|exhausted| Arc::ptr_eq(audio, exhausted)))
        {
            continue;
        }
        loop {
            if reporter.is_closed() {
                return Ok(());
            }
            if let Some(trace) = playback.startup_trace {
                trace.mark(StartupStage::CandidateStarted);
            }
            position = stream
                .reopen(candidate.audio.is_some() || playback.meter.is_some())
                .or(position);
            reporter.begin_attempt();
            let result = play_url(&mut playback, renderer, wake, &candidate, position, &mut stream);
            if (reporter.is_closed() || result.is_err())
                && let Some(cache) = &playback.pause.suspended
            {
                cache.restore(mpv);
            }
            if reporter.is_closed() {
                for command in playback.queued.take().into_iter().chain(playback.commands.try_iter()) {
                    capture_frame(renderer.as_ref(), command);
                }
                return Ok(());
            }
            if result.is_err()
                && let Some(trace) = playback.startup_trace
            {
                trace.mark(StartupStage::CandidateFailed);
            }
            match result {
                Ok(PlayOutcome::Finished) => return Ok(()),
                Ok(PlayOutcome::Retarget) => continue,
                Ok(PlayOutcome::Stalled(resume)) => {
                    if let Some(relay) = relay {
                        relay.cancel_pending();
                    }
                    position = Some(resume);
                    if let Some(next) = candidates.peek_mut() {
                        std::mem::swap(&mut candidate, next);
                    }
                    if let Some(audio) = &candidate.audio
                        && let Some((primary, rest)) = audio.backups.split_first()
                    {
                        candidate.audio = Some(Arc::new(AudioCandidates {
                            primary: primary.clone(),
                            backups: rest.iter().chain([&audio.primary]).cloned().collect(),
                        }));
                    }
                    eprintln!("点播进度停滞，正在从原位置重新连接");
                }
                Err(PlayFailure::Render(error))
                    if !playback.pause.is_suspended()
                        && renderer.as_ref().is_some_and(Renderer::has_gpu_output) =>
                {
                    position = playback_position(mpv).or(position);
                    mpv.command("stop", &[]).map_err(|error| error.to_string())?;
                    let requested = renderer
                        .take()
                        .map_or(output.super_resolution, |r| r.super_resolution.status.requested);
                    *renderer = Some(Renderer::software(mpv, output.hardware, requested).map_err(
                        |fallback| {
                            format!("无法显示视频画面（{error}），软件输出初始化失败（{fallback}）。")
                        },
                    )?);
                    if let Some(renderer) = renderer.as_mut() {
                        renderer.set_wake(Some(wake.clone()));
                    }
                    if let Some(trace) = playback.startup_trace {
                        trace.mark(StartupStage::RendererFallbackReady);
                    }
                    eprintln!("GPU 视频输出失败（{error}），正在使用软件输出恢复播放");
                }
                Err(error) => {
                    last_error = match error {
                        PlayFailure::Stream(error) => error,
                        PlayFailure::Render(error) => format!("无法显示视频画面（{error}）。"),
                        PlayFailure::ExhaustedAudio(audio) => {
                            exhausted_audio.push(audio);
                            StreamError::MissingAudio.to_string()
                        }
                    };
                    if playback.pause.is_suspended() {
                        break 'candidates;
                    }
                    match stream.retry() {
                        Retry::Stop => break 'candidates,
                        Retry::NextUrl => {
                            while candidates.next_if(|next| next.url == candidate.url).is_some() {}
                        }
                        Retry::NextCandidate => {}
                    }
                    continue 'candidates;
                }
            }
        }
    }
    Err(last_error)
}

fn initialize_mpv(
    configure: impl FnOnce(MpvInitializer) -> libmpv2::Result<()>,
) -> Result<(Mpv, libmpv2::Result<()>), String> {
    load_library().map_err(|error| format!("无法加载播放器：{error}"))?;
    let mut configured = Ok(());
    let mpv = Mpv::with_initializer(|init| {
        #[cfg(test)]
        init.set_option("ao", "null")?;
        #[cfg(all(feature = "playback-test", not(test)))]
        if std::env::var_os("GILIGILI_PLAYBACK_WORKER").is_some() {
            init.set_option("ao", "null")?;
            #[cfg(target_os = "macos")]
            if let Some(root) = std::env::var_os("GILIGILI_PLAYBACK_OUTPUT") {
                let path = std::path::PathBuf::from(root).join("audio.wav");
                init.set_option("ao", "pcm")?;
                init.set_option("ao-pcm-file", path.to_string_lossy().as_ref())?;
            }
        }
        configured = configure(init);
        Ok(())
    })
    .map_err(|error| format!("无法启动播放器（{error}）。"))?;
    Ok((mpv, configured))
}

#[repr(transparent)]
struct MpvFlag(std::ffi::c_int);

unsafe impl libmpv2::GetData for MpvFlag {
    fn get_format() -> Format {
        Format::Flag
    }
}

fn read_flag(mpv: &Mpv, name: &str) -> libmpv2::Result<bool> {
    mpv.get_property::<MpvFlag>(name).map(|flag| flag.0 != 0)
}

fn playback_position(mpv: &Mpv) -> Option<Duration> {
    if !read_flag(mpv, "seekable").unwrap_or(false) {
        return None;
    }
    Duration::try_from_secs_f64(mpv.get_property::<f64>("time-pos").ok()?).ok()
}

enum PlayFailure {
    Stream(String),
    Render(String),
    ExhaustedAudio(Arc<AudioCandidates>),
}

impl From<String> for PlayFailure {
    fn from(error: String) -> Self {
        Self::Stream(error)
    }
}

fn local_path(path: &Path) -> Result<&str, String> {
    path.to_str().ok_or_else(|| "播放器无法识别此本地路径。".into())
}

fn local_video(parts: &[(PathBuf, u64)]) -> Result<String, String> {
    match parts {
        [] => Err("缓存视频没有可播放的文件。".into()),
        [(path, _)] => Ok(local_path(path)?.to_owned()),
        _ => {
            let mut playlist = String::from("edl://");
            for (file, duration_ms) in parts {
                let file = local_path(file)?;
                playlist.push('%');
                playlist.push_str(&file.len().to_string());
                playlist.push('%');
                playlist.push_str(file);
                if *duration_ms > 0 {
                    playlist.push_str(&format!(",0,{:.3}", *duration_ms as f64 / 1000.));
                }
                playlist.push(';');
            }
            Ok(playlist)
        }
    }
}

struct VideoOutput {
    viewport: [u32; 2],
    mirrored: bool,
    pacer: FramePacer,
}

struct ScheduledFrame {
    frame: Frame,
    target: Instant,
    deadline: Instant,
}

struct Playback<'a> {
    relay: Option<&'a dyn PlaybackRelay>,
    mpv: &'a Mpv,
    commands: mpsc::Receiver<Command>,
    queued: Option<Command>,
    seeks: SeekQueue,
    reporter: &'a Reporter,
    online: bool,
    recover_stalls: bool,
    startup_trace: Option<StartupTrace>,
    interpolation: interpolation::Session<'a>,
    subtitle: SubtitlePlayback,
    geometry: VideoOutput,
    gate: OutputGate,
    segment_muted: bool,
    muted: bool,
    pause: PlaybackPause,
    meter: &'a mut Option<AudioMeter>,
}

#[derive(Default)]
struct FrameQueue {
    pending: Option<Frame>,
    scheduled: Option<ScheduledFrame>,
    retry: Option<Instant>,
}

#[derive(Default)]
struct Changes {
    status: bool,
    redraw: bool,
}

const SEEK_COALESCE: Duration = Duration::from_millis(70);
const SEEK_REPEAT: Duration = Duration::from_millis(155);

#[derive(Default)]
struct SeekQueue {
    latest: Option<(Command, Instant)>,
    received: Option<Instant>,
}

impl SeekQueue {
    fn deadline(&self) -> Option<Instant> {
        self.latest.as_ref().map(|(_, at)| *at)
    }

    fn update(&mut self, command: Option<Command>, now: Instant) -> Option<Command> {
        match command {
            Some(seek @ Command::SeekTo { .. }) => {
                let gap = self.received.replace(now).map(|at| now.saturating_duration_since(at));
                let delay = if gap.is_some_and(|gap| (SEEK_COALESCE..SEEK_REPEAT).contains(&gap)) {
                    SEEK_REPEAT
                } else {
                    SEEK_COALESCE
                };
                self.latest = Some((seek, now + delay));
                None
            }
            Some(replay @ Command::Replay { .. }) => {
                *self = Self::default();
                Some(replay)
            }
            None => self.latest.take_if(|(_, at)| now >= *at).map(|(seek, _)| seek),
            other => other,
        }
    }
}

impl Playback<'_> {
    fn next_command(
        &mut self,
        wake: &Wake,
        deadline: Option<Instant>,
        stream: &StreamState,
        video_visible: bool,
    ) -> Result<Option<Command>, mpsc::RecvError> {
        let deadline = deadline.into_iter().chain(self.seeks.deadline()).min();
        let mut command = if let Some(command) = self.queued.take() {
            Some(command)
        } else {
            wake.wait(&self.commands, deadline, || {
                self.reporter.is_closed()
                    || self.desired_mute() != self.muted
                    || self
                        .meter
                        .as_ref()
                        .is_some_and(|meter| meter.requested != self.gate.levels_requested())
                    || stream.ready() && self.gate.video_visible() != video_visible
            })?
        };
        if matches!(command, Some(Command::SeekTo { .. })) {
            while let Ok(next) = self.commands.try_recv() {
                if !matches!(next, Command::SeekTo { .. }) {
                    self.queued = Some(next);
                    break;
                }
                command = Some(next);
            }
        }
        if self.relay.is_some() {
            command = self.seeks.update(command, Instant::now());
        }
        Ok(command)
    }

    fn desired_mute(&self) -> bool {
        self.segment_muted || self.gate.muted()
    }

    fn update_mute(&mut self) -> libmpv2::Result<()> {
        let muted = self.desired_mute();
        if muted != self.muted {
            self.mpv.set_property("mute", muted)?;
            self.muted = muted;
        }
        Ok(())
    }

    fn reset_timing(&mut self, measurements: &mut Measurements) {
        self.interpolation.reset();
        self.geometry.pacer.reset();
        measurements.reset_render();
    }

    fn discard_frames(&mut self, frames: &mut FrameQueue, measurements: &mut Measurements) {
        *frames = FrameQueue::default();
        self.reporter.discard_frame();
        self.reset_timing(measurements);
    }

    fn control(
        &mut self,
        command: Command,
        renderer: &mut Option<Renderer<'_>>,
        stream: &mut StreamState,
        frames: &mut FrameQueue,
        measurements: &mut Measurements,
        phase: &Phase,
    ) -> libmpv2::Result<Changes> {
        let mut changes = Changes::default();
        let mpv = self.mpv;
        match command {
            Command::SetAudioOnly(_) => return Ok(changes),
            Command::SetDisplay(display) => {
                self.geometry.pacer.set_display(display);
                if let Some(output) = &mut frames.scheduled {
                    output.deadline = self.geometry.pacer.deadline(output.target).min(output.target);
                }
                measurements.reset_timings();
            }
            Command::Resize(size) => {
                self.geometry.viewport = size;
                #[cfg(not(target_os = "macos"))]
                self.interpolation.discard();
                measurements.reset_timings();
                changes.redraw = *phase != Phase::Playing;
            }
            Command::SetMirror(mirrored) => {
                self.geometry.mirrored = mirrored;
                #[cfg(not(target_os = "macos"))]
                self.interpolation.discard();
                measurements.reset_timings();
                changes.redraw = true;
            }
            command @ Command::CaptureFrame { .. } => capture_frame(renderer.as_ref(), command),
            Command::SetInterpolation(settings) => {
                if let Some(renderer) = renderer {
                    renderer.redraw();
                    changes.redraw = true;
                }
                self.interpolation.prefs = settings;
                self.interpolation.reset();
                measurements.reset_render();
                changes.status = true;
            }
            Command::SetHdrOutput(hdr) => {
                if let Some(renderer) = renderer {
                    renderer.super_resolution.hdr = hdr;
                    renderer.redraw();
                }
                changes.redraw = true;
                changes.status = true;
            }
            Command::SetSuperResolution(mode) => {
                if let Some(renderer) = renderer {
                    renderer.set_super_resolution(mode);
                }
                changes.redraw = true;
                changes.status = true;
            }
            Command::SetSubtitle { file, revision } => {
                self.subtitle = SubtitlePlayback { file, revision, error: None };
                if stream.ready() {
                    self.subtitle.apply(mpv);
                }
                changes.status = true;
            }
            Command::Suspend => {
                stream.command(&command, Instant::now());
                if self.pause.suspend(mpv)? {
                    self.discard_frames(frames, measurements);
                    if let Some(renderer) = renderer {
                        renderer.trim();
                        renderer.super_resolution.monitor = Default::default();
                    }
                    changes.status = true;
                }
            }
            Command::Resume { paused } => {
                let was_suspended = self.pause.is_suspended();
                self.pause.resume(mpv, paused)?;
                if was_suspended && let Some(renderer) = renderer {
                    renderer.redraw();
                    changes.redraw = true;
                }
                changes.status = true;
            }
            Command::SetSegmentMute(muted) => self.segment_muted = muted,
            Command::SetVolume(volume) => {
                mpv.set_property("volume", f64::from(volume))?;
                changes.status = true;
            }
            Command::Rotate(degrees) => {
                self.interpolation.reset();
                measurements.reset_render();
                mpv.set_property("video-rotate", i64::from(degrees))?;
                changes.status = true;
            }
            Command::SetSpeed(speed) => {
                self.reset_timing(measurements);
                mpv.set_property("speed", speed)?;
                changes.status = true;
            }
            Command::TogglePause | Command::SetPaused(_) => {
                self.reset_timing(measurements);
                self.pause.paused = if let Command::SetPaused(paused) = command {
                    paused
                } else {
                    !self.pause.paused
                };
                self.pause.apply(mpv)?;
                changes.status = true;
            }
            Command::SeekTo { .. } | Command::Replay { .. } => {
                stream.command(&command, self.seeks.received.unwrap_or_else(Instant::now));
                self.discard_frames(frames, measurements);
                if let Command::SeekTo { position, .. } = command {
                    mpv.command("seek", &[&position.to_string(), "absolute+exact"])?;
                } else {
                    mpv.command("seek", &["0", "absolute+exact"])?;
                    self.pause.paused = false;
                    self.pause.apply(mpv)?;
                }
                changes.status = true;
            }
        }
        Ok(changes)
    }
}

enum PlayOutcome {
    Finished,
    Retarget,
    Stalled(Duration),
}

fn play_url(
    playback: &mut Playback<'_>,
    renderer: &mut Option<Renderer<'_>>,
    wake: &Arc<Wake>,
    candidate: &MediaCandidate,
    start: Option<Duration>,
    stream: &mut StreamState,
) -> Result<PlayOutcome, PlayFailure> {
    let mpv = playback.mpv;
    let reporter = playback.reporter;
    let online = playback.online;
    let stream_error = |error| format!("无法播放媒体流（{error}）。");
    let split_audio = candidate.audio.as_ref().filter(|_| online && renderer.is_some());
    let mut audio_backups = split_audio.into_iter().flat_map(|audio| &audio.backups);
    let mut audio_add: Option<AudioAdd<'_>> = None;
    let mut opening = true;
    let mut check_audio = split_audio.is_some_and(|audio| !audio.backups.is_empty());
    playback.update_mute().map_err(stream_error)?;
    playback
        .pause
        .set_startup_hold(mpv, renderer.is_some() && playback.meter.is_none())
        .map_err(stream_error)?;
    let started = Instant::now();
    playback.interpolation.reset();
    load_file::replace(mpv, candidate, start).map_err(stream_error)?;
    wake.request_events();
    #[cfg(target_os = "macos")]
    if let Some(renderer) = renderer {
        renderer.discard_pending_frame();
    }
    if let Some(trace) = playback.startup_trace {
        trace.mark(StartupStage::LoadfileSent);
    }
    let mut status = Status::default();
    let mut next_status = started;
    let mut next_position = started;
    let mut position_sample = PositionSample::default();
    let mut frames = FrameQueue::default();
    let mut display_size = None;
    let mut rotation = 0;
    let mut info = None;
    let mut measurements = Measurements::new(online);
    if let Some(renderer) = renderer {
        renderer.super_resolution.invalidate();
    }
    let mut restore_deadline = None;
    let mut video_visible = true;
    playback.geometry.pacer.reset();
    while !reporter.is_closed() {
        let running = !matches!(status.phase, Phase::Paused | Phase::Ended)
            || (playback.recover_stalls && stream.awaiting_seek());
        let deadline = if playback.pause.is_suspended() {
            None
        } else {
            let poll = if restore_deadline.is_some() {
                restore_deadline
            } else if !stream.ready() {
                Some((Instant::now() + POSITION_INTERVAL).min(started + START_TIMEOUT))
            } else if !running {
                None
            } else if video_visible {
                let slack = if renderer.is_some() && status.phase == Phase::Playing {
                    POSITION_SLACK
                } else {
                    Duration::ZERO
                };
                Some((next_position + slack).min(next_status))
            } else {
                Some(next_status)
            };
            let seek = if playback.recover_stalls && playback.seeks.latest.is_none() {
                stream.seek_deadline()
            } else {
                None
            };
            poll.into_iter()
                .chain(seek)
                .chain(frames.retry)
                .chain(frames.scheduled.as_ref().map(|output| output.deadline))
                .min()
        };
        #[cfg(not(target_os = "macos"))]
        let deadline = deadline.into_iter().chain(playback.interpolation.deadline()).min();
        let fade = playback.pause.tick(mpv, stream.ready()).map_err(stream_error)?;
        let sample = playback.meter.as_mut().and_then(|meter| {
            meter.sample(
                mpv,
                &playback.gate,
                !playback.muted
                    && status.volume != Some(0)
                    && !playback.pause.paused
                    && status.phase == Phase::Playing,
            )
        });
        let deadline = deadline.into_iter().chain(fade).chain(sample).min();
        let command = playback.next_command(wake, deadline, stream, video_visible);
        if reporter.is_closed() {
            if let Ok(Some(command)) = command {
                capture_frame(renderer.as_ref(), command);
            }
            break;
        }
        if let Ok(Some(seek @ Command::SeekTo { .. })) = &command
            && let Some(relay) = playback.relay
            && (stream.awaiting_seek() || position_sample.seeking == Some(true))
        {
            stream.command(seek, playback.seeks.received.unwrap_or_else(Instant::now));
            relay.cancel_pending();
            return Ok(PlayOutcome::Retarget);
        }
        if let Ok(Some(Command::SetAudioOnly(audio))) = command {
            if playback.meter.is_some() != audio
                && let Some(render) = renderer.as_mut()
            {
                playback.discard_frames(&mut frames, &mut measurements);
                if audio {
                    let paused_position = if playback.pause.paused
                        && status.phase == Phase::Paused
                        && !stream.awaiting_seek()
                    {
                        playback_position(mpv)
                    } else {
                        None
                    };
                    mpv.set_property("vid", "no").map_err(stream_error)?;
                    if let Some(position) = paused_position {
                        mpv.command("seek", &[&position.as_secs_f64().to_string(), "absolute+exact"])
                            .map_err(stream_error)?;
                    }
                    restore_deadline = None;
                    display_size = None;
                    render.set_wake(None);
                    render.trim();
                    playback.interpolation.update(None, status.speed, false, &status.stats);
                    *playback.meter = Some(AudioMeter::default());
                } else {
                    if let Some(mut meter) = playback.meter.take() {
                        meter.detach(mpv);
                    }
                    restore_deadline = Some(Instant::now() + VIDEO_RESTORE_TIMEOUT);
                    render.set_wake(Some(wake.clone()));
                    mpv.set_property("vid", "auto").map_err(stream_error)?;
                }
                stream.set_frame_required(!audio);
                info = None;
                next_status = Instant::now();
                wake.request_events();
            }
            continue;
        }
        let mut inactive = None;
        let renderer = if playback.meter.is_some() {
            &mut inactive
        } else {
            &mut *renderer
        };
        let Changes { status: mut status_changed, mut redraw } = match command {
            Ok(Some(command)) => playback
                .control(command, renderer, stream, &mut frames, &mut measurements, &status.phase)
                .map_err(stream_error)?,
            Err(mpsc::RecvError) => {
                drop(audio_add.take());
                let _ = mpv.command("stop", &[]);
                return Ok(PlayOutcome::Finished);
            }
            Ok(None) => Changes::default(),
        };
        if reporter.is_closed() {
            break;
        }
        playback.update_mute().map_err(stream_error)?;
        if playback.relay.is_some_and(|relay| relay.exhausted()) {
            return Err("当前画质的播放线路均不可用。".to_owned().into());
        }

        stream.begin_poll();
        let mut reconfigured = false;
        let active = !playback.pause.is_suspended();
        let render_requested = wake.take_render();
        let read_events = wake.take_events();
        while let Some(event) = read_events.then(|| mpv.wait_event(0.0)).flatten() {
            if opening {
                match event {
                    Ok(Event::StartFile) => opening = false,
                    Ok(Event::Shutdown | Event::QueueOverflow) => {
                        return Err(StreamError::Interrupted.to_string().into());
                    }
                    _ => continue,
                }
            }
            let event = event.map_err(|error| {
                if matches!(error, MpvError::Raw(mpv_error::LoadingFailed)) {
                    stream.observe(StreamEvent::OpenFailed);
                }
                stream_error(error)
            })?;
            match event {
                Event::FileLoaded => {
                    if let Some(trace) = playback.startup_trace {
                        trace.mark(StartupStage::MpvFileLoaded);
                    }
                    stream.observe(StreamEvent::Loaded);
                    reconfigured = true;
                }
                Event::VideoReconfig => {
                    playback.interpolation.reset();
                    measurements.reset_render();
                    if let Some(renderer) = renderer {
                        renderer.super_resolution.invalidate();
                    }
                    reconfigured = true;
                }
                Event::AudioReconfig => reconfigured = true,
                Event::Seek => {
                    playback.discard_frames(&mut frames, &mut measurements);
                    #[cfg(target_os = "macos")]
                    if let Some(renderer) = renderer {
                        renderer.discard_pending_frame();
                    }
                    stream.observe(StreamEvent::Seeking);
                    if let Some(renderer) = renderer {
                        renderer.super_resolution.monitor = Default::default();
                    }
                    status_changed = true;
                }
                Event::PlaybackRestart => {
                    measurements.invalidate_sample();
                    stream.observe(StreamEvent::Restarted);
                    status_changed = true;
                }
                Event::PropertyChange { .. } | Event::QueueOverflow => status_changed = true,
                Event::EndFile(reason) => stream
                    .end(reason == mpv_end_file_reason::Stop)
                    .map_err(|error| error.to_string())?,
                Event::Shutdown => stream.end(false).map_err(|error| error.to_string())?,
                _ => {}
            }
        }
        let visible = !stream.ready() || playback.gate.video_visible();
        let visibility_changed = visible != video_visible;
        if visibility_changed {
            video_visible = visible;
            playback.discard_frames(&mut frames, &mut measurements);
            if let Some(renderer) = renderer {
                renderer.super_resolution.monitor = Default::default();
                if visible {
                    renderer.redraw();
                    redraw = true;
                } else {
                    renderer.trim();
                }
            }
            status_changed = true;
        }
        let now = Instant::now();
        if let Some(deadline) = restore_deadline
            && let Some(render) = renderer.as_mut()
        {
            if render.advance_frame().map_err(PlayFailure::Render)? {
                render.redraw();
            } else if now < deadline && active && stream.ready() {
                continue;
            }
            restore_deadline = None;
            status_changed = true;
            redraw = true;
        }
        let seek_due = active
            && playback.recover_stalls
            && playback.seeks.latest.is_none()
            && stream.seek_deadline().is_some_and(|deadline| now >= deadline);
        if seek_due
            && !stream.ready()
            && let Some(position) = stream
                .stalled_position(&status, now, start)
                .map_err(|error| PlayFailure::Stream(error.to_string()))?
            && !playback.relay.is_some_and(|relay| relay.retry_video_range())
        {
            return Ok(PlayOutcome::Stalled(position));
        }
        let status_due = seek_due || (active && running && now >= next_status);
        if !active || !video_visible {
            if render_requested && let Some(renderer) = renderer {
                renderer.advance_frame().map_err(PlayFailure::Render)?;
            }
            if !status_changed && !reconfigured && !status_due {
                continue;
            }
        }
        if stream.waiting_for_restart()
            && active
            && let Some(renderer) = renderer.as_mut()
            && renderer.advance_frame().map_err(PlayFailure::Render)?
        {
            renderer.redraw();
        }
        let can_render = stream.loaded() && !stream.waiting_for_restart();
        if can_render
            && renderer.is_some()
            && (reconfigured || status_changed || status_due || display_size.is_none())
        {
            let size = dimensions(mpv, "dwidth", "dheight");
            let angle = mpv.get_property::<i64>("video-out-params/rotate").unwrap_or_default();
            redraw |= size != display_size || angle != rotation;
            display_size = size;
            rotation = angle;
        }
        let delivered = frames
            .scheduled
            .take_if(|output| now >= output.deadline || playback.pause.paused);
        let advanced = delivered.is_some();
        if let Some(output) = delivered {
            measurements.frame();
            reporter.publish(None, Some(output.frame));
        }
        let render_due = can_render
            && (render_requested
                || (stream.waiting_for_playback() && frames.pending.is_none())
                || reconfigured
                || redraw
                || frames.retry.is_some_and(|retry| now >= retry || status_changed)
                || renderer.as_ref().is_some_and(Renderer::import_failed));
        #[cfg(not(target_os = "macos"))]
        let mut frame = playback.interpolation.due();
        #[cfg(target_os = "macos")]
        let mut frame = None;
        #[cfg(not(target_os = "macos"))]
        let render_due = if frame.is_some() || playback.interpolation.deadline().is_some() {
            if render_due {
                frames.retry = Some(playback.interpolation.deadline().unwrap_or(now));
            }
            false
        } else {
            render_due
        };
        if active
            && video_visible
            && render_due
            && let Some(renderer) = renderer
        {
            let faster_than_display = status
                .info
                .as_ref()
                .and_then(|info| info.video.as_ref()?.source_fps)
                .zip(playback.geometry.pacer.refresh_rate())
                .is_some_and(|(fps, hz)| fps * status.speed > hz + 0.01);
            if faster_than_display
                && render_requested
                && !playback.pause.paused
                && !redraw
                && !reconfigured
                && frames.retry.is_none()
                && !renderer.import_failed()
            {
                renderer
                    .skip_covered(&playback.geometry.pacer)
                    .map_err(PlayFailure::Render)?;
            }
            #[cfg(not(target_os = "macos"))]
            let timing = playback.interpolation.timing(renderer);
            frame = renderer
                .frame(display_size, rotation, playback.geometry.viewport, playback.geometry.mirrored)
                .map_err(PlayFailure::Render)?;
            if let Some(elapsed) = renderer.take_render_time() {
                measurements.render_call(elapsed);
            }
            frames.retry = renderer.needs_retry().then(|| Instant::now() + RENDER_RETRY);
            #[cfg(target_os = "macos")]
            if renderer.has_deferred_submission() {
                wake.request_render();
            }
            if frame.is_some() {
                frames.scheduled = None;
                let target = renderer.take_target();
                #[cfg(not(target_os = "macos"))]
                let target = if timing.is_some() && stream.ready() && !playback.pause.paused {
                    frame =
                        frame.and_then(|frame| playback.interpolation.schedule(renderer, timing, frame));
                    None
                } else {
                    target
                };
                if stream.ready()
                    && !playback.pause.paused
                    && let Some(target) = target
                {
                    let deadline = playback.geometry.pacer.deadline(target).min(target);
                    if deadline > Instant::now() {
                        frames.scheduled =
                            frame.take().map(|frame| ScheduledFrame { frame, target, deadline });
                    }
                }
            }
        }
        if let Some(renderer) = renderer
            && renderer.enhancement() != status.super_resolution
        {
            measurements.reset_render();
            status_changed = true;
        }
        if stream.waiting_for_playback() && frame.is_some() {
            if frames.pending.is_none()
                && let Some(trace) = playback.startup_trace
            {
                trace.mark(StartupStage::FirstFrameProduced);
            }
            frames.pending = frame.take();
        }
        let elapsed = now.duration_since(started);
        let audio_available = || {
            if split_audio.is_some() {
                external_audio_selected(mpv)
            } else {
                mpv.get_property::<i64>("aid").is_ok_and(|track| track >= 1)
            }
        };
        if let Some(command) = &mut audio_add {
            match command.poll() {
                Some(attached) => {
                    audio_add = None;
                    check_audio = !attached;
                    if let Some(trace) = playback.startup_trace {
                        trace.mark(if attached {
                            StartupStage::AudioFallbackAttached
                        } else {
                            StartupStage::AudioFallbackFailed
                        });
                    }
                }
                None if elapsed < START_TIMEOUT => continue,
                None => {}
            }
        }
        let prepared = if !active {
            Ok(false)
        } else if audio_add.is_some() {
            Err(StreamError::Timeout)
        } else if stream.waiting_for_playback() && std::mem::take(&mut check_audio) && !audio_available()
        {
            Err(StreamError::MissingAudio)
        } else {
            stream.prepare(elapsed, frames.pending.is_some(), audio_available)
        };
        let (became_ready, trace_to_release) = match prepared {
            Ok(true) => {
                if playback.subtitle.file.is_some() {
                    playback.subtitle.apply(mpv);
                }
                playback.pause.set_startup_hold(mpv, false).map_err(stream_error)?;
                frame = frames.pending.take();
                (true, playback.startup_trace.take())
            }
            Ok(false) => (false, None),
            Err(StreamError::MissingAudio) if let Some(audio) = split_audio => {
                if reporter.is_closed() {
                    return Ok(PlayOutcome::Finished);
                }
                let Some(url) = audio_backups.next() else {
                    return Err(PlayFailure::ExhaustedAudio(audio.clone()));
                };
                if elapsed >= START_TIMEOUT {
                    let _ = mpv.command("stop", &[]);
                    return Err(StreamError::Timeout.to_string().into());
                }
                audio_add = Some(
                    AudioAdd::start(mpv, wake, url)
                        .ok_or_else(|| PlayFailure::Stream(StreamError::MissingAudio.to_string()))?,
                );
                if let Some(trace) = playback.startup_trace {
                    trace.mark(StartupStage::AudioFallbackStarted);
                }
                continue;
            }
            Err(error) => {
                if error == StreamError::Timeout {
                    drop(audio_add.take());
                    let _ = mpv.command("stop", &[]);
                }
                return Err(error.to_string().into());
            }
        };
        if stream.ready() && (reconfigured || became_ready || info.is_none()) {
            info = Some(Arc::new(playback_info(mpv, online.then_some(candidate))));
        }
        if (became_ready || reconfigured || status_due)
            && let (Some(relay), Some(info)) = (playback.relay, info.as_mut())
        {
            let (main, external) = relay.upstream();
            let (video, audio) = if info.video.is_some() {
                (Some(main), external)
            } else {
                (None, Some(main))
            };
            let video = video.and_then(diagnostics::cdn_endpoint);
            let audio = audio.and_then(diagnostics::cdn_endpoint);
            if info.video_cdn != video || info.audio_cdn != audio {
                let info = Arc::make_mut(info);
                info.video_cdn = video;
                info.audio_cdn = audio;
            }
        }
        let delivered_frame = advanced || frame.is_some();
        let position_due = active
            && video_visible
            && ((running && now >= next_position) || (delivered_frame && stream.waiting_for_progress()));
        let check_import = matches!(&frame, Some(Frame::Shared(_)));
        if stream.ready() && !became_ready && frame.is_some() {
            measurements.frame();
            reporter.publish(None, frame.take());
        }
        let refresh_status = became_ready || status_changed || reconfigured || status_due;
        let status_update = if stream.should_report(refresh_status || position_due) {
            next_position =
                if !refresh_status && now >= next_position && now < next_position + POSITION_INTERVAL {
                    next_position + POSITION_INTERVAL
                } else {
                    now + POSITION_INTERVAL
                };
            let mut current = status.clone();
            if refresh_status {
                next_status = now + STATUS_INTERVAL;
                read_status(mpv, &mut current, &mut position_sample);
                current.display_size = display_size.map(|[width, height]| {
                    if matches!(rotation, 90 | 270) {
                        [height, width]
                    } else {
                        [width, height]
                    }
                });
                current.info = info.clone();
                current.subtitle_revision = playback.subtitle.revision;
                current.subtitle_error = playback.subtitle.error.clone();
                current.subtitle_text = (playback.subtitle.file.is_some()
                    && playback.subtitle.error.is_none())
                .then(|| mpv.get_property::<String>("sub-text").ok())
                .flatten()
                .filter(|text| !text.trim().is_empty());
                if let Some(renderer) = renderer {
                    current.super_resolution = renderer.enhancement();
                    current.supports_super_resolution = renderer.super_resolution.available;
                }
            }
            let position = mpv
                .get_property::<f64>("time-pos")
                .ok()
                .filter(|value| value.is_finite() && *value >= 0.);
            let observed_at = Instant::now();
            stream.update_status(
                &mut current,
                PositionSample { position, ..position_sample },
                observed_at,
            );
            if playback.recover_stalls
                && playback.seeks.latest.is_none()
                && active
                && let Some(resume) = stream
                    .stalled_position(&current, observed_at, start)
                    .map_err(|error| PlayFailure::Stream(error.to_string()))?
                && (!stream.awaiting_seek()
                    || !playback.relay.is_some_and(|relay| relay.retry_video_range()))
            {
                return Ok(PlayOutcome::Stalled(resume));
            }
            if !active || !video_visible {
                current.stats.render_fps = None;
                current.stats.render_call = None;
                current.stats.delivery_interval = None;
            } else if refresh_status && let Some(info) = &info {
                let playing = position_sample.seeking == Some(false) && current.phase == Phase::Playing;
                current.stats = measurements.read(mpv, observed_at, info, playing);
                current.interpolation = playback.interpolation.update(
                    info.video.as_ref(),
                    current.speed,
                    playing,
                    &current.stats,
                );
                if let Some(renderer) = renderer {
                    let sr = &mut renderer.super_resolution;
                    let fps = info
                        .video
                        .as_ref()
                        .and_then(|v| v.source_fps)
                        .map(|fps| fps * current.speed)
                        .map(|fps| playback.geometry.pacer.refresh_rate().map_or(fps, |hz| fps.min(hz)));
                    if !playing || sr.status.pipeline.is_none() || current.speed != status.speed {
                        sr.monitor = Default::default();
                    } else if sr.monitor.overloaded(observed_at, &current.stats, fps) {
                        sr.downgrade();
                        wake.request_render();
                    }
                }
            }
            #[cfg(feature = "playback-test")]
            if info.as_ref().is_some_and(|i| i.video.is_some() && i.audio.is_some()) {
                current.stats.av_offset_seconds = diagnostics::av_offset(mpv);
            }
            (status != current || visibility_changed && visible).then(|| {
                status = current;
                status.clone()
            })
        } else {
            None
        };
        if check_import && matches!(status.phase, Phase::Paused | Phase::Ended) {
            frames.retry.get_or_insert_with(|| Instant::now() + POSITION_INTERVAL);
        }
        let frame = frame.filter(|_| stream.ready());
        if let Some(trace) = trace_to_release {
            trace.mark(if frame.is_some() {
                StartupStage::FirstFrameReleased
            } else {
                StartupStage::AudioReady
            });
        }
        if frame.is_some() {
            measurements.frame();
        }
        reporter.publish(status_update, frame);
    }
    Ok(PlayOutcome::Finished)
}

fn capture_frame(renderer: Option<&Renderer<'_>>, command: Command) {
    if let Command::CaptureFrame { frame, reply } = command
        && !reply.is_closed()
    {
        let result = renderer
            .ok_or_else(|| "视频画面不可用".to_owned())
            .and_then(|renderer| renderer.capture(&frame));
        let _ = reply.try_send(result);
    }
}

fn read_status(mpv: &Mpv, status: &mut Status, sample: &mut PositionSample) {
    let flag = |name| read_flag(mpv, name).unwrap_or_default();
    let seconds = |name| {
        mpv.get_property::<f64>(name)
            .ok()
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or_default()
    };
    sample.ended = flag("eof-reached");
    sample.paused = flag("pause");
    sample.buffering = flag("paused-for-cache");
    sample.duration = seconds("duration");
    sample.seeking = read_flag(mpv, "seeking").ok();
    status.seekable = flag("seekable");
    status.speed = seconds("speed").max(0.01);
    status.volume = mpv
        .get_property::<f64>("volume")
        .ok()
        .map(|volume| volume.round() as u16);
}

fn dimensions(mpv: &Mpv, width: &str, height: &str) -> Option<[u32; 2]> {
    let dimension = |name| u32::try_from(mpv.get_property::<i64>(name).ok()?).ok();
    let width = dimension(width)?;
    let height = dimension(height)?;
    (width > 0 && height > 0).then_some([width, height])
}

fn external_audio_selected(mpv: &Mpv) -> bool {
    read_flag(mpv, "current-tracks/audio/external").unwrap_or(false)
}

#[derive(Default)]
struct CollectAfterPlayback {
    initialized: bool,
}

impl Drop for CollectAfterPlayback {
    fn drop(&mut self) {
        if self.initialized {
            memory_allocator::collect();
        }
    }
}
