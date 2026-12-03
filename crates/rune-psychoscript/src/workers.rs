//! Background work off the UI thread and the [`Completer`] handle that resolves a JS Promise on the next poll.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rune::Waker;

use crate::Data;

/// Outcome queued from any thread for a pending host async Promise.
pub(crate) type Completion = (u64, Result<Data, String>);

/// State shared between a script on the UI thread and background worker threads.
#[derive(Default)]
pub(crate) struct Shared {
    dirty: AtomicBool,
    completions: Mutex<Vec<Completion>>,
    waker: Mutex<Option<Waker>>,
    next_job: AtomicU64,
}

impl Shared {
    pub(crate) fn set_waker(&self, waker: Waker) {
        let prev = {
            let mut w = self.waker.lock().unwrap_or_else(PoisonError::into_inner);
            w.replace(waker)
        };
        drop(prev);
    }

    /// Requests a frame so the next [`Script::poll`](crate::Script::poll) runs.
    pub(crate) fn wake(&self) {
        let waker = self.waker.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(waker) = waker {
            let _ = catch_unwind(AssertUnwindSafe(|| waker()));
        }
    }

    pub(crate) fn mark(&self) {
        self.dirty.store(true, Ordering::Release);
    }

    /// Whether anything arrived since the last check.
    pub(crate) fn take_dirty(&self) -> bool {
        self.dirty.swap(false, Ordering::AcqRel)
    }

    pub(crate) fn take_completions(&self) -> Vec<Completion> {
        let mut c = self.completions.lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *c)
    }

    pub(crate) fn job(self: &Arc<Self>) -> Completer {
        Completer {
            id: self.next_job.fetch_add(1, Ordering::Relaxed) + 1,
            shared: self.clone(),
            done: false,
        }
    }
}

/// Settles one call of a host async function: the JS `Promise` resolves (or rejects) on the next
/// [`Script::poll`](crate::Script::poll). `Send`, so any thread can settle it.
/// Dropping it unfinished resolves the Promise with `null`.
pub struct Completer {
    pub(crate) id: u64,
    shared: Arc<Shared>,
    done: bool,
}

impl Completer {
    /// Resolves the JS Promise with `value`.
    pub fn complete(mut self, value: impl Into<Data>) {
        self.finish(Ok(value.into()));
    }

    /// Rejects the JS Promise with an `Error(message)`.
    pub fn reject(mut self, message: impl Into<String>) {
        self.finish(Err(message.into()));
    }

    fn finish(&mut self, outcome: Result<Data, String>) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        self.shared
            .completions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((self.id, outcome));
        self.shared.mark();
        self.shared.wake();
    }
}

impl Drop for Completer {
    fn drop(&mut self) {
        self.finish(Ok(Data::Nil));
    }
}

#[cfg(not(target_arch = "wasm32"))]
const MAX_WORKERS: usize = 4;

#[cfg(not(target_arch = "wasm32"))]
type Job = Box<dyn FnOnce() + Send>;

#[cfg(not(target_arch = "wasm32"))]
static WORKERS: Mutex<(VecDeque<Job>, usize)> = Mutex::new((VecDeque::new(), 0));

/// Runs `job` off the UI thread on Rune's shared task pool (at most 4 concurrent workers, retiring
/// cleanly when idle, with panics isolated per job).
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
    let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
    q.0.push_back(Box::new(job));
    if q.1 >= MAX_WORKERS {
        return;
    }
    q.1 += 1;
    drop(q);
    if rune::task::spawn("rune-psychoscript-worker", drain_jobs).is_err() {
        let stale = {
            let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
            q.1 -= 1;
            if q.1 == 0 { q.0.pop_back() } else { None }
        };
        drop(stale);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn drain_jobs() {
    struct WorkerGuard {
        active: bool,
    }

    impl Drop for WorkerGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let respawn = {
                let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
                if q.0.is_empty() {
                    q.1 -= 1;
                    false
                } else {
                    true
                }
            };
            if respawn && rune::task::spawn("rune-psychoscript-worker", drain_jobs).is_err() {
                let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
                q.1 -= 1;
            }
        }
    }

    let mut guard = WorkerGuard { active: true };
    loop {
        let job = {
            let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(job) = q.0.pop_front() else {
                q.1 -= 1;
                guard.active = false;
                return;
            };
            job
        };
        let _ = catch_unwind(AssertUnwindSafe(job));
    }
}

/// Runs `job` on wasm32 via `rune::task::spawn`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
    rune::task::spawn("rune-psychoscript-worker", move || {
        let _ = catch_unwind(AssertUnwindSafe(job));
    })
    .ok();
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "workers_tests.rs"]
mod tests;
