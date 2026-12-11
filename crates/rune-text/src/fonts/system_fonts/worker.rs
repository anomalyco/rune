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
pub(super) struct OnDemandWorker<T> {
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
    pub(super) const fn new(name: &'static str) -> Self {
        Self {
            name,
            state: Mutex::new(WorkerState {
                jobs: VecDeque::new(),
                running: false,
            }),
        }
    }

    pub(super) fn enqueue(&'static self, item: T, run: fn(T), on_abort: fn(T)) -> bool {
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

    #[cfg(test)]
    pub(super) fn is_running(&self) -> bool {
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
                drop,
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
                drop,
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
                drop,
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
                drop,
                |_, _task| false,
            )
        });

        std::thread::sleep(Duration::from_millis(20));
        release_tx.send(()).ok();

        assert!(!first.join().expect("first thread must not panic"));
        assert!(!second.join().expect("second thread must not panic"));
        assert!(!WORKER.is_running());
    }

    #[test]
    fn panic_with_failed_respawn_drains_and_notifies_all_queued_jobs() {
        struct Job {
            id: usize,
            run: Box<dyn FnOnce() + Send>,
            on_abort: mpsc::Sender<usize>,
        }

        fn run_job(job: Job) {
            (job.run)();
        }

        fn abort_job(job: Job) {
            job.on_abort.send(job.id).ok();
        }

        static WORKER: OnDemandWorker<Job> = OnDemandWorker::new("rune-fb-respawn-fail");
        let (started_tx, started_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (aborted_tx, aborted_rx) = mpsc::channel();
        let (after_tx, after_rx) = mpsc::channel();

        assert!(WORKER.enqueue_with(
            Job {
                id: 1,
                run: Box::new(move || {
                    started_tx.send(()).ok();
                    release_rx.recv_timeout(Duration::from_secs(2)).ok();
                    panic!("simulated panic before failed respawn");
                }),
                on_abort: aborted_tx.clone(),
            },
            run_job,
            abort_job,
            |name, task| {
                std::thread::Builder::new()
                    .name(name.into())
                    .spawn(move || {
                        task.worker.worker_loop_with(task.run, task.on_abort, |_, _| false);
                    })
                    .is_ok()
            },
        ));

        started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first job must start");

        for id in [2usize, 3usize] {
            assert!(WORKER.enqueue(
                Job {
                    id,
                    run: Box::new(|| unreachable!("abandoned queued job must not execute")),
                    on_abort: aborted_tx.clone(),
                },
                run_job,
                abort_job,
            ));
        }
        release_tx.send(()).ok();

        let first_aborted = aborted_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("first queued job must receive abort notification");
        let second_aborted = aborted_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("second queued job must receive abort notification");
        assert_eq!([first_aborted, second_aborted], [2, 3]);
        assert!(
            aborted_rx.recv_timeout(Duration::from_millis(50)).is_err(),
            "only queued jobs behind the panicking job must be aborted"
        );
        assert!(!WORKER.is_running());

        assert!(WORKER.enqueue(
            Job {
                id: 4,
                run: Box::new(move || {
                    after_tx.send(4usize).ok();
                }),
                on_abort: aborted_tx,
            },
            run_job,
            abort_job,
        ));
        assert_eq!(
            after_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("new job after drain must run"),
            4
        );
    }
}
