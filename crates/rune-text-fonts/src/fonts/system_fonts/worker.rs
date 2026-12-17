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
/// guard clears `running` or spawns a replacement worker if more jobs are already queued; if
/// spawning the replacement fails, the guard drains all remaining queued jobs and invokes
/// `on_abort` for each so no acknowledged job can remain permanently pending.
pub struct OnDemandWorker<T> {
    name: &'static str,
    state: Mutex<WorkerState<T>>,
}

struct SpawnTask<T: Send + 'static> {
    worker: &'static OnDemandWorker<T>,
    run: fn(T),
    on_abort: fn(T),
}

impl<T: Send + 'static> SpawnTask<T> {
    fn run(self) {
        self.worker.worker_loop(self.run, self.on_abort);
    }
}

fn spawn_os_thread<T: Send + 'static>(name: &'static str, task: SpawnTask<T>) -> bool {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || task.run())
        .is_ok()
}

impl<T: Send + 'static> OnDemandWorker<T> {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            state: Mutex::new(WorkerState {
                jobs: VecDeque::new(),
                running: false,
            }),
        }
    }

    pub fn enqueue(&'static self, item: T, run: fn(T), on_abort: fn(T)) -> bool {
        self.enqueue_with(item, run, on_abort, spawn_os_thread)
    }

    fn enqueue_with(
        &'static self,
        item: T,
        run: fn(T),
        on_abort: fn(T),
        spawn: impl FnOnce(&'static str, SpawnTask<T>) -> bool,
    ) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.running {
            state.jobs.push_back(item);
            return true;
        }
        // Hold `state` until the worker thread has spawned so no concurrent caller can observe
        // `running == true`, receive `true`, and have its queued job dropped on startup failure.
        if !spawn(self.name, SpawnTask { worker: self, run, on_abort }) {
            return false;
        }
        state.running = true;
        state.jobs.push_back(item);
        true
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_running(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).running
    }

    fn worker_loop(&'static self, run: fn(T), on_abort: fn(T)) {
        self.worker_loop_with(run, on_abort, spawn_os_thread);
    }

    fn worker_loop_with(
        &'static self,
        run: fn(T),
        on_abort: fn(T),
        respawn: fn(&'static str, SpawnTask<T>) -> bool,
    ) {
        struct RunningGuard<T: Send + 'static> {
            worker: &'static OnDemandWorker<T>,
            run: fn(T),
            on_abort: fn(T),
            respawn: fn(&'static str, SpawnTask<T>) -> bool,
            armed: bool,
        }

        impl<T: Send + 'static> Drop for RunningGuard<T> {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                let abandoned = {
                    let mut state = self.worker.state.lock().unwrap_or_else(|e| e.into_inner());
                    if state.jobs.is_empty() {
                        state.running = false;
                        return;
                    }
                    if (self.respawn)(
                        self.worker.name,
                        SpawnTask {
                            worker: self.worker,
                            run: self.run,
                            on_abort: self.on_abort,
                        },
                    ) {
                        return;
                    }
                    state.running = false;
                    std::mem::take(&mut state.jobs)
                };
                for item in abandoned {
                    let _ok = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        (self.on_abort)(item);
                    }))
                    .is_ok();
                }
            }
        }

        let mut guard = RunningGuard { worker: self, run, on_abort, respawn, armed: true };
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

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
