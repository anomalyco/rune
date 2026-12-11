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

struct SpawnTask<T: Send + 'static> {
    worker: &'static OnDemandWorker<T>,
    run: fn(T),
}

impl<T: Send + 'static> SpawnTask<T> {
    fn run(self) {
        self.worker.worker_loop(self.run);
    }
}

fn spawn_os_thread<T: Send + 'static>(name: &'static str, task: SpawnTask<T>) -> bool {
    std::thread::Builder::new()
        .name(name.into())
        .spawn(move || task.run())
        .is_ok()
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
        self.enqueue_with(item, run, spawn_os_thread)
    }

    fn enqueue_with(
        &'static self,
        item: T,
        run: fn(T),
        spawn: impl FnOnce(&'static str, SpawnTask<T>) -> bool,
    ) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.running {
            state.jobs.push_back(item);
            return true;
        }
        // Hold `state` until the worker thread has spawned so no concurrent caller can observe
        // `running == true`, receive `true`, and have its queued job dropped on startup failure.
        if !spawn(self.name, SpawnTask { worker: self, run }) {
            return false;
        }
        state.running = true;
        state.jobs.push_back(item);
        true
    }

    #[cfg(test)]
    pub(super) fn is_running(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).running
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
                let mut state = self.worker.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.jobs.is_empty()
                    || !spawn_os_thread(
                        self.worker.name,
                        SpawnTask { worker: self.worker, run: self.run },
                    )
                {
                    state.running = false;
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

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::OnDemandWorker;

    fn run_boxed(job: Box<dyn FnOnce() + Send>) {
        job();
    }

    #[test]
    fn concurrent_enqueue_is_never_dropped_when_startup_spawn_fails() {
        static WORKER: OnDemandWorker<Box<dyn FnOnce() + Send>> =
            OnDemandWorker::new("rune-fb-spawn-fail");
        let (in_spawn_tx, in_spawn_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (ran_tx, ran_rx) = mpsc::channel();

        let failing = std::thread::spawn(move || {
            WORKER.enqueue_with(
                Box::new(|| unreachable!("failed startup job must never run")),
                run_boxed,
                move |_, _task| {
                    in_spawn_tx.send(()).ok();
                    release_rx.recv_timeout(Duration::from_secs(2)).ok();
                    false
                },
            )
        });

        in_spawn_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first caller must enter startup spawn");

        let concurrent = std::thread::spawn(move || {
            WORKER.enqueue(
                Box::new(move || {
                    ran_tx.send(()).ok();
                }),
                run_boxed,
            )
        });

        std::thread::sleep(Duration::from_millis(20));
        release_tx.send(()).ok();

        assert!(
            !failing.join().expect("failing thread must not panic"),
            "failed startup spawn must return false"
        );
        assert!(
            concurrent.join().expect("concurrent thread must not panic"),
            "concurrent caller must spawn its own worker after the first startup fails"
        );
        ran_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("acknowledged concurrent job must execute and never be dropped");
    }

    #[test]
    fn concurrent_enqueue_returns_false_when_its_own_spawn_also_fails() {
        static WORKER: OnDemandWorker<Box<dyn FnOnce() + Send>> =
            OnDemandWorker::new("rune-fb-spawn-fail2");
        let (in_spawn_tx, in_spawn_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        let first = std::thread::spawn(move || {
            WORKER.enqueue_with(
                Box::new(|| unreachable!("first failed job must never run")),
                run_boxed,
                move |_, _task| {
                    in_spawn_tx.send(()).ok();
                    release_rx.recv_timeout(Duration::from_secs(2)).ok();
                    false
                },
            )
        });

        in_spawn_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first caller must enter startup spawn");

        let second = std::thread::spawn(move || {
            WORKER.enqueue_with(
                Box::new(|| unreachable!("second failed job must never run")),
                run_boxed,
                |_, _task| false,
            )
        });

        std::thread::sleep(Duration::from_millis(20));
        release_tx.send(()).ok();

        assert!(!first.join().expect("first thread must not panic"));
        assert!(!second.join().expect("second thread must not panic"));
        assert!(!WORKER.is_running());
    }
}
