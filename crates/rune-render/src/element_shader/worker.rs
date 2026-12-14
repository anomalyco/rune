//! Background compilation worker for custom per-element WGSL fragment shaders (`El::shader`).
//!
//! On native targets, [`CompileWorker`] compiles uncached custom shader pipelines off the UI
//! thread on a single lazily spawned worker thread (`rune-element-shader`) that exits after
//! [`DEFAULT_IDLE_TIMEOUT`] with an empty queue and respawns on demand, deduplicating rapid
//! frame requests and prewarm registrations by `(content_hash, format)`. Visible-frame (`Demand`)
//! compiles jump ahead of speculative `Prewarm` entries and notify the window's `frame_wake` once
//! compilation settles so the shaded element appears on the very next frame.
//!
//! [`CompileWorker`] is declared ahead of GPU handles on `Renderer` and `WarmRenderer` so its
//! `Drop` detaches shared device-cache watchers, cancels queued shaders, and joins the worker
//! before GPU resources or the process tear down — preventing detached threads from touching
//! Metal/Vulkan/DX12 drivers during shutdown.

use std::sync::{Arc, Weak};

use super::super::pipelines::cache::{CacheHandle, WeakCache};
use super::ShaderSpec;

#[cfg(not(target_arch = "wasm32"))]
mod pool;
#[cfg(not(target_arch = "wasm32"))]
mod queue;

#[cfg(not(target_arch = "wasm32"))]
pub use pool::{DEFAULT_IDLE_TIMEOUT, WorkerCore};
#[cfg(not(target_arch = "wasm32"))]
pub use queue::{
    CompletedJob, EnqueueStatus, InFlight, Priority, QueueState, Queued, Shared, WaitOutcome,
};

#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::Ordering;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use std::sync::{Mutex, atomic::AtomicBool};

#[cfg(not(target_arch = "wasm32"))]
use super::super::pipelines::cache::ElementShaderPipelineKey;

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
/// detaches shared watchers, cancels queued compiles, and joins the worker before GPU handles tear
/// down.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Default)]
pub struct CompileWorker {
    core: Option<Box<WorkerCore<CompileJob, wgpu::RenderPipeline>>>,
    #[cfg(any(test, feature = "test-hooks"))]
    pending_idle_timeout: Option<std::time::Duration>,
    pub prewarm_specs: Vec<ShaderSpec>,
    pub prewarm_dispatched_format: Option<wgpu::TextureFormat>,
    pub watched_hashes: Vec<u64>,
    pub watched_device_cache: Option<WeakCache>,
    pub watched_wake: Option<Weak<rune_core::live::Wake>>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub on_compile_start: Arc<Mutex<Option<CompileStartHook>>>,
}

/// Web worker state: browser WebGPU uses `CompileState::Checking` with `popErrorScope()` promises
/// and WebGL2 compiles synchronously without background OS threads, while still tracking prewarm
/// specs and shared per-device watchers across sibling WebGPU canvases.
#[cfg(target_arch = "wasm32")]
#[derive(Default)]
pub struct CompileWorker {
    pub prewarm_specs: Vec<ShaderSpec>,
    pub prewarm_dispatched_format: Option<wgpu::TextureFormat>,
    pub watched_device_cache: Option<WeakCache>,
    pub watched_wake: Option<Weak<rune_core::live::Wake>>,
}

impl Drop for CompileWorker {
    fn drop(&mut self) {
        if self.watched_device_cache.is_some() || self.watched_wake.is_some() {
            if let Some(h) = super::hooks::get() {
                (h.detach_shared_watchers)(self);
            }
        }
    }
}

impl CompileWorker {
    /// Synchronizes `wake`'s watched shader hashes for `format` on `device`'s shared
    /// [`DevicePipelineCache`](super::super::pipelines::cache::DevicePipelineCache), detaching any
    /// previous cache or wake registration first so unsubscribed readers and torn-down renderers
    /// stop waking on completion.
    pub fn sync_shared_watchers(
        &mut self,
        device: &wgpu::Device,
        format: wgpu::TextureFormat,
        watched: &[u64],
        wake: Option<&Arc<rune_core::live::Wake>>,
    ) {
        let next_cache = super::super::pipelines::cache::for_device(device);
        let prev_cache = self.watched_device_cache.as_ref().and_then(WeakCache::upgrade);
        let prev_wake = self.watched_wake.as_ref().and_then(Weak::upgrade);
        let same_cache = match (&prev_cache, &next_cache) {
            (Some(a), Some(b)) => CacheHandle::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_wake = match (&prev_wake, wake) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if (!same_cache || !same_wake)
            && let (Some(old_cache), Some(old_wake)) = (prev_cache, prev_wake)
        {
            old_cache.detach_element_shader_wake(&old_wake);
        }
        match (next_cache, wake) {
            (Some(cache), Some(wake)) => {
                if watched.is_empty() {
                    cache.detach_element_shader_wake(wake);
                    self.watched_device_cache = None;
                    self.watched_wake = None;
                } else {
                    cache.sync_element_shader_watchers(format, watched, wake);
                    self.watched_device_cache = Some(CacheHandle::downgrade(&cache));
                    self.watched_wake = Some(Arc::downgrade(wake));
                }
            }
            _ => {
                self.watched_device_cache = None;
                self.watched_wake = None;
            }
        }
    }

    /// Detaches any watcher registration held by this worker on its shared per-device cache.
    #[inline]
    pub fn detach_shared_watchers(&mut self) {
        if self.watched_device_cache.is_none() && self.watched_wake.is_none() {
            return;
        }
        if let Some(h) = super::hooks::get() {
            (h.detach_shared_watchers)(self);
        } else {
            self.watched_device_cache = None;
            self.watched_wake = None;
        }
    }

    pub(crate) fn detach_shared_watchers_impl(&mut self) {
        let cache = self.watched_device_cache.take().and_then(|w| w.upgrade());
        let wake = self.watched_wake.take().and_then(|w| w.upgrade());
        if let (Some(cache), Some(wake)) = (cache, wake) {
            cache.detach_element_shader_wake(&wake);
        }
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
}

#[cfg(not(target_arch = "wasm32"))]
impl CompileWorker {
    #[inline]
    fn core_mut(&mut self) -> &mut WorkerCore<CompileJob, wgpu::RenderPipeline> {
        #[cfg(any(test, feature = "test-hooks"))]
        let timeout = self.pending_idle_timeout.unwrap_or(DEFAULT_IDLE_TIMEOUT);
        #[cfg(not(any(test, feature = "test-hooks")))]
        let timeout = DEFAULT_IDLE_TIMEOUT;
        self.core
            .get_or_insert_with(|| Box::new(WorkerCore::with_idle_timeout(timeout)))
    }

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
        wake: Option<&Arc<rune_core::live::Wake>>,
    ) -> EnqueueStatus {
        let wake = wake.filter(|_| self.is_watched(key.content_hash)).cloned();
        self.enqueue_with(key, Priority::Prewarm, wake, device, pipeline_layout, spec, device_cache)
    }

    pub fn set_watched_hashes(&mut self, hashes: &[u64]) {
        if self.watched_hashes.as_slice() == hashes {
            return;
        }
        self.watched_hashes.clear();
        self.watched_hashes.extend_from_slice(hashes);
        if let Some(core) = &mut self.core {
            core.detach_unwatched_prewarm_wakes(hashes);
        }
    }

    #[inline]
    pub fn is_watched(&self, hash: u64) -> bool {
        self.watched_hashes.contains(&hash)
    }

    pub fn attach_wake(
        &self,
        key: ElementShaderPipelineKey,
        wake: &Arc<rune_core::live::Wake>,
    ) -> bool {
        self.core.as_ref().is_some_and(|core| core.attach_wake(key, wake))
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
        super::hooks::register_element_shader_render();
        #[cfg(any(test, feature = "test-hooks"))]
        let on_start = Arc::clone(&self.on_compile_start);
        self.core_mut().enqueue(key, priority, wake, payload, move |job_key, job, cancel| {
            #[cfg(any(test, feature = "test-hooks"))]
            let hook = on_start.lock().unwrap_or_else(|e| e.into_inner()).clone();
            #[cfg(any(test, feature = "test-hooks"))]
            if let Some(hook) = hook {
                hook(job_key, cancel);
            }
            if cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            if let Some(cache) = job.device_cache.as_ref().and_then(WeakCache::upgrade) {
                if let Some(cached) = cache.get_element_shader_pipeline(job_key) {
                    return Ok(cached);
                }
                if cache.is_element_shader_failed(job_key) {
                    return Err("element shader previously failed to compile on this device".into());
                }
            }
            let built = super::compile_pipeline_checked(
                &job.device,
                &job.pipeline_layout,
                job_key.format,
                &job.spec,
            );
            if !cancel.load(Ordering::Acquire)
                && let Some(cache) = job.device_cache.as_ref().and_then(WeakCache::upgrade)
            {
                match &built {
                    Ok(pipeline) => cache.put_element_shader_pipeline(job_key, pipeline.clone()),
                    Err(_) => cache.put_element_shader_failed(job_key),
                }
            }
            built
        })
    }

    pub fn wait_for(&mut self, key: ElementShaderPipelineKey) -> WaitOutcome {
        self.core
            .as_mut()
            .map_or(WaitOutcome::NotTracked, |core| core.wait_for(key))
    }

    pub fn drain_completed(&mut self) -> Vec<CompletedJob<wgpu::RenderPipeline>> {
        self.core
            .as_mut()
            .map_or_else(Vec::new, |core| core.drain_completed())
    }

    /// Drops queued jobs and stale completed entries without blocking the UI thread (for example
    /// after `invalidate_layer_format` switches `layer_format()`), detaches shared watchers for
    /// the old format, and allows registered prewarm shaders to re-warm for the new format.
    #[inline]
    pub fn cancel_pending(&mut self) {
        if let Some(h) = super::hooks::get() {
            (h.cancel_worker_pending)(self);
        }
    }

    pub(crate) fn cancel_pending_impl(&mut self) {
        self.detach_shared_watchers_impl();
        if let Some(core) = &mut self.core {
            core.cancel_pending();
        }
        self.prewarm_dispatched_format = None;
    }

    pub fn set_prewarm_specs(&mut self, specs: impl IntoIterator<Item = ShaderSpec>) {
        let deduped = super::dedup_prewarm_specs(specs);
        if !deduped.is_empty() {
            super::hooks::register_element_shader_render();
        }
        if self.prewarm_specs == deduped {
            return;
        }
        self.prewarm_specs = deduped;
        self.prewarm_dispatched_format = None;
        if let Some(core) = &mut self.core {
            core.cancel_prewarm_only();
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_on_compile_start(&self, hook: Option<CompileStartHook>) {
        *self.on_compile_start.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn wait_all(&mut self) {
        if let Some(core) = &mut self.core {
            core.wait_all();
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn has_live_thread(&self) -> bool {
        self.core.as_ref().is_some_and(|core| core.has_live_thread())
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_idle_timeout(&mut self, idle_timeout: std::time::Duration) {
        self.pending_idle_timeout = Some(idle_timeout);
        if let Some(core) = &mut self.core {
            core.idle_timeout = idle_timeout;
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl CompileWorker {
    #[inline]
    pub fn cancel_pending(&mut self) {
        if let Some(h) = super::hooks::get() {
            (h.cancel_worker_pending)(self);
        }
    }

    pub(crate) fn cancel_pending_impl(&mut self) {
        self.detach_shared_watchers_impl();
        self.prewarm_dispatched_format = None;
    }

    pub fn set_prewarm_specs(&mut self, specs: impl IntoIterator<Item = ShaderSpec>) {
        let deduped = super::dedup_prewarm_specs(specs);
        if !deduped.is_empty() {
            super::hooks::register_element_shader_render();
        }
        if self.prewarm_specs == deduped {
            return;
        }
        self.prewarm_specs = deduped;
        self.prewarm_dispatched_format = None;
    }
}
