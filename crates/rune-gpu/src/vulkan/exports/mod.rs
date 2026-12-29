//! Zero-vtable concrete `exports` facade for Rune's direct Vulkan backend, matching
//! `webgpu::exports` and `noop::exports` 1:1.

pub mod command;
pub(crate) mod density_map;
pub mod descriptors;
mod external_sync;
mod raw_create;
pub mod resources;
pub(crate) mod scratch;
mod shader;
pub mod surface;
mod ycbcr;

pub use density_map::{VkFragmentDensityMap, VkFragmentDensityMapDesc};
pub use raw_create::VkCreateInstanceError;
pub use ycbcr::{VkYcbcrConversionDesc, VkYcbcrSampler};
pub use external_sync::{
    ExternalBarrierOp, ExternalQueueFamily, VkExternalSignal, VkExternalWait, VkSubmitError,
};
pub use surface::{CurrentSurfaceTexture, Queue, Surface, SurfaceTexture, util};

use core::fmt;
use core::future::{Ready, ready};
use core::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use rune_alloc::SmallBuf;

use super::vk_ffi as vk;

pub use raw_window_handle as rwh;

pub use crate::error_hub::{ErrorScopeGuard, UncapturedErrorHandler};
use crate::types::{
    AdapterInfo, AllocatorReport, Backend, Backends, BufferDescriptor, BufferSize,
    CreateSurfaceError, DeviceDescriptor, DeviceKey,
    ErrorFilter, Features, InstanceDescriptor,
    InternalCounters, Label, Limits, PipelineCacheDescriptor, PollError, PollStatus, PollType,
    PresentationTimestamp, QuerySetDescriptor, RequestAdapterError, RequestAdapterOptions,
    RequestDeviceError, SamplerDescriptor, ShaderModuleDescriptor, SurfaceTarget,
    SurfaceTargetUnsafe, TextureFormat, TextureFormatFeatures, WgslLanguageFeatures,
};

use super::descriptors::{VulkanBindGroupEntry, VulkanBindResource};
use super::device::VulkanDevice;
use super::instance::{VulkanAdapter, VulkanInstance};
use super::pipeline::{ColorTargetDesc, ComputePipelineDesc, RenderPipelineDesc, VertexBufferDesc};
use super::VulkanError;
use crate::wgsl_hooks::HookShaderStage;
use self::scratch::ExportsScratchPool;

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

/// Infallible concrete Vulkan instance (stores `None` when `libvulkan` is absent so
/// `enumerate_adapters` returns `[]` and `request_adapter` returns `NotFound`).
#[derive(Clone)]
pub struct Instance {
    id: DeviceKey,
    raw: Option<VulkanInstance>,
    init_error: Option<Arc<str>>,
}
impl PartialEq for Instance {
    fn eq(&self, other: &Self) -> bool { self.id == other.id }
}
impl Eq for Instance {}

impl fmt::Debug for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportInstance").field("loaded", &self.raw.is_some()).finish()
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
        let (raw, init_error) = if desc.backends.contains(Backends::VULKAN) {
            match VulkanInstance::new(desc.flags) {
                Ok(inst) => (Some(inst), None),
                Err(err) if err.is_permanent_absence() => (None, None),
                Err(err) => (None, Some(Arc::from(err.to_string()))),
            }
        } else {
            (None, None)
        };
        Self { id: DeviceKey::next(), raw, init_error }
    }

    /// Whether this instance is free of a cached transient initialization error.
    ///
    /// Returns `false` when `VulkanInstance::new` failed transiently (`init_error.is_some()`) so
    /// `health::cached_instance_unlocked` retries instance creation instead of replaying the error.
    #[inline]
    #[must_use]
    pub fn is_current(&self) -> bool {
        self.init_error.is_none()
    }

    #[cfg(all(test, not(feature = "test-gpu-noop")))]
    pub(crate) fn with_init_error_for_test(err: &str) -> Self {
        Self { id: DeviceKey::next(), raw: None, init_error: Some(Arc::from(err)) }
    }

    #[must_use]
    pub const fn enabled_backend_features() -> Backends {
        Backends::VULKAN
    }

    #[must_use]
    pub fn is_direct_driver_instance(&self) -> bool {
        self.raw
            .as_ref()
            .is_some_and(VulkanInstance::is_direct_driver_instance)
    }

    pub fn enumerate_adapters(&self, backends: Backends) -> Ready<Vec<Adapter>> {
        if !backends.contains(Backends::VULKAN) {
            return ready(Vec::new());
        }
        let list = self
            .raw
            .as_ref()
            .and_then(|i| i.enumerate_adapters().ok())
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
            return ready(Err(match &self.init_error {
                Some(err) => RequestAdapterError::ProbeFailed {
                    backend: Backend::Vulkan,
                    message: err.to_string(),
                },
                None => not_found_error(Backends::empty(), Backends::empty()),
            }));
        };
        let res = match options.compatible_surface {
            Some(s) => s
                .with_raw(|raw| inst.request_adapter(options.power_preference, Some(raw)))
                .unwrap_or(Ok(None)),
            None => inst.request_adapter(options.power_preference, None),
        };
        ready(classify_vulkan_request_adapter(res).map(Adapter))
    }

    pub fn create_surface<'window>(
        &self,
        target: impl Into<SurfaceTarget<'window>>,
    ) -> Result<Surface<'window>, CreateSurfaceError> {
        let Some(inst) = &self.raw else {
            return Err(CreateSurfaceError::from_message("Vulkan loader unavailable"));
        };
        let owned_target = target.into();
        let (display, window) = match &owned_target {
            SurfaceTarget::DisplayAndWindow(w) => {
                let d = w
                    .display_handle()
                    .map_err(|e| CreateSurfaceError::from_message(e.to_string()))?
                    .as_raw();
                let win = w
                    .window_handle()
                    .map_err(|e| CreateSurfaceError::from_message(e.to_string()))?
                    .as_raw();
                (Some(d), win)
            }
            SurfaceTarget::Window(w) => {
                let win = w
                    .window_handle()
                    .map_err(|e| CreateSurfaceError::from_message(e.to_string()))?
                    .as_raw();
                (None, win)
            }
        };
        // SAFETY: handles were borrowed from `owned_target`, which is retained inside `Surface<'window>`
        // and dropped strictly AFTER `VkSurfaceKHR`.
        let raw = unsafe { inst.create_surface(display, window) }?;
        Ok(Surface::new(raw, Some(owned_target)))
    }

    /// # Safety
    /// Raw handles inside `target` must be valid native handles outliving the returned surface.
    pub unsafe fn create_surface_unsafe(
        &self,
        target: SurfaceTargetUnsafe,
    ) -> Result<Surface<'static>, CreateSurfaceError> {
        let Some(inst) = &self.raw else {
            return Err(CreateSurfaceError::from_message("Vulkan loader unavailable"));
        };
        let SurfaceTargetUnsafe::RawHandle {
            raw_display_handle,
            raw_window_handle,
        } = target;
        // SAFETY: caller upholds raw handle validity and lifetime.
        let raw = unsafe { inst.create_surface(raw_display_handle, raw_window_handle) }?;
        Ok(Surface::new(raw, None))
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

pub(crate) fn classify_vulkan_request_adapter<A>(
    res: Result<Option<A>, VulkanError>,
) -> Result<A, RequestAdapterError> {
    match res {
        Ok(Some(adapter)) => Ok(adapter),
        Ok(None) => Err(not_found_error(Backends::VULKAN, Backends::VULKAN)),
        Err(err) if err.is_permanent_absence() => {
            Err(not_found_error(Backends::empty(), Backends::empty()))
        }
        Err(err) => Err(RequestAdapterError::ProbeFailed {
            backend: Backend::Vulkan,
            message: err.to_string(),
        }),
    }
}

fn not_found_error(active: Backends, no_adapter: Backends) -> RequestAdapterError {
    RequestAdapterError::NotFound {
        active_backends: active,
        requested_backends: Backends::VULKAN,
        supported_backends: Backends::VULKAN,
        no_fallback_backends: Backends::empty(),
        no_adapter_backends: no_adapter,
        incompatible_surface_backends: Backends::empty(),
    }
}

#[derive(Clone)]
pub struct Adapter(pub(crate) VulkanAdapter);

impl fmt::Debug for Adapter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportAdapter").field("info", self.0.info()).finish()
    }
}

impl Adapter {
    #[must_use] pub fn get_info(&self) -> AdapterInfo { self.0.get_info() }
    #[must_use] pub fn features(&self) -> Features { self.0.features() }
    #[must_use] pub fn limits(&self) -> Limits { self.0.limits().clone() }
    #[must_use] pub fn is_surface_supported(&self, surface: &Surface<'_>) -> bool {
        surface.with_raw(|raw| self.0.is_surface_supported(raw)).unwrap_or(false)
    }
    #[must_use] pub fn get_texture_format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        self.0.get_texture_format_features(format)
    }
    #[must_use] pub fn get_presentation_timestamp(&self) -> PresentationTimestamp {
        self.0.get_presentation_timestamp()
    }
    #[must_use] pub const fn pipeline_cache_props(&self) -> (u32, u32, [u8; 16]) {
        self.0.pipeline_cache_props()
    }
    /// Returns Linux DRM primary/render node `(major, minor)` IDs from `VK_EXT_physical_device_drm`
    /// without opening a logical device (`None` off Linux, below Vulkan 1.1, or without the extension).
    #[must_use] pub const fn drm_node_ids(&self) -> Option<crate::types::DrmNodeIds> {
        self.0.drm_node_ids()
    }

    pub fn request_device(
        &self,
        desc: &DeviceDescriptor<Label<'_>>,
    ) -> Ready<Result<(Device, Queue), RequestDeviceError>> {
        let unsupported = desc.required_features - self.0.features();
        if !unsupported.is_empty() {
            return ready(Err(RequestDeviceError::from_message(format!(
                "Vulkan device does not support required features: {unsupported:?}",
            ))));
        }
        match self.0.open(desc) {
            Ok((dev, queue)) => ready(Ok((Device(dev, Arc::default()), Queue(queue)))),
            Err(err) => ready(Err(RequestDeviceError::from_message(err.to_string()))),
        }
    }
}

#[derive(Clone)]
pub struct Device(pub(crate) VulkanDevice, Arc<ExportsScratchPool>);

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VulkanExportDevice")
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
    #[inline] #[must_use] pub fn is_lost(&self) -> bool { self.0.is_lost() }
    /// True only on hardware `VK_ERROR_DEVICE_LOST`, not after logical `destroy()` (unlike [`Self::is_lost`]).
    #[inline] #[must_use] pub fn is_hardware_lost(&self) -> bool { self.0.is_hardware_lost() }
    #[inline] #[must_use] pub fn error_gen(&self) -> u64 { self.0.error_gen() }
    #[must_use] pub fn features(&self) -> Features { self.0.features() }
    #[must_use] pub fn limits(&self) -> Limits { self.0.limits() }
    #[must_use] pub fn adapter_info(&self) -> AdapterInfo { self.0.adapter_info() }
    /// Returns the loader `vkGetInstanceProcAddr` Rune used; valid only while this `Device` (and its `Instance`/`libvulkan`) stays alive.
    #[must_use] pub fn raw_vk_get_instance_proc_addr(&self) -> vk::PFN_vkGetInstanceProcAddr { self.0.raw_vk_get_instance_proc_addr() }
    #[must_use] pub fn raw_vk_instance(&self) -> &vk::Instance { self.0.raw_vk_instance() }
    #[must_use] pub fn raw_physical_device(&self) -> vk::PhysicalDevice { self.0.raw_physical_device() }
    #[must_use] pub fn raw_vk_device(&self) -> &vk::Device { self.0.raw_vk_device() }
    #[must_use] pub fn graphics_queue_family(&self) -> u32 { self.0.graphics_queue_family() }
    #[must_use] pub fn try_raw_vk_get_instance_proc_addr(&self) -> Option<vk::PFN_vkGetInstanceProcAddr> { Some(self.0.raw_vk_get_instance_proc_addr()) }
    #[must_use] pub fn try_raw_vk_instance(&self) -> Option<&vk::Instance> { Some(self.0.raw_vk_instance()) }
    #[must_use] pub fn try_raw_physical_device(&self) -> Option<vk::PhysicalDevice> { Some(self.0.raw_physical_device()) }
    #[must_use] pub fn try_raw_vk_device(&self) -> Option<&vk::Device> { Some(self.0.raw_vk_device()) }
    #[must_use] pub fn try_graphics_queue_family(&self) -> Option<u32> { Some(self.0.graphics_queue_family()) }
    #[must_use] pub fn instance_api_version(&self) -> u32 { self.0.instance_api_version() }
    #[must_use] pub fn raw_vk_device_api_version(&self) -> u32 { self.0.raw_vk_device_api_version() }
    #[must_use] pub fn uses_timeline_semaphore(&self) -> bool { self.0.uses_timeline_semaphore() }
    #[must_use] pub fn has_queue_family_foreign(&self) -> bool { self.0.has_queue_family_foreign() }
    #[must_use] pub fn has_external_semaphore_fd(&self) -> bool { self.0.has_external_semaphore_fd() }
    #[must_use] pub fn has_external_fence_fd(&self) -> bool { self.0.has_external_fence_fd() }
    #[must_use] pub fn has_external_memory_dma_buf(&self) -> bool { self.0.has_external_memory_dma_buf() }
    #[must_use] pub fn has_image_drm_format_modifier(&self) -> bool { self.0.has_image_drm_format_modifier() }
    #[must_use] pub fn has_android_hardware_buffer(&self) -> bool { self.0.has_android_hardware_buffer() }
    #[must_use] pub fn has_sampler_ycbcr_conversion(&self) -> bool { self.0.has_sampler_ycbcr_conversion() }
    #[must_use] pub fn push_error_scope(&self, filter: ErrorFilter) -> ErrorScopeGuard { self.0.push_error_scope(filter) }
    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) { self.0.on_uncaptured_error(handler); }
    pub fn set_device_lost_callback(
        &self,
        cb: impl FnOnce(crate::types::DeviceLostReason, String) + Send + 'static,
    ) {
        self.0.set_device_lost_callback(Box::new(cb));
    }
    pub fn destroy(&self) { self.0.destroy(); self.1.clear(); }
    #[must_use] pub fn get_internal_counters(&self) -> InternalCounters { self.0.get_internal_counters() }
    #[must_use] pub fn generate_allocator_report(&self) -> Option<AllocatorReport> { None }

    /// # Safety
    /// `raw_image` must be a live `VkImage` belonging to this device matching `desc`.
    pub unsafe fn texture_from_vk_image(
        &self,
        raw_image: vk::Image,
        desc: &TextureDescriptor<'_>,
        drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
    ) -> Texture {
        // SAFETY: caller upholds `raw_image` validity and lifetime through `drop_callback`.
        let raw = unsafe { self.0.texture_from_raw(raw_image, desc, drop_callback) };
        Texture::valid(raw)
    }

    /// Wraps an external `VkImage` with explicit component swizzle and initial `VkImageLayout`.
    ///
    /// # Safety
    /// `raw_image` must be a live `VkImage` belonging to this device matching `desc`,
    /// `view_components`, and `initial_layout`.
    pub unsafe fn texture_from_vk_image_with_components(
        &self,
        raw_image: vk::Image,
        desc: &TextureDescriptor<'_>,
        drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
        view_components: vk::ComponentMapping,
        initial_layout: vk::ImageLayout,
    ) -> Texture {
        // SAFETY: caller upholds `raw_image`, `view_components`, and `initial_layout`.
        let raw = unsafe {
            self.0.texture_from_raw_with_layout(
                raw_image,
                desc,
                drop_callback,
                view_components,
                initial_layout,
            )
        };
        Texture::valid(raw)
    }

    /// Checks or waits for GPU progress, frees completed retained resources (including batches
    /// behind pending callbacks that `Queue::submit` skips), and runs ready map, work-done, and
    /// external-texture drop callbacks.
    pub fn poll(&self, poll_type: PollType) -> Result<PollStatus, PollError> {
        let mapped = poll_type.map_index(|idx| idx.index);
        match self.0.poll(mapped) {
            Ok(status) => Ok(status),
            Err(VulkanError::Vulkan { code: vk::Result::TIMEOUT, .. }) => Err(PollError::Timeout),
            Err(VulkanError::WrongSubmissionIndex { requested, last }) => {
                Err(PollError::WrongSubmissionIndex(requested, last))
            }
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                Ok(PollStatus::Poll)
            }
        }
    }

    #[must_use]
    pub fn create_buffer(&self, desc: &BufferDescriptor<Label<'_>>) -> Buffer {
        match self.0.create_buffer(desc) {
            Ok(b) => Buffer::valid(b),
            Err(err) => {
                let hub = Arc::clone(&self.0.shared.error_hub);
                resources::report_vk_error_for(&hub, desc.label, &err);
                Buffer::invalid(hub, desc.size, desc.usage)
            }
        }
    }

    #[must_use]
    pub fn create_texture(&self, desc: &TextureDescriptor<'_>) -> Texture {
        match self.0.create_texture(desc) {
            Ok(t) => Texture::valid(t),
            Err(err) => {
                let hub = Arc::clone(&self.0.shared.error_hub);
                resources::report_texture_error(&hub, desc, &err);
                Texture::invalid(hub, desc)
            }
        }
    }

    #[must_use]
    pub fn create_sampler(&self, desc: &SamplerDescriptor<Label<'_>>) -> Sampler {
        match self.0.create_sampler(desc) {
            Ok(s) => Sampler { raw: Some(s) },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                Sampler { raw: None }
            }
        }
    }

    #[must_use]
    pub fn create_bind_group_layout(&self, desc: &BindGroupLayoutDescriptor<'_>) -> BindGroupLayout {
        match self.0.create_bind_group_layout(desc.entries) {
            Ok(l) => BindGroupLayout { raw: Some(l) },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                BindGroupLayout { raw: None }
            }
        }
    }

    #[must_use]
    pub fn create_bind_group(&self, desc: &BindGroupDescriptor<'_>) -> BindGroup {
        let Some(layout) = &desc.layout.raw else {
            return BindGroup { raw: None };
        };
        // Declared before `raw_entries` so LIFO drops `raw_entries` (which borrows `view_arrays`)
        // strictly before `view_arrays`, including on early `None` returns.
        let mut view_arrays: SmallBuf<Vec<&super::descriptors::VulkanTextureView>, 4> =
            SmallBuf::new();
        let mut raw_entries: SmallBuf<VulkanBindGroupEntry<'_>, INLINE_BIND_GROUP_ENTRIES> =
            SmallBuf::with_capacity(desc.entries.len());
        for entry in desc.entries {
            if let BindingResource::TextureViewArray(arr) = entry.resource {
                let mut v = Vec::with_capacity(arr.len());
                for tv in arr {
                    let Some(rv) = &tv.raw else { return BindGroup { raw: None }; };
                    v.push(rv);
                }
                view_arrays.push(v);
            }
        }
        let mut array_cursor = 0usize;
        for entry in desc.entries {
            let resource = match &entry.resource {
                BindingResource::Buffer(b) => match b.buffer.raw_vulkan() {
                    Some(buf) => VulkanBindResource::Buffer {
                        buffer: buf,
                        offset: b.offset,
                        size: b.size.map(BufferSize::get),
                    },
                    None => return BindGroup { raw: None },
                },
                BindingResource::Sampler(s) => match &s.raw {
                    Some(smp) => VulkanBindResource::Sampler(smp),
                    None => return BindGroup { raw: None },
                },
                BindingResource::TextureView(v) => match &v.raw {
                    Some(tv) => VulkanBindResource::TextureView(tv),
                    None => return BindGroup { raw: None },
                },
                BindingResource::TextureViewArray(_) => {
                    let slice = view_arrays[array_cursor].as_slice();
                    array_cursor += 1;
                    VulkanBindResource::TextureViewArray(slice)
                }
                BindingResource::ExternalTexture(ext) => match &ext.raw {
                    Some(e) => VulkanBindResource::ExternalTexture(e),
                    None => return BindGroup { raw: None },
                },
                BindingResource::BufferArray(_) | BindingResource::SamplerArray(_) => {
                    self.0
                        .shared
                        .error_hub
                        .report_validation("Vulkan buffer/sampler binding arrays are unsupported");
                    return BindGroup { raw: None };
                }
            };
            raw_entries.push(VulkanBindGroupEntry { binding: entry.binding, resource });
        }
        match raw_entries.with_slice(|entries| self.0.create_bind_group(layout, entries)) {
            Ok(bg) => BindGroup { raw: Some(bg) },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                BindGroup { raw: None }
            }
        }
    }

    #[must_use]
    pub fn create_pipeline_layout(&self, desc: &PipelineLayoutDescriptor<'_>) -> PipelineLayout {
        let saved_layouts: Arc<[Option<BindGroupLayout>]> = desc
            .bind_group_layouts
            .iter()
            .map(|slot| slot.cloned())
            .collect();
        let mut layouts =
            SmallBuf::<_, INLINE_PIPELINE_LAYOUTS>::with_capacity(desc.bind_group_layouts.len());
        for l in desc.bind_group_layouts.iter().flatten() {
            let Some(raw) = &l.raw else {
                return PipelineLayout { raw: None, layouts: saved_layouts };
            };
            layouts.push(raw);
        }
        let push = [vk::PushConstantRange {
            stage_flags: vk::ShaderStageFlags::VERTEX
                | vk::ShaderStageFlags::FRAGMENT
                | vk::ShaderStageFlags::COMPUTE,
            offset: 0,
            size: desc.immediate_size,
        }];
        let push_slice = &push[..usize::from(desc.immediate_size > 0)];
        match layouts.with_slice(|ls| self.0.create_pipeline_layout(ls, push_slice)) {
            Ok(pl) => PipelineLayout { raw: Some(pl), layouts: saved_layouts },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                PipelineLayout { raw: None, layouts: saved_layouts }
            }
        }
    }

    #[must_use]
    pub fn create_shader_module(&self, desc: ShaderModuleDescriptor<'_>) -> ShaderModule {
        self.create_shader_module_inner(desc)
    }

    #[must_use]
    pub fn create_shader_spv(&self, spirv: &[u32]) -> ShaderModule {
        self.create_shader_spv_inner(spirv)
    }

    #[must_use]
    pub fn create_render_pipeline(&self, desc: &RenderPipelineDescriptor<'_>) -> RenderPipeline { self.create_render_pipeline_inner(desc, None) }

    pub(super) fn create_render_pipeline_inner(&self, desc: &RenderPipelineDescriptor<'_>, fragment_density_map: Option<vk::Format>) -> RenderPipeline {
        let saved_layouts = desc.layout.map(|l| Arc::clone(&l.layouts)).unwrap_or_default();
        let Some(layout) = desc.layout.and_then(|l| l.raw.as_ref()) else {
            self.0
                .shared
                .error_hub
                .report_validation("RenderPipeline requires an explicit layout");
            return RenderPipeline::new(None, saved_layouts);
        };
        let Some((vs_arc, vs_entry)) = self.resolve_stage_module(
            desc.vertex.module,
            HookShaderStage::Vertex,
            desc.vertex.entry_point,
            desc.vertex.compilation_options.constants,
        ) else {
            self.0
                .shared
                .error_hub
                .report_validation("RenderPipeline requires a valid vertex shader module");
            return RenderPipeline::new(None, saved_layouts);
        };
        let fs_resolved = match &desc.fragment {
            Some(f) => match self.resolve_stage_module(
                f.module,
                HookShaderStage::Fragment,
                f.entry_point,
                f.compilation_options.constants,
            ) {
                Some(pair) => Some(pair),
                None => {
                    self.0
                        .shared
                        .error_hub
                        .report_validation("RenderPipeline requires a valid fragment shader module");
                    return RenderPipeline::new(None, saved_layouts);
                }
            },
            None => None,
        };
        let vs = vs_arc.as_ref();
        let fs = fs_resolved.as_ref().map(|(m, _)| m.as_ref());
        let vbs: Vec<Option<VertexBufferDesc<'_>>> = desc
            .vertex
            .buffers
            .iter()
            .map(|vb_opt| {
                vb_opt.as_ref().map(|vb| VertexBufferDesc {
                    array_stride: vb.array_stride,
                    step_mode: vb.step_mode,
                    attributes: vb.attributes,
                })
            })
            .collect();
        let targets: Vec<Option<ColorTargetDesc>> = desc
            .fragment
            .as_ref()
            .map(|f| {
                f.targets
                    .iter()
                    .map(|t_opt| {
                        t_opt.as_ref().map(|t| ColorTargetDesc {
                            format: t.format,
                            blend: t.blend,
                            write_mask: t.write_mask,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some((i, fmt)) = super::pipeline_check::first_non_renderable_color_target(&targets, self.features()) {
            let label = desc.label.unwrap_or("RenderPipeline");
            self.0.shared.error_hub.report_validation(format!("{label}: color target {i} format {fmt:?} is not color-renderable"));
            return RenderPipeline::new(None, saved_layouts);
        }
        let raw_desc = RenderPipelineDesc {
            layout,
            vertex_entry: vs_entry.as_str(),
            fragment_entry: fs_resolved.as_ref().map(|(_, e)| e.as_str()),
            vertex_buffers: &vbs,
            targets: &targets,
            primitive: desc.primitive,
            depth_stencil: desc.depth_stencil.clone(),
            multisample: desc.multisample,
            cache: desc.cache.and_then(|c| c.raw.as_deref()),
        };
        match super::multiview::create_render_pipeline(&self.0, &raw_desc, desc.multiview_mask, vs, fs, fragment_density_map) {
            Ok(p) => RenderPipeline::new(Some(p), saved_layouts),
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                RenderPipeline::new(None, saved_layouts)
            }
        }
    }

    #[must_use]
    pub fn create_compute_pipeline(&self, desc: &ComputePipelineDescriptor<'_>) -> ComputePipeline {
        let saved_layouts = desc.layout.map(|l| Arc::clone(&l.layouts)).unwrap_or_default();
        let Some(layout) = desc.layout.and_then(|l| l.raw.as_ref()) else {
            self.0
                .shared
                .error_hub
                .report_validation("ComputePipeline requires an explicit layout");
            return ComputePipeline { raw: None, layouts: saved_layouts };
        };
        let Some((module_arc, cs_entry)) = self.resolve_stage_module(
            desc.module,
            HookShaderStage::Compute,
            desc.entry_point,
            desc.compilation_options.constants,
        ) else {
            self.0
                .shared
                .error_hub
                .report_validation("ComputePipeline requires a valid compute shader module");
            return ComputePipeline { raw: None, layouts: saved_layouts };
        };
        let module = module_arc.as_ref();
        let raw_desc = ComputePipelineDesc {
            layout,
            entry_point: cs_entry.as_str(),
            cache: desc.cache.and_then(|c| c.raw.as_deref()),
        };
        match self.0.create_compute_pipeline(&raw_desc, module) {
            Ok(p) => ComputePipeline { raw: Some(p), layouts: saved_layouts },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                ComputePipeline { raw: None, layouts: saved_layouts }
            }
        }
    }

    /// # Safety
    /// Caller guarantees serialized cache bytes came from a trusted source (header is validated).
    #[must_use]
    pub unsafe fn create_pipeline_cache(&self, desc: &PipelineCacheDescriptor<'_>) -> PipelineCache {
        match self.0.create_pipeline_cache(desc.data) {
            Ok(c) => PipelineCache { raw: Some(Arc::new(c)) },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                PipelineCache { raw: None }
            }
        }
    }

    #[must_use]
    pub fn create_query_set(&self, desc: &QuerySetDescriptor<Label<'_>>) -> QuerySet {
        match self.0.create_query_set(desc) {
            Ok(q) => QuerySet { raw: Some(q), ty: desc.ty, count: desc.count },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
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
        let mut raw_planes = Vec::with_capacity(planes.len());
        for p in planes {
            let Some(rv) = &p.raw else { return ExternalTexture { raw: None }; };
            raw_planes.push(rv);
        }
        match self.0.create_external_texture(desc, &raw_planes) {
            Ok(ext) => ExternalTexture { raw: Some(ext) },
            Err(err) => {
                resources::report_vk_error(&self.0.shared.error_hub, &err);
                ExternalTexture { raw: None }
            }
        }
    }

    #[must_use]
    pub fn create_command_encoder(&self, _desc: &CommandEncoderDescriptor<'_>) -> CommandEncoder {
        let hub = Arc::clone(&self.0.shared.error_hub);
        let id = NEXT_ENCODER_ID.fetch_add(1, Ordering::Relaxed);
        let pool = Arc::clone(&self.1);
        match self.0.create_command_encoder() {
            Ok(enc) => CommandEncoder::new(id, Some(enc), pool, hub),
            Err(err) => {
                resources::report_vk_error(&hub, &err);
                CommandEncoder::new(id, None, pool, hub)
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

const INLINE_BIND_GROUP_ENTRIES: usize = 12;
const INLINE_PIPELINE_LAYOUTS: usize = 8;

#[cfg(test)]
mod density_map_tests;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
mod raw_create_tests;
#[cfg(test)]
mod resources_tests;
#[cfg(test)]
mod tests;
