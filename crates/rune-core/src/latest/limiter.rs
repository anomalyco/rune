//! Bounded-concurrency dispatcher for native [`super::Latest`] requests over the shared
//! [`crate::task`] pool (zero dedicated OS threads).

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Maximum concurrent `Latest` jobs executing at once on the shared task pool: enough that a newer
/// request needn't wait behind a slow stale one, few enough that typing never saturates the pool.
const MAX_CONCURRENT: usize = 4;

pub(super) trait Drive: Send + Sync {
    fn drive(self: Arc<Self>, limiter: &Arc<Limiter>);
    fn on_debounce(self: Arc<Self>, timer_gen: u64, limiter: &Arc<Limiter>);
    fn abort_queued(self: Arc<Self>);
}

/// Bounded-concurrency dispatcher over the shared [`crate::task`] pool (zero dedicated OS threads).
pub(crate) struct Limiter {
    state: Mutex<LimiterState>,
    max: usize,
    #[cfg(test)]
    refuse: std::sync::atomic::AtomicBool,
}

struct QueuedTask {
    epoch: u64,
    task: Arc<dyn Drive>,
}

#[derive(Default)]
struct LimiterState {
    queue: VecDeque<QueuedTask>,
    running: usize,
    #[cfg(test)]
    dispatched: usize,
}

pub(super) fn shared_limiter() -> Arc<Limiter> {
    static LIMITER: OnceLock<Arc<Limiter>> = OnceLock::new();
    LIMITER.get_or_init(|| Limiter::new(MAX_CONCURRENT)).clone()
}

fn abort_all(tasks: Vec<QueuedTask>) {
    for queued in tasks {
        catch_unwind(AssertUnwindSafe(|| queued.task.abort_queued())).ok();
    }
}

impl Limiter {
    pub(super) fn new(max: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::default(),
            max: max.max(1),
            #[cfg(test)]
            refuse: std::sync::atomic::AtomicBool::new(false),
        })
    }

    fn is_refused(&self) -> bool {
        #[cfg(test)]
        {
            self.refuse.load(std::sync::atomic::Ordering::SeqCst)
        }
        #[cfg(not(test))]
        {
            false
        }
    }

    fn spawn_drain(self: &Arc<Self>) -> std::io::Result<()> {
        if self.is_refused() {
            return Err(std::io::Error::other("test: worker refused"));
        }
        let limiter = Arc::clone(self);
        crate::task::spawn("latest", move || limiter.drain())
    }

    /// Queues `task` and dispatches onto the shared task pool when below `self.max`. Returns
    /// `false` when no slot is active and the task pool refused to spawn.
    pub(super) fn submit_now(self: &Arc<Self>, epoch: u64, task: Arc<dyn Drive>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.queue.push_back(QueuedTask { epoch, task: Arc::clone(&task) });
        if state.running >= self.max {
            return true;
        }
        state.running += 1;
        #[cfg(test)]
        {
            state.dispatched += 1;
        }
        drop(state);
        if self.spawn_drain().is_ok() {
            return true;
        }
        self.rollback_failed_spawn(epoch, &task)
    }

    pub(super) fn rollback_failed_spawn(&self, epoch: u64, task: &Arc<dyn Drive>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.running = state.running.saturating_sub(1);
        #[cfg(test)]
        {
            state.dispatched = state.dispatched.saturating_sub(1);
        }
        if state.running > 0 {
            return true;
        }
        let removed = state
            .queue
            .iter()
            .position(|queued| queued.epoch == epoch && Arc::ptr_eq(&queued.task, task))
            .and_then(|idx| state.queue.remove(idx));
        let orphaned: Vec<_> = state.queue.drain(..).collect();
        state.queue.shrink_to_fit();
        drop(state);
        abort_all(orphaned);
        removed.is_none()
    }

    /// Schedules `task`'s debounce wake on the shared lazy timer thread (`task::spawn_after`).
    pub(super) fn submit_after(
        self: &Arc<Self>,
        delay: Duration,
        timer_gen: u64,
        task: Arc<dyn Drive>,
    ) -> bool {
        if self.is_refused() {
            return false;
        }
        let limiter = Arc::clone(self);
        crate::task::spawn_after("latest-debounce", delay, move || {
            task.on_debounce(timer_gen, &limiter);
        })
        .is_ok()
    }

    /// Runs a now-due task inline on the current task-pool worker when below `self.max`, or
    /// queues it for an active drainer without spawning another task.
    pub(super) fn run_due_inline(self: &Arc<Self>, epoch: u64, task: Arc<dyn Drive>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.queue.push_back(QueuedTask { epoch, task });
        if state.running >= self.max {
            return;
        }
        state.running += 1;
        #[cfg(test)]
        {
            state.dispatched += 1;
        }
        drop(state);
        self.drain();
    }

    fn drain(self: &Arc<Self>) {
        struct DrainGuard<'a> {
            limiter: &'a Arc<Limiter>,
            active: bool,
        }
        impl Drop for DrainGuard<'_> {
            fn drop(&mut self) {
                if !self.active {
                    return;
                }
                let respawn = {
                    let mut state = self.limiter.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.running = state.running.saturating_sub(1);
                    if state.queue.is_empty() || state.running >= self.limiter.max {
                        false
                    } else {
                        state.running += 1;
                        #[cfg(test)]
                        {
                            state.dispatched += 1;
                        }
                        true
                    }
                };
                if respawn && self.limiter.spawn_drain().is_err() {
                    let orphaned = {
                        let mut state =
                            self.limiter.state.lock().unwrap_or_else(|e| e.into_inner());
                        state.running = state.running.saturating_sub(1);
                        #[cfg(test)]
                        {
                            state.dispatched = state.dispatched.saturating_sub(1);
                        }
                        if state.running == 0 {
                            let drained: Vec<_> = state.queue.drain(..).collect();
                            state.queue.shrink_to_fit();
                            drained
                        } else {
                            Vec::new()
                        }
                    };
                    abort_all(orphaned);
                }
            }
        }
        let mut guard = DrainGuard {
            limiter: self,
            active: true,
        };
        loop {
            let next = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                match state.queue.pop_front() {
                    Some(queued) => queued.task,
                    None => {
                        state.running = state.running.saturating_sub(1);
                        if state.running == 0 {
                            state.queue.shrink_to_fit();
                        }
                        guard.active = false;
                        return;
                    }
                }
            };
            next.drive(self);
        }
    }

    #[cfg(test)]
    pub(super) fn seed_queued(&self, epoch: u64, running: usize, task: Arc<dyn Drive>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.queue.push_back(QueuedTask { epoch, task });
        state.running += running;
        state.dispatched += running;
    }

    #[cfg(test)]
    pub(super) fn refuse_workers(&self, refuse: bool) {
        self.refuse.store(refuse, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    pub(super) fn active(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).running
    }

    #[cfg(test)]
    pub(super) fn dispatched(&self) -> usize {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).dispatched
    }
}
