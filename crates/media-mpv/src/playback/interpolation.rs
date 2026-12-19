#[cfg(target_os = "macos")]
mod apple;
#[cfg(target_os = "macos")]
pub(super) use apple::{Session, components};
#[cfg(any(test, target_os = "linux", windows))]
mod component;
#[cfg(not(target_os = "macos"))]
pub(super) use component::components;
#[cfg(any(test, not(target_os = "macos")))]
mod portable;
#[cfg(not(target_os = "macos"))]
pub(super) use portable::Session;

use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant},
};

use media_core::playback::{
    Interpolation, PlaybackStats, VideoStreamInfo,
    interpolation::{Engine, Load, Quality, Report, State, Timing, eligible},
};

struct Pair<I> {
    previous: I,
    current: I,
    #[cfg(target_os = "macos")]
    pts: [f64; 2],
    #[cfg(target_os = "macos")]
    timing: Timing,
    quality: Quality,
}

trait Generator: Default + 'static {
    type Image: Send + 'static;

    fn generate(&mut self, pair: Pair<Self::Image>) -> Result<(Self::Image, State), State>;
}

type Output<I> = Result<(I, State), State>;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);
const WORKER_TIMEOUT: Duration = Duration::from_secs(5);

static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
struct WorkerSlot;

impl WorkerSlot {
    fn acquire() -> Result<Self, State> {
        IN_FLIGHT
            .try_update(Ordering::AcqRel, Ordering::Acquire, |count| (count < 2).then_some(count + 1))
            .map(|_| Self)
            .map_err(|_| State::Failed)
    }
}

impl Drop for WorkerSlot {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, Ordering::Release);
    }
}

struct Worker<I> {
    send: SyncSender<Pair<I>>,
    receive: Receiver<(Output<I>, Duration)>,
    pending: Option<Instant>,
    warm: bool,
    quality: Quality,
}

impl<I: Send + 'static> Worker<I> {
    fn start<G: Generator<Image = I>>() -> Result<Self, State> {
        let slot = WorkerSlot::acquire()?;
        let (send, jobs) = mpsc::sync_channel(1);
        let (results, receive) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("frame-interpolation".into())
            .spawn(move || {
                let _slot = slot;
                let mut generator = G::default();
                for pair in jobs {
                    let now = Instant::now();
                    let output = generator.generate(pair);
                    if results.send((output, now.elapsed())).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| State::Failed)?;
        Ok(Self {
            send,
            receive,
            pending: None,
            warm: false,
            quality: Quality::Adaptive,
        })
    }

    fn run(&mut self, pair: Pair<I>, budget: Duration) -> Result<(I, State, Duration), State> {
        if let Some(started) = self.pending {
            let timeout = if self.warm {
                WORKER_TIMEOUT
            } else {
                STARTUP_TIMEOUT
            };
            match self.receive.try_recv() {
                Ok((output, _)) => {
                    self.pending = None;
                    let (_, state) = output?;
                    self.warm |= state == State::Active;
                }
                Err(mpsc::TryRecvError::Disconnected) => return Err(State::Failed),
                Err(mpsc::TryRecvError::Empty) if started.elapsed() > timeout => {
                    return Err(State::Failed);
                }
                Err(mpsc::TryRecvError::Empty) => {
                    return Err(if self.warm { State::Late } else { State::Warming });
                }
            }
        }
        if pair.quality != self.quality {
            self.quality = pair.quality;
            self.warm = false;
        }
        self.pending = Some(Instant::now());
        self.send.try_send(pair).map_err(|_| State::Failed)?;
        let wait = if self.warm {
            budget
        } else {
            Duration::from_millis(1).min(budget)
        };
        match self.receive.recv_timeout(wait) {
            Ok((output, elapsed)) => {
                self.pending = None;
                let (image, state) = output?;
                self.warm |= state == State::Active;
                Ok((image, state, elapsed))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(State::Failed),
            Err(mpsc::RecvTimeoutError::Timeout) if !self.warm => Err(State::Warming),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(State::Late),
        }
    }
}

struct Pipeline<G: Generator> {
    worker: Option<Worker<G::Image>>,
    load: Load,
    report: Report,
    prefs: Interpolation,
    fps: Option<f64>,
    last_pair: Option<Instant>,
}

impl<G: Generator> Default for Pipeline<G> {
    fn default() -> Self {
        Self {
            worker: None,
            load: Load::default(),
            report: Report::default(),
            prefs: Interpolation::default(),
            fps: None,
            last_pair: None,
        }
    }
}

impl<G: Generator> Pipeline<G> {
    fn update(
        &mut self,
        prefs: Interpolation,
        video: Option<&VideoStreamInfo>,
        speed: f64,
        playing: bool,
        stats: &PlaybackStats,
        available: bool,
    ) -> Report {
        let prefs = video.map_or(prefs, |video| prefs.for_video(video));
        let engine = prefs.engine.resolve();
        let ready = if !prefs.enabled {
            Err(State::Off)
        } else if !available {
            Err(State::Unsupported)
        } else if !playing {
            Err(State::Waiting)
        } else {
            video.ok_or(State::Waiting).and_then(|video| eligible(video, speed))
        };
        if self.prefs != prefs || self.fps != ready.ok() {
            *self = Self {
                prefs,
                fps: ready.ok(),
                report: Report {
                    engine,
                    state: State::Waiting,
                    ..Default::default()
                },
                ..Default::default()
            };
        }
        if let Err(state) = ready {
            self.report.state = state;
        } else if let Some(fps) = self.fps {
            let now = Instant::now();
            let last = self.last_pair.get_or_insert(now);
            if let Err(reason) = self.load.quality(now, self.prefs.quality) {
                self.report.state = reason;
            } else if now.duration_since(*last) > Duration::from_secs(2) {
                self.report.state = State::Unsupported;
            } else if self.report.state.doubled() {
                self.load.sample(now, stats, fps, self.report.quality);
            }
        }
        self.report
    }

    fn generate(
        &mut self,
        previous: G::Image,
        current: G::Image,
        pts: [f64; 2],
        limit: Duration,
    ) -> Option<G::Image> {
        let fps = self.fps?;
        let now = Instant::now();
        self.last_pair = Some(now);
        let quality = match self.load.quality(now, self.prefs.quality) {
            Ok(quality) => quality,
            Err(state) => {
                self.report.state = state;
                return None;
            }
        };
        self.report.quality = quality;
        let Some(timing) = Timing::between(pts[0], pts[1], fps) else {
            self.report.state = State::Discontinuity;
            return None;
        };
        let result = (|| {
            let budget = timing.budget.min(limit);
            if budget.is_zero() {
                return Err(State::Late);
            }
            let worker = match &mut self.worker {
                Some(worker) => worker,
                None => self.worker.insert(Worker::start::<G>()?),
            };
            worker.run(
                Pair {
                    previous,
                    current,
                    #[cfg(target_os = "macos")]
                    pts,
                    #[cfg(target_os = "macos")]
                    timing,
                    quality,
                },
                budget,
            )
        })();
        let output = match result {
            Ok((image, state, elapsed)) => {
                self.report.state = state;
                if state == State::Active {
                    self.report.inference = Some(elapsed);
                }
                Some(image)
            }
            Err(state) => {
                if state.requires_restart() {
                    self.worker = None;
                }
                self.report.state = state;
                None
            }
        };
        self.load.outcome(now, quality, self.report.state);
        output
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_result_is_retired_before_submitting_the_next_pair() {
        let (send, jobs) = mpsc::sync_channel::<Pair<u32>>(1);
        let (results, receive) = mpsc::sync_channel(1);
        results
            .send((Ok((12, State::Active)), Duration::from_millis(50)))
            .unwrap();
        let mut worker = Worker {
            send,
            receive,
            pending: Some(Instant::now()),
            warm: true,
            quality: Quality::High,
        };
        let generation = thread::spawn(move || {
            let pair = jobs.recv().unwrap();
            results
                .send((
                    Ok(((pair.previous + pair.current) / 2, State::Active)),
                    Duration::from_millis(1),
                ))
                .unwrap();
        });
        let pair = Pair {
            previous: 20,
            current: 22,
            quality: Quality::High,
            #[cfg(target_os = "macos")]
            pts: [1., 1.04],
            #[cfg(target_os = "macos")]
            timing: Timing::between(1., 1.04, 25.).unwrap(),
        };
        let (image, _, _) = worker.run(pair, Duration::from_secs(1)).unwrap();
        assert_eq!(image, 21);
        generation.join().unwrap();
    }
}
