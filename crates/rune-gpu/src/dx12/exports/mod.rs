//! Zero-vtable concrete `exports` facade for Rune's direct DX12 backend, matching `webgpu::exports`,
//! `vulkan::exports`, and `noop::exports` 1:1.

mod adopt;
pub mod command;
pub mod descriptors;
pub mod resources;
pub(crate) mod scratch;
pub mod surface;

pub use surface::{CurrentSurfaceTexture, Queue, Surface, SurfaceTexture, util};

use core::fmt;
use core::future::{Ready, ready};
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use raw_window_handle::RawWindowHandle;
use rune_alloc::{SmallBuf, SmallVec};
use rune_win32::Win32::Foundation::{HWND, LUID};
use crate::win_com::d3d12::*;
use crate::win_com::{DxWrapper, IDCompositionVisual, IDXGIAdapter1, IDXGIFactory4};

pub use raw_window_handle as rwh;

pub use crate::error_hub::{ErrorScopeGuard, UncapturedErrorHandler};
use crate::types::{
    AdapterInfo, AllocatorReport, Backends, BufferDescriptor, BufferSize, BufferUsages,
    CreateSurfaceError, DeviceDescriptor, DeviceKey,
    ErrorFilter, ExternalTextureParams, Features,
    InstanceDescriptor, InternalCounters, Label, Limits, PipelineCacheDescriptor, PollError,
    PollStatus, PollType, PresentationTimestamp, QuerySetDescriptor, RequestAdapterError,
    RequestAdapterOptions, RequestDeviceError, SamplerDescriptor, ShaderModuleDescriptor,
    ShaderSource, SurfaceTarget, SurfaceTargetUnsafe, TextureFormat, TextureFormatFeatures,
    WgslLanguageFeatures,
};

use super::device::{Dx12Adapter, Dx12Device, Dx12Instance, Dx12Live};
use super::pipeline::{
    Dx12BindGroupDescriptor, Dx12BindGroupEntry, Dx12BindingResource, Dx12BufferBinding,
    Dx12ComputePipelineRef, Dx12FragmentStageRef, Dx12PipelineLayoutDescriptor,
    Dx12RenderPipelineRef, Dx12VertexStageRef, MAX_BIND_GROUPS,
};
use super::swapchain::Dx12Surface;
use scratch::ExportsScratchPool;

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

static NEXT_ENCODER_ID: AtomicU64 = AtomicU64::new(1);
const INLINE_BIND_GROUP_ENTRIES: usize = 12;

/// Infallible concrete DX12 instance (stores `None` when `d3d12.dll`/`dxgi.dll` cannot load so
/// `enumerate_adapters` returns `[]` and `request_adapter` returns `NotFound`).
#[derive(Clone)]
pub struct Instance {
    id: DeviceKey,
    raw: Option<Dx12Instance>,
}
impl PartialEq for Instance {
    fn eq(&self, other: &Self) -> bool { self.id == other.id }
}
impl Eq for Instance {}

impl fmt::Debug for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportInstance").field("loaded", &self.raw.is_some()).finish()
    }
}

impl Default for Instance {
    fn default() -> Self {
        Self::new(InstanceDescriptor::new_without_display_handle())
    }
}

impl Instance {
    #[must_use]
    pub fn new(desc: InstanceDescriptor) -> Self {
        let raw = if desc.backends.contains(Backends::DX12) {
            Dx12Instance::new_with_options(desc.flags, &desc.backend_options.dx12).ok()
        } else {
            None
        };
        Self { id: DeviceKey::next(), raw }
    }

    #[must_use]
    pub const fn enabled_backend_features() -> Backends {
        Backends::DX12
    }

    #[must_use]
    pub fn is_current(&self) -> bool {
        self.raw.as_ref().is_some_and(Dx12Instance::is_current)
    }

    #[must_use]
    pub fn raw_factory(&self) -> Option<&IDXGIFactory4> {
        self.raw.as_ref().map(Dx12Instance::raw_factory)
    }

    #[must_use]
    pub fn expose_dxgi_adapter(&self, raw: IDXGIAdapter1) -> Option<Adapter> {
        self.try_expose_dxgi_adapter(raw).ok()
    }

    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(crate) fn try_expose_dxgi_adapter(&self, raw: IDXGIAdapter1) -> Result<Adapter, crate::dx12::Dx12Error> {
        let Some(inst) = &self.raw else {
            return Err(crate::dx12::Dx12Error::MissingLibrary("DX12 instance unavailable"));
        };
        inst.wrap_dxgi_adapter_checked(raw).map(Adapter)
    }

    pub fn enumerate_adapters(&self, backends: Backends) -> Ready<Vec<Adapter>> {
        if !backends.contains(Backends::DX12) {
            return ready(Vec::new());
        }
        let list = self
            .raw
            .as_ref()
            .map(Dx12Instance::enumerate_adapters)
            .unwrap_or_default()
            .into_iter()
            .map(Adapter)
            .collect();
        ready(list)
    }

    pub fn request_adapter(
        &self,
        options: &RequestAdapterOptions<&Surface<'_>>,
    ) -> Ready<Result<Adapter, RequestAdapterError>> {
        let Some(inst) = &self.raw else {
            return ready(Err(not_found_error(Backends::empty(), Backends::empty())));
        };
        let opts = RequestAdapterOptions {
            power_preference: options.power_preference,
            force_fallback_adapter: options.force_fallback_adapter,
            compatible_surface: options.compatible_surface.map(|s| &s.raw),
            apply_limit_buckets: options.apply_limit_buckets,
        };
        match inst.request_adapter(&opts) {
            Ok(adapter) => ready(Ok(Adapter(adapter))),
            Err(_) => ready(Err(not_found_error(Backends::DX12, Backends::DX12))),
        }
    }

    pub fn create_surface<'window>(
        &self,
        target: impl Into<SurfaceTarget<'window>>,
    ) -> Result<Surface<'window>, CreateSurfaceError> {
        let owned_target = target.into();
        let win_handle = match &owned_target {
            SurfaceTarget::DisplayAndWindow(w) => w
                .window_handle()
                .map_err(|e| CreateSurfaceError::from_message(e.to_string()))?
                .as_raw(),
            SurfaceTarget::Window(w) => w
                .window_handle()
                .map_err(|e| CreateSurfaceError::from_message(e.to_string()))?
                .as_raw(),
        };
        // SAFETY: `win_handle` was borrowed from `owned_target`, which is retained inside
        // `Surface<'window>` and dropped strictly AFTER `Dx12Surface`.
        let raw = unsafe { self.create_raw_hwnd_surface(win_handle) }?;
        Ok(Surface::new(raw, Some(owned_target)))
    }

    /// # Safety
    /// Raw handles inside `target` must be valid live Win32 `HWND` handles outliving the surface.
    pub unsafe fn create_surface_unsafe(
        &self,
        target: SurfaceTargetUnsafe,
    ) -> Result<Surface<'static>, CreateSurfaceError> {
        match target {
            SurfaceTargetUnsafe::RawHandle { raw_window_handle, .. } => {
                // SAFETY: caller upholds handle validity and lifetime.
                let raw = unsafe { self.create_raw_hwnd_surface(raw_window_handle) }?;
                Ok(Surface::new(raw, None))
            }
            SurfaceTargetUnsafe::CompositionVisual(visual_ptr) => {
                let Some(inst) = &self.raw else {
                    return Err(CreateSurfaceError::from_message("DX12 loader unavailable"));
                };
                if visual_ptr.is_null() {
                    return Err(CreateSurfaceError::from_message("null IDCompositionVisual pointer"));
                }
                // SAFETY: caller guarantees `visual_ptr` is a valid live `IDCompositionVisual` COM pointer.
                let visual = unsafe {
                    IDCompositionVisual::from_raw_borrowed(&visual_ptr)
                }
                .ok_or_else(|| CreateSurfaceError::from_message("null IDCompositionVisual pointer"))?
                .clone();
                let raw = Dx12Surface::for_composition_visual(
                    inst.raw_factory().clone(),
                    inst.supports_allow_tearing(),
                    visual,
                )
                .with_waitable_mode(inst.waitable_mode.clone());
                Ok(Surface::new(raw, None))
            }
        }
    }

    unsafe fn create_raw_hwnd_surface(
        &self,
        window: RawWindowHandle,
    ) -> Result<Dx12Surface, CreateSurfaceError> {
        let Some(inst) = &self.raw else {
            return Err(CreateSurfaceError::from_message("DX12 loader unavailable"));
        };
        let RawWindowHandle::Win32(h) = window else {
            return Err(CreateSurfaceError::from_message(
                "DX12 surface requires a Win32 HWND window handle",
            ));
        };
        let hwnd: HWND = h.hwnd.get() as *mut core::ffi::c_void;
        // SAFETY: caller upholds `hwnd` validity and lifetime.
        Ok(unsafe { inst.create_surface_for_hwnd(hwnd) })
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

fn not_found_error(active: Backends, no_adapter: Backends) -> RequestAdapterError {
    RequestAdapterError::NotFound {
        active_backends: active,
        requested_backends: Backends::DX12,
        supported_backends: Backends::DX12,
        no_fallback_backends: Backends::empty(),
        no_adapter_backends: no_adapter,
        incompatible_surface_backends: Backends::empty(),
    }
}

#[derive(Clone)]
pub struct Adapter(pub(crate) Dx12Adapter);

impl fmt::Debug for Adapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportAdapter").field("info", self.0.info()).finish()
    }
}

impl Adapter {
    #[must_use] pub fn get_info(&self) -> AdapterInfo { self.0.get_info() }
    #[must_use] pub fn luid(&self) -> LUID { self.0.luid() }
    #[must_use] pub fn raw_dxgi_adapter(&self) -> &IDXGIAdapter1 { self.0.raw_dxgi_adapter() }
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    pub(crate) fn qualify_tier2(&self) -> Result<(), crate::dx12::Dx12Error> { self.0.qualify_tier2() }
    #[must_use] pub fn features(&self) -> Features { self.0.features() }
    #[must_use] pub fn limits(&self) -> Limits { self.0.limits() }
    #[must_use] pub fn is_surface_supported(&self, surface: &Surface<'_>) -> bool {
        self.0.is_surface_supported(&surface.raw)
    }
    #[must_use] pub fn get_texture_format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        self.0.get_texture_format_features(format)
    }
    #[must_use] pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        self.0.get_presentation_timestamp()
    }
    #[must_use] pub const fn drm_node_ids(&self) -> Option<crate::types::DrmNodeIds> { None }

    pub fn request_device(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Ready<Result<(Device, Queue), RequestDeviceError>> {
        match self.0.request_device(desc) {
            Ok((dev, queue)) => ready(Ok((Device(dev, Arc::default()), Queue(queue)))),
            Err(err) => ready(Err(RequestDeviceError::from_message(err.to_string()))),
        }
    }
}

#[derive(Clone)]
pub struct Device(pub(crate) Dx12Device, Arc<ExportsScratchPool>);

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Dx12ExportDevice")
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
    #[inline] #[must_use] pub fn key(&self) -> DeviceKey { self.0.key() }
    #[cfg_attr(feature = "test-gpu-noop", allow(dead_code))]
    #[inline] pub(crate) fn mipmap_cache(&self) -> &crate::mipmap::DeviceMipmapCache { &self.1.mipmap_cache }
    #[inline] #[must_use] pub fn is_lost(&self) -> bool { self.0.is_lost() }
    #[inline] #[must_use] pub fn error_gen(&self) -> u64 { self.0.error_gen() }
    #[must_use] pub fn features(&self) -> Features { self.0.features() }
    #[must_use] pub fn limits(&self) -> Limits { self.0.limits().clone() }
    #[must_use] pub fn adapter_info(&self) -> AdapterInfo { self.0.adapter_info().clone() }
    #[must_use] pub fn raw_d3d12_device(&self) -> &ID3D12Device { self.0.raw_d3d12_device() }
    #[must_use] pub fn adapter_luid(&self) -> LUID { self.0.adapter_luid() }
    #[must_use] pub fn try_raw_d3d12_device(&self) -> Option<&ID3D12Device> { Some(self.0.raw_d3d12_device()) }
    #[must_use] pub fn try_adapter_luid(&self) -> Option<LUID> { Some(self.0.adapter_luid()) }
    #[must_use] pub fn push_error_scope(&self, filter: ErrorFilter) -> ErrorScopeGuard {
        self.0.push_error_scope_guard(filter)
    }
    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) { self.0.on_uncaptured_error(handler); }
    pub fn set_device_lost_callback(
        &self,
        cb: impl FnOnce(crate::types::DeviceLostReason, String) + Send + 'static,
    ) {
        self.0.set_device_lost_callback(Box::new(cb));
    }
    pub fn destroy(&self) {
        self.0.destroy();
        self.1.clear();
    }
    #[must_use] pub fn get_internal_counters(&self) -> InternalCounters { self.0.get_internal_counters() }
    #[must_use] pub fn generate_allocator_report(&self) -> Option<AllocatorReport> { None }

    #[must_use]
    pub fn texture_from_d3d12(
        &self,
        resource: ID3D12Resource,
        desc: &TextureDescriptor<'_>,
        initial_state: D3D12_RESOURCE_STATES,
    ) -> Texture {
        self.texture_from_d3d12_plane(resource, desc, initial_state, 0)
    }

    #[must_use]
    pub fn texture_from_d3d12_plane(
        &self,
        resource: ID3D12Resource,
        desc: &TextureDescriptor<'_>,
        initial_state: D3D12_RESOURCE_STATES,
        plane_slice: u32,
    ) -> Texture {
        let raw = self.0.texture_from_raw_plane(resource, desc, initial_state, plane_slice);
        Texture::valid(raw, &self.0.heaps, &self.0.error_hub, &self.0.counters, true)
    }

    pub fn poll(&self, poll_type: PollType) -> Result<PollStatus, PollError> {
        self.0.poll(poll_type)
    }

    #[must_use]
    pub fn create_buffer(&self, desc: &BufferDescriptor<Label<'_>>) -> Buffer {
        match self.0.create_buffer(desc) {
            Ok(b) => Buffer::valid(b, &self.0.error_hub, &self.0.counters),
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                Buffer::invalid(Arc::clone(&self.0.error_hub), desc.size, desc.usage)
            }
        }
    }

    #[must_use]
    pub fn create_texture(&self, desc: &TextureDescriptor<'_>) -> Texture {
        match self.0.create_texture(desc) {
            Ok(t) => Texture::valid(t, &self.0.heaps, &self.0.error_hub, &self.0.counters, true),
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                Texture::invalid(Arc::clone(&self.0.error_hub), desc)
            }
        }
    }

    #[must_use]
    pub fn create_sampler(&self, desc: &SamplerDescriptor<Label<'_>>) -> Sampler {
        match self.0.create_sampler(desc) {
            Ok(s) => Sampler { id: DeviceKey::next(), raw: Some(s) },
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                Sampler { id: DeviceKey::next(), raw: None }
            }
        }
    }

    #[must_use]
    pub fn create_bind_group_layout(&self, desc: &BindGroupLayoutDescriptor<'_>) -> BindGroupLayout {
        BindGroupLayout {
            id: DeviceKey::next(),
            raw: self.0.create_bind_group_layout(desc.label, desc.entries),
        }
    }

    #[must_use]
    pub fn create_bind_group(&self, desc: &BindGroupDescriptor<'_>) -> BindGroup {
        let mut buf_arrays: SmallBuf<Vec<Dx12BufferBinding<'_>>, 4> = SmallBuf::new();
        let mut view_arrays: SmallBuf<Vec<&super::upload::Dx12TextureView>, 4> = SmallBuf::new();
        let mut smp_arrays: SmallBuf<Vec<&super::upload::Dx12Sampler>, 4> = SmallBuf::new();
        for entry in desc.entries {
            match entry.resource {
                BindingResource::BufferArray(arr) => {
                    let mut v = Vec::with_capacity(arr.len());
                    for b in arr {
                        let Some(rb) = b.buffer.raw_dx12() else { return BindGroup { raw: None, _live: None }; };
                        v.push(Dx12BufferBinding { buffer: rb, offset: b.offset, size: b.size.map(BufferSize::get) });
                    }
                    buf_arrays.push(v);
                }
                BindingResource::TextureViewArray(arr) => {
                    let mut v = Vec::with_capacity(arr.len());
                    for tv in arr {
                        let Some(rtv) = &tv.raw else { return BindGroup { raw: None, _live: None }; };
                        v.push(rtv);
                    }
                    view_arrays.push(v);
                }
                BindingResource::SamplerArray(arr) => {
                    let mut v = Vec::with_capacity(arr.len());
                    for s in arr {
                        let Some(rs) = &s.raw else { return BindGroup { raw: None, _live: None }; };
                        v.push(rs);
                    }
                    smp_arrays.push(v);
                }
                _ => {}
            }
        }
        let (mut bi, mut vi, mut si) = (0usize, 0usize, 0usize);
        let mut raw_entries: SmallBuf<Dx12BindGroupEntry<'_>, INLINE_BIND_GROUP_ENTRIES> =
            SmallBuf::with_capacity(desc.entries.len());
        for entry in desc.entries {
            let resource = match &entry.resource {
                BindingResource::Buffer(b) => match b.buffer.raw_dx12() {
                    Some(rb) => Dx12BindingResource::Buffer(Dx12BufferBinding {
                        buffer: rb,
                        offset: b.offset,
                        size: b.size.map(BufferSize::get),
                    }),
                    None => return BindGroup { raw: None, _live: None },
                },
                BindingResource::BufferArray(_) => {
                    let s = buf_arrays[bi].as_slice();
                    bi += 1;
                    Dx12BindingResource::BufferArray(s)
                }
                BindingResource::TextureView(v) => match &v.raw {
                    Some(rv) => Dx12BindingResource::TextureView(rv),
                    None => return BindGroup { raw: None, _live: None },
                },
                BindingResource::TextureViewArray(_) => {
                    let s = view_arrays[vi].as_slice();
                    vi += 1;
                    Dx12BindingResource::TextureViewArray(s)
                }
                BindingResource::Sampler(s) => match &s.raw {
                    Some(rs) => Dx12BindingResource::Sampler(rs),
                    None => return BindGroup { raw: None, _live: None },
                },
                BindingResource::SamplerArray(_) => {
                    let s = smp_arrays[si].as_slice();
                    si += 1;
                    Dx12BindingResource::SamplerArray(s)
                }
                BindingResource::ExternalTexture(ext) => match (&ext.planes, &ext.params_buffer) {
                    (Some(planes), Some(params)) => Dx12BindingResource::ExternalTexture {
                        planes: [&planes[0], &planes[1], &planes[2]],
                        params,
                    },
                    _ => return BindGroup { raw: None, _live: None },
                },
            };
            raw_entries.push(Dx12BindGroupEntry { binding: entry.binding, resource });
        }
        let created = raw_entries.with_slice(|entries| {
            let raw_desc = Dx12BindGroupDescriptor {
                label: desc.label,
                layout: &desc.layout.raw,
                entries,
            };
            self.0.create_bind_group(&raw_desc)
        });
        match created {
            Ok(bg) => BindGroup {
                raw: Some(bg),
                _live: Some(Arc::new(Dx12Live::new(&self.0.counters.bind_groups))),
            },
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                BindGroup { raw: None, _live: None }
            }
        }
    }

    #[must_use]
    pub fn create_pipeline_layout(&self, desc: &PipelineLayoutDescriptor<'_>) -> PipelineLayout {
        let layouts: SmallVec<Option<&super::pipeline::Dx12BindGroupLayout>, MAX_BIND_GROUPS> =
            desc.bind_group_layouts.iter().map(|slot| slot.map(|l| &l.raw)).collect();
        let raw_desc = Dx12PipelineLayoutDescriptor {
            label: desc.label,
            bind_group_layouts: &layouts,
            immediate_size: desc.immediate_size,
        };
        let saved_layouts: Arc<[Option<BindGroupLayout>]> = desc
            .bind_group_layouts
            .iter()
            .map(|slot| slot.cloned())
            .collect();
        match self.0.create_pipeline_layout(&raw_desc) {
            Ok(pl) => PipelineLayout { raw: Some(pl), layouts: saved_layouts },
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                PipelineLayout { raw: None, layouts: saved_layouts }
            }
        }
    }

    #[must_use]
    pub fn create_shader_module(&self, desc: ShaderModuleDescriptor<'_>) -> ShaderModule {
        match desc.source {
            ShaderSource::Wgsl(src) => ShaderModule::from_module(
                super::shader::Dx12ShaderModule::from_wgsl_cow(desc.label, src),
            ),
            _ => {
                self.0
                    .error_hub
                    .report_validation("unsupported ShaderSource variant on DX12");
                ShaderModule { raw: None }
            }
        }
    }

    #[must_use]
    pub fn create_shader_dxbc(&self, label: Label<'_>, bytecode: &[u8]) -> ShaderModule {
        match self.0.create_shader_dxbc(label, bytecode) {
            Ok(m) => ShaderModule::from_module(m),
            Err(err) => {
                self.0.error_hub.report_validation(err.to_string());
                ShaderModule { raw: None }
            }
        }
    }

    #[doc(hidden)]
    #[must_use]
    pub fn create_shader_dxbc_static(&self, _label: Label<'_>, bytecode: &'static [u8]) -> ShaderModule {
        match super::shader::validate_dxbc_container(bytecode) {
            Ok(()) => ShaderModule { raw: Some(resources::ShaderBacking::StaticDxbc(bytecode)) },
            Err(err) => {
                self.0.error_hub.report_validation(err.to_string());
                ShaderModule { raw: None }
            }
        }
    }

    #[must_use]
    pub fn create_render_pipeline(&self, desc: &RenderPipelineDescriptor<'_>) -> RenderPipeline {
        let saved_layouts = desc.layout.map(|l| Arc::clone(&l.layouts)).unwrap_or_default();
        let (Some(layout), Some(vs)) = (
            desc.layout.and_then(|l| l.raw.as_ref()),
            desc.vertex.module.raw.as_ref().map(resources::ShaderBacking::as_shader_ref),
        ) else {
            self.0
                .error_hub
                .report_validation("RenderPipeline requires explicit layout and valid vertex module");
            return RenderPipeline::new(None, saved_layouts, None);
        };
        let vbs = desc.vertex.buffers;
        let frag = match &desc.fragment {
            Some(f) => match f.module.raw.as_ref().map(resources::ShaderBacking::as_shader_ref) {
                Some(m) => Some(Dx12FragmentStageRef {
                    module: m,
                    entry_point: f.entry_point.unwrap_or("fs_main"),
                    targets: f.targets,
                    constants: f.compilation_options.constants,
                }),
                None => return RenderPipeline::new(None, saved_layouts, None),
            },
            None => None,
        };
        let raw_desc = Dx12RenderPipelineRef {
            label: desc.label,
            layout,
            vertex: Dx12VertexStageRef {
                module: vs,
                entry_point: desc.vertex.entry_point.unwrap_or("vs_main"),
                buffers: vbs,
                constants: desc.vertex.compilation_options.constants,
            },
            primitive: desc.primitive,
            depth_stencil: desc.depth_stencil.clone(),
            multisample: desc.multisample,
            fragment: frag,
        };
        let cache = desc.cache.and_then(|c| c.raw.as_deref());
        match self.0.create_render_pipeline_cached_ref(&raw_desc, cache) {
            Ok(p) => RenderPipeline::new(Some(p), saved_layouts, Some(Dx12Live::new(&self.0.counters.render_pipelines))),
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                RenderPipeline::new(None, saved_layouts, None)
            }
        }
    }

    #[must_use]
    pub fn create_compute_pipeline(&self, desc: &ComputePipelineDescriptor<'_>) -> ComputePipeline {
        let saved_layouts = desc.layout.map(|l| Arc::clone(&l.layouts)).unwrap_or_default();
        let (Some(layout), Some(module)) = (
            desc.layout.and_then(|l| l.raw.as_ref()),
            desc.module.raw.as_ref().map(resources::ShaderBacking::as_shader_ref),
        ) else {
            self.0
                .error_hub
                .report_validation("ComputePipeline requires explicit layout and valid compute module");
            return ComputePipeline::new(None, saved_layouts);
        };
        let raw_desc = Dx12ComputePipelineRef {
            label: desc.label,
            layout,
            module,
            entry_point: desc.entry_point.unwrap_or("main"),
            constants: desc.compilation_options.constants,
        };
        let cache = desc.cache.and_then(|c| c.raw.as_deref());
        match self.0.create_compute_pipeline_cached_ref(&raw_desc, cache) {
            Ok(p) => ComputePipeline::new(Some(p), saved_layouts),
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                ComputePipeline::new(None, saved_layouts)
            }
        }
    }

    /// Creates an empty `ID3D12PipelineLibrary`-backed pipeline cache with no initial bytes.
    ///
    /// Safe for `#![forbid(unsafe_code)]` callers because no caller-supplied bytes reach D3D12's
    /// pipeline library parser. Reloading persisted bytes remains on
    /// [`Self::create_pipeline_cache`].
    #[must_use]
    pub fn create_empty_pipeline_cache(&self, label: Label<'_>) -> PipelineCache {
        let (cache, _rejected) = self.0.create_pipeline_cache(label, None);
        PipelineCache { raw: cache.is_valid().then(|| Arc::new(cache)) }
    }

    /// Creates an `ID3D12PipelineLibrary`-backed pipeline cache.
    ///
    /// Invalid, mismatched, or corrupted `desc.data` is rejected via the `RUNEDXC1` header before
    /// invoking D3D12 (and falls back cleanly to an empty library on any driver mismatch).
    ///
    /// # Safety
    /// `desc.data` must be `None`, bytes previously returned by `PipelineCache::get_data`, or the
    /// internal 16-byte `RUNEDXE1` epoch-probe descriptor (`[b"RUNEDXE1" | cache_id(8 LE)]`,
    /// intercepted before any COM call, mirroring Metal's `RUNEMPE1` probe; pairs with a cache
    /// whose `desc.label` carries `#rune-epoch=<cache_id>`). Unrecognized or corrupt blobs are
    /// rejected before reaching D3D12.
    #[must_use]
    pub unsafe fn create_pipeline_cache(&self, desc: &PipelineCacheDescriptor<'_>) -> PipelineCache {
        let (cache, rejected) = self.0.create_pipeline_cache(desc.label, desc.data);
        if rejected && !desc.fallback {
            let label = desc.label.unwrap_or("PipelineCache");
            self.0.error_hub.report_validation(format!(
                "pipeline cache '{label}' initial data was rejected or unsupported on this DX12 device; falling back to empty cache"
            ));
        }
        PipelineCache { raw: cache.is_valid().then(|| Arc::new(cache)) }
    }

    #[must_use]
    pub fn create_query_set(&self, desc: &QuerySetDescriptor<Label<'_>>) -> QuerySet {
        match self.0.create_query_set(desc) {
            Ok(q) => QuerySet { raw: Some(q), ty: desc.ty, count: desc.count },
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                QuerySet { raw: None, ty: desc.ty, count: desc.count }
            }
        }
    }

    #[must_use]
    pub fn create_external_texture(
        &self,
        desc: &ExternalTextureDescriptor<'_>,
        planes: &[&TextureView],
    ) -> ExternalTexture {
        let params = ExternalTextureParams::from_desc(desc);
        let expected = desc.num_planes();
        if planes.len() != expected {
            self.0
                .error_hub
                .report_validation("external texture plane count does not match format");
            return ExternalTexture { planes: None, params_buffer: None, params };
        }
        let Some(p0) = planes[0].raw.clone() else {
            return ExternalTexture { planes: None, params_buffer: None, params };
        };
        let p1 = planes.get(1).and_then(|v| v.raw.clone()).unwrap_or_else(|| p0.clone());
        let p2 = planes.get(2).and_then(|v| v.raw.clone()).unwrap_or_else(|| p0.clone());
        let buf = self.0.create_buffer(&BufferDescriptor {
            label: desc.label,
            size: params.as_bytes().len() as u64,
            usage: BufferUsages::UNIFORM | BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        let params_buffer = match buf {
            Ok(b) => {
                if let Ok(mut mapped) = b.get_mapped_range_mut(0..params.as_bytes().len() as u64) {
                    mapped.copy_from_slice(params.as_bytes());
                }
                b.unmap().ok();
                Some(b)
            }
            Err(err) => {
                resources::report_dx12_error(&self.0.error_hub, &err);
                return ExternalTexture { planes: None, params_buffer: None, params };
            }
        };
        ExternalTexture {
            planes: Some([p0, p1, p2]),
            params_buffer,
            params,
        }
    }

    #[must_use]
    pub fn create_command_encoder(&self, desc: &CommandEncoderDescriptor<'_>) -> CommandEncoder {
        let hub = Arc::clone(&self.0.error_hub);
        let id = NEXT_ENCODER_ID.fetch_add(1, Ordering::Relaxed);
        let pool = Arc::clone(&self.1);
        match self.0.create_command_encoder(desc) {
            Ok(enc) => CommandEncoder::new(id, Some(enc), hub, pool),
            Err(err) => {
                resources::report_dx12_error(&hub, &err);
                CommandEncoder::new(id, None, hub, pool)
            }
        }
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
mod resources_tests;
#[cfg(test)]
mod tests;
