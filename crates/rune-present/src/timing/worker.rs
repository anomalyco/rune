//! A thread that finishes, submits and presents a surface's frames, so the event loop's thread
//! records a frame and moves on: wgpu-core encodes the recorded passes at `finish`, and
//! `finish`, `submit` and `present` are most of a simple frame's CPU time.
//!
//! One job is in flight at most. The owner calls `wait` before it next touches the surface
//! (acquire, configure, drop), because wgpu lends a surface one texture at a time.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use rune_core::machine::Effects;

type Job = Box<dyn FnOnce() + Send>;

pub struct PresentWorker {
    state: State,
    done: mpsc::Receiver<std::thread::Result<()>>,
    thread: Option<JoinHandle<()>>,
}

/// Where jobs run.
enum State {
    /// On the thread, which has finished the job before.
    Idle(mpsc::Sender<Job>),
    /// On the thread, which may still be running the last job sent.
    Busy(mpsc::Sender<Job>),
    /// On the owner's thread: a job panicked, or the worker is closing.
    Inline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Event {
    /// The owner waits for the job in flight.
    Wait,
    /// The thread took a job.
    Sent,
    /// The job waited for panicked.
    Panicked,
    /// The worker drops.
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    /// Block for the job in flight's result.
    Recv,
}

fn step(state: &mut State, event: Event) -> Effects<Effect> {
    let mut effects = Effects::none();
    *state = match (std::mem::replace(state, State::Inline), event) {
        (State::Busy(jobs), Event::Wait) => {
            effects.push(Effect::Recv);
            State::Idle(jobs)
        }
        (State::Idle(jobs), Event::Sent) => State::Busy(jobs),
        (_, Event::Panicked | Event::Close) => State::Inline,
        (state, _) => state,
    };
    effects
}

impl PresentWorker {
    /// `None` when the thread can't be made; the caller presents on its own thread.
    pub fn spawn() -> Option<PresentWorker> {
        Self::spawn_with_init(|| {})
    }

    /// Spawns the worker thread, running `on_start` once on the worker thread before processing
    /// jobs (used by native hosts for platform QoS / priority / TID registration).
    pub fn spawn_with_init(on_start: impl FnOnce() + Send + 'static) -> Option<PresentWorker> {
        let (jobs, inbox) = mpsc::channel::<Job>();
        let (finished, done) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("rune present".into())
            .spawn(move || {
                on_start();
                while let Ok(job) = inbox.recv() {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                    if finished.send(result).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(PresentWorker {
            state: State::Idle(jobs),
            done,
            thread: Some(thread),
        })
    }

    /// Runs `job` on the thread once the job before it has finished.
    pub fn run(&mut self, job: impl FnOnce() + Send + 'static) {
        self.wait();
        let State::Idle(jobs) = &self.state else {
            return job();
        };
        match jobs.send(Box::new(job)) {
            Ok(()) => {
                step(&mut self.state, Event::Sent);
            }
            Err(mpsc::SendError(job)) => job(),
        }
    }

    /// Returns `true` while an off-thread job is in flight and has not yet been awaited with
    /// [`Self::wait`].
    #[inline]
    pub fn is_busy(&self) -> bool {
        matches!(self.state, State::Busy(_))
    }

    /// Returns `true` when the worker has fallen back to running jobs inline on the caller's
    /// thread (after a prior panic or while closing).
    #[inline]
    pub fn is_inline(&self) -> bool {
        matches!(self.state, State::Inline)
    }

    /// Blocks until the job in flight, if any, has finished. A job that panicked panics here,
    /// on the owner's thread, as it would have without the worker.
    pub fn wait(&mut self) {
        for Effect::Recv in step(&mut self.state, Event::Wait) {
            if let Ok(Err(panic)) = self.done.recv() {
                step(&mut self.state, Event::Panicked);
                std::panic::resume_unwind(panic);
            }
        }
    }

    /// Blocks for at most `timeout` until the job in flight, if any, has finished.
    ///
    /// Returns `true` when no job remains in flight, or `false` if the job is still running when
    /// `timeout` expires (leaving the worker busy so the caller must not acquire, reconfigure, or
    /// drop the surface yet). A job that panicked panics here on the owner's thread, matching
    /// [`Self::wait`].
    pub fn wait_timeout(&mut self, timeout: Duration) -> bool {
        if !matches!(self.state, State::Busy(_)) {
            return true;
        }
        match self.done.recv_timeout(timeout) {
            Ok(Ok(())) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                let _ = step(&mut self.state, Event::Wait);
                true
            }
            Ok(Err(panic)) => {
                step(&mut self.state, Event::Panicked);
                std::panic::resume_unwind(panic);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => false,
        }
    }
}

impl Drop for PresentWorker {
    fn drop(&mut self) {
        if matches!(self.state, State::Busy(_)) && !std::thread::panicking() {
            self.wait();
        }
        step(&mut self.state, Event::Close);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
