//! GPU pipeline cache, uniform ABI, background compilation worker, and offscreen scratch pass for
//! per-element custom WGSL fragment shaders (`El::shader`).
use std::mem::size_of;



pub mod abi;
pub mod worker;

pub use abi::{ELEMENT_SHADER_PRELUDE_WGSL, MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, ShaderSpec};
pub use abi::{ElementShaderDraw, LAYER_SHADER_PARAM, MAX_SHADER_PIPELINES};
pub use worker::CompileWorker;

use abi::{UniformBlock, build_base, build_pipeline};


#[cfg(target_arch = "wasm32")]
pub struct CheckingState {
    pub pipeline: wgpu::RenderPipeline,
    pub answer: super::shader_check::Answer,
    pub device_cache: Option<super::pipelines::cache::WeakCache>,
}

pub enum CompileState {
    Working(wgpu::RenderPipeline),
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
    assert!(size_of::<CompileState>() <= size_of::<wgpu::RenderPipeline>() + 8);
    assert!(size_of::<CacheEntry>() <= 40);
};

/// Bounded LRU pipeline cache for custom per-element WGSL fragment shaders.
pub struct Cache {
    pub format: wgpu::TextureFormat,
    pub bind_layout: wgpu::BindGroupLayout,
    pub pipeline_layout: wgpu::PipelineLayout,
    pub sampler: wgpu::Sampler,
    pub entries: Vec<CacheEntry>,
    pub stamp: u64,
}

impl Cache {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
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
            entries: Vec::new(),
            stamp: 0,
        }
    }

    fn upsert_local(&mut self, hash: u64, stamp: u64, state: CompileState) {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.hash == hash) {
            existing.last_used = stamp;
            existing.state = state;
            return;
        }
        if self.entries.len() >= MAX_SHADER_PIPELINES {
            let victim = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !is_checking_state(&e.state))
                .min_by_key(|(_, e)| e.last_used)
                .or_else(|| self.entries.iter().enumerate().min_by_key(|(_, e)| e.last_used))
                .map(|(i, _)| i);
            if let Some(oldest) = victim {
                self.entries.swap_remove(oldest);
            }
        }
        self.entries.push(CacheEntry { hash, last_used: stamp, state });
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn compile_sync_and_store(
        &mut self,
        device: &wgpu::Device,
        spec: &ShaderSpec,
        device_cache: Option<&super::pipelines::cache::DevicePipelineCache>,
        key: super::pipelines::cache::ElementShaderPipelineKey,
        stamp: u64,
    ) -> Option<u64> {
        let state = compile_pipeline_sync(device, &self.pipeline_layout, self.format, spec);
        let ok = if let CompileState::Working(ref pipeline) = state {
            if let Some(c) = device_cache {
                c.put_element_shader_pipeline(key, pipeline.clone());
            }
            true
        } else {
            false
        };
        self.upsert_local(key.content_hash, stamp, state);
        ok.then_some(key.content_hash)
    }

    /// Compiles or retrieves the cached pipeline for `spec` (synchronously on native when called
    /// without a background worker, or via browser WebGPU async error scopes on `wasm32`). Returns
    /// `Some(content_hash)` when validated and ready to encode, or `None` if compilation failed or
    /// is still pending (in which case the element draws unshaded).
    #[cfg_attr(all(not(target_arch = "wasm32"), not(any(test, feature = "test-hooks"))), allow(dead_code))]
    pub fn prepare_pipeline(
        &mut self,
        device: &wgpu::Device,
        spec: &ShaderSpec,
        #[cfg(target_arch = "wasm32")] wake: &super::shader_check::WakeSlot,
    ) -> Option<u64> {
        #[cfg(target_arch = "wasm32")]
        let _ = self.poll_checks();
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let hash = spec.content_hash();

        if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
            entry.last_used = stamp;
            return matches!(entry.state, CompileState::Working(_)).then_some(hash);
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
            return Some(hash);
        }

        #[cfg(target_arch = "wasm32")]
        {
            let weak_cache = device_cache.as_ref().map(super::pipelines::cache::CacheHandle::downgrade);
            let state = compile_pipeline_web(device, &self.pipeline_layout, self.format, spec, wake, weak_cache);
            let ok = if let CompileState::Working(ref pipeline) = state {
                if let Some(c) = &device_cache {
                    c.put_element_shader_pipeline(key, pipeline.clone());
                }
                true
            } else {
                false
            };
            self.upsert_local(hash, stamp, state);
            ok.then_some(hash)
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            self.compile_sync_and_store(device, spec, device_cache.as_deref(), key, stamp)
        }
    }

    /// Native non-blocking path for live window frames: returns a cached pipeline immediately or
    /// dispatches compilation onto `worker` (deduplicated by `(content_hash, format)`), returning
    /// `None` so this frame draws unshaded and `wake.notify()` requests a redraw once settled.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prepare_pipeline_async(
        &mut self,
        device: &wgpu::Device,
        spec: &ShaderSpec,
        worker: &mut CompileWorker,
        wake: &std::sync::Arc<rune_core::live::Wake>,
    ) -> Option<u64> {
        let _ = self.poll_worker(worker);
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let hash = spec.content_hash();

        if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
            entry.last_used = stamp;
            return matches!(entry.state, CompileState::Working(_)).then_some(hash);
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
            return Some(hash);
        }

        let weak_cache = device_cache.as_ref().map(super::pipelines::cache::CacheHandle::downgrade);
        match worker.enqueue_demand(key, device, &self.pipeline_layout, spec, weak_cache, wake) {
            worker::EnqueueStatus::Ready => {
                let _ = self.poll_worker(worker);
                self.entries
                    .iter_mut()
                    .find(|e| e.hash == hash)
                    .and_then(|e| {
                        e.last_used = stamp;
                        matches!(e.state, CompileState::Working(_)).then_some(hash)
                    })
            }
            worker::EnqueueStatus::Pending => {
                self.upsert_local(hash, stamp, CompileState::Checking);
                None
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
        device: &wgpu::Device,
        spec: &ShaderSpec,
        worker: &mut CompileWorker,
    ) -> Option<u64> {
        let _ = self.poll_worker(worker);
        self.stamp = self.stamp.wrapping_add(1);
        let stamp = self.stamp;
        let hash = spec.content_hash();

        if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
            entry.last_used = stamp;
            match entry.state {
                CompileState::Working(_) => return Some(hash),
                CompileState::Broken => return None,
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
            return Some(hash);
        }

        match worker.wait_for(key) {
            worker::WaitOutcome::Settled => {
                let _ = self.poll_worker(worker);
                if let Some(entry) = self.entries.iter_mut().find(|e| e.hash == hash) {
                    entry.last_used = stamp;
                    return match entry.state {
                        CompileState::Working(_) => Some(hash),
                        CompileState::Broken => None,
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
                    return Some(hash);
                }
            }
            worker::WaitOutcome::CompileLocally | worker::WaitOutcome::NotTracked => {}
        }

        self.compile_sync_and_store(device, spec, device_cache.as_deref(), key, stamp)
    }

    /// Queues `spec` for speculative low-priority background compilation without marking it as a
    /// visible `Checking` entry.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn prewarm_pipeline(
        &mut self,
        device: &wgpu::Device,
        spec: &ShaderSpec,
        worker: &mut CompileWorker,
    ) {
        let _ = self.poll_worker(worker);
        let hash = spec.content_hash();
        if self.entries.iter().any(|e| e.hash == hash) {
            return;
        }
        let device_cache = super::pipelines::cache::for_device(device);
        let key = super::pipelines::cache::ElementShaderPipelineKey {
            content_hash: hash,
            format: self.format,
        };
        if device_cache
            .as_ref()
            .and_then(|c| c.get_element_shader_pipeline(key))
            .is_some()
        {
            return;
        }
        let weak_cache = device_cache.as_ref().map(super::pipelines::cache::CacheHandle::downgrade);
        let _ = worker.enqueue_prewarm(key, device, &self.pipeline_layout, spec, weak_cache);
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
            self.stamp = self.stamp.wrapping_add(1);
            let stamp = self.stamp;
            match job.outcome {
                Ok(pipeline) => {
                    self.upsert_local(hash, stamp, CompileState::Working(pipeline));
                    settled = true;
                }
                Err(why) => {
                    report_compile_error(&why);
                    self.upsert_local(hash, stamp, CompileState::Broken);
                    settled = true;
                }
            }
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

    /// Allocates an offscreen input texture and uniform buffer matching `size` (the owning layer
    /// target's bucket size).
    pub fn scratch(&self, device: &wgpu::Device, size: wgpu::Extent3d) -> Scratch {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("element shader input"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: self.format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("element shader uniforms"),
            size: size_of::<UniformBlock>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("element shader bind group"),
            layout: &self.bind_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: uniforms.as_entire_binding(),
                },
            ],
        });
        Scratch {
            texture,
            view,
            uniforms,
            bind_group,
            pipeline_hash: None,
            size: [0.0; 2],
            last_key: None,
        }
    }

    /// Runs the compiled fragment shader reading `scratch.texture` (`t_src`) and writing into
    /// `destination` (the layer's composite target).
    pub fn encode(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        scratch: &Scratch,
        destination: &wgpu::TextureView,
    ) {
        let Some(hash) = scratch.pipeline_hash else { return };
        let Some(CompileState::Working(pipeline)) =
            self.entries.iter().find(|e| e.hash == hash).map(|e| &e.state)
        else {
            return;
        };
        if scratch.size[0] <= 0.0 || scratch.size[1] <= 0.0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("element shader"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: destination,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        pass.set_viewport(0.0, 0.0, scratch.size[0], scratch.size[1], 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &scratch.bind_group, &[]);
        pass.draw(0..3, 0..1);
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
    pub fn pipeline(&self, hash: u64) -> Option<&wgpu::RenderPipeline> {
        self.entries.iter().find_map(|e| match &e.state {
            CompileState::Working(p) if e.hash == hash => Some(p),
            _ => None,
        })
    }
}

#[inline]
fn is_checking_state(state: &CompileState) -> bool {
    #[cfg(target_arch = "wasm32")]
    {
        matches!(state, CompileState::Checking(_))
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        matches!(state, CompileState::Checking)
    }
}

/// Per-target input texture and uniform buffer for an active element shader pass.
pub struct Scratch {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub uniforms: wgpu::Buffer,
    pub bind_group: wgpu::BindGroup,
    pub pipeline_hash: Option<u64>,
    pub size: [f32; 2],
    pub last_key: Option<(u64, [u32; 4], bool)>,
}

impl Scratch {
    #[inline]
    pub fn active(&self) -> bool {
        self.pipeline_hash.is_some()
    }

    #[inline]
    pub fn bytes(&self) -> u64 {
        u64::from(self.texture.width())
            * u64::from(self.texture.height())
            * u64::from(self.texture.format().block_copy_size(None).unwrap())
    }

    #[inline]
    pub fn uniform_bytes(&self) -> u64 {
        self.uniforms.size()
    }

    pub fn forget_uniforms(&mut self) {
        self.last_key = None;
    }

    pub fn prepare(
        &mut self,
        staging: &rune_staging::Staging,
        draw: &ElementShaderDraw,
        pipeline_hash: u64,
        layer_rect: [f32; 4],
        srgb_blend: bool,
    ) {
        self.pipeline_hash = Some(pipeline_hash);
        self.size = [layer_rect[2], layer_rect[3]];
        let key = (draw.state_hash, layer_rect.map(f32::to_bits), srgb_blend);
        if self.last_key == Some(key) {
            return;
        }
        let block = draw.uniform_block(layer_rect, srgb_blend);
        staging.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&block));
        self.last_key = Some(key);
    }
}

impl super::Renderer {
    /// Registers custom [`ShaderSpec`]s to compile in the background after this renderer's first
    /// frame completes (alongside [`Self::set_prewarm_effects`]), so their pipelines are already
    /// cached before first display. Ignored on `wasm32`.
    pub fn set_prewarm_shaders(&mut self, specs: impl IntoIterator<Item = ShaderSpec>) {
        self.element_shader_worker.set_prewarm_specs(specs);
    }

    /// Custom [`ShaderSpec`]s registered for background prewarming ([`Self::set_prewarm_shaders`]).
    pub fn prewarm_shaders(&self) -> &[ShaderSpec] {
        self.element_shader_worker.prewarm_specs()
    }

    /// Immediately schedules `spec` for low-priority off-thread compilation for this renderer's
    /// current layer format so it is ready in the shared per-device pipeline cache before first
    /// display. No-op when already cached, broken, in-flight, lost, or on `wasm32`.
    pub fn prewarm_shader(&mut self, device: &wgpu::Device, spec: &ShaderSpec) {
        #[cfg(not(target_arch = "wasm32"))]
        {
            if self.is_host_lost_or_terminal_failed() {
                return;
            }
            let layer_fmt = self.layer_format();
            let cache = self
                .layers
                .element_shaders
                .get_or_insert_with(|| Cache::new(device, layer_fmt));
            cache.prewarm_pipeline(device, spec, &mut self.element_shader_worker);
        }
        #[cfg(target_arch = "wasm32")]
        let _ = (device, spec);
    }

    /// Post-first-frame hook called by `warm_effects`: dispatches registered custom `ShaderSpec`s
    /// once per active `layer_format()`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn warm_element_shaders(&mut self, device: &wgpu::Device) {
        let layer_fmt = self.layer_format();
        let batch = self.element_shader_worker.take_prewarm_batch_for(layer_fmt);
        if batch.is_empty() {
            return;
        }
        let cache = self
            .layers
            .element_shaders
            .get_or_insert_with(|| Cache::new(device, layer_fmt));
        for spec in &batch {
            cache.prewarm_pipeline(device, spec, &mut self.element_shader_worker);
        }
    }

    /// Forces synchronous custom `El::shader` compilation/waiting on this renderer for the
    /// upcoming frame (used when a live window has pending `tx.capture_frame` screenshots).
    #[inline]
    pub fn set_sync_element_shaders(&mut self, sync: bool) {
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
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
    spec: &ShaderSpec,
) -> Result<wgpu::RenderPipeline, String> {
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
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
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
    device: &wgpu::Device,
    pipeline_layout: &wgpu::PipelineLayout,
    format: wgpu::TextureFormat,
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
    #[cfg(target_arch = "wasm32")]
    web_sys::console::error_1(
        &["rune: element shader failed to compile (", why, "); drawing element unshaded"].concat().into(),
    );
    #[cfg(not(target_arch = "wasm32"))]
    eprintln!("rune: element shader failed to compile ({why}); drawing element unshaded");
}
