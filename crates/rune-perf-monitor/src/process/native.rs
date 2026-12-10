//! Native worker thread that samples process memory off the UI thread.

use std::sync::{Arc, Condvar, Mutex};

use super::MemorySample;

/// Explicit worker lifecycle state machine (no boolean flag clusters).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum WorkerState {
    #[default]
    Stopped,
    Idle,
    Requested,
    Reading {
        queued: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestEffect {
    NoOp,
    Wake,
    Spawn(u64),
}

fn step_request(
    worker: &mut WorkerState,
    worker_gen: &mut u64,
    subscribers: usize,
) -> RequestEffect {
    if subscribers == 0 {
        return RequestEffect::NoOp;
    }
    match worker {
        WorkerState::Stopped => {
            *worker_gen = worker_gen.wrapping_add(1);
            *worker = WorkerState::Requested;
            RequestEffect::Spawn(*worker_gen)
        }
        WorkerState::Idle => {
            *worker = WorkerState::Requested;
            RequestEffect::Wake
        }
        WorkerState::Requested => RequestEffect::NoOp,
        WorkerState::Reading { queued } => {
            *queued = true;
            RequestEffect::NoOp
        }
    }
}

#[derive(Default)]
struct State {
    subscribers: usize,
    generation: u64,
    worker_gen: u64,
    worker: WorkerState,
    latest: Option<MemorySample>,
}

pub(super) struct Inner {
    state: Mutex<State>,
    wake: Condvar,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
        }
    }
}

impl Inner {
    pub(super) fn subscribe(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.subscribers += 1;
    }

    pub(super) fn unsubscribe(&self) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.subscribers = st.subscribers.saturating_sub(1);
        if st.subscribers == 0 {
            st.generation = st.generation.wrapping_add(1);
            st.latest = None;
            if st.worker == WorkerState::Requested {
                st.worker = WorkerState::Idle;
            }
            self.wake.notify_all();
        }
    }

    pub(super) fn request(self: &Arc<Self>) {
        let effect = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let st = &mut *guard;
            let effect = step_request(&mut st.worker, &mut st.worker_gen, st.subscribers);
            if effect == RequestEffect::Wake {
                self.wake.notify_one();
            }
            effect
        };

        if let RequestEffect::Spawn(worker_gen) = effect {
            let inner = Arc::clone(self);
            let spawned = std::thread::Builder::new()
                .name("rune-perf-memory".into())
                .spawn(move || worker_loop(inner, worker_gen));
            if spawned.is_err() {
                self.reset_worker_if_current(worker_gen);
            }
        }
    }

    fn reset_worker_if_current(&self, worker_gen: u64) {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.worker_gen == worker_gen {
            st.worker = WorkerState::Stopped;
        }
    }

    pub(super) fn subscribers(&self) -> usize {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .subscribers
    }

    pub(super) fn latest(&self) -> Option<MemorySample> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).latest
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
    }

    #[cfg(test)]
    pub(crate) fn step_request_for_test(&self) -> Option<u64> {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let st = &mut *guard;
        match step_request(&mut st.worker, &mut st.worker_gen, st.subscribers) {
            RequestEffect::Spawn(worker_gen) => Some(worker_gen),
            RequestEffect::NoOp | RequestEffect::Wake => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn worker_state(&self) -> WorkerState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).worker
    }

    #[cfg(test)]
    pub(crate) fn set_worker_state_for_test(&self, worker: WorkerState) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).worker = worker;
    }

    #[cfg(test)]
    pub(crate) fn exit_guard_for_test(&self, worker_gen: u64) -> WorkerExitGuard<'_> {
        WorkerExitGuard {
            inner: self,
            worker_gen,
        }
    }

    /// Commits a completed read only if `read_gen` still matches the active subscriber
    /// generation, and transitions `worker` to `Requested` (if queued), `Idle`, or `Stopped`.
    pub(crate) fn complete_read(&self, read_gen: u64, sample: MemorySample) -> bool {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.subscribers > 0 && st.generation == read_gen {
            st.latest = Some(sample);
        }
        if st.subscribers == 0 {
            st.worker = WorkerState::Stopped;
            return false;
        }
        st.worker = match st.worker {
            WorkerState::Reading { queued: true } => WorkerState::Requested,
            _ => WorkerState::Idle,
        };
        true
    }
}

/// Ensures a panic inside `MemorySample::read()` always marks the worker `Stopped` so
/// subsequent requests can spawn a fresh worker instead of wedging forever, while ignoring
/// drops from stale workers superseded by a newer `worker_gen`.
pub(crate) struct WorkerExitGuard<'a> {
    inner: &'a Inner,
    worker_gen: u64,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        self.inner.reset_worker_if_current(self.worker_gen);
    }
}

fn worker_loop(inner: Arc<Inner>, worker_gen: u64) {
    let _exit_guard = WorkerExitGuard {
        inner: &inner,
        worker_gen,
    };
    loop {
        let read_gen = {
            let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
            while st.subscribers > 0 && st.worker != WorkerState::Requested {
                st = inner.wake.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if st.subscribers == 0 {
                st.worker = WorkerState::Stopped;
                return;
            }
            st.worker = WorkerState::Reading { queued: false };
            st.generation
        };

        let sample = MemorySample::read();

        if !inner.complete_read(read_gen, sample) {
            return;
        }
    }
}
