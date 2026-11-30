//! The worker threads behind every `Latest`: a few, started on demand, that exit when idle.

use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use super::Inner;

/// Threads at most, shared by every `Latest`: enough that a newer request needn't wait behind
/// a slow stale one, few enough that typing never piles threads up.
const MAX_THREADS: usize = 4;
const IDLE_EXIT: Duration = Duration::from_secs(10);

/// What a worker runs: one `Latest`'s newest request, after its debounce.
pub(crate) trait Drive: Send + Sync {
    fn drive(&self);
}

pub(crate) struct Pool {
    state: Mutex<State>,
    ready: Condvar,
    max: usize,
    idle_exit: Duration,
    /// Tests refuse a worker thread to prove a failed spawn leaves the request for the next submit.
    #[cfg(test)]
    refuse: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct State {
    queue: VecDeque<Arc<dyn Drive>>,
    threads: usize,
    idle: usize,
    #[cfg(test)]
    started: usize,
}

pub(crate) fn shared() -> Arc<Pool> {
    static POOL: OnceLock<Arc<Pool>> = OnceLock::new();
    POOL.get_or_init(|| Pool::new(MAX_THREADS, IDLE_EXIT)).clone()
}

impl Pool {
    pub(crate) fn new(max: usize, idle_exit: Duration) -> Arc<Pool> {
        Arc::new(Pool {
            state: Mutex::default(),
            ready: Condvar::new(),
            max: max.max(1),
            idle_exit,
            #[cfg(test)]
            refuse: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Queues `task` and starts a worker when none is free. `false` when the OS refused a thread:
    /// the task is left out of the queue, so the request waits for the next submit to try again.
    pub(crate) fn submit(self: &Arc<Self>, task: Arc<dyn Drive>) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.queue.push_back(task.clone());
        self.ready.notify_one();
        if state.queue.len() <= state.idle || state.threads >= self.max {
            return true;
        }
        state.threads += 1;
        #[cfg(test)]
        { state.started += 1; }
        drop(state);
        let pool = self.clone();
        #[cfg(test)]
        let refused = self.refuse.load(std::sync::atomic::Ordering::SeqCst);
        #[cfg(not(test))]
        let refused = false;
        let spawned = if refused {
            Err(std::io::Error::other("test: worker refused"))
        } else {
            std::thread::Builder::new().name("rune-latest".into()).spawn(move || pool.work())
        };
        if spawned.is_ok() {
            return true;
        }
        // No thread could start: take the task back so a later submit can try again.
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.threads -= 1;
        #[cfg(test)]
        { state.started -= 1; }
        state.queue.retain(|queued| !Arc::ptr_eq(queued, &task));
        false
    }

    /// Refuse every worker thread a submit would start, as a process out of threads does.
    #[cfg(test)]
    pub(crate) fn refuse_workers(&self, refuse: bool) {
        self.refuse.store(refuse, std::sync::atomic::Ordering::SeqCst);
    }

    fn work(&self) {
        let mut state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        loop {
            if let Some(task) = state.queue.pop_front() {
                drop(state);
                task.drive();
                state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                continue;
            }
            state.idle += 1;
            let (next, wait) = self.ready.wait_timeout(state, self.idle_exit).unwrap_or_else(|poisoned| poisoned.into_inner());
            state = next;
            state.idle -= 1;
            if wait.timed_out() && state.queue.is_empty() {
                state.threads -= 1;
                return;
            }
        }
    }

    /// Live worker threads, and how many ever started.
    #[cfg(test)]
    pub(crate) fn threads(&self) -> (usize, usize) {
        let state = self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        (state.threads, state.started)
    }
}

impl<T: Send + 'static> Drive for Inner<T> {
    /// Waits out the newest request's debounce, restarting it when a newer one replaces it, then
    /// runs it. A request that comes in meanwhile is another task's to drive, so a slow stale
    /// one doesn't hold up the newest.
    fn drive(&self) {
        let mut slot = super::guard(&self.slot);
        let job = loop {
            let super::Request::Waiting(job) = &slot.request else {
                slot.driven = false;
                return;
            };
            let (due, now) = (job.due, crate::time::now());
            if due <= now {
                slot.driven = false;
                break slot.start().expect("a waiting request");
            }
            slot = self.changed.wait_timeout(slot, due - now).unwrap_or_else(|poisoned| poisoned.into_inner()).0;
        };
        drop(slot);
        // A panic prints through the hook and settles the request; the worker carries on.
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job.work)).map_err(drop);
        self.land(job.attempt, out);
    }
}
