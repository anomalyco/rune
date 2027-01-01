//! Zero-vtable concrete `exports` facade for Rune's native Apple Metal backend.
//!
//! Exposes concrete handles matching `webgpu::exports`, `vulkan::exports`, `dx12::exports`, and
//! `noop::exports` 1:1 (zero `wgpu::custom::Dispatch*` vtables), plus first-class Apple interop:
//! - [`Device::raw_metal_device`]
//! - [`Device::texture_from_metal`]
//! - [`Device::texture_from_iosurface`] (one-call `-[MTLDevice newTextureWithDescriptor:iosurface:plane:]`)
//! - [`Device::create_shader_metallib`]
//! - [`Device::current_allocated_size`]
//! - [`Surface::layer`]

#![allow(unsafe_code)]

mod adopt;
pub mod command;
mod pipeline_direct;
pub mod resources;
pub mod surface;

#[cfg(not(feature = "test-gpu-noop"))]
pub use surface::MetalSurfaceLease;
pub use surface::{CurrentSurfaceTexture, Queue, Surface, SurfaceTexture, util};

use core::ffi::c_void;
use core::fmt;
use core::future::{Ready, ready};
use core::sync::atomic::{AtomicBool, Ordering};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, OnceLock};

use rune_alloc::SmallBuf;
use rune_objc::Retained;
use rune_objc::metal::{MTLDevice, MTLPixelFormat, MTLTexture};

pub use raw_window_handle as rwh;

pub use crate::error_hub::{ErrorScopeGuard, UncapturedErrorHandler};
use crate::types::{
    AdapterInfo, AllocatorReport, Backends, BufferDescriptor, CreateSurfaceError, DeviceDescriptor, DeviceKey, ErrorFilter,
    ExternalTextureParams, Features, InstanceDescriptor,
    InternalCounters, Label, Limits, PipelineCacheDescriptor, PollError, PollStatus, PollType,
    PresentationTimestamp, QuerySetDescriptor, RequestAdapterError,
    RequestAdapterOptions, RequestDeviceError, SamplerDescriptor, ShaderModuleDescriptor,
    SurfaceTarget, SurfaceTargetUnsafe, TextureFormat, TextureFormatFeatures,
    WgslLanguageFeatures,
};

use super::cache::PipelineCache as RawPipelineCache;
use super::device::MetalDevice;
use super::encode::MetalEncoder;
use super::layout::{BindGroupLayout as RawBindGroupLayout, PipelineLayout as RawPipelineLayout};
use super::query::QuerySet as RawQuerySet;
use super::resource::{MetalBuffer, MetalSampler, MetalTexture};
use super::shader::ShaderModule as RawShaderModule;
use super::surface::MetalSurface;
use super::{MetalAdapter, Owner};

pub use command::{
    BindGroupDescriptor, BindGroupEntry, BindGroupLayoutDescriptor, BindingResource, BufferBinding,
    CommandBuffer, CommandEncoder, ComputePass, ComputePassDescriptor, ComputePassTimestampWrites,
    ComputePipelineDescriptor, FragmentState, PipelineLayoutDescriptor, RenderPass,
    RenderPassColorAttachment, RenderPassDepthStencilAttachment, RenderPassDescriptor,
    RenderPassTimestampWrites, RenderPipelineDescriptor, VertexState,
};
use resources::MetalMapState;
pub use resources::{
    BindGroup, BindGroupLayout, Buffer, BufferSlice, BufferView, BufferViewMut, ComputePipeline,
    ExternalTexture, PipelineCache, PipelineLayout, QuerySet, QueueWriteBufferView,
    RenderPipeline, Sampler, ShaderModule, Texture, TextureView,
};

/// Single-lifetime `TextureDescriptor<'a>` alias matching `wgpu::TextureDescriptor<'a>`.
pub type TextureDescriptor<'a> =
    crate::types::TextureDescriptor<crate::types::Label<'a>, &'a [crate::types::TextureFormat]>;

/// Single-lifetime `ExternalTextureDescriptor<'a>` alias matching `wgpu::ExternalTextureDescriptor<'a>`.
pub type ExternalTextureDescriptor<'a> =
    crate::types::ExternalTextureDescriptor<crate::types::Label<'a>>;

/// Single-lifetime `CommandEncoderDescriptor<'a>` alias matching `wgpu::CommandEncoderDescriptor<'a>`.
pub type CommandEncoderDescriptor<'a> =
    crate::types::CommandEncoderDescriptor<crate::types::Label<'a>>;

#[derive(Clone, Debug)]
pub struct Instance {
    id: DeviceKey,
    backends: Backends,
}
impl PartialEq for Instance {
    fn eq(&self, other: &Self) -> bool { self.id == other.id }
}
impl Eq for Instance {}

impl Default for Instance {
    fn default() -> Self {
        Self { id: DeviceKey::next(), backends: Backends::METAL }
    }
}

impl Instance {
    #[must_use]
    pub fn new(desc: InstanceDescriptor) -> Self {
        super::init_direct_hooks();
        Self { id: DeviceKey::next(), backends: desc.backends }
    }

    #[must_use]
    pub const fn enabled_backend_features() -> Backends {
        Backends::METAL
    }

    pub fn enumerate_adapters(&self, backends: Backends) -> Ready<Vec<Adapter>> {
        if !(self.backends & backends).contains(Backends::METAL) {
            return ready(Vec::new());
        }
        ready(
            super::devices()
                .into_iter()
                .map(|dev| Adapter(Arc::new(MetalAdapter::new(dev))))
                .collect(),
        )
    }

    pub fn request_adapter(
        &self,
        options: &RequestAdapterOptions<&Surface<'_>>,
    ) -> Ready<Result<Adapter, RequestAdapterError>> {
        if !self.backends.contains(Backends::METAL) || options.force_fallback_adapter {
            return ready(Err(RequestAdapterError::NotFound {
                active_backends: self.backends & Backends::METAL,
                requested_backends: self.backends,
                supported_backends: Backends::METAL,
                no_fallback_backends: if options.force_fallback_adapter { Backends::METAL } else { Backends::empty() },
                no_adapter_backends: Backends::empty(),
                incompatible_surface_backends: Backends::empty(),
            }));
        }
        let devices = super::devices();
        let defer_intel_macos = devices.len() > 1 && super::defer_intel_macos();
        let Some(dev) = super::preferred(devices, options.power_preference, defer_intel_macos) else {
            return ready(Err(RequestAdapterError::NotFound {
                active_backends: Backends::METAL,
                requested_backends: Backends::METAL,
                supported_backends: Backends::METAL,
                no_fallback_backends: Backends::empty(),
                no_adapter_backends: Backends::METAL,
                incompatible_surface_backends: Backends::empty(),
            }));
        };
        ready(Ok(Adapter(Arc::new(MetalAdapter::new(dev)))))
    }

    pub fn create_surface<'window>(
        &self,
        target: impl Into<SurfaceTarget<'window>>,
    ) -> Result<Surface<'window>, CreateSurfaceError> {
        let owned_target = target.into();
        let handle = match &owned_target {
            SurfaceTarget::DisplayAndWindow(w) => w
                .window_handle()
                .map_err(|e| CreateSurfaceError::from_message(e.to_string()))?
                .as_raw(),
            SurfaceTarget::Window(w) => w
                .window_handle()
                .map_err(|e| CreateSurfaceError::from_message(e.to_string()))?
                .as_raw(),
        };
        // SAFETY: `handle` is borrowed from `owned_target`, which is retained inside
        // `Surface<'window>` and dropped strictly AFTER `MetalSurface`.
        let raw = unsafe {
            Self::create_surface_from_raw(SurfaceTargetUnsafe::RawHandle {
                raw_display_handle: None,
                raw_window_handle: handle,
            })
        }?;
        Ok(Surface {
            raw: std::sync::Arc::new(raw),
            bound: std::sync::Arc::new(std::sync::Mutex::new(None)),
            _target: Some(owned_target),
        })
    }

    /// # Safety
    /// `target` must contain a valid live `CALayer`, AppKit `NSView`, or UIKit `UIView` handle.
    pub unsafe fn create_surface_unsafe(
        &self,
        target: SurfaceTargetUnsafe,
    ) -> Result<Surface<'static>, CreateSurfaceError> {
        // SAFETY: caller upholds target handle validity and lifetime.
        let raw = unsafe { Self::create_surface_from_raw(target) }?;
        Ok(Surface {
            raw: std::sync::Arc::new(raw),
            bound: std::sync::Arc::new(std::sync::Mutex::new(None)),
            _target: None,
        })
    }

    unsafe fn create_surface_from_raw(
        target: SurfaceTargetUnsafe,
    ) -> Result<MetalSurface, CreateSurfaceError> {
        let layer = match target {
            SurfaceTargetUnsafe::CoreAnimationLayer(ptr) => {
                let Some(nn) = NonNull::new(ptr) else {
                    return Err(CreateSurfaceError::from_message("null CAMetalLayer pointer"));
                };
                // SAFETY: caller guarantees `nn` points to a live `CALayer` / `CAMetalLayer`.
                unsafe { super::surface::raw_layer::from_ca_layer(nn) }
            }
            SurfaceTargetUnsafe::RawHandle {
                raw_window_handle: raw_window_handle::RawWindowHandle::AppKit(h),
                ..
            } => {
                // SAFETY: caller guarantees `ns_view` is a live AppKit `NSView` on the main thread.
                unsafe { super::surface::raw_layer::from_ns_view(h.ns_view) }
            }
            SurfaceTargetUnsafe::RawHandle {
                raw_window_handle: raw_window_handle::RawWindowHandle::UiKit(h),
                ..
            } => {
                // SAFETY: caller guarantees `ui_view` is a live UIKit `UIView`.
                unsafe { super::surface::raw_layer::from_ui_view(h.ui_view) }
            }
            _ => {
                return Err(CreateSurfaceError::from_message(
                    "Metal surface requires an AppKit NSView, UIKit UIView, or CALayer",
                ));
            }
        };
        Ok(super::surface::from_layer_direct(layer))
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

#[derive(Clone)]
pub struct Adapter(Arc<MetalAdapter>);

impl fmt::Debug for Adapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportAdapter")
            .field("name", &self.0.device.name().to_string())
            .finish()
    }
}

impl Adapter {
    #[must_use] pub fn get_info(&self) -> AdapterInfo { super::info(&self.0.device) }
    #[must_use] pub fn features(&self) -> Features { self.0.features }
    #[must_use] pub fn limits(&self) -> Limits { super::limits(&self.0.device, self.0.caps) }
    #[must_use] pub fn is_surface_supported(&self, _surface: &Surface<'_>) -> bool { true }
    #[must_use] pub fn get_texture_format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        format.guaranteed_format_features(self.features())
    }
    #[must_use] pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        PresentationTimestamp(super::query::presentation_timestamp().0)
    }
    #[must_use] pub const fn drm_node_ids(&self) -> Option<crate::types::DrmNodeIds> { None }

    pub fn request_device(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Ready<Result<(Device, Queue), RequestDeviceError>> {
        match super::device::new(self.0.device.clone(), self.0.caps, self.0.features, desc) {
            Ok((dev, queue)) => {
                ready(Ok((Device(Arc::new(dev), Arc::default()), Queue(Arc::new(queue)))))
            }
            Err(err) => ready(Err(RequestDeviceError::from_message(err.to_string()))),
        }
    }
}

const EXPORTS_SCRATCH_POOL_CAP: usize = 8;
const USED_BUFFERS_RETAIN_CAP: usize = 256;

fn clear_and_cap_used_buffers(used: &mut Vec<Arc<MetalMapState>>) {
    used.clear();
    if used.capacity() > USED_BUFFERS_RETAIN_CAP {
        used.shrink_to(USED_BUFFERS_RETAIN_CAP);
    }
}

fn empty_layouts() -> Arc<[Option<BindGroupLayout>]> {
    static EMPTY: OnceLock<Arc<[Option<BindGroupLayout>]>> = OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from([])))
}

/// Shared per-encoder pass lock and tracked-buffer scratch, pooled per [`Device`].
#[derive(Default)]
pub(super) struct ExportsEncoderScratch {
    pub(super) active_pass: AtomicBool,
    pub(super) used_buffers: Mutex<Vec<Arc<MetalMapState>>>,
}

/// Bounded LIFO pool of exclusively owned [`ExportsEncoderScratch`] allocations (strict leaf lock).
#[derive(Default)]
pub(super) struct ExportsScratchPool {
    items: Mutex<Vec<Arc<ExportsEncoderScratch>>>,
    mipmap_cache: crate::mipmap::DeviceMipmapCache,
}

impl ExportsScratchPool {
    #[inline]
    pub(super) fn acquire(&self) -> Arc<ExportsEncoderScratch> {
        let pooled = self.items.lock().unwrap_or_else(|e| e.into_inner()).pop();
        pooled.unwrap_or_default()
    }

    /// Clears `used` and any retained `scratch.used_buffers` outside every mutex, then returns
    /// `scratch` to the pool only when exclusively owned (no live `forget_lifetime()` pass).
    pub(super) fn release(&self, mut scratch: Arc<ExportsEncoderScratch>, mut used: Vec<Arc<MetalMapState>>) {
        clear_and_cap_used_buffers(&mut used);
        let Some(inner) = Arc::get_mut(&mut scratch) else {
            return;
        };
        inner.active_pass.store(false, Ordering::Release);
        {
            let slot = inner.used_buffers.get_mut().unwrap_or_else(|e| e.into_inner());
            clear_and_cap_used_buffers(slot);
            if used.capacity() > slot.capacity() {
                core::mem::swap(slot, &mut used);
            }
        }
        inner.used_buffers.clear_poison();
        drop(used);
        let overflow = {
            let mut items = self.items.lock().unwrap_or_else(|e| e.into_inner());
            if items.len() < EXPORTS_SCRATCH_POOL_CAP {
                items.push(scratch);
                None
            } else {
                Some(scratch)
            }
        };
        drop(overflow);
    }

    /// Called only from `Device::destroy()`; marks `mipmap_cache` destroyed.
    pub(super) fn clear(&self) {
        let drained = core::mem::take(&mut *self.items.lock().unwrap_or_else(|e| e.into_inner()));
        drop(drained);
        self.mipmap_cache.destroy();
    }
}

#[cfg(not(feature = "test-gpu-noop"))]
#[inline] pub(crate) fn sampler_is_valid(sampler: &resources::Sampler) -> bool { sampler.raw.raw.raw.is_some() }

/// Zero-vtable concrete Apple Metal logical device.
#[derive(Clone)]
pub struct Device(pub(super) Arc<MetalDevice>, Arc<ExportsScratchPool>);

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetalExportDevice")
            .field("key", &self.key())
            .field("lost", &self.is_lost())
            .finish()
    }
}
impl PartialEq for Device {
    fn eq(&self, other: &Self) -> bool { self.key() == other.key() }
}
impl Eq for Device {}
impl core::hash::Hash for Device {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) { self.key().hash(state); }
}

impl Device {
    #[inline] #[must_use] pub fn key(&self) -> DeviceKey { self.0.shared.key }
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    #[inline] pub(crate) fn mipmap_cache(&self) -> &crate::mipmap::DeviceMipmapCache { &self.1.mipmap_cache }
    #[cfg(not(feature = "test-gpu-noop"))] pub(crate) fn error_hub(&self) -> Arc<crate::error_hub::ErrorHub> { Arc::clone(&self.0.shared.error_hub) }
    #[inline] #[must_use] pub fn is_lost(&self) -> bool { self.0.shared.is_lost() || self.0.shared.error_hub.is_lost() }
    #[inline] #[must_use] pub fn error_gen(&self) -> u64 {
        self.0.shared.error_gen.load(Ordering::Acquire).saturating_add(self.0.shared.error_hub.error_gen())
    }
    #[must_use] pub fn features(&self) -> Features { self.0.features }
    #[must_use] pub fn limits(&self) -> Limits { self.0.limits.clone() }
    #[must_use] pub fn adapter_info(&self) -> AdapterInfo { super::info(&self.0.shared.device) }
    #[must_use] pub fn current_allocated_size(&self) -> Option<u64> { self.0.current_allocated_size() }

    /// Direct typed borrow of the underlying Apple `id<MTLDevice>`.
    #[inline]
    #[must_use]
    pub fn raw_metal_device(&self) -> &MTLDevice {
        &self.0.shared.device
    }

    /// Fallible borrow of the underlying Apple `id<MTLDevice>` (uniform across `direct_metal` and `direct_noop`).
    #[inline]
    #[must_use]
    pub fn try_raw_metal_device(&self) -> Option<&MTLDevice> {
        Some(&self.0.shared.device)
    }

    /// Wraps an externally created `id<MTLTexture>` (e.g. CoreVideo or Mach surface) with an
    /// `owner` keeping its backing memory valid until GPU completion.
    #[must_use]
    pub fn texture_from_metal(
        &self,
        raw: Retained<MTLTexture>,
        desc: &TextureDescriptor<'_>,
        owner: Owner,
    ) -> Texture {
        Texture::new(MetalTexture::from_raw(raw, desc, owner, Some(self.0.shared.clone())))
    }

    /// Zero-copy `IOSurfaceRef` -> `MTLTexture` import via
    /// `-[MTLDevice newTextureWithDescriptor:iosurface:plane:]` without `CVMetalTextureCache`
    /// overhead.
    ///
    /// # Safety
    /// `io_surface` must be a valid non-null `IOSurfaceRef` whose backing store remains immutable
    /// until `owner` drops after all GPU submissions sampling the returned [`Texture`] complete.
    pub unsafe fn texture_from_iosurface(
        &self,
        io_surface: *mut c_void,
        plane: usize,
        metal_format: MTLPixelFormat,
        desc: &TextureDescriptor<'_>,
        owner: Owner,
    ) -> Result<Texture, String> {
        // SAFETY: caller guarantees `io_surface` is a live `IOSurfaceRef` matching `desc`/`plane`.
        let mtl = unsafe {
            new_texture_from_iosurface(
                &self.0.shared.device,
                io_surface,
                plane,
                metal_format,
                desc,
            )
        }?;
        Ok(self.texture_from_metal(mtl, desc, owner))
    }

    /// Loads a precompiled Metal binary library (`.metallib`) directly without `passthrough`.
    pub fn create_shader_metallib(
        &self,
        _label: Label<'_>,
        bytes: &[u8],
        entry_points: &[(&str, [u32; 3])],
    ) -> Result<ShaderModule, String> {
        Ok(ShaderModule {
            raw: Arc::new(RawShaderModule::from_metallib(&self.0.shared, bytes, entry_points)),
        })
    }

    #[must_use]
    pub fn push_error_scope(&self, filter: ErrorFilter) -> ErrorScopeGuard {
        self.0.shared.error_hub.push_error_scope(filter)
    }

    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) {
        self.0.shared.error_hub.on_uncaptured_error(handler);
    }

    pub fn set_device_lost_callback(
        &self,
        cb: impl FnOnce(crate::types::DeviceLostReason, String) + Send + 'static,
    ) {
        self.0.shared.error_hub.set_device_lost_callback(Box::new(cb));
    }

    pub fn destroy(&self) {
        self.0.shared.error_hub.destroy();
        self.1.clear();
    }

    pub fn poll(&self, poll_type: PollType) -> Result<PollStatus, PollError> {
        self.0.shared.error_hub.fire_pending_destroy_on_poll();
        self.0.shared.poll(poll_type.map_index(|s| s.index))
    }

    #[must_use]
    pub fn get_internal_counters(&self) -> InternalCounters {
        let c = InternalCounters::default();
        c.hal.buffers.set(self.0.shared.buffers.load(Ordering::Relaxed));
        c.hal.textures.set(self.0.shared.textures.load(Ordering::Relaxed));
        c.hal.render_pipelines.set(self.0.shared.render_pipelines.load(Ordering::Relaxed));
        c
    }

    #[must_use]
    pub fn generate_allocator_report(&self) -> Option<AllocatorReport> {
        None
    }

    #[must_use]
    pub fn create_buffer(&self, desc: &BufferDescriptor<Label<'_>>) -> Buffer {
        let name = desc.label.unwrap_or("buffer");
        let max = self.0.limits.max_buffer_size;
        if desc.size > max {
            self.0.shared.report(
                ErrorFilter::Validation,
                format!("{name}: buffer size {} exceeds max_buffer_size ({max})", desc.size),
            );
            return Buffer::new(MetalBuffer::invalid(&self.0.shared, desc.size, desc.usage), false);
        }
        if desc.mapped_at_creation && !desc.size.is_multiple_of(crate::types::COPY_BUFFER_ALIGNMENT) {
            self.0.shared.report(
                ErrorFilter::Validation,
                format!(
                    "{name}: mapped_at_creation buffer size {} must be a multiple of {}",
                    desc.size,
                    crate::types::COPY_BUFFER_ALIGNMENT,
                ),
            );
            return Buffer::new(MetalBuffer::invalid(&self.0.shared, desc.size, desc.usage), false);
        }
        let raw = MetalBuffer::new(&self.0.shared, desc.size, desc.usage, desc.label);
        let mapped = desc.mapped_at_creation && raw.store.is_valid();
        Buffer::new(raw, mapped)
    }

    #[must_use]
    pub fn create_texture(&self, desc: &TextureDescriptor<'_>) -> Texture {
        use crate::types::{TextureDimension, TextureUsages};
        if desc.sample_count > 1
            && !desc.format.is_depth_stencil_format()
            && !desc.usage.contains(TextureUsages::RENDER_ATTACHMENT)
        {
            let name = desc.label.unwrap_or("texture");
            self.0.shared.report(
                ErrorFilter::Validation,
                format!("{name}: multisampled {:?} texture requires RENDER_ATTACHMENT usage", desc.format),
            );
            return Texture::new(MetalTexture::invalid(&self.0.shared, desc));
        }
        let texture = MetalTexture::new(&self.0.shared, self.0.features, &self.0.limits, desc);
        let raw = texture.raw.clone();
        if !raw.is_valid() || raw.is_shared() || raw.is_lazy() {
            return Texture::new(texture);
        }
        if raw.format.is_depth_stencil_format() && raw.dimension == TextureDimension::D2 {
            let subs = (0..raw.layers).flat_map(|layer| {
                (0..raw.mips).map(move |mip| crate::lazy_init::Subresource { mip, layer })
            });
            self.0.shared.clear_subresources(&raw, subs);
        } else if raw.sample_count > 1 {
            let can_render_clear = raw.dimension == TextureDimension::D2
                && raw.usage.contains(TextureUsages::RENDER_ATTACHMENT)
                && !raw.format.is_compressed()
                && !raw.format.is_multi_planar_format()
                && raw.format != TextureFormat::Rgb9e5Ufloat;
            if can_render_clear {
                let subs = (0..raw.layers).flat_map(|layer| {
                    (0..raw.mips).map(move |mip| crate::lazy_init::Subresource { mip, layer })
                });
                self.0.shared.clear_subresources(&raw, subs);
            } else {
                let name = desc.label.unwrap_or("texture");
                self.0.shared.report(
                    ErrorFilter::Validation,
                    format!(
                        "{name}: multisampled {:?} texture (sample_count={}) cannot be zero-initialized",
                        raw.format, raw.sample_count,
                    ),
                );
                drop(raw);
                return Texture::new(MetalTexture::invalid(&self.0.shared, desc));
            }
        } else {
            let Some(zeros) = self.0.shared.zeros() else {
                drop(raw);
                return Texture::new(MetalTexture::invalid(&self.0.shared, desc));
            };
            self.0.shared.upload(
                "zero_texture",
                |blit| super::encode::zero_texture(blit, zeros, &raw),
                [raw.clone() as _],
                None,
            );
        }
        Texture::new(texture)
    }

    #[must_use]
    pub fn create_sampler(&self, desc: &SamplerDescriptor<Label<'_>>) -> Sampler {
        Sampler { raw: MetalSampler::new(&self.0.shared, desc) }
    }

    #[must_use]
    pub fn create_bind_group_layout(&self, desc: &BindGroupLayoutDescriptor<'_>) -> BindGroupLayout {
        BindGroupLayout { raw: Arc::new(RawBindGroupLayout::new(&self.0.shared, self.0.features, desc)) }
    }

    #[must_use]
    pub fn create_bind_group(&self, desc: &BindGroupDescriptor<'_>) -> BindGroup {
        pipeline_direct::create_bind_group_direct(&self.0.shared, desc)
    }

    #[must_use]
    pub fn create_pipeline_layout(&self, desc: &PipelineLayoutDescriptor<'_>) -> PipelineLayout {
        let groups: SmallBuf<Option<&RawBindGroupLayout>, 4> = desc
            .bind_group_layouts
            .iter()
            .map(|slot| slot.map(|l| &*l.raw))
            .collect();
        let saved_layouts: Arc<[Option<BindGroupLayout>]> = if desc.bind_group_layouts.is_empty() {
            empty_layouts()
        } else {
            desc.bind_group_layouts.iter().map(|slot| slot.cloned()).collect()
        };
        match groups.with_slice(|gs| RawPipelineLayout::try_from_groups(gs, desc.immediate_size)) {
            Ok(pl) => PipelineLayout { raw: Some(Arc::new(pl)), layouts: saved_layouts },
            Err(msg) => {
                self.0.shared.error_hub.report_validation(msg);
                PipelineLayout { raw: None, layouts: saved_layouts }
            }
        }
    }

    #[must_use]
    pub fn create_shader_module(&self, desc: ShaderModuleDescriptor<'_>) -> ShaderModule {
        ShaderModule { raw: Arc::new(RawShaderModule::new(&self.0.shared, desc, crate::types::ShaderRuntimeChecks::checked())) }
    }

    #[must_use]
    pub fn create_render_pipeline(&self, desc: &RenderPipelineDescriptor<'_>) -> RenderPipeline {
        let layouts = desc.layout.map_or_else(empty_layouts, |pl| Arc::clone(&pl.layouts));
        pipeline_direct::create_render_pipeline_direct(&self.0.shared, desc, layouts)
    }

    #[must_use]
    pub fn create_compute_pipeline(&self, desc: &ComputePipelineDescriptor<'_>) -> ComputePipeline {
        let layouts = desc.layout.map_or_else(empty_layouts, |pl| Arc::clone(&pl.layouts));
        pipeline_direct::create_compute_pipeline_direct(&self.0.shared, desc, layouts)
    }

    /// Creates an empty pipeline cache with no initial serialized bytes.
    ///
    /// Safe for `#![forbid(unsafe_code)]` callers because no caller-supplied bytes reach Metal's
    /// binary archive parser. Reloading persisted bytes remains on [`Self::create_pipeline_cache`].
    #[must_use]
    pub fn create_empty_pipeline_cache(&self, label: Label<'_>) -> PipelineCache {
        let desc = PipelineCacheDescriptor { label, data: None, fallback: true };
        let (cache, _refused) = RawPipelineCache::new(&self.0.shared.device, &desc);
        PipelineCache { raw: Arc::new(cache) }
    }

    /// # Safety
    /// Caller guarantees serialized binary archive bytes come from a trusted source.
    #[must_use]
    pub unsafe fn create_pipeline_cache(&self, desc: &PipelineCacheDescriptor<'_>) -> PipelineCache {
        let (cache, refused) = RawPipelineCache::new(&self.0.shared.device, desc);
        if refused && !desc.fallback {
            let label = desc.label.unwrap_or("PipelineCache");
            self.0.shared.error_hub.report_validation(format!(
                "{label}: the data isn't a cache for this GPU and macOS build"
            ));
        }
        PipelineCache { raw: Arc::new(cache) }
    }

    #[must_use]
    pub fn create_query_set(&self, desc: &QuerySetDescriptor<Label<'_>>) -> QuerySet {
        QuerySet {
            raw: Arc::new(RawQuerySet::new(&self.0.shared, desc)),
            ty: desc.ty,
            count: desc.count,
        }
    }

    #[must_use]
    pub fn create_external_texture(
        &self,
        desc: &ExternalTextureDescriptor<'_>,
        planes: &[&TextureView],
    ) -> ExternalTexture {
        let params = ExternalTextureParams::from_desc(desc);
        let bytes = params.as_bytes();
        let params_label = desc.label.map(|l| format!("{l} params"));
        let params_store = super::resource::BufferRaw::with_bytes(
            &self.0.shared,
            bytes,
            params_label.as_deref(),
        )
        .map(|buf| Arc::new(super::store::Store::new(buf)));
        if params_store.is_none() {
            self.0.shared.report(
                ErrorFilter::OutOfMemory,
                "Metal could not allocate 208-byte external texture params buffer".into(),
            );
        }
        ExternalTexture {
            params,
            planes: planes.iter().copied().cloned().collect(),
            params_store,
        }
    }

    #[must_use]
    pub fn create_command_encoder(&self, desc: &CommandEncoderDescriptor<'_>) -> CommandEncoder {
        CommandEncoder::new(
            self.0.shared.clone(),
            MetalEncoder::new(self.0.shared.clone(), desc.label),
            Arc::clone(&self.1),
        )
    }

    /// # Safety
    /// No-op capture hook for API parity.
    pub unsafe fn start_graphics_debugger_capture(&self) {}
    /// # Safety
    /// No-op capture hook for API parity.
    pub unsafe fn stop_graphics_debugger_capture(&self) {}
}

#[cfg(test)]
mod adopt_tests;
#[cfg(test)]
mod bind_group_tests;
#[cfg(test)]
mod binding_array_tests;
#[cfg(test)]
mod pipeline_direct_tests;
#[cfg(test)]
mod tests;

/// Zero-copy `IOSurfaceRef` -> `MTLTexture` import via
/// `-[MTLDevice newTextureWithDescriptor:iosurface:plane:]` without `CVMetalTextureCache`.
unsafe fn new_texture_from_iosurface(
    device: &MTLDevice,
    io_surface: *mut c_void,
    plane: usize,
    metal_format: MTLPixelFormat,
    desc: &TextureDescriptor<'_>,
) -> Result<Retained<MTLTexture>, String> {
    use rune_objc::metal::{MTLStorageMode, MTLTextureDescriptor, MTLTextureType, MTLTextureUsage};
    if io_surface.is_null() {
        return Err("texture_from_iosurface: null IOSurfaceRef".to_owned());
    }
    if desc.dimension != crate::types::TextureDimension::D2 {
        return Err(format!("texture_from_iosurface: requires TextureDimension::D2, got {:?}", desc.dimension));
    }
    if desc.mip_level_count != 1 {
        return Err(format!("texture_from_iosurface: requires mip_level_count == 1, got {}", desc.mip_level_count));
    }
    if desc.sample_count != 1 {
        return Err(format!("texture_from_iosurface: requires sample_count == 1, got {}", desc.sample_count));
    }
    if desc.size.width == 0 || desc.size.height == 0 || desc.size.depth_or_array_layers != 1 {
        return Err(format!("texture_from_iosurface: invalid 2D single-layer extent {:?}", desc.size));
    }
    if plane >= 3 {
        return Err(format!("texture_from_iosurface: plane index {plane} out of range (0..3)"));
    }
    if metal_format == MTLPixelFormat::Invalid {
        return Err("texture_from_iosurface: MTLPixelFormat::Invalid is not allowed".to_owned());
    }
    let expected_mtl = super::format::try_pixel_format(desc.format);
    let planar_ok = matches!(
        (desc.format, plane, metal_format),
        (TextureFormat::NV12, 0, MTLPixelFormat::R8Unorm)
            | (TextureFormat::NV12, 1, MTLPixelFormat::RG8Unorm)
            | (TextureFormat::P010, 0, MTLPixelFormat::R16Unorm)
            | (TextureFormat::P010, 1, MTLPixelFormat::RG16Unorm)
    );
    let compact_ok = super::format::compact_format_of_mtl(metal_format).is_some()
        && desc.format == TextureFormat::Rgba16Float;
    if !planar_ok && !compact_ok {
        if plane != 0 {
            return Err(format!("texture_from_iosurface: non-zero plane {plane} requires planar format (NV12/P010), got {:?}", desc.format));
        }
        if expected_mtl != Some(metal_format) {
            return Err(format!("texture_from_iosurface: metal_format {metal_format:?} does not match descriptor format {:?}", desc.format));
        }
    }
    let mtl_desc = MTLTextureDescriptor::new();
    mtl_desc.set_texture_type(MTLTextureType::Type2D);
    mtl_desc.set_pixel_format(metal_format);
    // SAFETY: validated non-zero width/height for a single-mip 2D IOSurface plane.
    unsafe {
        mtl_desc.set_width(desc.size.width as usize);
        mtl_desc.set_height(desc.size.height as usize);
        mtl_desc.set_depth(1);
        mtl_desc.set_array_length(1);
        mtl_desc.set_mipmap_level_count(1);
    }
    let mut usage = MTLTextureUsage::Unknown;
    if desc.usage.intersects(crate::types::TextureUsages::TEXTURE_BINDING | crate::types::TextureUsages::STORAGE_BINDING) {
        usage |= MTLTextureUsage::ShaderRead;
    }
    if desc.usage.contains(crate::types::TextureUsages::STORAGE_BINDING) {
        usage |= MTLTextureUsage::ShaderWrite;
    }
    if desc.usage.contains(crate::types::TextureUsages::RENDER_ATTACHMENT) {
        usage |= MTLTextureUsage::RenderTarget;
    }
    if desc.view_formats.iter().any(|&vf| vf != desc.format) {
        usage |= MTLTextureUsage::PixelFormatView;
    }
    mtl_desc.set_usage(usage);
    mtl_desc.set_storage_mode(MTLStorageMode::Shared);
    // SAFETY: caller guarantees `io_surface` is a valid `IOSurfaceRef` compatible with `mtl_desc` and `plane`.
    let tex = unsafe { device.new_texture_with_iosurface_raw(&mtl_desc, io_surface, plane) };
    tex.ok_or_else(|| format!("-[MTLDevice newTextureWithDescriptor:iosurface:plane:{plane}] returned nil ({}x{}, format={metal_format:?})", desc.size.width, desc.size.height))
}
