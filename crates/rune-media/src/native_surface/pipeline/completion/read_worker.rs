//! Background FIFO queue worker for blocking GPU wait/readback callbacks (`ReadWorker`).

use std::collections::VecDeque;
use std::ops::ControlFlow;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{JoinHandle, ThreadId};
use std::time::Duration;

/// Callback invoked once a queued GPU wait finishes (or fails).
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub(crate) type OnRead = Box<dyn FnOnce(Result<(), String>) + Send>;

#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
enum QueueState<T> {
    /// Worker is running and accepts queued items.
    Running {
        queue: VecDeque<T>,
        in_flight: bool,
        /// When true, the worker exits cleanly once `queue` drains instead of parking.
        exit_when_idle: bool,
    },
    /// Shutdown requested; no more items are accepted and the worker is finishing up.
    Stopping,
    /// Worker has released its closure, device, and queued items and is exiting.
    Stopped,
}

#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
struct ReadShared<T> {
    state: Mutex<QueueState<T>>,
    condvar: Condvar,
}

/// Marks a [`ReadWorker`] `Stopped` on every thread exit path (normal stop, lost device, or
/// panic unwind) after its closure, device, and any queued items have been dropped.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
struct ReadExitGuard<T>(Arc<ReadShared<T>>);

impl<T> Drop for ReadExitGuard<T> {
    fn drop(&mut self) {
        let pending = {
            let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
            match std::mem::replace(&mut *state, QueueState::Stopping) {
                QueueState::Running { queue, .. } => queue,
                QueueState::Stopping | QueueState::Stopped => VecDeque::new(),
            }
        };
        // Drop any unpolled items outside the lock; catch panics so unwinding from a worker
        // panic cannot double-panic and abort the process.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(pending))).ok();
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        *state = QueueState::Stopped;
        self.0.condvar.notify_all();
    }
}

/// Test-only probe for observing a [`ReadWorker`]'s shutdown transitions after the worker has
/// been moved to another thread to drop.
#[cfg(test)]
pub(crate) struct ReadStopProbe<T>(Arc<ReadShared<T>>);

#[cfg(test)]
impl<T> ReadStopProbe<T> {
    /// Waits until `ReadWorker::stop` or worker exit has moved the queue out of `Running`.
    pub(crate) fn wait_stopping(&self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        while matches!(*state, QueueState::Running { .. }) {
            state = self
                .0
                .condvar
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Waits until the worker has transitioned to `Stopped` (after releasing its closure, device,
    /// and queued items).
    pub(crate) fn wait_stopped(&self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        while !matches!(*state, QueueState::Stopped) {
            state = self
                .0
                .condvar
                .wait(state)
                .unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// Background thread that processes queued GPU waits in FIFO order and stops and joins cleanly
/// before its `rune_gpu::Device` is torn down.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub(crate) struct ReadWorker<T: Send + 'static> {
    shared: Arc<ReadShared<T>>,
    thread: Option<JoinHandle<()>>,
    worker_tid: Option<ThreadId>,
}

#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
impl<T: Send + 'static> ReadWorker<T> {
    pub(crate) fn spawn(
        name: &str,
        run: impl FnMut(T) -> ControlFlow<()> + Send + 'static,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(ReadShared {
            state: Mutex::new(QueueState::Running {
                queue: VecDeque::new(),
                in_flight: false,
                exit_when_idle: false,
            }),
            condvar: Condvar::new(),
        });
        let worker_shared = shared.clone();
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                // Declared first so `run` (and any `rune_gpu::Device` it owns) drops before
                // `ReadExitGuard::drop` transitions to `Stopped` and notifies waiters, on both
                // normal exit and panic unwind.
                let _exit = ReadExitGuard(worker_shared.clone());
                let mut run = run;
                run_queue(&worker_shared, &mut run);
                drop(run);
            })?;
        let worker_tid = Some(thread.thread().id());
        Ok(Self {
            shared,
            thread: Some(thread),
            worker_tid,
        })
    }

    pub(crate) fn send(&self, item: T) -> Result<(), T> {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        match &mut *state {
            QueueState::Running {
                queue,
                exit_when_idle,
                ..
            } => {
                *exit_when_idle = false;
                queue.push_back(item);
                self.shared.condvar.notify_one();
                Ok(())
            }
            QueueState::Stopping | QueueState::Stopped => Err(item),
        }
    }

    /// True when no items are queued or currently running on the worker thread.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_idle(&self) -> bool {
        let state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        match &*state {
            QueueState::Running {
                queue, in_flight, ..
            } => queue.is_empty() && !*in_flight,
            QueueState::Stopping => false,
            QueueState::Stopped => true,
        }
    }

    /// Queues `item` onto this worker (cancelling any pending idle retirement while `Running`).
    /// If the worker is already `Stopping` or `Stopped`, spawns a fresh worker via `respawn`,
    /// queues `item` onto it, and fences the retiring worker on drop. Returns `Err(item)` only if
    /// `respawn` fails or the fresh worker rejects `item`.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn send_or_respawn(
        &mut self,
        item: T,
        respawn: impl FnOnce() -> std::io::Result<Self>,
    ) -> Result<(), T> {
        match self.send(item) {
            Ok(()) => Ok(()),
            Err(item) => match respawn() {
                Ok(fresh) => {
                    let old = std::mem::replace(self, fresh);
                    let res = self.send(item);
                    drop(old);
                    res
                }
                Err(_) => Err(item),
            },
        }
    }

    /// True once `ReadExitGuard::drop` has released the worker's closure and device.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_stopped(&self) -> bool {
        matches!(
            *self.shared.state.lock().unwrap_or_else(|e| e.into_inner()),
            QueueState::Stopped
        )
    }

    #[cfg(test)]
    pub(crate) fn has_join_handle(&self) -> bool {
        self.thread.is_some()
    }

    /// Stops and joins the worker immediately if idle or already stopped (returning `true`), or
    /// marks an active worker to exit once its queue drains and detaches its `JoinHandle` so the
    /// OS/glibc can reap the thread and stack once it exits (returning `false`).
    /// `Self::stop` still fences on `QueueState::Stopped` via `worker_tid` before device teardown.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn retire_when_idle(&mut self) -> bool {
        let stop_now = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            match &mut *state {
                QueueState::Running {
                    queue,
                    in_flight,
                    exit_when_idle,
                } => {
                    if queue.is_empty() && !*in_flight {
                        true
                    } else {
                        *exit_when_idle = true;
                        false
                    }
                }
                QueueState::Stopping => false,
                QueueState::Stopped => true,
            }
        };
        if stop_now {
            self.stop();
            true
        } else {
            drop(self.thread.take());
            false
        }
    }

    /// Returns a test-only probe for observing this worker's shutdown transitions after it has
    /// been moved to another thread to drop.
    #[cfg(test)]
    pub(crate) fn stop_probe(&self) -> ReadStopProbe<T> {
        ReadStopProbe(self.shared.clone())
    }

    /// Waits until the worker has transitioned to `Stopped` (after releasing its closure and
    /// device).
    #[cfg(test)]
    pub(crate) fn wait_stopped(&self) {
        self.stop_probe().wait_stopped();
    }

    /// Signals the worker to stop, discards unpolled items, and joins the thread so no wait can
    /// race device teardown. Idempotent, unwind-safe, and safe if dropped from a callback running
    /// on the worker thread itself (in which case it signals stop without self-joining).
    pub(crate) fn stop(&mut self) {
        let pending = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let prev = match *state {
                QueueState::Stopped => QueueState::Stopped,
                QueueState::Running { .. } | QueueState::Stopping => {
                    std::mem::replace(&mut *state, QueueState::Stopping)
                }
            };
            self.shared.condvar.notify_all();
            prev
        };
        let current = std::thread::current().id();
        if let Some(handle) = self.thread.take() {
            if handle.thread().id() != current {
                handle.join().ok();
            }
        } else if self.worker_tid.is_some_and(|id| id != current) {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            while !matches!(*state, QueueState::Stopped) {
                state = self
                    .shared
                    .condvar
                    .wait(state)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
        // Drop any unpolled items outside the lock and after joining; catch panics so caller
        // unwinding cannot double-panic.
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || drop(pending))).ok();
    }
}

impl<T: Send + 'static> Drop for ReadWorker<T> {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
impl ReadWorker<(rune_gpu::SubmissionIndex, OnRead)> {
    /// Spawns a worker named `name` that waits on `device` for each queued submission (up to
    /// `timeout`) and calls its `OnRead` callback, exiting if the device is lost.
    pub(crate) fn spawn_device(
        name: &str,
        device: rune_gpu::Device,
        timeout: Duration,
    ) -> std::io::Result<Self> {
        Self::spawn(
            name,
            move |(submission, f): (rune_gpu::SubmissionIndex, OnRead)| {
                let done = rune_gpu::health::poll(
                    &device,
                    rune_gpu::PollType::Wait {
                        submission_index: Some(submission),
                        timeout: Some(timeout),
                    },
                );
                let lost = matches!(done, Err(rune_gpu::health::PollFailed::Lost));
                f(done
                    .map(|_| ())
                    .map_err(|e| format!("wait for the dmabuf copy: {e}")));
                if lost {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            },
        )
    }
}

#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
fn run_queue<T>(shared: &ReadShared<T>, run: &mut impl FnMut(T) -> ControlFlow<()>) {
    loop {
        let item = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if let QueueState::Running { in_flight, .. } = &mut *state {
                *in_flight = false;
            }
            loop {
                match &mut *state {
                    QueueState::Stopping | QueueState::Stopped => return,
                    QueueState::Running {
                        queue,
                        in_flight,
                        exit_when_idle,
                    } => {
                        if let Some(item) = queue.pop_front() {
                            *in_flight = true;
                            break item;
                        }
                        if *exit_when_idle {
                            *state = QueueState::Stopping;
                            shared.condvar.notify_all();
                            return;
                        }
                        state = shared
                            .condvar
                            .wait(state)
                            .unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        };
        if run(item).is_break() {
            return;
        }
    }
}
