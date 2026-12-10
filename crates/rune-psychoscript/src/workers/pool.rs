//! Schedules blocking jobs on native worker threads or the wasm task runner.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Mutex, PoisonError};

#[cfg(not(target_arch = "wasm32"))]
pub(super) const MAX_WORKERS: usize = 4;

#[cfg(not(target_arch = "wasm32"))]
type Job = Box<dyn FnOnce() + Send>;

#[cfg(not(target_arch = "wasm32"))]
static WORKERS: Mutex<(VecDeque<Job>, usize)> = Mutex::new((VecDeque::new(), 0));

/// Runs `job` off the UI thread on Rune's shared task pool (at most 4 concurrent workers, retiring
/// cleanly when idle, with panics isolated per job).
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
    let job: Job = Box::new(job);
    let mut q = WORKERS.lock().unwrap_or_else(PoisonError::into_inner);
    q.0.push_back(job);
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
        catch_unwind(AssertUnwindSafe(job)).ok();
    }
}

/// Runs `job` on wasm32 via `rune::task::spawn`.
#[cfg(target_arch = "wasm32")]
pub fn spawn_blocking(job: impl FnOnce() + Send + 'static) {
    rune::task::spawn("rune-psychoscript-worker", move || {
        catch_unwind(AssertUnwindSafe(job)).ok();
    })
    .ok();
}
