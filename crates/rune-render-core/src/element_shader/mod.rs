//! GPU pipeline cache, uniform ABI, background compilation worker, and offscreen scratch pass for
//! per-element custom WGSL fragment shaders (`El::shader`).

pub mod abi;
pub mod hooks;
pub mod worker;

pub use hooks::register_element_shader_render;
#[cfg(any(test, feature = "test-hooks"))]
pub use hooks::element_shader_render_registered;

pub use abi::{
    ELEMENT_SHADER_PRELUDE_WGSL, MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES,
    MAX_SHADER_UNIFORM_FLOATS, ShaderPending, ShaderSpec, ShaderStatus, ShaderTexUniform,
};
pub use abi::{ElementShaderDraw, ElementShaderTexture, LAYER_SHADER_PARAM, MAX_SHADER_PIPELINES};

/// Result of querying or preparing a custom element shader pipeline for a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PipelineStatus {
    /// Validated pipeline is cached and ready to encode for this frame.
    Ready(u64),
    /// Pipeline is compiling asynchronously; the worker/error scope will wake once settled.
    Pending,
    /// Compilation or validation failed; this shader will not compile on later frames.
    Broken,
}

/// Deduplicates `specs` by [`ShaderSpec::content_hash`], preserving first-seen order and capping
/// at [`MAX_SHADER_PIPELINES`].
pub fn dedup_prewarm_specs(specs: impl IntoIterator<Item = ShaderSpec>) -> Vec<ShaderSpec> {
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
    deduped
}

/// Appends unique `incoming` specs into `dst` (by [`ShaderSpec::content_hash`]), capping at
/// [`MAX_SHADER_PIPELINES`]. Returns `true` when at least one new spec was added.
pub fn merge_prewarm_specs(
    dst: &mut Vec<ShaderSpec>,
    incoming: impl IntoIterator<Item = ShaderSpec>,
) -> bool {
    let mut changed = false;
    for spec in incoming {
        if dst.len() >= MAX_SHADER_PIPELINES {
            break;
        }
        if !dst.iter().any(|s: &ShaderSpec| s.content_hash() == spec.content_hash()) {
            dst.push(spec);
            changed = true;
        }
    }
    changed
}
pub use worker::CompileWorker;

mod scratch;
pub use scratch::Scratch;
mod status;

use abi::{build_base, build_pipeline};

#[cfg(target_arch = "wasm32")]
pub struct CheckingState {
    pub pipeline: rune_gpu::RenderPipeline,
    pub answer: super::shader_check::Answer,
    pub device_cache: Option<super::pipelines::cache::WeakCache>,
}

pub enum CompileState {
    Working(rune_gpu::RenderPipeline),
    Broken,
    #[cfg(target_arch = "wasm32")]
    Checking(Box<CheckingState>),
    #[cfg(not(target_arch = "wasm32"))]
    Checking,
}

pub struct CacheEntry {
    pub hash: u64,
    pub last_used: u64,
    pub state: CompileState,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<CompileState>() <= std::mem::size_of::<rune_gpu::RenderPipeline>() + 8);
    assert!(std::mem::size_of::<CacheEntry>() <= 40);
};

/// Bounded LRU pipeline cache for custom per-element WGSL fragment shaders.
pub struct Cache {
    pub format: rune_gpu::TextureFormat,
    pub bind_layout: rune_gpu::BindGroupLayout,
    pub pipeline_layout: rune_gpu::PipelineLayout,
    pub sampler: rune_gpu::Sampler,
    pub _empty_texture: std::sync::Arc<rune_staging::OwnedTexture>,
    pub empty_view: rune_gpu::TextureView,
    pub entries: Vec<CacheEntry>,
    pub stamp: u64,
    #[cfg(not(target_arch = "wasm32"))]
    device_cache: Option<super::pipelines::cache::WeakCache>,
}

impl Cache {
    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Self {
        hooks::register_element_shader_render();
        let device_cache = super::pipelines::cache::for_device(device);
        let base = device_cache
            .as_ref()
            .and_then(|c| c.get_element_shader_base())
            .unwrap_or_else(|| {
                let base = build_base(device);
                if let Some(c) = &device_cache {
                    c.put_element_shader_base(base.clone());
                }
                base
            });
        Self {
            format,
            bind_layout: base.bind_layout,
            pipeline_layout: base.pipeline_layout,
            sampler: base.sampler,
            _empty_texture: base._empty_texture,
            empty_view: base.empty_view,
            entries: Vec::new(),
            stamp: 0,
            #[cfg(not(target_arch = "wasm32"))]
            device_cache: device_cache.as_ref().map(super::pipelines::cache::CacheHandle::downgrade),
        }
    }

    fn upsert_local(&mut self, hash: u64, stamp: u64, state: CompileState) {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.hash == hash) {
            existing.last_used = stamp;
            existing.state = state;
            return;
        }
        if self.entries.len() >= MAX_SHADER_PIPELINES
            && let Some(oldest) = select_eviction_index(self.entries.iter().map(|e| (slot_kind(&e.state), e.last_used)))
        {
            self.entries.swap_remove(oldest);
        }
        self.entries.push(CacheEntry { hash, last_used: stamp, state });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn should_skip_prewarm_insert(&self, hash: u64, in_device_cache: bool) -> bool {
        should_skip_prewarm_local_insert(self.entries.iter().map(|e| (e.hash, slot_kind(&e.state))), hash, in_device_cache)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn compile_sync_and_store(
        &mut self,
        device: &rune_gpu::Device,
        spec: &ShaderSpec,
        device_cache: Option<&super::pipelines::cache::DevicePipelineCache>,
        key: super::pipelines::cache::ElementShaderPipelineKey,
        stamp: u64,
    ) -> PipelineStatus {
        let state = compile_pipeline_sync(device, &self.pipeline_layout, self.format, spec);
        let status = match &state {
            CompileState::Working(pipeline) => {
                if let Some(c) = device_cache {
                    c.put_element_shader_pipeline(key, pipeline.clone());
                }
                PipelineStatus::Ready(key.content_hash)
            }
            CompileState::Broken => {
                if let Some(c) = device_cache {
                    c.put_element_shader_failed(key);
                }
                PipelineStatus::Broken
            }
            CompileState::Checking => PipelineStatus::Pending,
        };
        self.upsert_local(key.content_hash, stamp, state);
        status
    }

    /// Compiles or retrieves the cached pipeline for `spec`, returning its explicit
    /// [`PipelineStatus`] (`Ready`, `Pending`, or `Broken`).
    #[cfg_attr(all(not(target_arch = "wasm32"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
    pub fn prepare_pipeline_status(
        &mut self,
        device: &rune_gpu::Device,
        spec: &ShaderSpec,
        #[cfg(target_arch = "wasm32")] wake: &super::shader_check::WakeSlot,
    ) -> PipelineStatus {
        #[cfg(target_arch = "wasm32")]
        let _ = self.poll_checks();
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let hash = spec.content_hash();

        if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
            entry.last_used = stamp;
            return status_of_state(hash, &entry.state);
        }

        let device_cache = super::pipelines::cache::for_device(device);
        let key = super::pipelines::cache::ElementShaderPipelineKey {
            content_hash: hash,
            format: self.format,
        };
        if let Some(pipeline) = device_cache
            .as_ref()
            .and_then(|c| c.get_element_shader_pipeline(key))
        {
            self.upsert_local(hash, stamp, CompileState::Working(pipeline));
            return PipelineStatus::Ready(hash);
        }
        if device_cache.as_ref().is_some_and(|c| c.is_element_shader_failed(key)) {
            self.upsert_local(hash, stamp, CompileState::Broken);
            return PipelineStatus::Broken;
        }

        #[cfg(target_arch = "wasm32")]
        {
            let weak_cache = device_cache.as_ref().map(super::pipelines::cache::CacheHandle::downgrade);
            let state = compile_pipeline_web(device, &self.pipeline_layout, self.format, spec, wake, weak_cache);
            if let Some(c) = &device_cache {
                match &state {
                    CompileState::Working(pipeline) => c.put_element_shader_pipeline(key, pipeline.clone()),
                    CompileState::Broken => c.put_element_shader_failed(key),
                    CompileState::Checking(_) => {}
                }
            }
            let status = status_of_state(hash, &state);
            self.upsert_local(hash, stamp, state);
            status
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.compile_sync_and_store(device, spec, device_cache.as_deref(), key, stamp)
        }
    }

    /// Compiles or retrieves the cached pipeline for `spec` (synchronously on native when called
    /// without a background worker, or via browser WebGPU async error scopes on `wasm32`). Returns
    /// `Some(content_hash)` when validated and ready to encode, or `None` if compilation failed or
    /// is still pending.
    #[cfg_attr(all(not(target_arch = "wasm32"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
    pub fn prepare_pipeline(
        &mut self,
        device: &rune_gpu::Device,
        spec: &ShaderSpec,
        #[cfg(target_arch = "wasm32")] wake: &super::shader_check::WakeSlot,
    ) -> Option<u64> {
        match self.prepare_pipeline_status(
            device,
            spec,
            #[cfg(target_arch = "wasm32")]
            wake,
        ) {
            PipelineStatus::Ready(hash) => Some(hash),
            PipelineStatus::Pending | PipelineStatus::Broken => None,
        }
    }

    /// Native non-blocking path for live window frames: returns a cached pipeline immediately or
    /// dispatches compilation onto `worker` (deduplicated by `(content_hash, format)`), returning
    /// [`PipelineStatus::Pending`] while compiling and notifying `wake` once settled.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prepare_pipeline_async(
        &mut self,
        device: &rune_gpu::Device,
        spec: &ShaderSpec,
        worker: &mut CompileWorker,
        wake: &std::sync::Arc<rune_core::live::Wake>,
    ) -> PipelineStatus {
        let _ = self.poll_worker(worker);
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let hash = spec.content_hash();

        if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
            entry.last_used = stamp;
            return status_of_state(hash, &entry.state);
        }

        let device_cache = super::pipelines::cache::for_device(device);
        let key = super::pipelines::cache::ElementShaderPipelineKey {
            content_hash: hash,
            format: self.format,
        };
        if let Some(pipeline) = device_cache
            .as_ref()
            .and_then(|c| c.get_element_shader_pipeline(key))
        {
            self.upsert_local(hash, stamp, CompileState::Working(pipeline));
            return PipelineStatus::Ready(hash);
        }
        if device_cache.as_ref().is_some_and(|c| c.is_element_shader_failed(key)) {
            self.upsert_local(hash, stamp, CompileState::Broken);
            return PipelineStatus::Broken;
        }

        let weak_cache = device_cache.as_ref().map(super::pipelines::cache::CacheHandle::downgrade);
        match worker.enqueue_demand(key, device, &self.pipeline_layout, spec, weak_cache, wake) {
            worker::EnqueueStatus::Ready => {
                let _ = self.poll_worker(worker);
                self.entries
                    .iter_mut()
                    .find(|e| e.hash == hash)
                    .map_or(PipelineStatus::Pending, |e| {
                        e.last_used = stamp;
                        status_of_state(hash, &e.state)
                    })
            }
            worker::EnqueueStatus::Pending => {
                self.upsert_local(hash, stamp, CompileState::Checking);
                PipelineStatus::Pending
            }
            worker::EnqueueStatus::SpawnFailed => {
                self.compile_sync_and_store(device, spec, device_cache.as_deref(), key, stamp)
            }
        }
    }

    /// Native deterministic path for headless, offscreen, subtree-readback, and frame-capture
    /// renders: reuses any in-flight worker compile for `spec` (waiting without duplicating work)
    /// or compiles synchronously so the produced frame deterministically includes the shader.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prepare_pipeline_sync_with_worker(
        &mut self,
        device: &rune_gpu::Device,
        spec: &ShaderSpec,
        worker: &mut CompileWorker,
    ) -> PipelineStatus {
        let _ = self.poll_worker(worker);
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let hash = spec.content_hash();

        if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
            entry.last_used = stamp;
            match entry.state {
                CompileState::Working(_) => return PipelineStatus::Ready(hash),
                CompileState::Broken => return PipelineStatus::Broken,
                CompileState::Checking => {}
            }
        }

        let device_cache = super::pipelines::cache::for_device(device);
        let key = super::pipelines::cache::ElementShaderPipelineKey {
            content_hash: hash,
            format: self.format,
        };
        if let Some(pipeline) = device_cache
            .as_ref()
            .and_then(|c| c.get_element_shader_pipeline(key))
        {
            self.upsert_local(hash, stamp, CompileState::Working(pipeline));
            return PipelineStatus::Ready(hash);
        }
        if device_cache.as_ref().is_some_and(|c| c.is_element_shader_failed(key)) {
            self.upsert_local(hash, stamp, CompileState::Broken);
            return PipelineStatus::Broken;
        }

        let stolen_wake = match worker.wait_for_taking_wake(key) {
            (worker::WaitOutcome::Settled, _) => {
                let _ = self.poll_worker(worker);
                if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
                    entry.last_used = stamp;
                    return match entry.state {
                        CompileState::Working(_) => PipelineStatus::Ready(hash),
                        CompileState::Broken => PipelineStatus::Broken,
                        CompileState::Checking => {
                            self.compile_sync_and_store(device, spec, device_cache.as_deref(), key, stamp)
                        }
                    };
                }
                if let Some(pipeline) = device_cache
                    .as_ref()
                    .and_then(|c| c.get_element_shader_pipeline(key))
                {
                    self.upsert_local(hash, stamp, CompileState::Working(pipeline));
                    return PipelineStatus::Ready(hash);
                }
                if device_cache.as_ref().is_some_and(|c| c.is_element_shader_failed(key)) {
                    self.upsert_local(hash, stamp, CompileState::Broken);
                    return PipelineStatus::Broken;
                }
                None
            }
            (worker::WaitOutcome::CompileLocally | worker::WaitOutcome::NotTracked, wake) => wake,
        };
        let status = self.compile_sync_and_store(device, spec, device_cache.as_deref(), key, stamp);
        if let Some(wake) = stolen_wake { wake.notify(); }
        status
    }

    /// Queues `spec` for speculative low-priority background compilation without marking it as a
    /// visible `Checking` entry. Attaches `wake` only when `spec`'s content hash is watched by
    /// the caller's view (`Cx::shader_status` / `Cx::is_shader_ready`).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prewarm_pipeline(
        &mut self,
        device: &rune_gpu::Device,
        spec: &ShaderSpec,
        worker: &mut CompileWorker,
        wake: Option<&std::sync::Arc<rune_core::live::Wake>>,
    ) {
        self.poll_worker(worker);
        let hash = spec.content_hash();
        if self.entries.iter().any(|e| e.hash == hash) {
            return;
        }
        let device_cache = super::pipelines::cache::for_device(device);
        let key = super::pipelines::cache::ElementShaderPipelineKey {
            content_hash: hash,
            format: self.format,
        };
        if let Some(state) = device_cache.as_ref().and_then(|c| {
            c.get_element_shader_pipeline(key)
                .map(CompileState::Working)
                .or_else(|| c.is_element_shader_failed(key).then_some(CompileState::Broken))
        }) {
            if !self.should_skip_prewarm_insert(hash, true) {
                self.stamp = self.stamp.wrapping_add(1);
                self.upsert_local(hash, self.stamp, state);
            }
            return;
        }
        let weak_cache = device_cache.as_ref().map(super::pipelines::cache::CacheHandle::downgrade);
        if worker.enqueue_prewarm(key, device, &self.pipeline_layout, spec, weak_cache, wake)
            == worker::EnqueueStatus::Ready
        {
            self.poll_worker(worker);
        }
    }

    /// Drains settled native background compilations into `Working` or `Broken` (reporting each
    /// compile error once). Returns `true` when at least one shader settled.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn poll_worker(&mut self, worker: &mut CompileWorker) -> bool {
        let completed = worker.drain_completed();
        if completed.is_empty() {
            return false;
        }
        let mut settled = false;
        for job in completed {
            if job.key.format != self.format {
                continue;
            }
            let hash = job.key.content_hash;
            if self
                .entries
                .iter()
                .any(|e| e.hash == hash && !matches!(e.state, CompileState::Checking))
            {
                continue;
            }
            let key = job.key;
            let settled_res = settle_worker_job(job, self.entries.iter().map(|e| (e.hash, slot_kind(&e.state))), |expected| {
                self.device_cache
                    .as_ref()
                    .and_then(super::pipelines::cache::WeakCache::upgrade)
                    .is_some_and(|c| c.element_shader_status(key) == expected)
            });
            if let Some(res) = settled_res {
                self.stamp = self.stamp.wrapping_add(1);
                self.upsert_local(hash, self.stamp, res.map_or(CompileState::Broken, CompileState::Working));
            }
            settled = true;
        }
        settled
    }

    /// Polls any async browser WebGPU validation checks, settling them into `Working` or `Broken`.
    #[cfg(target_arch = "wasm32")]
    pub fn poll_checks(&mut self) -> bool {
        let mut settled = false;
        for entry in &mut self.entries {
            let answer = match &entry.state {
                CompileState::Checking(checking) => {
                    checking.answer.lock().unwrap_or_else(|e| e.into_inner()).take()
                }
                _ => None,
            };
            if let Some(error) = answer {
                settled = true;
                let prev = std::mem::replace(&mut entry.state, CompileState::Broken);
                match (prev, error) {
                    (CompileState::Checking(checking), None) => {
                        let CheckingState { pipeline, device_cache, .. } = *checking;
                        if let Some(cache) = device_cache.and_then(|w| w.upgrade()) {
                            cache.put_element_shader_pipeline(
                                super::pipelines::cache::ElementShaderPipelineKey {
                                    content_hash: entry.hash,
                                    format: self.format,
                                },
                                pipeline.clone(),
                            );
                        }
                        entry.state = CompileState::Working(pipeline);
                    }
                    (CompileState::Checking(checking), Some(why)) => {
                        report_compile_error(&why);
                        if let Some(cache) = checking.device_cache.and_then(|w| w.upgrade()) {
                            cache.put_element_shader_failed(
                                super::pipelines::cache::ElementShaderPipelineKey {
                                    content_hash: entry.hash,
                                    format: self.format,
                                },
                            );
                        }
                        entry.state = CompileState::Broken;
                    }
                    (_, Some(why)) => {
                        report_compile_error(&why);
                        entry.state = CompileState::Broken;
                    }
                    _ => {}
                }
            }
        }
        settled
    }

    pub fn checking(&self) -> bool {
        self.entries.iter().any(|e| is_checking_state(&e.state))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_broken(&self, hash: u64) -> bool {
        self.entries
            .iter()
            .any(|e| e.hash == hash && matches!(e.state, CompileState::Broken))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn is_checking_hash(&self, hash: u64) -> bool {
        self.entries
            .iter()
            .any(|e| e.hash == hash && is_checking_state(&e.state))
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn pipeline(&self, hash: u64) -> Option<&rune_gpu::RenderPipeline> {
        self.entries.iter().find_map(|e| match &e.state {
            CompileState::Working(p) if e.hash == hash => Some(p),
            _ => None,
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum SlotKind { Broken, Working, Checking }

#[inline]
fn slot_kind(state: &CompileState) -> SlotKind {
    match state { CompileState::Broken => SlotKind::Broken, CompileState::Working(_) => SlotKind::Working, _ => SlotKind::Checking }
}

#[inline]
fn is_checking_state(state: &CompileState) -> bool { slot_kind(state) == SlotKind::Checking }

fn select_eviction_index(slots: impl IntoIterator<Item = (SlotKind, u64)>) -> Option<usize> {
    slots.into_iter().enumerate().min_by_key(|(_, k)| *k).map(|(i, _)| i)
}

#[cfg(not(target_arch = "wasm32"))]
fn should_skip_prewarm_local_insert(mut entries: impl ExactSizeIterator<Item = (u64, SlotKind)>, hash: u64, in_device_cache: bool) -> bool {
    in_device_cache && entries.len() >= MAX_SHADER_PIPELINES && !entries.any(|(h, k)| h == hash || k == SlotKind::Broken)
}

#[cfg(not(target_arch = "wasm32"))]
fn settle_worker_job<P>(
    job: worker::CompletedJob<P>, entries: impl ExactSizeIterator<Item = (u64, SlotKind)>, in_cache: impl FnOnce(ShaderStatus) -> bool,
) -> Option<Result<P, ()>> {
    let (expected, value) = match job.outcome {
        Ok(pipeline) => (ShaderStatus::Ready, Ok(pipeline)),
        Err(why) => { if why != worker::CACHED_DEVICE_FAILURE { report_compile_error(&why); } (ShaderStatus::Failed, Err(())) }
    };
    let skip = job.priority == worker::Priority::Prewarm
        && should_skip_prewarm_local_insert(entries, job.key.content_hash, true)
        && in_cache(expected);
    (!skip).then_some(value)
}

#[inline]
fn status_of_state(hash: u64, state: &CompileState) -> PipelineStatus {
    match state {
        CompileState::Working(_) => PipelineStatus::Ready(hash),
        CompileState::Broken => PipelineStatus::Broken,
        #[cfg(target_arch = "wasm32")]
        CompileState::Checking(_) => PipelineStatus::Pending,
        #[cfg(not(target_arch = "wasm32"))]
        CompileState::Checking => PipelineStatus::Pending,
    }
}

impl super::Renderer {
    /// Registers custom [`ShaderSpec`]s to compile ahead of first display (off-thread on native,
    /// async WebGPU error scopes or synchronous WebGL2 compilation on `wasm32`).
    pub fn set_prewarm_shaders(&mut self, specs: impl IntoIterator<Item = ShaderSpec>) {
        self.element_shader_worker.set_prewarm_specs(specs);
    }

    /// Custom [`ShaderSpec`]s registered for prewarming ([`Self::set_prewarm_shaders`]).
    pub fn prewarm_shaders(&self) -> &[ShaderSpec] {
        self.element_shader_worker.prewarm_specs()
    }

    #[inline]
    fn is_element_shader_host_lost(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.is_host_lost_or_terminal_failed()
        }
        #[cfg(target_arch = "wasm32")]
        {
            self.host_hooks.as_ref().is_some_and(|h| h.is_lost())
        }
    }

    /// Immediately schedules or compiles `spec` for this renderer's current layer format so it is
    /// ready in the shared per-device pipeline cache before first display. On native this queues
    /// a low-priority off-thread compile; on `wasm32` this starts browser WebGPU async validation
    /// (waking `uber_check_wake` on settlement) or compiles synchronously on WebGL2. No-op when
    /// already cached, broken, in-flight, or lost.
    pub fn prewarm_shader(&mut self, device: &rune_gpu::Device, spec: &ShaderSpec) {
        hooks::register_element_shader_render();
        crate::register_wgsl_compiler();
        if self.is_element_shader_host_lost() {
            return;
        }
        let layer_fmt = self.layer_format();
        #[cfg(not(target_arch = "wasm32"))]
        {
            let cache = self
                .layers
                .element_shaders
                .get_or_insert_with(|| Cache::new(device, layer_fmt));
            cache.prewarm_pipeline(
                device,
                spec,
                &mut self.element_shader_worker,
                self.frame_wake.as_ref(),
            );
        }
        #[cfg(target_arch = "wasm32")]
        {
            let wake = self.uber_check_wake.clone();
            let cache = self
                .layers
                .element_shaders
                .get_or_insert_with(|| Cache::new(device, layer_fmt));
            match cache.prepare_pipeline_status(device, spec, &wake) {
                PipelineStatus::Ready(_) | PipelineStatus::Pending | PipelineStatus::Broken => {}
            }
        }
    }

    /// Post-first-frame hook called by `warm_effects` (and overlay / web startup prewarming):
    /// dispatches registered custom `ShaderSpec`s once per active `layer_format()`.
    #[inline]
    pub fn warm_element_shaders(&mut self, device: &rune_gpu::Device) {
        if let Some(h) = hooks::get() {
            (h.warm_element_shaders)(self, device);
        }
    }

    pub(crate) fn warm_element_shaders_impl(&mut self, device: &rune_gpu::Device) {
        if self.is_element_shader_host_lost() {
            return;
        }
        let layer_fmt = self.layer_format();
        let batch = self.element_shader_worker.take_prewarm_batch_for(layer_fmt);
        if batch.is_empty() {
            return;
        }
        #[cfg(target_arch = "wasm32")]
        {
            for spec in &batch {
                self.prewarm_shader(device, spec);
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let cache = self
                .layers
                .element_shaders
                .get_or_insert_with(|| Cache::new(device, layer_fmt));
            for spec in &batch {
                cache.prewarm_pipeline(
                    device,
                    spec,
                    &mut self.element_shader_worker,
                    self.frame_wake.as_ref(),
                );
            }
        }
    }

    /// Forces synchronous custom `El::shader` compilation/waiting on this renderer for the
    /// upcoming frame (used when a live window has pending `tx.capture_frame` screenshots).
    #[inline]
    pub fn set_sync_element_shaders(&mut self, sync: bool) {
        if sync {
            hooks::register_element_shader_render();
        }
        self.layers.sync_element_shaders = sync;
    }

    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub fn wait_element_shaders(&mut self) {
        self.element_shader_worker.wait_all();
        if let Some(cache) = &mut self.layers.element_shaders {
            let _ = cache.poll_worker(&mut self.element_shader_worker);
        }
    }
}

pub fn compile_pipeline_checked(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    spec: &ShaderSpec,
) -> Result<rune_gpu::RenderPipeline, String> {
    let (pipeline, errors) = rune_gpu::health::with_error_scopes(device, || {
        build_pipeline(device, pipeline_layout, format, spec)
    });
    if let Some(err) = errors.internal.or(errors.memory).or(errors.validation) {
        Err(err.to_string())
    } else {
        Ok(pipeline)
    }
}

fn compile_pipeline_sync(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    spec: &ShaderSpec,
) -> CompileState {
    match compile_pipeline_checked(device, pipeline_layout, format, spec) {
        Ok(pipeline) => CompileState::Working(pipeline),
        Err(why) => {
            report_compile_error(&why);
            CompileState::Broken
        }
    }
}

#[cfg(target_arch = "wasm32")]
fn compile_pipeline_web(
    device: &rune_gpu::Device,
    pipeline_layout: &rune_gpu::PipelineLayout,
    format: rune_gpu::TextureFormat,
    spec: &ShaderSpec,
    wake: &super::shader_check::WakeSlot,
    device_cache: Option<super::pipelines::cache::WeakCache>,
) -> CompileState {
    if let Some(scopes) = crate::host::push_web_scopes(device) {
        let pipeline = build_pipeline(device, pipeline_layout, format, spec);
        let answer = super::shader_check::pop_scope_answer(scopes, wake);
        return CompileState::Checking(Box::new(CheckingState { pipeline, answer, device_cache }));
    }
    drop(device_cache);
    compile_pipeline_sync(device, pipeline_layout, format, spec)
}

#[cold]
#[inline(never)]
fn report_compile_error(why: &str) {
    let msg = ["element shader failed to compile (", why, "); drawing element unshaded"].concat();
    #[cfg(target_arch = "wasm32")]
    web_sys::console::error_1(&["rune: ", &msg].concat().into());
    #[cfg(not(target_arch = "wasm32"))]
    rune_core::eprintln_lossy!("rune: {msg}");
    use rune_core::diagnostic::{DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, emit};
    emit(DiagnosticSubsystem::Shader, DiagnosticSeverity::Error, DiagnosticCode::ShaderElementFailed, None, &msg);
}

#[cfg(test)]
mod tests;
