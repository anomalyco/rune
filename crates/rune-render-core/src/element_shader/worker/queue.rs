use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, atomic::AtomicBool};

use crate::pipelines::cache::ElementShaderPipelineKey;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Required by a currently visible frame; jumps ahead of `Prewarm` jobs and wakes the window.
    Demand,
    /// Speculative idle background warming; runs after `Demand` jobs and never wakes an idle
    /// window on completion.
    Prewarm,
}

/// Immediate outcome of submitting a compile request to [`super::CompileWorker`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueStatus {
    /// Result is already sitting in the completed queue; poll immediately.
    Ready,
    /// Queued or already compiling on the worker thread (deduplicated).
    Pending,
    /// Worker thread could not be spawned (or worker was shut down); caller falls back to sync.
    SpawnFailed,
}

/// Outcome of waiting synchronously for a tracked compile key (headless/snapshot/readback).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    /// The worker finished compiling `key`; result is in the completed queue ready to drain.
    Settled,
    /// `key` was still queued (not yet started by the worker) and was removed so the caller can
    /// compile it immediately on the current thread without waiting behind unrelated jobs.
    CompileLocally,
    /// `key` was not tracked by the worker; caller compiles synchronously.
    NotTracked,
}

/// Finished compilation delivered from the worker back to the renderer's `element_shader::Cache`.
pub struct CompletedJob<P = rune_gpu::RenderPipeline> {
    pub key: ElementShaderPipelineKey,
    pub priority: Priority,
    pub outcome: Result<P, String>,
}

pub struct Queued<J> {
    pub key: ElementShaderPipelineKey,
    pub priority: Priority,
    pub wake: Option<Arc<rune_core::live::Wake>>,
    pub payload: J,
}

pub struct InFlight {
    pub key: ElementShaderPipelineKey,
    pub priority: Priority,
    pub wake: Option<Arc<rune_core::live::Wake>>,
    pub worker_id: u64,
}

pub struct QueueState<J, P> {
    pub pending: VecDeque<Queued<J>>,
    pub in_flight: Option<InFlight>,
    pub completed: Vec<CompletedJob<P>>,
    pub shutdown: bool,
    pub live_worker_id: Option<u64>,
    pub next_worker_id: u64,
    pub active_workers: usize,
}

impl<J, P> Default for QueueState<J, P> {
    fn default() -> Self {
        Self {
            pending: VecDeque::new(),
            in_flight: None,
            completed: Vec::new(),
            shutdown: false,
            live_worker_id: None,
            next_worker_id: 1,
            active_workers: 0,
        }
    }
}

pub struct Shared<J, P> {
    pub state: Mutex<QueueState<J, P>>,
    pub work_cv: Condvar,
    pub done_cv: Condvar,
    pub cancel: Arc<AtomicBool>,
}

impl<J, P> Default for Shared<J, P> {
    fn default() -> Self {
        Self {
            state: Mutex::new(QueueState::default()),
            work_cv: Condvar::new(),
            done_cv: Condvar::new(),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Decrements `active_workers`, clears `live_worker_id` if this worker still owns it, and settles
/// any in-flight job owned by this worker even if the compile closure unwinds, so synchronous
/// waiters and `shutdown_and_join` never deadlock and callers transition to `Broken`.
pub(super) struct WorkerExitGuard<J, P> {
    pub shared: Arc<Shared<J, P>>,
    pub worker_id: u64,
}

impl<J, P> Drop for WorkerExitGuard<J, P> {
    fn drop(&mut self) {
        let wake = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.active_workers = state.active_workers.saturating_sub(1);
            if state.live_worker_id == Some(self.worker_id) {
                state.live_worker_id = None;
            }
            let wake = if let Some(active) =
                state.in_flight.take_if(|active| active.worker_id == self.worker_id)
            {
                if !state.shutdown {
                    state.completed.push(CompletedJob {
                        key: active.key,
                        priority: active.priority,
                        outcome: Err("element shader compile worker exited unexpectedly".into()),
                    });
                }
                active.wake
            } else {
                None
            };
            self.shared.done_cv.notify_all();
            wake
        };
        if let Some(wake) = wake {
            wake.notify();
        }
    }
}
