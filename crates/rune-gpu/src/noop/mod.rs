//! Pure-Rust headless `noop` GPU backend (`#![forbid(unsafe_code)]`, zero `wgpu` dependency).
//!
//! Serves two roles:
//! 1. Headless surface-failure, device-loss, and `Staging` readback verification under
//!    `test-gpu-noop` (preserving `window/gpu_surface_tests.rs` deferred-on-poll `destroy()` and
//!    unconfigured surface validation error semantics).
//! 2. Standalone concrete backend for `wasm32-wasip2` (`cfg(direct_noop)`).

#![forbid(unsafe_code)]

pub mod command;
pub mod dispatch;
pub mod resources;
mod texture;

use core::fmt;
use core::future::{Ready, ready};
use core::marker::PhantomData;
use core::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crate::error_hub::{ErrorHub, ErrorScopeGuard, UncapturedErrorHandler};
use crate::types::{
    AdapterInfo, AllocatorReport, Backend, Backends, BufferAddress, BufferDescriptor, BufferSize,
    CommandEncoderDescriptor, CreateSurfaceError, DeviceDescriptor, DeviceKey, DeviceType,
    DisplayHdrInfo, ErrorFilter, ExternalTextureDescriptor, Extent3d,
    Features, InstanceDescriptor, InternalCounters, Label, Limits, MAXIMUM_SUBGROUP_MAX_SIZE,
    MINIMUM_SUBGROUP_MIN_SIZE, NoopBackendOptions, PipelineCacheDescriptor, PollError, PollStatus,
    PollType, PresentationTimestamp, QuerySetDescriptor, RequestAdapterError,
    RequestAdapterOptions, RequestDeviceError, SamplerDescriptor, ShaderModuleDescriptor,
    SubmissionIndex, SurfaceCapabilities, SurfaceConfiguration, SurfaceTarget, SurfaceTargetUnsafe,
    TexelCopyBufferLayout, TexelCopyTextureInfo, TextureDescriptor, TextureFormat,
    TextureFormatFeatures, TextureUsages, TextureViewDescriptor, WgslLanguageFeatures,
};

use command::{
    BindGroupDescriptor, BindGroupLayoutDescriptor, ComputePipelineDescriptor, NoopCommandBuffer,
    NoopCommandEncoder, PipelineLayoutDescriptor, RecordedOp, RenderPipelineDescriptor,
};
use resources::{
    NoopBindGroup, NoopBindGroupLayout, NoopBuffer, NoopComputePipeline, NoopExternalTexture,
    NoopPipelineCache, NoopPipelineLayout, NoopQuerySet, NoopQueueWriteBufferView,
    NoopRenderPipeline, NoopSampler, NoopShaderModule, NoopTexture, NoopTextureView,
};

#[derive(Default)]
pub(crate) struct NoopCounters {
    pub(crate) buffers: Arc<AtomicIsize>,
    pub(crate) textures: Arc<AtomicIsize>,
    pub(crate) texture_views: Arc<AtomicIsize>,
    pub(crate) bind_groups: Arc<AtomicIsize>,
    pub(crate) bind_group_layouts: Arc<AtomicIsize>,
    pub(crate) render_pipelines: Arc<AtomicIsize>,
    pub(crate) compute_pipelines: Arc<AtomicIsize>,
    pub(crate) pipeline_layouts: Arc<AtomicIsize>,
    pub(crate) samplers: Arc<AtomicIsize>,
    pub(crate) shader_modules: Arc<AtomicIsize>,
    pub(crate) query_sets: Arc<AtomicIsize>,
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type NoopThunk = Box<dyn FnOnce() + Send + 'static>;
#[cfg(target_arch = "wasm32")]
pub(crate) type NoopThunk = Box<dyn FnOnce() + 'static>;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) type NoopMapCb = Box<dyn FnOnce(Result<(), crate::types::BufferAsyncError>) + Send + 'static>;
#[cfg(target_arch = "wasm32")]
pub(crate) type NoopMapCb = Box<dyn FnOnce(Result<(), crate::types::BufferAsyncError>) + 'static>;
#[cfg(not(target_arch = "wasm32"))]
type SharedMipmapCache = Arc<crate::mipmap::DeviceMipmapCache>;
#[cfg(target_arch = "wasm32")]
type SharedMipmapCache = std::rc::Rc<crate::mipmap::DeviceMipmapCache>;

pub(crate) enum PendingCallback {
    Map(NoopThunk),
    WorkDone(NoopThunk),
}

pub(crate) struct NoopDeviceInner {
    pub(crate) key: DeviceKey,
    pub(crate) hub: Arc<ErrorHub>,
    pub(crate) features: Features,
    pub(crate) limits: Limits,
    pub(crate) adapter_info: AdapterInfo,
    pub(crate) counters: NoopCounters,
    next_encoder_id: AtomicU64,
    submit_lock: Mutex<()>,
    next_submission: AtomicU64,
    last_submission: AtomicU64,
    pending_callbacks: Mutex<VecDeque<(u64, PendingCallback)>>,
}

impl NoopDeviceInner {
    pub(crate) fn current_submission(&self) -> u64 {
        self.last_submission.load(Ordering::Acquire)
    }

    pub(crate) fn enqueue_callback(&self, cb: PendingCallback) {
        self.enqueue_callback_at(self.current_submission(), cb);
    }

    pub(crate) fn enqueue_callback_at(&self, at: u64, cb: PendingCallback) {
        let mut guard = self
            .pending_callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if guard.back().is_some_and(|(last, _)| *last > at) {
            let pos = guard.iter().rposition(|(stamp, _)| *stamp <= at).map_or(0, |i| i + 1);
            guard.insert(pos, (at, cb));
        } else {
            guard.push_back((at, cb));
        }
    }

    fn drain_callbacks_through(&self, target: u64) {
        let mut drained = Vec::new();
        {
            let mut guard = self
                .pending_callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            while guard.front().is_some_and(|(at, _)| *at <= target) {
                if let Some((_, cb)) = guard.pop_front() {
                    drained.push(cb);
                }
            }
        }
        for cb in drained {
            match cb {
                PendingCallback::Map(f) | PendingCallback::WorkDone(f) => f(),
            }
        }
    }
}

/// Pure-Rust headless GPU instance.
#[derive(Clone, Debug)]
pub struct NoopInstance {
    id: DeviceKey,
    enabled: bool,
    options: NoopBackendOptions,
}
impl PartialEq for NoopInstance {
    fn eq(&self, other: &Self) -> bool { self.id == other.id }
}
impl Eq for NoopInstance {}

impl Default for NoopInstance {
    fn default() -> Self {
        Self {
            id: DeviceKey::next(),
            enabled: true,
            options: NoopBackendOptions::enabled(),
        }
    }
}

impl NoopInstance {
    /// Creates a noop instance from [`InstanceDescriptor`].
    #[must_use]
    pub fn new(desc: InstanceDescriptor) -> Self {
        let enabled = if cfg!(feature = "test-gpu-noop") {
            desc.backend_options.noop.enable || desc.backends == Backends::NOOP
        } else {
            cfg!(all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "test-gpu-noop", all(target_vendor = "apple", not(feature = "metal-backend")), all(target_os = "windows", not(feature = "dx12-backend")), not(any(target_vendor = "apple", target_os = "windows", target_os = "linux", target_os = "android"))))) || desc.backend_options.noop.enable || desc.backends == Backends::NOOP
        };
        Self {
            id: DeviceKey::next(),
            enabled,
            options: desc.backend_options.noop,
        }
    }

    #[must_use]
    pub const fn enabled_backend_features() -> Backends {
        Backends::NOOP
    }

    /// Enumerates the single headless [`NoopAdapter`] when enabled.
    pub fn enumerate_adapters(&self, backends: Backends) -> Ready<Vec<NoopAdapter>> {
        if self.enabled && backends.contains(Backends::NOOP) {
            ready(vec![NoopAdapter::from_options(&self.options)])
        } else {
            ready(Vec::new())
        }
    }

    /// Requests the headless [`NoopAdapter`].
    pub fn request_adapter(
        &self,
        _options: &RequestAdapterOptions<&NoopSurface<'_>>,
    ) -> Ready<Result<NoopAdapter, RequestAdapterError>> {
        if !self.enabled {
            return ready(Err(RequestAdapterError::NotFound {
                active_backends: Backends::empty(),
                requested_backends: Backends::NOOP,
                supported_backends: Backends::NOOP,
                no_fallback_backends: Backends::empty(),
                no_adapter_backends: Backends::empty(),
                incompatible_surface_backends: Backends::empty(),
            }));
        }
        ready(Ok(NoopAdapter::from_options(&self.options)))
    }

    /// Creates a headless surface that accepts creation but refuses configuration.
    pub fn create_surface<'window>(
        &self,
        _target: impl Into<SurfaceTarget<'window>>,
    ) -> Result<NoopSurface<'window>, CreateSurfaceError> {
        Ok(NoopSurface {
            _marker: PhantomData,
        })
    }

    /// Creates a headless surface from raw handles without ever dereferencing them (preserving
    /// `window/gpu_surface_tests.rs` dangling-handle test setup with zero `unsafe` code).
    pub fn create_surface_unsafe(
        &self,
        _target: SurfaceTargetUnsafe,
    ) -> Result<NoopSurface<'static>, CreateSurfaceError> {
        Ok(NoopSurface {
            _marker: PhantomData,
        })
    }

    #[must_use]
    pub fn wgsl_language_features(&self) -> WgslLanguageFeatures {
        WgslLanguageFeatures::empty()
    }

    #[must_use]
    pub fn poll_all(&self, _force_wait: bool) -> bool {
        true
    }
}

/// Pure-Rust headless GPU adapter (`Backend::Noop`, `DeviceType::Cpu`).
#[derive(Clone, Debug)]
pub struct NoopAdapter {
    info: AdapterInfo,
    features: Features,
    limits: Limits,
}

impl NoopAdapter {
    fn from_options(opts: &NoopBackendOptions) -> Self {
        let mut info = AdapterInfo::new(opts.device_type.unwrap_or(DeviceType::Cpu), Backend::Noop);
        info.name = "Rune Noop Adapter".to_owned();
        info.driver = "noop".to_owned();
        info.subgroup_min_size = opts.subgroup_min_size.unwrap_or(MINIMUM_SUBGROUP_MIN_SIZE);
        info.subgroup_max_size = opts.subgroup_max_size.unwrap_or(MAXIMUM_SUBGROUP_MAX_SIZE);
        Self {
            info,
            features: opts.features.unwrap_or_else(Features::empty),
            limits: opts.limits.clone().unwrap_or_else(Limits::defaults),
        }
    }

    #[must_use] pub fn get_info(&self) -> AdapterInfo { self.info.clone() }
    #[must_use] pub fn features(&self) -> Features { self.features }
    #[must_use] pub fn limits(&self) -> Limits { self.limits.clone() }
    #[must_use] pub fn is_surface_supported(&self, _surface: &NoopSurface<'_>) -> bool { false }
    #[must_use] pub fn get_texture_format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        format.guaranteed_format_features(self.features)
    }
    #[must_use] pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        PresentationTimestamp::INVALID_TIMESTAMP
    }

    pub fn request_device(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Ready<Result<(NoopDevice, NoopQueue), RequestDeviceError>> {
        let inner = Arc::new(NoopDeviceInner {
            key: DeviceKey::next(),
            hub: ErrorHub::new(),
            features: desc.required_features,
            limits: desc.required_limits.clone(),
            adapter_info: self.info.clone(),
            counters: NoopCounters::default(),
            next_encoder_id: AtomicU64::new(1),
            submit_lock: Mutex::new(()),
            next_submission: AtomicU64::new(0),
            last_submission: AtomicU64::new(0),
            pending_callbacks: Mutex::new(VecDeque::new()),
        });
        ready(Ok((
            NoopDevice {
                inner: Arc::clone(&inner),
                mipmap_cache: SharedMipmapCache::default(),
            },
            NoopQueue { inner },
        )))
    }
}

/// Pure-Rust headless logical device with [`ErrorHub`] and deferred-on-poll `destroy()`.
#[derive(Clone)]
pub struct NoopDevice {
    pub(crate) inner: Arc<NoopDeviceInner>,
    /// Held outside `NoopDeviceInner` so `NoopRenderPipeline -> Arc<NoopDeviceInner>` never cycles.
    mipmap_cache: SharedMipmapCache,
}

impl fmt::Debug for NoopDevice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoopDevice")
            .field("key", &self.inner.key)
            .field("lost", &self.is_lost())
            .finish()
    }
}

impl PartialEq for NoopDevice {
    fn eq(&self, other: &Self) -> bool {
        self.inner.key == other.inner.key
    }
}
impl Eq for NoopDevice {}

impl core::hash::Hash for NoopDevice {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.inner.key.hash(state);
    }
}

impl NoopDevice {
    #[inline] #[must_use] pub fn key(&self) -> DeviceKey { self.inner.key }
    #[allow(dead_code)]
    #[inline] pub(crate) fn mipmap_cache(&self) -> &crate::mipmap::DeviceMipmapCache { &self.mipmap_cache }
    #[inline] #[must_use] pub fn is_lost(&self) -> bool { self.inner.hub.is_lost() }
    #[inline] #[must_use] pub fn error_gen(&self) -> u64 { self.inner.hub.error_gen() }
    #[must_use] pub fn features(&self) -> Features { self.inner.features }
    #[must_use] pub fn limits(&self) -> Limits { self.inner.limits.clone() }
    #[must_use] pub fn adapter_info(&self) -> AdapterInfo { self.inner.adapter_info.clone() }

    #[must_use]
    pub fn push_error_scope(&self, filter: ErrorFilter) -> ErrorScopeGuard {
        self.inner.hub.push_error_scope(filter)
    }

    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) {
        self.inner.hub.on_uncaptured_error(handler);
    }

    pub fn set_device_lost_callback(
        &self,
        callback: impl FnOnce(crate::types::DeviceLostReason, String) + crate::types::WasmNotSend + 'static,
    ) {
        self.inner.hub.set_device_lost_callback(Box::new(callback));
    }

    /// Marks the device destroyed; the lost callback and `is_lost()` transition occur on the next
    /// [`Self::poll`] (matching `window/gpu_surface_tests.rs`).
    pub fn destroy(&self) {
        self.inner.hub.destroy();
        self.mipmap_cache.destroy();
    }

    pub fn poll(&self, poll_type: PollType) -> Result<PollStatus, PollError> {
        self.inner.hub.fire_pending_destroy_on_poll();
        let last = self.inner.last_submission.load(Ordering::Acquire);
        let (target, status) = match poll_type {
            PollType::Wait { submission_index: Some(idx), .. } => {
                if idx.index > last {
                    return Err(PollError::WrongSubmissionIndex(idx.index, last));
                }
                (idx.index, PollStatus::WaitSucceeded)
            }
            PollType::Wait { submission_index: None, .. } => (last, PollStatus::WaitSucceeded),
            PollType::Poll => (last, PollStatus::QueueEmpty),
        };
        self.inner.drain_callbacks_through(target);
        Ok(status)
    }

    #[must_use]
    pub fn get_internal_counters(&self) -> InternalCounters {
        let c = InternalCounters::default();
        c.hal.buffers.set(self.inner.counters.buffers.load(Ordering::Relaxed));
        c.hal.textures.set(self.inner.counters.textures.load(Ordering::Relaxed));
        c.hal.texture_views.set(self.inner.counters.texture_views.load(Ordering::Relaxed));
        c.hal.bind_groups.set(self.inner.counters.bind_groups.load(Ordering::Relaxed));
        c.hal.bind_group_layouts.set(self.inner.counters.bind_group_layouts.load(Ordering::Relaxed));
        c.hal.render_pipelines.set(self.inner.counters.render_pipelines.load(Ordering::Relaxed));
        c.hal.compute_pipelines.set(self.inner.counters.compute_pipelines.load(Ordering::Relaxed));
        c.hal.pipeline_layouts.set(self.inner.counters.pipeline_layouts.load(Ordering::Relaxed));
        c.hal.samplers.set(self.inner.counters.samplers.load(Ordering::Relaxed));
        c.hal.shader_modules.set(self.inner.counters.shader_modules.load(Ordering::Relaxed));
        c.hal.query_sets.set(self.inner.counters.query_sets.load(Ordering::Relaxed));
        c
    }

    #[must_use]
    pub fn generate_allocator_report(&self) -> Option<AllocatorReport> {
        None
    }

    #[must_use]
    pub fn create_buffer(&self, desc: &BufferDescriptor<Label<'_>>) -> NoopBuffer {
        NoopBuffer::new(&self.inner, desc)
    }

    #[must_use]
    pub fn create_texture(
        &self,
        desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
    ) -> NoopTexture {
        NoopTexture::new(&self.inner, desc)
    }

    #[must_use]
    pub fn create_sampler(&self, _desc: &SamplerDescriptor<Label<'_>>) -> NoopSampler {
        NoopSampler::new(&self.inner)
    }

    #[must_use]
    pub fn create_bind_group_layout(&self, _desc: &BindGroupLayoutDescriptor<'_>) -> NoopBindGroupLayout {
        NoopBindGroupLayout::new(&self.inner)
    }

    #[must_use]
    pub fn create_bind_group(&self, _desc: &BindGroupDescriptor<'_>) -> NoopBindGroup {
        NoopBindGroup::new(&self.inner)
    }

    #[must_use]
    pub fn create_pipeline_layout(&self, _desc: &PipelineLayoutDescriptor<'_>) -> NoopPipelineLayout {
        NoopPipelineLayout::new(&self.inner)
    }

    #[must_use]
    pub fn create_shader_module(&self, _desc: ShaderModuleDescriptor<'_>) -> NoopShaderModule {
        NoopShaderModule::new(&self.inner)
    }

    #[must_use]
    pub fn create_render_pipeline(&self, _desc: &RenderPipelineDescriptor<'_>) -> NoopRenderPipeline {
        NoopRenderPipeline::new(&self.inner)
    }

    #[must_use]
    pub fn create_compute_pipeline(&self, _desc: &ComputePipelineDescriptor<'_>) -> NoopComputePipeline {
        NoopComputePipeline::new(&self.inner)
    }

    #[must_use]
    pub fn create_pipeline_cache(&self, _desc: &PipelineCacheDescriptor<'_>) -> NoopPipelineCache {
        NoopPipelineCache
    }

    #[must_use]
    pub fn create_query_set(&self, desc: &QuerySetDescriptor<Label<'_>>) -> NoopQuerySet {
        NoopQuerySet::new(&self.inner, desc.ty, desc.count)
    }

    #[must_use]
    pub fn create_external_texture(
        &self,
        desc: &ExternalTextureDescriptor<Label<'_>>,
        _planes: &[&NoopTextureView],
    ) -> NoopExternalTexture {
        NoopExternalTexture::new(desc)
    }

    #[must_use]
    pub fn create_command_encoder(&self, _desc: &CommandEncoderDescriptor<Label<'_>>) -> NoopCommandEncoder {
        let id = self.inner.next_encoder_id.fetch_add(1, Ordering::Relaxed);
        NoopCommandEncoder::new(&self.inner, id)
    }

    pub fn start_graphics_debugger_capture(&self) {}

    pub fn stop_graphics_debugger_capture(&self) {}
}

/// Pure-Rust headless command queue executing buffer copies/clears and queuing callbacks.
#[derive(Clone)]
pub struct NoopQueue {
    inner: Arc<NoopDeviceInner>,
}

impl fmt::Debug for NoopQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("NoopQueue")
    }
}

impl NoopQueue {
    pub fn write_buffer(&self, buffer: &NoopBuffer, offset: BufferAddress, data: &[u8]) {
        buffer.write_bytes(offset, data);
    }

    #[must_use]
    pub fn write_buffer_with<'a>(
        &self,
        buffer: &'a NoopBuffer,
        offset: BufferAddress,
        size: BufferSize,
    ) -> Option<NoopQueueWriteBufferView<'a>> {
        if !buffer.is_valid() || buffer.inner.destroyed.load(Ordering::Acquire) {
            return None;
        }
        let len = usize::try_from(size.get()).ok()?;
        if offset.checked_add(size.get())? > buffer.size() {
            return None;
        }
        Some(NoopQueueWriteBufferView::new(buffer, offset, len))
    }

    pub fn write_texture(
        &self,
        texture: TexelCopyTextureInfo<&NoopTexture>,
        data: &[u8],
        data_layout: TexelCopyBufferLayout,
        size: Extent3d,
    ) {
        texture.texture.write_texels(texture.mip_level, texture.origin, data, data_layout, size);
    }

    #[inline]
    pub fn submit<I: IntoIterator<Item = NoopCommandBuffer>>(
        &self,
        command_buffers: I,
    ) -> SubmissionIndex {
        self.submit_vec(command_buffers.into_iter().collect())
    }

    #[inline(never)]
    fn submit_vec(&self, batch: Vec<NoopCommandBuffer>) -> SubmissionIndex {
        if batch.is_empty() {
            return SubmissionIndex::new(self.inner.last_submission.load(Ordering::Acquire));
        }
        let submit_guard = self.inner.submit_lock.lock().unwrap_or_else(|e| e.into_inner());
        let idx = self.inner.next_submission.fetch_add(1, Ordering::AcqRel) + 1;
        let mut deferred_maps = Vec::new();
        let mut work_done = Vec::new();
        let mut deferred_errors = Vec::new();
        for cb in batch {
            for op in cb.ops {
                match op {
                    RecordedOp::CopyBuffer { src, src_offset, dst, dst_offset, size } => {
                        if !src.is_valid()
                            || !dst.is_valid()
                            || src.inner.destroyed.load(Ordering::Acquire)
                            || dst.inner.destroyed.load(Ordering::Acquire)
                        {
                            continue;
                        }
                        if let (Ok(s), Ok(l)) = (usize::try_from(src_offset), usize::try_from(size)) {
                            let bytes = {
                                let guard = src.inner.data.lock().unwrap_or_else(|e| e.into_inner());
                                if src.inner.destroyed.load(Ordering::Acquire) {
                                    None
                                } else {
                                    s.checked_add(l)
                                        .and_then(|end| guard.get(s..end))
                                        .map(|slice| slice.to_vec())
                                }
                            };
                            if let Some(bytes) = bytes {
                                dst.write_bytes(dst_offset, &bytes);
                            }
                        }
                    }
                    RecordedOp::CopyBufferToTexture { src, layout, dst, mip_level, origin, size } => {
                        if let Err(err) = dst.copy_from_buffer(&src, layout, mip_level, origin, size) {
                            deferred_errors.push(("copy_buffer_to_texture", err));
                        }
                    }
                    RecordedOp::CopyTextureToBuffer { src, mip_level, origin, dst, layout, size } => {
                        if let Err(err) = src.copy_to_buffer(mip_level, origin, &dst, layout, size) {
                            deferred_errors.push(("copy_texture_to_buffer", err));
                        }
                    }
                    RecordedOp::CopyTextureToTexture { src, src_mip, src_origin, dst, dst_mip, dst_origin, size } => {
                        if let Err(err) = src.copy_to_texture(src_mip, src_origin, &dst, dst_mip, dst_origin, size) {
                            deferred_errors.push(("copy_texture_to_texture", err));
                        }
                    }
                    RecordedOp::ClearBuffer { buffer, offset, size } => buffer.clear_bytes(offset, size),
                    RecordedOp::ClearTexture { texture, range } => texture.clear_subresources(&range),
                    RecordedOp::MapOnSubmit { buffer, mode, range, callback } => {
                        deferred_maps.push((buffer, mode, range, callback));
                    }
                }
            }
            work_done.extend(cb.work_done);
        }
        for (buffer, mode, range, callback) in deferred_maps {
            buffer.slice(range).map_async_at(idx, mode, callback);
        }
        for cb in work_done {
            self.inner.enqueue_callback_at(idx, PendingCallback::WorkDone(cb));
        }
        self.inner.last_submission.store(idx, Ordering::Release);
        drop(submit_guard);
        for (op, err) in deferred_errors {
            texture::report_copy_error(&self.inner, op, err);
        }
        SubmissionIndex::new(idx)
    }

    pub fn present(&self, _texture: NoopSurfaceTexture) {}

    #[must_use]
    pub fn get_timestamp_period(&self) -> f32 {
        1.0
    }

    pub fn on_submitted_work_done(&self, callback: impl FnOnce() + crate::types::WasmNotSend + 'static) {
        self.inner
            .enqueue_callback(PendingCallback::WorkDone(Box::new(callback)));
    }
}

/// Result of acquiring the next frame from [`NoopSurface::get_current_texture`].
#[derive(Debug)]
pub enum CurrentSurfaceTexture {
    Success(NoopSurfaceTexture),
    Suboptimal(NoopSurfaceTexture),
    Timeout,
    Occluded,
    Outdated,
    Lost,
    Validation,
}

#[derive(Debug)]
pub struct NoopSurfaceTexture {
    pub texture: NoopTexture,
    pub suboptimal: bool,
}

impl PartialEq for NoopSurfaceTexture { fn eq(&self, o: &Self) -> bool { self.texture == o.texture && self.suboptimal == o.suboptimal } }
impl Eq for NoopSurfaceTexture {}
impl NoopSurfaceTexture {
    /// Returns a whole-image 2D [`NoopTextureView`] for this swapchain image and optional format
    /// override.
    #[inline]
    #[must_use]
    pub fn cached_view(&self, format: Option<TextureFormat>) -> NoopTextureView {
        self.texture.create_view(&TextureViewDescriptor {
            format: format.filter(|&f| f != self.texture.format()),
            ..Default::default()
        })
    }

    #[inline]
    pub fn present(self) {}
}

/// Headless surface that refuses every configuration (matching `wgpu/noop` and
/// `window/gpu_surface_tests.rs`).
#[derive(Debug)]
pub struct NoopSurface<'window> {
    _marker: PhantomData<&'window ()>,
}

impl NoopSurface<'_> {
    #[must_use]
    pub fn get_capabilities(&self, _adapter: &NoopAdapter) -> SurfaceCapabilities {
        SurfaceCapabilities {
            formats: Vec::new(),
            format_capabilities: Vec::new(),
            present_modes: Vec::new(),
            alpha_modes: Vec::new(),
            usages: TextureUsages::empty(),
        }
    }

    #[must_use]
    pub fn get_default_config(
        &self,
        _adapter: &NoopAdapter,
        _width: u32,
        _height: u32,
    ) -> Option<SurfaceConfiguration> {
        None
    }

    #[must_use]
    pub fn display_hdr_info(&self, _adapter: &NoopAdapter) -> DisplayHdrInfo {
        DisplayHdrInfo::default()
    }

    /// Refuses configuration with a validation error on a live device; on a destroyed/lost device,
    /// mirrors `wgpu-core` by returning silently so the subsequent `Device::poll()` delivers
    /// `DeviceLostReason::Destroyed`.
    pub fn configure(&self, device: &NoopDevice, _config: &SurfaceConfiguration) {
        if device.inner.hub.is_destroyed_or_lost() {
            return;
        }
        device
            .inner
            .hub
            .report_validation("In Surface::configure: noop surface does not support presentation");
    }

    /// No-op for facade parity with `WebGpuSurface::unconfigure`.
    pub fn unconfigure(&self) {}

    #[must_use]
    pub const fn take_present_uncommitted(&self) -> bool { false }

    #[must_use]
    pub fn get_current_texture(&self) -> CurrentSurfaceTexture {
        CurrentSurfaceTexture::Validation
    }
}

/// Zero-vtable concrete API facade matching `webgpu::exports` and `wgpu_backend`.
pub mod exports {
    pub use raw_window_handle as rwh;

    /// Single-lifetime `TextureDescriptor<'a>` alias matching `wgpu::TextureDescriptor<'a>`.
    pub type TextureDescriptor<'a> =
        crate::types::TextureDescriptor<crate::types::Label<'a>, &'a [crate::types::TextureFormat]>;

    /// Single-lifetime `ExternalTextureDescriptor<'a>` alias matching `wgpu::ExternalTextureDescriptor<'a>`.
    pub type ExternalTextureDescriptor<'a> =
        crate::types::ExternalTextureDescriptor<crate::types::Label<'a>>;

    /// Single-lifetime `CommandEncoderDescriptor<'a>` alias matching `wgpu::CommandEncoderDescriptor<'a>`.
    pub type CommandEncoderDescriptor<'a> =
        crate::types::CommandEncoderDescriptor<crate::types::Label<'a>>;

    pub use crate::error_hub::{ErrorScopeGuard, UncapturedErrorHandler};
    pub use super::command::{
        BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor, BindingResource,
        BufferBinding, ComputePassDescriptor, ComputePassTimestampWrites,
        ComputePipelineDescriptor, FragmentState, NoopCommandBuffer as CommandBuffer,
        NoopCommandEncoder as CommandEncoder, NoopComputePass as ComputePass,
        NoopRenderPass as RenderPass, PipelineLayoutDescriptor, RenderPassColorAttachment,
        RenderPassDepthStencilAttachment, RenderPassDescriptor, RenderPassTimestampWrites,
        RenderPipelineDescriptor, VertexState,
    };
    pub use super::resources::{
        NoopBindGroup as BindGroup, NoopBindGroupLayout as BindGroupLayout, NoopBuffer as Buffer,
        NoopBufferSlice as BufferSlice, NoopBufferView as BufferView,
        NoopBufferViewMut as BufferViewMut, NoopComputePipeline as ComputePipeline,
        NoopExternalTexture as ExternalTexture, NoopPipelineCache as PipelineCache,
        NoopPipelineLayout as PipelineLayout, NoopQuerySet as QuerySet,
        NoopQueueWriteBufferView as QueueWriteBufferView, NoopRenderPipeline as RenderPipeline,
        NoopSampler as Sampler, NoopShaderModule as ShaderModule, NoopTexture as Texture,
        NoopTextureView as TextureView,
    };
    pub use super::{
        CurrentSurfaceTexture, NoopAdapter as Adapter, NoopDevice as Device,
        NoopInstance as Instance, NoopQueue as Queue, NoopSurface as Surface,
        NoopSurfaceTexture as SurfaceTexture,
    };

    /// Utility helpers matching `wgpu::util`.
    pub mod util {
        use crate::types::{BufferDescriptor, BufferUsages, Label};

        use super::{Buffer, Device};

        #[derive(Clone, Debug)]
        pub struct BufferInitDescriptor<'a> {
            pub label: Label<'a>,
            pub contents: &'a [u8],
            pub usage: BufferUsages,
        }

        pub trait DeviceExt {
            fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer;
        }

        impl DeviceExt for Device {
            fn create_buffer_init(&self, descriptor: &BufferInitDescriptor<'_>) -> Buffer {
                let len = descriptor.contents.len() as u64;
                let padded = (len + 3) & !3;
                let buffer = self.create_buffer(&BufferDescriptor {
                    label: descriptor.label,
                    size: padded,
                    usage: descriptor.usage,
                    mapped_at_creation: true,
                });
                if !buffer.is_valid() {
                    return buffer;
                }
                if padded > 0 {
                    if let Ok(mut view) = buffer.slice(..padded).get_mapped_range_mut() {
                        view[..descriptor.contents.len()].copy_from_slice(descriptor.contents);
                        view[descriptor.contents.len()..].fill(0);
                    }
                }
                buffer.unmap();
                buffer
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod submit_iter_drop_tests {
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    use crate::types::{
        Backends, BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor,
        Extent3d, InstanceDescriptor, Origin3d, RequestAdapterOptions, TexelCopyBufferInfo,
        TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect, TextureDimension,
        TextureFormat, TextureUsages,
    };

    use super::exports;

    #[test]
    fn submit_drops_iterator_before_uncaptured_error_handler() {
        let mut desc = InstanceDescriptor::new_without_display_handle();
        desc.backends = Backends::NOOP;
        desc.backend_options.noop.enable = true;
        let instance = exports::Instance::new(desc);
        let adapter = rune_core::task::block_on(
            instance.request_adapter(&RequestAdapterOptions::default()),
        )
        .expect("noop adapter");
        let (device, queue) =
            rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default()))
                .expect("noop device");

        let lock = Arc::new(Mutex::new(0usize));
        let ran = Arc::new(AtomicBool::new(false));
        let (lock_cb, ran_cb) = (Arc::clone(&lock), Arc::clone(&ran));
        device.on_uncaptured_error(Arc::new(move |_| {
            assert!(
                lock_cb.try_lock().is_ok(),
                "iterator guard must be dropped before uncaptured error handler runs"
            );
            ran_cb.store(true, Ordering::Release);
        }));

        let bc1 = device.create_texture(&exports::TextureDescriptor {
            label: Some("bc1_iter_drop"),
            size: Extent3d { width: 8, height: 8, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Bc1RgbaUnorm,
            usage: TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let src = device.create_buffer(&BufferDescriptor {
            label: Some("bc1_iter_drop_src"),
            size: 16,
            usage: BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
        enc.copy_buffer_to_texture(
            TexelCopyBufferInfo { buffer: &src, layout: TexelCopyBufferLayout::default() },
            TexelCopyTextureInfo {
                texture: &bc1,
                mip_level: 0,
                origin: Origin3d { x: 2, y: 0, z: 0 },
                aspect: TextureAspect::All,
            },
            Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        );
        let mut guard = lock.lock().unwrap();
        let mut pending = vec![enc.finish()];
        let idx = queue.submit(core::iter::from_fn(move || {
            *guard += 1;
            pending.pop()
        }));
        assert_eq!(idx.index, 1);
        assert!(ran.load(Ordering::Acquire));
    }
}