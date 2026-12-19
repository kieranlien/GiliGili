use std::{
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle, Thread, ThreadId},
    time::Duration,
};

use media_core::playback::{Phase, Reporter, StartupStage, Status};

use super::{Job, WorkerConfig};

const IDLE_TIMEOUT: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(super) struct SessionSlot {
    state: Mutex<State>,
    changed: Condvar,
}

#[derive(Default)]
struct State {
    active: Option<Session>,
    native: bool,
    stopping: Vec<JoinHandle<()>>,
}

struct Session {
    config: WorkerConfig,
    reporter: Option<Arc<Reporter>>,
    pending: Option<Job>,
    worker: JoinHandle<()>,
}

impl Session {
    fn owns(&self, reporter: &Arc<Reporter>) -> bool {
        self.reporter
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(active, reporter))
    }

    fn cancel(&mut self) {
        if let Some(reporter) = self.reporter.take() {
            reporter.discard();
            self.pending = None;
            self.worker.thread().unpark();
        }
    }
}

impl State {
    fn worker(&mut self, id: ThreadId) -> Option<&mut Session> {
        self.active
            .as_mut()
            .filter(|session| session.worker.thread().id() == id)
    }

    fn retire(&mut self) {
        self.stopping.retain(|worker| !worker.is_finished());
        if let Some(mut session) = self.active.take() {
            session.cancel();
            self.stopping.push(session.worker);
        }
    }
}

impl SessionSlot {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[cfg(test)]
    pub(super) fn worker_id(&self) -> Option<ThreadId> {
        self.lock().active.as_ref().map(|session| session.worker.thread().id())
    }

    pub(super) fn dispatch(
        self: &Arc<Self>,
        config: WorkerConfig,
        job: Option<Job>,
    ) -> io::Result<Thread> {
        let mut state = self.lock();
        if let Some(session) = &mut state.active {
            if job.is_none() && session.reporter.is_some() {
                return Ok(session.worker.thread().clone());
            }
            if session.config.compatible(&config) {
                if let Some(job) = job {
                    if let Some(trace) = config.trace {
                        trace.mark(StartupStage::WorkerReused);
                    }
                    session.cancel();
                    session.reporter = Some(job.reporter.clone());
                    session.pending = Some(job);
                    self.changed.notify_all();
                }
                return Ok(session.worker.thread().clone());
            }
        }
        let slot = self.clone();
        let init = config.clone();
        let worker = thread::Builder::new().name("giligili-player".into()).spawn(move || {
            let Some(_native) = slot.acquire() else {
                return;
            };
            if let Err(message) = super::run(&slot, init) {
                let mut state = slot.lock();
                if let Some(session) = state.worker(thread::current().id()) {
                    if let Some(reporter) = session.reporter.take() {
                        reporter.publish(
                            Some(Status { phase: Phase::Failed(message), ..Status::default() }),
                            None,
                        );
                        reporter.close();
                    }
                    state.retire();
                }
            }
        })?;
        let thread = worker.thread().clone();
        state.retire();
        state.active = Some(Session {
            config,
            reporter: job.as_ref().map(|job| job.reporter.clone()),
            pending: job,
            worker,
        });
        self.changed.notify_all();
        Ok(thread)
    }

    fn acquire(&self) -> Option<NativeSession<'_>> {
        let id = thread::current().id();
        let mut state = self
            .changed
            .wait_while(self.lock(), |state| state.native && state.worker(id).is_some())
            .unwrap_or_else(PoisonError::into_inner);
        state.worker(id)?;
        state.native = true;
        Some(NativeSession(self))
    }

    pub(super) fn take_mode_switch(&self) -> Option<Job> {
        self.lock()
            .worker(thread::current().id())?
            .pending
            .take_if(|job| job.options.mode_switch)
    }

    pub(super) fn next(&self) -> Option<Job> {
        let id = thread::current().id();
        let (mut state, _) = self
            .changed
            .wait_timeout_while(self.lock(), IDLE_TIMEOUT, |state| {
                state.worker(id).is_some_and(|session| session.pending.is_none())
            })
            .unwrap_or_else(PoisonError::into_inner);
        let job = state.worker(id)?.pending.take();
        if job.is_none() {
            state.retire();
        }
        job
    }

    pub(super) fn is_running(&self, reporter: &Arc<Reporter>) -> bool {
        !reporter.is_closed()
            && self
                .lock()
                .active
                .as_ref()
                .is_some_and(|session| session.owns(reporter))
    }

    pub(super) fn stop(&self, reporter: &Arc<Reporter>) {
        let mut state = self.lock();
        if let Some(session) = &mut state.active
            && session.owns(reporter)
        {
            if session.config.reusable() {
                session.cancel();
            } else {
                state.retire();
            }
            self.changed.notify_all();
        }
    }

    pub(super) fn wait_for_stopped(&self) {
        let stopping = {
            let mut state = self.lock();
            if state.active.as_ref().is_some_and(|session| session.reporter.is_none()) {
                state.retire();
                self.changed.notify_all();
            }
            std::mem::take(&mut state.stopping)
        };
        for worker in stopping {
            let _ = worker.join();
        }
    }
}

struct NativeSession<'a>(&'a SessionSlot);

impl Drop for NativeSession<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.native = false;
        if let Some(session) = state.worker(thread::current().id()) {
            if let Some(reporter) = session.reporter.take() {
                reporter.close();
            }
            state.retire();
        }
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playback::{
        MpvBackend,
        tests::{online, video, video_options},
    };
    use media_core::playback::Backend;

    #[test]
    fn a_replaced_waiter_exits_without_acquiring_the_native_slot() {
        let backend = MpvBackend::default();
        let video = video();
        let slot = &backend.session;
        slot.lock().native = true;
        let start = |seconds| {
            let mut options = video_options(true);
            options.output.buffer.seconds = seconds;
            backend
                .start(online(video.path()), String::new(), options, "test")
                .unwrap()
        };
        let (old, _old_updates) = start(12);
        let (superseded, _superseded_updates) = start(24);
        let (latest, _updates) = start(36);
        drop(old);
        assert!(!superseded.is_running());
        assert!(latest.is_running());
        let (joined, result) = std::sync::mpsc::channel();
        thread::scope(|scope| {
            scope.spawn(|| {
                slot.wait_for_stopped();
                let _ = joined.send(());
            });
            let retired = result.recv_timeout(Duration::from_secs(3));
            slot.lock().native = false;
            slot.changed.notify_all();
            assert!(retired.is_ok());
        });
        drop(superseded);
        assert!(latest.is_running());
        drop(latest);
        backend.wait_for_stopped_players();
    }
}
