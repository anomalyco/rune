//! Background compilation worker for custom per-element WGSL fragment shaders (`El::shader`).
//!
//! On native targets, [`CompileWorker`] compiles uncached custom shader pipelines off the UI
//! thread on a single lazily spawned worker thread (`rune-element-shader`), deduplicating rapid
//! frame requests and prewarm registrations by `(content_hash, format)`. Visible-frame (`Demand`)
//! compiles jump ahead of speculative `Prewarm` entries and notify the window's `frame_wake` once
//! compilation settles so the shaded element appears on the very next frame.
//!
//! [`CompileWorker`] is declared ahead of GPU handles on `Renderer` and `WarmRenderer` so its
//! `Drop` cancels queued shaders and joins the worker before GPU resources or the process tear
//! down — preventing detached threads from touching Metal/Vulkan/DX12 drivers during shutdown.

use super::ShaderSpec;

#[cfg(not(target_arch = "wasm32"))]
use std::collections::VecDeque;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
#[cfg(not(target_arch = "wasm32"))]
use std::thread::JoinHandle;

#[cfg(not(target_arch = "wasm32"))]
use super::super::pipelines::cache::{ElementShaderPipelineKey, WeakCache};
#[cfg(not(target_arch = "wasm32"))]
use super::MAX_SHADER_PIPELINES;

/// Scheduling priority for a background element-shader compile job.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priority {
    /// Required by a currently visible frame; jumps ahead of `Prewarm` jobs and wakes the window.
    Demand,
    /// Speculative idle background warming; runs after `Demand` jobs and never wakes an idle
    /// window on completion.
    Prewarm,
}

/// Immediate outcome of submitting a compile request to [`CompileWorker`].
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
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
#[cfg(not(target_arch = "wasm32"))]
pub struct CompletedJob<P = wgpu::RenderPipeline> {
    pub key: ElementShaderPipelineKey,
    pub outcome: Result<P, String>,
}

#[cfg(not(target_arch = "wasm32"))]
pub struct Queued<J> {
    pub key: ElementShaderPipelineKey,
    pub priority: Priority,
    pub wake: Option<Arc<rune_core::live::Wake>>,
    pub payload: J,
}

#[cfg(not(target_arch = "wasm32"))]
pub struct InFlight {
    pub key: ElementShaderPipelineKey,
    pub wake: Option<Arc<rune_core::live::Wake>>,
}

#[cfg(not(target_arch = "wasm32"))]
pub struct QueueState<J, P> {
    pub pending: VecDeque<Queued<J>>,
    pub in_flight: Option<InFlight>,
    pub completed: Vec<CompletedJob<P>>,
    pub shutdown: bool,
    pub worker_exited: bool,
}

#[cfg(not(target_arch = "wasm32"))]
impl<J, P> Default for QueueState<J, P> {
    fn default() -> Self {
        Self {
            pending: VecDeque::new(),
            in_flight: None,
            completed: Vec::new(),
            shutdown: false,
            worker_exited: false,
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub struct Shared<J, P> {
    pub state: Mutex<QueueState<J, P>>,
    pub work_cv: Condvar,
    pub done_cv: Condvar,
    pub cancel: Arc<AtomicBool>,
}

#[cfg(not(target_arch = "wasm32"))]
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

/// Ensures `worker_exited` is marked and any in-flight job is settled even if the compile closure
/// unwinds, so synchronous waiters never deadlock and callers transition to `Broken`.
#[cfg(not(target_arch = "wasm32"))]
struct WorkerExitGuard<J, P> {
    pub shared: Arc<Shared<J, P>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<J, P> Drop for WorkerExitGuard<J, P> {
    fn drop(&mut self) {
        let wake = {
            let mut state = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
            state.worker_exited = true;
            let wake = if let Some(active) = state.in_flight.take() {
                if !state.shutdown {
                    state.completed.push(CompletedJob {
                        key: active.key,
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

/// Generic single-worker deduplicating queue core (parameterized so unit tests exercise every
/// concurrency, cancellation, priority-promotion, and panic path without requiring a GPU).
#[cfg(not(target_arch = "wasm32"))]
pub struct WorkerCore<J: Send + 'static, P: Send + 'static> {
    pub shared: Arc<Shared<J, P>>,
    pub thread: Option<JoinHandle<()>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl<J: Send + 'static, P: Send + 'static> Default for WorkerCore<J, P> {
    fn default() -> Self {
        Self { shared: Arc::new(Shared::default()), thread: None }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl<J: Send + 'static, P: Send + 'static> Drop for WorkerCore<J, P> {
    fn drop(&mut self) {
        self.shutdown_and_join();
    }
}

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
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

#[cfg(not(target_arch = "wasm32"))]
pub struct CompileJob {
    pub device: wgpu::Device,
    pub pipeline_layout: wgpu::PipelineLayout,
    pub spec: ShaderSpec,
    pub device_cache: Option<WeakCache>,
}

#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub type CompileStartHook = Arc<dyn Fn(ElementShaderPipelineKey, &AtomicBool) + Send + Sync>;

/// Renderer-owned background compiler and prewarm registry for custom `El::shader` pipelines.
///
/// Ordered immediately after `pinned_building` on `Renderer` and `WarmRenderer` so [`Drop`]
/// cancels queued compiles and joins the worker before GPU handles tear down.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct CompileWorker {
    pub core: WorkerCore<CompileJob, wgpu::RenderPipeline>,
    pub prewarm_specs: Vec<ShaderSpec>,
    pub prewarm_dispatched_format: Option<wgpu::TextureFormat>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_compile_start: Arc<Mutex<Option<CompileStartHook>>>,
}

#[cfg(not(target_arch = "wasm32"))]
impl CompileWorker {
    pub fn enqueue_demand(
        &mut self,
        key: ElementShaderPipelineKey,
        device: &wgpu::Device,
        pipeline_layout: &wgpu::PipelineLayout,
        spec: &ShaderSpec,
        device_cache: Option<WeakCache>,
        wake: &Arc<rune_core::live::Wake>,
    ) -> EnqueueStatus {
        self.enqueue_with(
            key,
            Priority::Demand,
            Some(Arc::clone(wake)),
            device,
            pipeline_layout,
            spec,
            device_cache,
        )
    }

    pub fn enqueue_prewarm(
        &mut self,
        key: ElementShaderPipelineKey,
        device: &wgpu::Device,
        pipeline_layout: &wgpu::PipelineLayout,
        spec: &ShaderSpec,
        device_cache: Option<WeakCache>,
    ) -> EnqueueStatus {
        self.enqueue_with(key, Priority::Prewarm, None, device, pipeline_layout, spec, device_cache)
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_with(
        &mut self,
        key: ElementShaderPipelineKey,
        priority: Priority,
        wake: Option<Arc<rune_core::live::Wake>>,
        device: &wgpu::Device,
        pipeline_layout: &wgpu::PipelineLayout,
        spec: &ShaderSpec,
        device_cache: Option<WeakCache>,
    ) -> EnqueueStatus {
        let payload = CompileJob {
            device: device.clone(),
            pipeline_layout: pipeline_layout.clone(),
            spec: spec.clone(),
            device_cache,
        };
        #[cfg(any(test, feature = "test-hooks"))]
        let on_start = Arc::clone(&self.on_compile_start);
        self.core.enqueue(key, priority, wake, payload, move |job_key, job, cancel| {
            #[cfg(any(test, feature = "test-hooks"))]
            let hook = on_start.lock().unwrap_or_else(|e| e.into_inner()).clone();
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(hook) = hook {
                hook(job_key, cancel);
            }
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            if let Some(cached) = job
                .device_cache
                .as_ref()
                .and_then(WeakCache::upgrade)
                .and_then(|c| c.get_element_shader_pipeline(job_key))
            {
                return Ok(cached);
            }
            let built = super::compile_pipeline_checked(
                &job.device,
                &job.pipeline_layout,
                job_key.format,
                &job.spec,
            );
            if let Ok(ref pipeline) = built
                && !cancel.load(Ordering::Acquire)
                && let Some(cache) = job.device_cache.as_ref().and_then(WeakCache::upgrade)
            {
                cache.put_element_shader_pipeline(job_key, pipeline.clone());
            }
            built
        })
    }

    pub fn wait_for(&mut self, key: ElementShaderPipelineKey) -> WaitOutcome {
        self.core.wait_for(key)
    }

    pub fn drain_completed(&mut self) -> Vec<CompletedJob<wgpu::RenderPipeline>> {
        self.core.drain_completed()
    }

    /// Drops queued jobs and stale completed entries without blocking the UI thread (for example
    /// after `invalidate_layer_format` switches `layer_format()`), and allows registered prewarm
    /// shaders to re-warm for the new format.
    pub fn cancel_pending(&mut self) {
        self.core.cancel_pending();
        self.prewarm_dispatched_format = None;
    }

    pub fn set_prewarm_specs(&mut self, specs: impl IntoIterator<Item = ShaderSpec>) {
        let specs = specs.into_iter();
        let mut deduped = Vec::with_capacity(specs.size_hint().0.min(MAX_SHADER_PIPELINES));
        for spec in specs {
            if deduped.len() >= MAX_SHADER_PIPELINES {
                break;
            }
            if !deduped.iter().any(|s: &ShaderSpec| s.content_hash() == spec.content_hash()) {
                deduped.push(spec);
            }
        }
        if self.prewarm_specs == deduped {
            return;
        }
        self.prewarm_specs = deduped;
        self.prewarm_dispatched_format = None;
        self.core.cancel_prewarm_only();
    }

    pub fn prewarm_specs(&self) -> &[ShaderSpec] {
        &self.prewarm_specs
    }

    pub fn take_prewarm_batch_for(&mut self, format: wgpu::TextureFormat) -> Vec<ShaderSpec> {
        if self.prewarm_specs.is_empty() || self.prewarm_dispatched_format == Some(format) {
            return Vec::new();
        }
        self.prewarm_dispatched_format = Some(format);
        self.prewarm_specs.clone()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_on_compile_start(&self, hook: Option<CompileStartHook>) {
        *self.on_compile_start.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn wait_all(&mut self) {
        self.core.wait_all();
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_live_thread(&self) -> bool {
        self.core.has_live_thread()
    }
}

/// Web stub: browser WebGPU uses `CompileState::Checking` with `popErrorScope()` promises and
/// WebGL2 compiles synchronously without background OS threads.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct CompileWorker {
    pub prewarm_specs: Vec<ShaderSpec>,
}

#[cfg(target_arch = "wasm32")]
impl CompileWorker {
    pub fn cancel_pending(&mut self) {}

    pub fn set_prewarm_specs(&mut self, specs: impl IntoIterator<Item = ShaderSpec>) {
        self.prewarm_specs.clear();
        for spec in specs {
            if self.prewarm_specs.len() >= super::MAX_SHADER_PIPELINES {
                break;
            }
            if !self
                .prewarm_specs
                .iter()
                .any(|s: &ShaderSpec| s.content_hash() == spec.content_hash())
            {
                self.prewarm_specs.push(spec);
            }
        }
    }

    pub fn prewarm_specs(&self) -> &[ShaderSpec] {
        &self.prewarm_specs
    }
}
