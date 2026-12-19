use std::{
    fmt,
    time::{Duration, Instant},
};

use crate::danmaku::Clock;

use super::{Command, Phase, Status};

pub const START_TIMEOUT: Duration = Duration::from_secs(12);
pub const VOD_TIMEOUT: Duration = Duration::from_secs(4);
const SEEK_TOLERANCE: f64 = 0.15;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Load {
    Opening,
    Loaded,
    Ready,
    Unavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    NextCandidate,
    NextUrl,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamError {
    MissingAudio,
    Timeout,
    Interrupted,
}

impl fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::MissingAudio => "无法加载音频轨道。",
            Self::Timeout => "等待媒体加载超时，请重试。",
            Self::Interrupted => "视频流已中断，请重试。",
        })
    }
}

pub enum StreamEvent {
    Loaded,
    Seeking,
    Restarted,
    OpenFailed,
}

#[derive(Default)]
pub struct PositionSample {
    pub ended: bool,
    pub paused: bool,
    pub buffering: bool,
    pub seeking: Option<bool>,
    pub position: Option<f64>,
    pub duration: f64,
}

struct PendingSeek {
    position: f64,
    revision: u64,
    started: bool,
}

#[derive(Default)]
struct ProgressWatch {
    position: Option<Duration>,
    since: Option<Instant>,
    retried_at: Option<Duration>,
}

pub struct StreamState {
    progress: ProgressWatch,
    load: Load,
    frame_required: bool,
    audio_required: bool,
    playback_ready: bool,
    seek: Option<PendingSeek>,
    seek_restarted: bool,
    seek_revision: u64,
    waiting_for_progress: bool,
    clock: Clock,
}

impl StreamState {
    pub fn new(frame_required: bool, audio_required: bool) -> Self {
        Self {
            progress: ProgressWatch::default(),
            load: Load::Opening,
            frame_required,
            audio_required,
            playback_ready: false,
            seek: None,
            seek_restarted: false,
            seek_revision: 0,
            waiting_for_progress: false,
            clock: Clock::default(),
        }
    }

    pub fn loaded(&self) -> bool {
        matches!(self.load, Load::Loaded | Load::Ready)
    }

    pub fn waiting_for_restart(&self) -> bool {
        !self.ready() && !self.playback_ready
    }

    pub fn waiting_for_playback(&self) -> bool {
        self.load == Load::Loaded
    }

    pub fn ready(&self) -> bool {
        self.load == Load::Ready
    }

    pub fn set_frame_required(&mut self, required: bool) {
        self.frame_required = required;
    }

    pub fn reopen(&mut self, audio_required: bool) -> Option<Duration> {
        self.audio_required = audio_required;
        if !self.awaiting_seek() {
            self.progress.since = None;
        }
        self.load = Load::Opening;
        self.playback_ready = false;
        self.clock.reset();
        self.seek_restarted = false;
        let seek = self.seek.as_mut()?;
        seek.started = true;
        Duration::try_from_secs_f64(seek.position).ok()
    }

    pub fn retry(&self) -> Retry {
        match self.load {
            Load::Opening | Load::Loaded => Retry::NextCandidate,
            Load::Unavailable => Retry::NextUrl,
            Load::Ready => Retry::Stop,
        }
    }

    pub fn begin_poll(&mut self) {
        self.seek_restarted = false;
    }

    pub fn observe(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::Loaded => self.load = Load::Loaded,
            StreamEvent::Seeking => {
                self.playback_ready = false;
                self.clock.reset();
                if let Some(seek) = &mut self.seek {
                    seek.started = true;
                    self.seek_restarted = false;
                }
            }
            StreamEvent::Restarted => {
                self.playback_ready = true;
                self.seek_restarted = self.seek.as_ref().is_some_and(|seek| seek.started);
            }
            StreamEvent::OpenFailed if self.load == Load::Opening => self.load = Load::Unavailable,
            StreamEvent::OpenFailed => {}
        }
    }

    pub fn end(&self, stopped: bool) -> Result<(), StreamError> {
        if stopped && !self.loaded() {
            Ok(())
        } else {
            Err(StreamError::Interrupted)
        }
    }

    pub fn prepare(
        &mut self,
        elapsed: Duration,
        frame_available: bool,
        audio_available: impl FnOnce() -> bool,
    ) -> Result<bool, StreamError> {
        if self.waiting_for_playback()
            && self.playback_ready
            && (!self.frame_required || frame_available)
        {
            if self.audio_required && !audio_available() {
                return Err(StreamError::MissingAudio);
            }
            self.load = Load::Ready;
            self.waiting_for_progress = self.frame_required && self.audio_required;
            return Ok(true);
        }
        if !self.ready() && elapsed >= START_TIMEOUT {
            return Err(StreamError::Timeout);
        }
        Ok(false)
    }

    pub fn command(&mut self, command: &Command, now: Instant) {
        let (position, revision) = match *command {
            Command::Suspend => {
                self.progress.since = None;
                return;
            }
            Command::SeekTo { position, revision } => (position, revision),
            Command::Replay { revision } => (0., revision),
            _ => return,
        };
        self.clock.reset();
        self.waiting_for_progress = false;
        self.progress = ProgressWatch {
            position: Duration::try_from_secs_f64(position).ok(),
            since: Some(now),
            ..ProgressWatch::default()
        };
        self.seek = Some(PendingSeek { position, revision, started: false });
    }

    pub fn awaiting_seek(&self) -> bool {
        self.seek.is_some()
    }

    pub fn seek_deadline(&self) -> Option<Instant> {
        self.seek.as_ref()?;
        let timeout = if self.progress.retried_at.is_some() {
            START_TIMEOUT
        } else {
            VOD_TIMEOUT
        };
        self.progress.since.map(|since| since + timeout)
    }

    pub fn stalled_position(
        &mut self,
        status: &Status,
        now: Instant,
        start: Option<Duration>,
    ) -> Result<Option<Duration>, StreamError> {
        let seeking = self.awaiting_seek();
        let watch = &mut self.progress;
        if let Some(position) = status.confirmed_position {
            if watch.position.is_none_or(|previous| position > previous) {
                watch.position = Some(position);
                watch.since = None;
            }
            if watch
                .retried_at
                .is_some_and(|at| position >= at.saturating_add(Duration::from_secs(1)))
            {
                watch.retried_at = None;
            }
        }
        if !seeking && !matches!(status.phase, Phase::Playing | Phase::Buffering) {
            watch.since = None;
            return Ok(None);
        }
        let elapsed = now.saturating_duration_since(*watch.since.get_or_insert(now));
        if watch.retried_at.is_some() {
            return if elapsed >= START_TIMEOUT {
                Err(StreamError::Timeout)
            } else {
                Ok(None)
            };
        }
        if elapsed < VOD_TIMEOUT {
            return Ok(None);
        }
        let position = watch.position.or(start).unwrap_or_default();
        watch.retried_at = Some(position);
        watch.since = Some(now);
        Ok(Some(position))
    }

    pub fn waiting_for_progress(&self) -> bool {
        self.waiting_for_progress
    }

    pub fn should_report(&self, periodic: bool) -> bool {
        self.ready() && (self.seek_restarted || periodic)
    }

    pub fn update_status(&mut self, status: &mut Status, sample: PositionSample, observed_at: Instant) {
        status.phase = if sample.ended {
            Phase::Ended
        } else if sample.paused {
            Phase::Paused
        } else if sample.buffering {
            Phase::Buffering
        } else {
            Phase::Playing
        };
        status.duration = sample.duration;
        let position = if sample.ended && sample.duration > 0. {
            Some(sample.duration)
        } else {
            sample.position
        };
        status.position = position.unwrap_or_default();

        let ready = self.playback_ready && sample.seeking == Some(false);
        if let Some(pending) = &self.seek
            && pending.started
            && ready
            && position.is_some()
            && (self.seek_restarted || (status.position - pending.position).abs() < SEEK_TOLERANCE)
        {
            self.seek_revision = pending.revision;
            self.seek = None;
        }
        status.seek_revision = self.seek_revision;
        let confirmed = position.filter(|_| ready && self.seek.is_none());
        status.confirmed_position =
            confirmed.map(|position| Duration::from_millis((position * 1000.) as u64));
        if let Some(position) = confirmed {
            if self.waiting_for_progress
                && let Some((initial, _)) = self.clock.position(observed_at)
                && position > initial
            {
                self.waiting_for_progress = false;
            }
            let moving = status.phase == Phase::Playing && !self.waiting_for_progress;
            self.clock.observe(position, moving, status.speed, observed_at);
        } else {
            self.clock.reset();
        }
        status.danmaku_clock = self.clock;
    }
}
