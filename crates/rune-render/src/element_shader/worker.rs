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
//! `Drop` cancels queued shaders and joins the worker before GPU resources or the process tear
//! down — preventing detached threads from touching Metal/Vulkan/DX12 drivers during shutdown.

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
use std::sync::{Arc, atomic::Ordering};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
use std::sync::{Mutex, atomic::AtomicBool};

#[cfg(not(target_arch = "wasm32"))]
use super::super::pipelines::cache::{ElementShaderPipelineKey, WeakCache};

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
    pub watched_hashes: Vec<u64>,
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
        self.core.attach_wake(key, wake)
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
        let deduped = super::dedup_prewarm_specs(specs);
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

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_idle_timeout(&mut self, idle_timeout: std::time::Duration) {
        self.core.idle_timeout = idle_timeout;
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
        self.prewarm_specs = super::dedup_prewarm_specs(specs);
    }

    pub fn prewarm_specs(&self) -> &[ShaderSpec] {
        &self.prewarm_specs
    }
}
