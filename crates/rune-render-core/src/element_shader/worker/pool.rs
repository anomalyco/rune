use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use super::queue::{
    CompletedJob, EnqueueStatus, InFlight, Priority, QueueState, Queued, Shared, WaitOutcome,
    WorkerExitGuard,
};
use crate::pipelines::cache::ElementShaderPipelineKey;

/// How long an idle `rune-element-shader` worker lingers after draining its queue before exiting
/// and returning its stack and allocator arena to the OS (matching `rune_core::task`'s `LINGER`).
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IdleAction {
    Wait(Option<Duration>),
    Exit,
}

enum EnqueueAction {
    Done(EnqueueStatus, Option<Arc<rune_core::live::Wake>>),
    Spawn(u64),
}

fn next_idle_action(
    last_active: rune_core::time::Instant,
    idle_timeout: Duration,
    now: rune_core::time::Instant,
) -> IdleAction {
    let Some(due) = last_active.checked_add(idle_timeout) else {
        return IdleAction::Wait(None);
    };
    if now >= due {
        IdleAction::Exit
    } else {
        IdleAction::Wait(Some(due.saturating_duration_since(now)))
    }
}

fn alloc_worker_id<J, P>(state: &mut QueueState<J, P>) -> u64 {
    let id = state.next_worker_id;
    state.next_worker_id = state.next_worker_id.wrapping_add(1).max(1);
    state.live_worker_id = Some(id);
    state.active_workers += 1;
    id
}

/// Generic single-worker deduplicating queue core (parameterized so unit tests exercise every
/// concurrency, cancellation, priority-promotion, idle-exit, and panic path without requiring a
/// GPU).
pub struct WorkerCore<J: Send + 'static, P: Send + 'static> {
    pub shared: Arc<Shared<J, P>>,
    pub idle_timeout: Duration,
}

impl<J: Send + 'static, P: Send + 'static> Default for WorkerCore<J, P> {
    fn default() -> Self {
        Self::with_idle_timeout(DEFAULT_IDLE_TIMEOUT)
    }
}

impl<J: Send + 'static, P: Send + 'static> Drop for WorkerCore<J, P> {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

impl<J: Send + 'static, P: Send + 'static> WorkerCore<J, P> {
    pub fn with_idle_timeout(idle_timeout: Duration) -> Self {
        Self { shared: Arc::new(Shared::default()), idle_timeout }
    }

    #[inline]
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
        match self.enqueue_inner(key, priority, wake, payload) {
            EnqueueAction::Done(status, wake) => {
                drop(compile);
                drop(wake);
                status
            }
            EnqueueAction::Spawn(worker_id) => self.spawn_worker(worker_id, key, compile),
        }
    }

    #[inline(never)]
    fn enqueue_inner(
        &self,
        key: ElementShaderPipelineKey,
        priority: Priority,
        wake: Option<Arc<rune_core::live::Wake>>,
        payload: J,
    ) -> EnqueueAction {
        let spawn_id = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if state.shutdown || self.shared.cancel.load(Ordering::Acquire) {
                drop(state);
                drop(payload);
                return EnqueueAction::Done(EnqueueStatus::SpawnFailed, wake);
            }
            if let Some(done) = state.completed.iter_mut().find(|c| c.key == key) {
                if priority == Priority::Demand {
                    done.priority = Priority::Demand;
                }
                drop(state);
                drop(payload);
                return EnqueueAction::Done(EnqueueStatus::Ready, wake);
            }
            if let Some(active) = state.in_flight.as_mut()
                && active.key == key
            {
                if priority == Priority::Demand {
                    active.priority = Priority::Demand;
                }
                if wake.is_some() {
                    active.wake = wake;
                }
                drop(state);
                drop(payload);
                return EnqueueAction::Done(EnqueueStatus::Pending, None);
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
                let respawn = state.live_worker_id.is_none().then(|| alloc_worker_id(&mut state));
                drop(state);
                drop(payload);
                return match respawn {
                    Some(id) => EnqueueAction::Spawn(id),
                    None => EnqueueAction::Done(EnqueueStatus::Pending, None),
                };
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
            state.live_worker_id.is_none().then(|| alloc_worker_id(&mut state))
        };
        let Some(worker_id) = spawn_id else {
            self.shared.work_cv.notify_one();
            return EnqueueAction::Done(EnqueueStatus::Pending, None);
        };
        EnqueueAction::Spawn(worker_id)
    }

    fn spawn_worker<F>(
        &mut self,
        worker_id: u64,
        key: ElementShaderPipelineKey,
        compile: F,
    ) -> EnqueueStatus
    where
        F: Fn(ElementShaderPipelineKey, &J, &AtomicBool) -> Result<P, String> + Send + 'static,
    {
        let shared = Arc::clone(&self.shared);
        let idle_timeout = self.idle_timeout;
        match std::thread::Builder::new()
            .name("rune-element-shader".into())
            .spawn(move || run_worker_loop(shared, worker_id, idle_timeout, compile))
        {
            Ok(handle) => {
                // Detach so an idle-exited worker returns its stack and OS handle immediately
                // without waiting for another enqueue or `Renderer::drop`; `shutdown_and_join`
                // synchronizes on `active_workers == 0` via `done_cv`.
                drop(handle);
                EnqueueStatus::Pending
            }
            Err(_) => self.on_spawn_failed(worker_id, key),
        }
    }

    #[cold]
    #[inline(never)]
    fn on_spawn_failed(&self, worker_id: u64, key: ElementShaderPipelineKey) -> EnqueueStatus {
        let removed = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.active_workers = state.active_workers.saturating_sub(1);
            if state.live_worker_id == Some(worker_id) {
                state.live_worker_id = None;
            }
            self.shared.done_cv.notify_all();
            state
                .pending
                .iter()
                .position(|j| j.key == key)
                .and_then(|i| state.pending.remove(i))
        };
        drop(removed);
        EnqueueStatus::SpawnFailed
    }

    pub fn wait_for(&mut self, key: ElementShaderPipelineKey) -> WaitOutcome {
        let (outcome, wake) = self.wait_for_taking_wake(key);
        if let Some(wake) = wake {
            wake.notify();
        }
        outcome
    }

    pub fn wait_for_taking_wake(
        &mut self,
        key: ElementShaderPipelineKey,
    ) -> (WaitOutcome, Option<Arc<rune_core::live::Wake>>) {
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
                    && state.active_workers > 0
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
        let wake = removed_pending.as_mut().and_then(|removed| removed.wake.take());
        drop(removed_pending);
        (outcome, wake)
    }

    /// Attaches `wake` to a matching queued or in-flight compile job for `key` so completion wakes
    /// the caller even when the job was submitted as a quiet `Prewarm`.
    ///
    /// Returns `true` when `key` is already sitting in `completed` so the caller can drain it
    /// immediately without missing a wake.
    pub fn attach_wake(
        &self,
        key: ElementShaderPipelineKey,
        wake: &Arc<rune_core::live::Wake>,
    ) -> bool {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.completed.iter().any(|c| c.key == key) {
            return true;
        }
        if let Some(active) = state.in_flight.as_mut()
            && active.key == key
        {
            active.wake = Some(Arc::clone(wake));
            return false;
        }
        if let Some(queued) = state.pending.iter_mut().find(|j| j.key == key) {
            queued.wake = Some(Arc::clone(wake));
        }
        false
    }

    /// Detaches wakes from queued or in-flight `Prewarm` jobs whose content hash is no longer in
    /// `watched_hashes`, preserving `Demand` wakes for visible `El::shader` nodes.
    pub fn detach_unwatched_prewarm_wakes(&self, watched_hashes: &[u64]) {
        let mut dropped = Vec::new();
        {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(active) = state.in_flight.as_mut()
                && active.priority == Priority::Prewarm
                && !watched_hashes.contains(&active.key.content_hash)
                && let Some(wake) = active.wake.take()
            {
                dropped.push(wake);
            }
            for queued in &mut state.pending {
                if queued.priority == Priority::Prewarm
                    && !watched_hashes.contains(&queued.key.content_hash)
                    && let Some(wake) = queued.wake.take()
                {
                    dropped.push(wake);
                }
            }
        }
        drop(dropped);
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
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while state.active_workers > 0 {
            state = self.shared.done_cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn wait_all(&mut self) {
        let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
        while (!state.pending.is_empty() || state.in_flight.is_some())
            && state.live_worker_id.is_some()
            && !state.shutdown
        {
            state = self.shared.done_cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_live_thread(&self) -> bool {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner()).active_workers > 0
    }
}

fn run_worker_loop<J, P, F>(
    shared: Arc<Shared<J, P>>,
    worker_id: u64,
    idle_timeout: Duration,
    compile: F,
) where
    J: Send + 'static,
    P: Send + 'static,
    F: Fn(ElementShaderPipelineKey, &J, &AtomicBool) -> Result<P, String> + Send + 'static,
{
    let _guard = WorkerExitGuard { shared: Arc::clone(&shared), worker_id };
    // Rebinding `compile` in an inner block after `_guard` guarantees the closure (and any
    // captured handles) drops before `WorkerExitGuard` decrements `active_workers` and wakes
    // `shutdown_and_join`, on both normal exit and panic unwind.
    {
        let compile = compile;
        run_worker_jobs(&shared, worker_id, idle_timeout, &compile);
    }
}

#[inline(never)]
fn run_worker_jobs<J, P>(
    shared: &Arc<Shared<J, P>>,
    worker_id: u64,
    idle_timeout: Duration,
    compile: &dyn Fn(ElementShaderPipelineKey, &J, &AtomicBool) -> Result<P, String>,
) where
    J: Send + 'static,
    P: Send + 'static,
{
    let mut last_active = rune_core::time::now();
    loop {
        let job = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if state.shutdown || shared.cancel.load(Ordering::Acquire) {
                    if state.live_worker_id == Some(worker_id) {
                        state.live_worker_id = None;
                    }
                    shared.done_cv.notify_all();
                    return;
                }
                if let Some(job) = state.pending.pop_front() {
                    state.in_flight = Some(InFlight {
                        key: job.key,
                        priority: job.priority,
                        wake: job.wake.clone(),
                        worker_id,
                    });
                    break job;
                }
                let now = rune_core::time::now();
                match next_idle_action(last_active, idle_timeout, now) {
                    IdleAction::Exit => {
                        // Queue was just checked empty under `state`: clear `live_worker_id`
                        // before unlocking so any concurrent `enqueue` spawns a fresh worker
                        // rather than stranding a job on this exiting thread.
                        if state.live_worker_id == Some(worker_id) {
                            state.live_worker_id = None;
                        }
                        state.pending.shrink_to_fit();
                        shared.done_cv.notify_all();
                        return;
                    }
                    IdleAction::Wait(Some(dur)) => {
                        state = shared
                            .work_cv
                            .wait_timeout(state, dur)
                            .unwrap_or_else(|e| e.into_inner())
                            .0;
                    }
                    IdleAction::Wait(None) => {
                        state = shared.work_cv.wait(state).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        };

        if shared.cancel.load(Ordering::Acquire) {
            let cancelled_flight = {
                let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
                let active = state.in_flight.take_if(|f| f.worker_id == worker_id);
                if state.live_worker_id == Some(worker_id) {
                    state.live_worker_id = None;
                }
                shared.done_cv.notify_all();
                active
            };
            drop(cancelled_flight);
            drop(job);
            return;
        }

        #[cfg(target_vendor = "apple")]
        let outcome = rune_objc::autoreleasepool(|| compile(job.key, &job.payload, &shared.cancel));
        #[cfg(not(target_vendor = "apple"))]
        let outcome = compile(job.key, &job.payload, &shared.cancel);

        let cancelled = shared.cancel.load(Ordering::Acquire);
        let (wake, discarded) = {
            let mut state = shared.state.lock().unwrap_or_else(|e| e.into_inner());
            let active = state.in_flight.take_if(|f| f.worker_id == worker_id);
            if cancelled || state.shutdown {
                shared.done_cv.notify_all();
                (None, Some(outcome))
            } else {
                let priority = active.as_ref().map_or(job.priority, |a| a.priority);
                state.completed.push(CompletedJob { key: job.key, priority, outcome });
                shared.done_cv.notify_all();
                (active.and_then(|a| a.wake), None)
            }
        };
        drop(discarded);
        drop(job);
        if let Some(wake) = wake {
            wake.notify();
        }
        last_active = rune_core::time::now();
    }
}
