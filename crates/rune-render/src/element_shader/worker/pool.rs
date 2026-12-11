use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;

use super::queue::{
    CompletedJob, EnqueueStatus, InFlight, Priority, Queued, Shared, WaitOutcome, WorkerExitGuard,
};
use crate::pipelines::cache::ElementShaderPipelineKey;

/// Generic single-worker deduplicating queue core (parameterized so unit tests exercise every
/// concurrency, cancellation, priority-promotion, and panic path without requiring a GPU).
pub struct WorkerCore<J: Send + 'static, P: Send + 'static> {
    pub shared: Arc<Shared<J, P>>,
    pub thread: Option<JoinHandle<()>>,
}

impl<J: Send + 'static, P: Send + 'static> Default for WorkerCore<J, P> {
    fn default() -> Self {
        Self { shared: Arc::new(Shared::default()), thread: None }
    }
}

impl<J: Send + 'static, P: Send + 'static> Drop for WorkerCore<J, P> {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

impl<J: Send + 'static, P: Send + 'static> WorkerCore<J, P> {
    pub fn enqueue<F>(
        &mut self,
        key: ElementShaderPipelineKey,
        priority: Priority,
        wake: Option<Arc<rune_core::live::Wake>>,
        payload: J,
        compile: F,
    ) -> EnqueueStatus
    where
        F: Fn(ElementShaderPipelineKey, &J, &AtomicBool) -> Result<P, String> + Send + 'static,
    {
        let need_spawn = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown || self.shared.cancel.load(Ordering::Acquire) {
                drop(state);
                drop(payload);
                return EnqueueStatus::SpawnFailed;
            }
            if state.completed.iter().any(|c| c.key == key) {
                drop(state);
                drop(payload);
                return EnqueueStatus::Ready;
            }
            if let Some(active) = state.in_flight.as_mut()
                && active.key == key
            {
                if wake.is_some() {
                    active.wake = wake;
                }
                drop(state);
                drop(payload);
                return EnqueueStatus::Pending;
            }
            if let Some(idx) = state.pending.iter().position(|j| j.key == key) {
                if priority == Priority::Demand && state.pending[idx].priority == Priority::Prewarm {
                    let mut existing = state.pending.remove(idx).expect("checked index");
                    existing.priority = Priority::Demand;
                    if wake.is_some() {
                        existing.wake = wake;
                    }
                    let insert_at = state
                        .pending
                        .iter()
                        .position(|j| j.priority == Priority::Prewarm)
                        .unwrap_or(state.pending.len());
                    state.pending.insert(insert_at, existing);
                } else if wake.is_some() {
                    state.pending[idx].wake = wake;
                }
                drop(state);
                drop(payload);
                return EnqueueStatus::Pending;
            }
            let queued = Queued { key, priority, wake, payload };
            match priority {
                Priority::Demand => {
                    let insert_at = state
                        .pending
                        .iter()
                        .position(|j| j.priority == Priority::Prewarm)
                        .unwrap_or(state.pending.len());
                    state.pending.insert(insert_at, queued);
                }
                Priority::Prewarm => state.pending.push_back(queued),
            }
            self.thread.is_none() || state.worker_exited
        };
        if !need_spawn {
            self.shared.work_cv.notify_one();
            return EnqueueStatus::Pending;
        }
        if let Some(old) = self.thread.take() {
            old.join().ok();
        }
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.worker_exited = false;
        }
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new()
            .name("rune-element-shader".into())
            .spawn(move || run_worker_loop(shared, compile))
        {
            Ok(handle) => {
                self.thread = Some(handle);
                self.shared.work_cv.notify_one();
                EnqueueStatus::Pending
            }
            Err(_) => {
                let removed = {
                    let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                    state.pending.iter().position(|j| j.key == key).and_then(|i| state.pending.remove(i))
                };
                drop(removed);
                EnqueueStatus::SpawnFailed
            }
        }
    }

    pub fn wait_for(&mut self, key: ElementShaderPipelineKey) -> WaitOutcome {
        let mut removed_pending: Option<Queued<J>> = None;
        let outcome = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.completed.iter().any(|c| c.key == key) {
                WaitOutcome::Settled
            } else if let Some(idx) = state.pending.iter().position(|j| j.key == key) {
                removed_pending = state.pending.remove(idx);
                WaitOutcome::CompileLocally
            } else {
                while state.in_flight.as_ref().is_some_and(|f| f.key == key)
                    && !state.worker_exited
                    && !state.shutdown
                {
                    state = self.shared.done_cv.wait(state).unwrap_or_else(|e| e.into_inner());
                }
                if state.completed.iter().any(|c| c.key == key) {
                    WaitOutcome::Settled
                } else {
                    WaitOutcome::NotTracked
                }
            }
        };
        drop(removed_pending);
        outcome
    }

    pub fn drain_completed(&mut self) -> Vec<CompletedJob<P>> {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.completed.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut state.completed)
    }

    pub fn cancel_pending(&mut self) {
        let dropped = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            (std::mem::take(&mut state.pending), std::mem::take(&mut state.completed))
        };
        drop(dropped);
    }

    pub fn cancel_prewarm_only(&mut self) {
        let removed: Vec<Queued<J>> = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut dropped = Vec::new();
            // One pass around the ring in place: kept `Demand` jobs return to the back in their
            // original order, so the queue keeps its own buffer instead of allocating a second one.
            for _ in 0..state.pending.len() {
                let Some(job) = state.pending.pop_front() else {
                    break;
                };
                if job.priority == Priority::Prewarm {
                    dropped.push(job);
                } else {
                    state.pending.push_back(job);
                }
            }
            dropped
        };
        drop(removed);
    }

    pub fn shutdown_and_join(&mut self) {
        self.shared.cancel.store(true, Ordering::Release);
        let dropped = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.shutdown = true;
            let pending = std::mem::take(&mut state.pending);
            let completed = std::mem::take(&mut state.completed);
            self.shared.work_cv.notify_all();
            self.shared.done_cv.notify_all();
            (pending, completed)
        };
        drop(dropped);
        if let Some(handle) = self.thread.take() {
            handle.join().ok();
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn wait_all(&mut self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while (!state.pending.is_empty() || state.in_flight.is_some())
            && !state.worker_exited
            && !state.shutdown
        {
            state = self.shared.done_cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_live_thread(&self) -> bool {
        self.thread.as_ref().is_some_and(|h| !h.is_finished())
    }
}

fn run_worker_loop<J, P, F>(shared: Arc<Shared<J, P>>, compile: F)
where
    J: Send + 'static,
    P: Send + 'static,
    F: Fn(ElementShaderPipelineKey, &J, &AtomicBool) -> Result<P, String> + Send + 'static,
{
    let _guard = WorkerExitGuard { shared: Arc::clone(&shared) };
    loop {
        let job = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.shutdown || shared.cancel.load(Ordering::Acquire) {
                    return;
                }
                if let Some(job) = state.pending.pop_front() {
                    state.in_flight = Some(InFlight { key: job.key, wake: job.wake.clone() });
                    break job;
                }
                state = shared.work_cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
        };

        if shared.cancel.load(Ordering::Acquire) {
            {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                state.in_flight = None;
                shared.done_cv.notify_all();
            }
            drop(job);
            return;
        }

        #[cfg(target_vendor = "apple")]
        let outcome = objc2::rc::autoreleasepool(|_| compile(job.key, &job.payload, &shared.cancel));
        #[cfg(not(target_vendor = "apple"))]
        let outcome = compile(job.key, &job.payload, &shared.cancel);

        let cancelled = shared.cancel.load(Ordering::Acquire);
        let (wake, discarded) = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let active = state.in_flight.take();
            if cancelled || state.shutdown {
                shared.done_cv.notify_all();
                (None, Some(outcome))
            } else {
                state.completed.push(CompletedJob { key: job.key, outcome });
                shared.done_cv.notify_all();
                (active.and_then(|a| a.wake), None)
            }
        };
        drop(discarded);
        drop(job);
        if let Some(wake) = wake {
            wake.notify();
        }
    }
}
