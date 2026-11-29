//! On-demand single-thread worker queue for off-thread system font fallback loading.
//!
//! Spawns one named background thread only while jobs are queued, drains queued work in FIFO
//! order, and exits cleanly as soon as the queue empties so idle apps keep no lingering worker
//! thread.

use std::collections::VecDeque;
use std::sync::Mutex;

struct WorkerState<T> {
    jobs: VecDeque<T>,
    running: bool,
}

/// Single-thread on-demand job runner.
///
/// Enqueueing pushes a job and spawns the worker thread if none is running. When the worker finds
/// the queue empty it clears `running` and returns under the same lock, so a job queued at the
/// same instant either joins the running worker or spawns the next one. If a job panics, a drop
/// guard clears `running` (or spawns a replacement worker if more jobs are already queued) so
/// future work never stalls.
pub(super) struct OnDemandWorker<T> {
    name: &'static str,
    state: Mutex<WorkerState<T>>,
}

impl<T: Send + 'static> OnDemandWorker<T> {
    pub(super) const fn new(name: &'static str) -> Self {
        Self {
            name,
            state: Mutex::new(WorkerState {
                jobs: VecDeque::new(),
                running: false,
            }),
        }
    }

    pub(super) fn enqueue(&'static self, item: T, run: fn(T)) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.jobs.push_back(item);
        if state.running {
            return true;
        }
        state.running = true;
        drop(state);
        self.spawn_worker(run)
    }

    #[cfg(test)]
    pub(super) fn is_running(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).running
    }

    fn spawn_worker(&'static self, run: fn(T)) -> bool {
        let spawned = std::thread::Builder::new()
            .name(self.name.into())
            .spawn(move || self.worker_loop(run));
        if spawned.is_err() {
            let dropped = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.running = false;
                std::mem::take(&mut state.jobs)
            };
            drop(dropped);
            return false;
        }
        true
    }

    fn worker_loop(&'static self, run: fn(T)) {
        struct RunningGuard<T: Send + 'static> {
            worker: &'static OnDemandWorker<T>,
            run: fn(T),
            armed: bool,
        }

        impl<T: Send + 'static> Drop for RunningGuard<T> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let has_more = {
                    let mut state = self.worker.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.jobs.is_empty() {
                        state.running = false;
                        false
                    } else {
                        true
                    }
                };
                if has_more {
                    let _ = self.worker.spawn_worker(self.run);
                }
            }
        }

        let mut guard = RunningGuard { worker: self, run, armed: true };
        loop {
            let item = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match state.jobs.pop_front() {
                    Some(item) => item,
                    None => {
                        state.running = false;
                        guard.armed = false;
                        return;
                    }
                }
            };
            run(item);
        }
    }
}
