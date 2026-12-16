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

pub mod command;
pub(crate) mod convert;
mod pipeline_direct;
pub mod resources;
pub mod surface;

pub use surface::{CurrentSurfaceTexture, Queue, Surface, SurfaceTexture, util};

use core::ffi::c_void;
use core::fmt;
use core::future::{Ready, ready};
use core::sync::atomic::Ordering;
use std::borrow::Cow;
use std::ptr::NonNull;
use std::sync::Arc;

use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLDevice, MTLPixelFormat, MTLTexture};

pub use raw_window_handle as rwh;

pub use crate::error_hub::{ErrorScopeGuard, UncapturedErrorHandler};
use crate::types::{
    AdapterInfo, AllocatorReport, Backends, BufferDescriptor, CreateSurfaceError, DeviceDescriptor, DeviceKey, DownlevelCapabilities, ErrorFilter,
    ExternalTextureParams, Features, InstanceDescriptor,
    InternalCounters, Label, Limits, PipelineCacheDescriptor, PollError, PollStatus, PollType,
    PresentationTimestamp, QuerySetDescriptor, QueryType, RequestAdapterError,
    RequestAdapterOptions, RequestDeviceError, SamplerDescriptor, ShaderModuleDescriptor,
    ShaderSource, SurfaceTarget, SurfaceTargetUnsafe, TextureFormat, TextureFormatFeatures,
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
        let Some(dev) = super::preferred(super::devices(), convert::to_wgpu_power_pref(options.power_preference)) else {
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
            raw,
            bound: std::sync::Mutex::new(None),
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
            raw,
            bound: std::sync::Mutex::new(None),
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
    #[must_use] pub fn get_info(&self) -> AdapterInfo { convert::from_wgpu_adapter_info(super::info(&self.0.device)) }
    #[must_use] pub fn features(&self) -> Features { convert::from_wgpu_features(self.0.features) }
    #[must_use] pub fn limits(&self) -> Limits { convert::from_wgpu_limits(&super::limits(&self.0.device, self.0.caps)) }
    #[must_use]
    pub fn get_downlevel_capabilities(&self) -> DownlevelCapabilities {
        let mut downlevel = DownlevelCapabilities::default();
        downlevel.flags.set(
            crate::types::DownlevelFlags::INDIRECT_EXECUTION,
            crate::features::supports_indirect_first_instance(self.0.caps),
        );
        downlevel
    }
    #[must_use] pub fn is_surface_supported(&self, _surface: &Surface<'_>) -> bool { true }
    #[must_use]
    pub fn get_texture_format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        let samples = crate::features::SampleCounts {
            x2: self.0.device.supportsTextureSampleCount(2),
            x4: self.0.device.supportsTextureSampleCount(4),
            x8: self.0.device.supportsTextureSampleCount(8),
        };
        let w = crate::features::texture_format_features(
            convert::to_wgpu_texture_format(format),
            self.0.features,
            samples,
        );
        TextureFormatFeatures {
            allowed_usages: convert::from_wgpu_texture_usages(w.allowed_usages),
            flags: crate::types::TextureFormatFeatureFlags::from_bits_truncate(w.flags.bits()),
        }
    }
    #[must_use] pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        PresentationTimestamp(super::query::presentation_timestamp().0)
    }

    pub fn request_device(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Ready<Result<(Device, Queue), RequestDeviceError>> {
        let wgpu_desc = wgpu::DeviceDescriptor {
            label: desc.label,
            required_features: convert::to_wgpu_features(desc.required_features),
            required_limits: convert::to_wgpu_limits(&desc.required_limits),
            experimental_features: if desc.experimental_features.is_enabled() {
                // SAFETY: caller explicitly enabled experimental features on `desc`.
                unsafe { wgpu::ExperimentalFeatures::enabled() }
            } else {
                wgpu::ExperimentalFeatures::disabled()
            },
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        };
        match super::device::new(self.0.device.clone(), self.0.caps, self.0.features, &wgpu_desc) {
            Ok((dev, queue)) => ready(Ok((Device(Arc::new(dev)), Queue(Arc::new(queue))))),
            Err(err) => ready(Err(RequestDeviceError::from_message(err.to_string()))),
        }
    }
}

/// Zero-vtable concrete Apple Metal logical device.
#[derive(Clone)]
pub struct Device(pub(super) Arc<MetalDevice>);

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
    #[inline] #[must_use] pub fn is_lost(&self) -> bool { self.0.shared.is_lost() || self.0.shared.error_hub.is_lost() }
    #[inline] #[must_use] pub fn error_gen(&self) -> u64 {
        self.0.shared.error_gen.load(Ordering::Acquire).saturating_add(self.0.shared.error_hub.error_gen())
    }
    #[must_use] pub fn features(&self) -> Features { convert::from_wgpu_features(self.0.features) }
    #[must_use] pub fn limits(&self) -> Limits { convert::from_wgpu_limits(&self.0.limits) }
    #[must_use] pub fn adapter_info(&self) -> AdapterInfo { convert::from_wgpu_adapter_info(super::info(&self.0.shared.device)) }
    #[must_use] pub fn current_allocated_size(&self) -> Option<u64> { self.0.current_allocated_size() }

    /// Direct typed borrow of the underlying Apple `id<MTLDevice>`.
    #[inline]
    #[must_use]
    pub fn raw_metal_device(&self) -> &ProtocolObject<dyn MTLDevice> {
        &self.0.shared.device
    }

    /// Fallible borrow of the underlying Apple `id<MTLDevice>` (uniform across `direct_metal` and `direct_noop`).
    #[inline]
    #[must_use]
    pub fn try_raw_metal_device(&self) -> Option<&ProtocolObject<dyn MTLDevice>> {
        Some(&self.0.shared.device)
    }

    /// Wraps an externally created `id<MTLTexture>` (e.g. CoreVideo or Mach surface) with an
    /// `owner` keeping its backing memory valid until GPU completion.
    #[must_use]
    pub fn texture_from_metal(
        &self,
        raw: Retained<ProtocolObject<dyn MTLTexture>>,
        desc: &TextureDescriptor<'_>,
        owner: Owner,
    ) -> Texture {
        let view_fmts: Vec<wgpu::TextureFormat> = desc
            .view_formats
            .iter()
            .copied()
            .map(convert::to_wgpu_texture_format)
            .collect();
        let wgpu_desc = wgpu::TextureDescriptor {
            label: desc.label,
            size: convert::to_wgpu_extent(desc.size),
            mip_level_count: desc.mip_level_count,
            sample_count: desc.sample_count,
            dimension: convert::to_wgpu_texture_dim(desc.dimension),
            format: convert::to_wgpu_texture_format(desc.format),
            usage: convert::to_wgpu_texture_usages(desc.usage),
            view_formats: &view_fmts,
        };
        Texture::new(MetalTexture::from_raw(raw, &wgpu_desc, owner))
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
            convert::new_texture_from_iosurface(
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
        label: Label<'_>,
        bytes: &[u8],
        entry_points: &[(&str, [u32; 3])],
    ) -> Result<ShaderModule, String> {
        let eps: Vec<wgpu::PassthroughShaderEntryPoint<'_>> = entry_points
            .iter()
            .map(|&(name, wg)| wgpu::PassthroughShaderEntryPoint {
                name: Cow::Borrowed(name),
                workgroup_size: (wg[0], wg[1], wg[2]),
            })
            .collect();
        let desc = wgpu::ShaderModuleDescriptorPassthrough {
            label,
            entry_points: Cow::Owned(eps),
            metallib: Some(Cow::Borrowed(bytes)),
            ..Default::default()
        };
        Ok(ShaderModule {
            raw: Arc::new(RawShaderModule::passthrough(&self.0.shared, &desc)),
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
    }

    pub fn poll(&self, poll_type: PollType) -> Result<PollStatus, PollError> {
        self.0.shared.error_hub.fire_pending_destroy_on_poll();
        self.0
            .shared
            .poll(convert::to_wgpu_poll_type(poll_type))
            .map(convert::from_wgpu_poll_status)
            .map_err(convert::from_wgpu_poll_error)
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
        Buffer::new(
            MetalBuffer::new(
                &self.0.shared,
                desc.size,
                convert::to_wgpu_buffer_usages(desc.usage),
                desc.label,
            ),
            desc.mapped_at_creation,
        )
    }

    #[must_use]
    pub fn create_texture(&self, desc: &TextureDescriptor<'_>) -> Texture {
        let view_fmts: Vec<wgpu::TextureFormat> = desc
            .view_formats
            .iter()
            .copied()
            .map(convert::to_wgpu_texture_format)
            .collect();
        let wgpu_desc = wgpu::TextureDescriptor {
            label: desc.label,
            size: convert::to_wgpu_extent(desc.size),
            mip_level_count: desc.mip_level_count,
            sample_count: desc.sample_count,
            dimension: convert::to_wgpu_texture_dim(desc.dimension),
            format: convert::to_wgpu_texture_format(desc.format),
            usage: convert::to_wgpu_texture_usages(desc.usage),
            view_formats: &view_fmts,
        };
        Texture::new(MetalTexture::new(&self.0.shared, self.0.features, &wgpu_desc))
    }

    #[must_use]
    pub fn create_sampler(&self, desc: &SamplerDescriptor<Label<'_>>) -> Sampler {
        let wgpu_desc = convert::to_wgpu_sampler_desc(desc);
        Sampler {
            raw: Arc::new(MetalSampler::new(&self.0.shared, &wgpu_desc)),
        }
    }

    #[must_use]
    pub fn create_bind_group_layout(&self, desc: &BindGroupLayoutDescriptor<'_>) -> BindGroupLayout {
        let entries: Vec<wgpu::BindGroupLayoutEntry> =
            desc.entries.iter().map(convert::to_wgpu_bgl_entry).collect();
        let wgpu_desc = wgpu::BindGroupLayoutDescriptor {
            label: desc.label,
            entries: &entries,
        };
        BindGroupLayout {
            raw: Arc::new(RawBindGroupLayout::new(&self.0.shared, self.0.features, &wgpu_desc)),
        }
    }

    #[must_use]
    pub fn create_bind_group(&self, desc: &BindGroupDescriptor<'_>) -> BindGroup {
        pipeline_direct::create_bind_group_direct(&self.0.shared, desc)
    }

    #[must_use]
    pub fn create_pipeline_layout(&self, desc: &PipelineLayoutDescriptor<'_>) -> PipelineLayout {
        let groups: Vec<Option<&RawBindGroupLayout>> = desc
            .bind_group_layouts
            .iter()
            .map(|slot| slot.map(|l| &*l.raw))
            .collect();
        let saved_layouts: Vec<Option<BindGroupLayout>> = desc
            .bind_group_layouts
            .iter()
            .map(|slot| slot.cloned())
            .collect();
        match RawPipelineLayout::try_from_groups(&groups, desc.immediate_size) {
            Ok(pl) => PipelineLayout { raw: Some(Arc::new(pl)), layouts: saved_layouts },
            Err(msg) => {
                self.0.shared.error_hub.report_validation(msg);
                PipelineLayout { raw: None, layouts: saved_layouts }
            }
        }
    }

    #[must_use]
    pub fn create_shader_module(&self, desc: ShaderModuleDescriptor<'_>) -> ShaderModule {
        let src = match desc.source {
            ShaderSource::Wgsl(s) => wgpu::ShaderSource::Wgsl(s),
            _ => wgpu::ShaderSource::Wgsl(Cow::Borrowed("")),
        };
        let wgpu_desc = wgpu::ShaderModuleDescriptor { label: desc.label, source: src };
        ShaderModule {
            raw: Arc::new(RawShaderModule::new(
                &self.0.shared,
                wgpu_desc,
                wgpu::ShaderRuntimeChecks::checked(),
            )),
        }
    }

    #[must_use]
    pub fn create_render_pipeline(&self, desc: &RenderPipelineDescriptor<'_>) -> RenderPipeline {
        let raw = pipeline_direct::create_render_pipeline_direct(&self.0.shared, desc);
        let layouts = desc.layout.map(|pl| pl.layouts.clone()).unwrap_or_default();
        RenderPipeline::new(raw.0.raw.clone(), layouts)
    }

    #[must_use]
    pub fn create_compute_pipeline(&self, desc: &ComputePipelineDescriptor<'_>) -> ComputePipeline {
        let mut pipe = pipeline_direct::create_compute_pipeline_direct(&self.0.shared, desc);
        if let Some(pl) = desc.layout {
            pipe.layouts = pl.layouts.clone();
        }
        pipe
    }

    /// # Safety
    /// Caller guarantees serialized binary archive bytes come from a trusted source.
    #[must_use]
    pub unsafe fn create_pipeline_cache(&self, desc: &PipelineCacheDescriptor<'_>) -> PipelineCache {
        let wgpu_desc = wgpu::PipelineCacheDescriptor {
            label: desc.label,
            data: desc.data,
            fallback: desc.fallback,
        };
        let (cache, refused) = RawPipelineCache::new(&self.0.shared.device, &wgpu_desc);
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
        let wgpu_desc = wgpu::QuerySetDescriptor {
            label: desc.label,
            ty: match desc.ty {
                QueryType::Occlusion => wgpu::QueryType::Occlusion,
                QueryType::Timestamp => wgpu::QueryType::Timestamp,
                QueryType::PipelineStatistics(_) => wgpu::QueryType::Occlusion,
            },
            count: desc.count,
        };
        QuerySet {
            raw: Arc::new(RawQuerySet::new(&self.0.shared, &wgpu_desc)),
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
                wgpu::ErrorFilter::OutOfMemory,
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
        CommandEncoder::new(self.0.shared.clone(), MetalEncoder::new(self.0.shared.clone(), desc.label))
    }

    /// # Safety
    /// No-op capture hook for API parity.
    pub unsafe fn start_graphics_debugger_capture(&self) {}
    /// # Safety
    /// No-op capture hook for API parity.
    pub unsafe fn stop_graphics_debugger_capture(&self) {}
}

#[cfg(test)]
mod tests;
