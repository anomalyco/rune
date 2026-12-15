//! Direct Vulkan logical device (`VulkanDevice`), `DeviceKey`, per-subresource image access
//! tracking (`ImageAccessState`), concrete textures/views with cycle-free retirement (P1-4),
//! extension dependency gating (P1-9), and external dmabuf / AHardwareBuffer raw import.

use core::ffi::{CStr, c_char};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ash::{ext, khr, vk};

use super::{VulkanError, check_same_device, lock_unpoison};
use super::allocator::{AllocationKind, AllocatorStats, MemoryClass, VulkanAllocation, VulkanAllocator};
use super::command::{CommandPoolRecycler, VulkanCommandEncoder, VulkanCommandPool};
use super::descriptors::{
    DescriptorArena, VulkanBindGroup, VulkanBindGroupEntry, VulkanBindGroupLayout,
    VulkanPipelineLayout, VulkanSampler, VulkanTextureView, VulkanTextureViewInner,
};
use super::instance::{VulkanAdapter, VulkanInstanceShared, VulkanPhysicalProperties, collect_device_extensions};
use super::pipeline::{
    ComputePipelineDesc, RenderPassKey, RenderPipelineDesc, ShaderError, VulkanComputePipeline,
    VulkanPipelineCache, VulkanRenderPipeline, VulkanShaderModule,
};
use super::readback::{UploadRing, VulkanBuffer};
use super::sync::{RetainedObject, VulkanQueue, VulkanSync};
use crate::error_hub::{DeviceLostCallback, ErrorHub, ErrorScopeGuard, UncapturedErrorHandler};
pub use crate::types::DeviceKey;
use crate::types::{
    AdapterInfo, BindGroupLayoutEntry, BufferDescriptor, DeviceDescriptor, DeviceLostReason,
    ErrorFilter, ExternalTextureDescriptor, Extent3d, Features, InternalCounters, Label, Limits,
    Origin3d, PollStatus, PollType, QuerySetDescriptor, SamplerDescriptor, TexelCopyTextureInfo,
    TextureAspect, TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
    TextureViewDescriptor, TextureViewDimension,
};

/// Tracked layout, stage, and access mask for one `(mip, layer)` image subresource (P1-1, P1-2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageAccessState {
    pub layout: vk::ImageLayout,
    pub stage: vk::PipelineStageFlags,
    pub access: vk::AccessFlags,
}

impl ImageAccessState {
    pub const UNDEFINED: Self = Self {
        layout: vk::ImageLayout::UNDEFINED,
        stage: vk::PipelineStageFlags::TOP_OF_PIPE,
        access: vk::AccessFlags::empty(),
    };
    pub const GENERAL: Self = Self {
        layout: vk::ImageLayout::GENERAL,
        stage: vk::PipelineStageFlags::ALL_COMMANDS,
        access: vk::AccessFlags::MEMORY_WRITE,
    };

    #[must_use]
    pub const fn has_write_access(self) -> bool {
        let write_bits = vk::AccessFlags::TRANSFER_WRITE.as_raw()
            | vk::AccessFlags::COLOR_ATTACHMENT_WRITE.as_raw()
            | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE.as_raw()
            | vk::AccessFlags::SHADER_WRITE.as_raw()
            | vk::AccessFlags::MEMORY_WRITE.as_raw()
            | vk::AccessFlags::HOST_WRITE.as_raw();
        (self.access.as_raw() & write_bits) != 0
    }
}

pub enum Maintenance1Source {
    Extension(khr::maintenance1::Device),
    Promoted,
    None,
}

pub enum TimelineSource {
    Promoted,
    Extension(khr::timeline_semaphore::Device),
    None,
}

#[must_use]
pub fn supports_dedicated_allocation(
    enabled_extensions: &[&CStr],
    instance_api_version: u32,
    device_api_version: u32,
) -> bool {
    enabled_extensions.contains(&khr::dedicated_allocation::NAME)
        || (instance_api_version >= vk::API_VERSION_1_1 && device_api_version >= vk::API_VERSION_1_1)
}

/// Shared Vulkan logical device state (zero `Arc` cycle with `sync::retained`, P1-4).
pub struct VulkanDeviceShared {
    pub key: DeviceKey,
    pub instance: Arc<VulkanInstanceShared>,
    pub physical_device: vk::PhysicalDevice,
    pub raw: ash::Device,
    pub graphics_queue: vk::Queue,
    pub graphics_queue_family: u32,
    pub physical_properties: VulkanPhysicalProperties,
    pub enabled_extensions: Vec<&'static CStr>,
    pub has_dedicated_allocation: bool,
    pub has_incremental_present: bool,
    pub has_sampler_ycbcr_conversion: bool,
    pub has_queue_family_foreign: bool,
    pub has_external_semaphore_fd: bool,
    pub has_external_memory_dma_buf: bool,
    pub has_image_drm_format_modifier: bool,
    pub has_android_hardware_buffer: bool,
    pub has_dual_src_blend: bool,
    pub has_independent_blend: bool,
    pub has_descriptor_indexing: bool,
    pub has_descriptor_binding_partially_bound: bool,
    pub maintenance1: Maintenance1Source,
    pub swapchain_loader: khr::swapchain::Device,
    hardware_lost: AtomicBool,
    error_gen: AtomicU64,
    pub(crate) adapter_info: AdapterInfo,
    pub(crate) features: Features,
    pub(crate) limits: Limits,
    pub(crate) error_hub: Arc<ErrorHub>,
    pub(crate) counters: super::query::VulkanCounters,
    /// Active acquired swapchain frame shared between `Surface`, `Device`, and `Queue` (P1-1).
    pub(crate) active_surface: Mutex<Option<Arc<Mutex<Option<super::swapchain::VulkanSurfaceTexture>>>>>,
    pub(crate) queue_lock: Mutex<()>,
    pub(crate) submit_lock: Mutex<()>,
    pub(crate) allocator: VulkanAllocator,
    pub(crate) render_pass_cache: Mutex<HashMap<RenderPassKey, vk::RenderPass>>,
    pub(crate) command_pools: CommandPoolRecycler,
    pub(crate) descriptor_arena: DescriptorArena,
    pub(crate) upload_ring: UploadRing,
    pub(crate) sync: VulkanSync,
}

impl VulkanDeviceShared {
    /// API-visible device loss (true on either hardware `VK_ERROR_DEVICE_LOST` or after
    /// logical `destroy()` + `poll()`).
    #[inline] #[must_use] pub fn is_lost(&self) -> bool {
        self.hardware_lost.load(Ordering::Acquire) || self.error_hub.is_lost()
    }
    /// True ONLY on actual hardware `VK_ERROR_DEVICE_LOST` (NOT logical `destroy()`), so
    /// retirement and shutdown continue waiting for in-flight GPU work after `device.destroy()`.
    #[inline] #[must_use] pub fn is_hardware_lost(&self) -> bool {
        self.hardware_lost.load(Ordering::Acquire)
    }
    /// Marks hardware device loss WITHOUT invoking user callbacks (safe to call while holding
    /// internal sync/submit locks; follow with `notify_hardware_lost` after releasing all locks).
    #[inline] pub fn mark_hardware_lost_locked(&self) {
        self.hardware_lost.store(true, Ordering::Release);
        self.error_gen.fetch_add(1, Ordering::AcqRel);
    }
    /// Delivers the hardware device-lost callback strictly outside internal sync/submit locks.
    #[inline] pub fn notify_hardware_lost(&self) {
        self.hardware_lost.store(true, Ordering::Release);
        self.error_hub.mark_lost_now(DeviceLostReason::Unknown, "Vulkan device lost");
    }
    /// Marks hardware device loss and notifies listeners (caller MUST NOT hold internal sync locks).
    #[inline] pub fn mark_lost(&self) {
        self.mark_hardware_lost_locked();
        self.notify_hardware_lost();
    }
    #[inline] #[must_use] pub fn error_gen(&self) -> u64 {
        self.error_gen.load(Ordering::Acquire).saturating_add(self.error_hub.error_gen())
    }
    #[inline] pub fn record_error(&self) { self.error_gen.fetch_add(1, Ordering::AcqRel); }

    pub(crate) fn recycle_command_pool(&self, pool: VulkanCommandPool) {
        self.command_pools.recycle(&self.raw, &self.maintenance1, pool);
    }
}

impl Drop for VulkanDeviceShared {
    fn drop(&mut self) {
        if !self.sync.shutdown(self) {
            // Non-device-loss idle wait failure: conservatively leak the parent `VkInstance` ref
            // and skip destroying child pools/allocations/`VkDevice` while live children may run.
            core::mem::forget(Arc::clone(&self.instance));
            return;
        }
        self.upload_ring.destroy_all(&self.raw, &self.allocator);
        self.descriptor_arena.destroy_all(&self.raw);
        self.command_pools.destroy_all(&self.raw);
        let rps: Vec<vk::RenderPass> = lock_unpoison(&self.render_pass_cache).drain().map(|(_, rp)| rp).collect();
        for rp in rps {
            // SAFETY: all pipelines and command pools are already destroyed.
            unsafe { self.raw.destroy_render_pass(rp, None) };
        }
        self.allocator.destroy_all(&self.raw);
        // SAFETY: zero child objects remain live when `VulkanDeviceShared` drops.
        unsafe { self.raw.destroy_device(None) };
    }
}

/// Concrete direct Vulkan logical device handle.
#[derive(Clone)]
pub struct VulkanDevice {
    pub(crate) shared: Arc<VulkanDeviceShared>,
}

impl VulkanDevice {
    pub(crate) fn open(
        adapter: &VulkanAdapter,
        _desc: &DeviceDescriptor<Label<'_>>,
    ) -> Result<(Self, VulkanQueue), VulkanError> {
        let enabled_extensions = collect_device_extensions(adapter);
        let dev_ver = adapter.device_api_version;
        let inst_ver = adapter.instance.api_version;

        // SAFETY: `adapter.physical_device` is valid on `adapter.instance.raw`.
        let sup_v10 = unsafe { adapter.instance.raw.get_physical_device_features(adapter.physical_device) };
        let enabled_v10 = vk::PhysicalDeviceFeatures {
            dual_src_blend: sup_v10.dual_src_blend,
            independent_blend: sup_v10.independent_blend,
            sampler_anisotropy: sup_v10.sampler_anisotropy,
            image_cube_array: sup_v10.image_cube_array,
            depth_clamp: sup_v10.depth_clamp,
            fill_mode_non_solid: sup_v10.fill_mode_non_solid,
            fragment_stores_and_atomics: sup_v10.fragment_stores_and_atomics,
            vertex_pipeline_stores_and_atomics: sup_v10.vertex_pipeline_stores_and_atomics,
            shader_clip_distance: sup_v10.shader_clip_distance,
            ..Default::default()
        };

        let can_f2 = inst_ver >= vk::API_VERSION_1_1 || adapter.instance.get_props2_loader.is_some();
        let can_ycbcr = dev_ver >= vk::API_VERSION_1_1 || enabled_extensions.contains(&khr::sampler_ycbcr_conversion::NAME);
        let can_timeline = dev_ver >= vk::API_VERSION_1_2 || enabled_extensions.contains(&khr::timeline_semaphore::NAME);
        let can_indexing = dev_ver >= vk::API_VERSION_1_2 || enabled_extensions.contains(&ext::descriptor_indexing::NAME);

        let mut q_ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
        let mut q_timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
        let mut q_indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default();

        if can_f2 {
            let mut f2 = vk::PhysicalDeviceFeatures2::default();
            if can_ycbcr { f2 = f2.push_next(&mut q_ycbcr); }
            if can_timeline { f2 = f2.push_next(&mut q_timeline); }
            if can_indexing { f2 = f2.push_next(&mut q_indexing); }
            if inst_ver >= vk::API_VERSION_1_1 {
                // SAFETY: `f2` and chained feature structs are valid writable structs.
                unsafe { adapter.instance.raw.get_physical_device_features2(adapter.physical_device, &mut f2) };
            } else if let Some(loader) = adapter.instance.get_props2_loader.as_ref() {
                // SAFETY: `VK_KHR_get_physical_device_properties2` loader is live.
                unsafe { loader.get_physical_device_features2(adapter.physical_device, &mut f2) };
            }
        }

        let has_ycbcr = can_ycbcr && q_ycbcr.sampler_ycbcr_conversion == vk::TRUE;
        let has_timeline = can_timeline && q_timeline.timeline_semaphore == vk::TRUE;
        let has_partially_bound = can_indexing && q_indexing.descriptor_binding_partially_bound == vk::TRUE;
        let has_indexing = can_indexing
            && (has_partially_bound || q_indexing.runtime_descriptor_array == vk::TRUE);

        let mut en_ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default()
            .sampler_ycbcr_conversion(has_ycbcr);
        let mut en_timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default()
            .timeline_semaphore(has_timeline);
        let mut en_indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default()
            .descriptor_binding_partially_bound(has_partially_bound)
            .runtime_descriptor_array(q_indexing.runtime_descriptor_array == vk::TRUE)
            .shader_sampled_image_array_non_uniform_indexing(
                q_indexing.shader_sampled_image_array_non_uniform_indexing == vk::TRUE,
            );

        let priorities = [1.0f32];
        let queue_infos = [vk::DeviceQueueCreateInfo::default()
            .queue_family_index(adapter.graphics_queue_family)
            .queue_priorities(&priorities)];
        let ext_ptrs: Vec<*const c_char> = enabled_extensions.iter().map(|c| c.as_ptr()).collect();

        let mut create_info = vk::DeviceCreateInfo::default()
            .queue_create_infos(&queue_infos)
            .enabled_extension_names(&ext_ptrs)
            .enabled_features(&enabled_v10);
        if has_ycbcr { create_info = create_info.push_next(&mut en_ycbcr); }
        if has_timeline { create_info = create_info.push_next(&mut en_timeline); }
        if has_indexing { create_info = create_info.push_next(&mut en_indexing); }

        // SAFETY: `create_info` and all chained structs outlive `vkCreateDevice`.
        let raw = unsafe { adapter.instance.raw.create_device(adapter.physical_device, &create_info, None) }
            .map_err(|e| VulkanError::from_vk("vkCreateDevice", e))?;
        // SAFETY: queue 0 on `graphics_queue_family` was requested in `queue_infos`.
        let graphics_queue = unsafe { raw.get_device_queue(adapter.graphics_queue_family, 0) };

        let maintenance1 = if enabled_extensions.contains(&khr::maintenance1::NAME) {
            Maintenance1Source::Extension(khr::maintenance1::Device::new(&adapter.instance.raw, &raw))
        } else if inst_ver >= vk::API_VERSION_1_1 && dev_ver >= vk::API_VERSION_1_1 {
            Maintenance1Source::Promoted
        } else {
            Maintenance1Source::None
        };
        let timeline_src = if has_timeline {
            if dev_ver >= vk::API_VERSION_1_2 {
                TimelineSource::Promoted
            } else {
                TimelineSource::Extension(khr::timeline_semaphore::Device::new(&adapter.instance.raw, &raw))
            }
        } else {
            TimelineSource::None
        };

        let has_dedicated = supports_dedicated_allocation(&enabled_extensions, inst_ver, dev_ver);
        let swapchain_loader = khr::swapchain::Device::new(&adapter.instance.raw, &raw);
        let sync = match VulkanSync::new(&raw, timeline_src) {
            Ok(s) => s,
            Err(err) => {
                // SAFETY: clean up logical device on sync initialization error.
                unsafe { raw.destroy_device(None) };
                return Err(err);
            }
        };
        let allocator = VulkanAllocator::new(
            adapter.memory_properties,
            adapter.physical_properties.non_coherent_atom_size,
            adapter.physical_properties.max_memory_allocation_count,
            has_dedicated,
        );

        let shared = Arc::new(VulkanDeviceShared {
            key: DeviceKey::next(),
            instance: Arc::clone(&adapter.instance),
            physical_device: adapter.physical_device,
            raw,
            graphics_queue,
            graphics_queue_family: adapter.graphics_queue_family,
            physical_properties: adapter.physical_properties,
            has_dedicated_allocation: has_dedicated,
            has_incremental_present: enabled_extensions.contains(&khr::incremental_present::NAME),
            has_sampler_ycbcr_conversion: has_ycbcr,
            has_queue_family_foreign: enabled_extensions.contains(&ext::queue_family_foreign::NAME),
            has_external_semaphore_fd: enabled_extensions.contains(&khr::external_semaphore_fd::NAME),
            has_external_memory_dma_buf: enabled_extensions.contains(&ext::external_memory_dma_buf::NAME),
            has_image_drm_format_modifier: enabled_extensions.contains(&ext::image_drm_format_modifier::NAME),
            has_android_hardware_buffer: enabled_extensions.contains(&ash::android::external_memory_android_hardware_buffer::NAME),
            has_dual_src_blend: enabled_v10.dual_src_blend == vk::TRUE,
            has_independent_blend: enabled_v10.independent_blend == vk::TRUE,
            has_descriptor_indexing: has_indexing,
            has_descriptor_binding_partially_bound: has_partially_bound,
            enabled_extensions,
            maintenance1,
            swapchain_loader,
            hardware_lost: AtomicBool::new(false),
            error_gen: AtomicU64::new(0),
            adapter_info: adapter.get_info(),
            features: adapter.features(),
            limits: adapter.limits().clone(),
            error_hub: ErrorHub::new(),
            counters: super::query::VulkanCounters::default(),
            active_surface: Mutex::new(None),
            queue_lock: Mutex::new(()),
            submit_lock: Mutex::new(()),
            allocator,
            render_pass_cache: Mutex::new(HashMap::new()),
            command_pools: CommandPoolRecycler::default(),
            descriptor_arena: DescriptorArena::new(),
            upload_ring: UploadRing::new(),
            sync,
        });

        let queue = VulkanQueue::new(Arc::clone(&shared));
        Ok((Self { shared }, queue))
    }

    #[must_use] pub fn key(&self) -> DeviceKey { self.shared.key }
    #[must_use] pub fn is_lost(&self) -> bool { self.shared.is_lost() }
    #[must_use] pub fn error_gen(&self) -> u64 { self.shared.error_gen() }
    #[must_use] pub fn physical_properties(&self) -> &VulkanPhysicalProperties { &self.shared.physical_properties }
    #[must_use] pub fn raw(&self) -> &ash::Device { &self.shared.raw }
    #[must_use] pub fn raw_vk_instance(&self) -> &ash::Instance { &self.shared.instance.raw }
    #[must_use] pub fn raw_physical_device(&self) -> vk::PhysicalDevice { self.shared.physical_device }
    #[must_use] pub fn raw_vk_device(&self) -> &ash::Device { &self.shared.raw }
    #[must_use] pub fn features(&self) -> Features { self.shared.features }
    #[must_use] pub fn limits(&self) -> Limits { self.shared.limits.clone() }
    #[must_use] pub fn adapter_info(&self) -> AdapterInfo { self.shared.adapter_info.clone() }
    #[must_use] pub fn push_error_scope(&self, filter: ErrorFilter) -> ErrorScopeGuard {
        self.shared.error_hub.push_error_scope(filter)
    }
    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) {
        self.shared.error_hub.on_uncaptured_error(handler);
    }
    pub fn set_device_lost_callback(&self, cb: DeviceLostCallback) {
        self.shared.error_hub.set_device_lost_callback(cb);
    }
    pub fn destroy(&self) {
        self.shared.error_hub.destroy();
    }
    #[must_use] pub fn get_internal_counters(&self) -> InternalCounters {
        self.shared.counters.snapshot()
    }
    #[must_use] pub fn graphics_queue_family(&self) -> u32 { self.shared.graphics_queue_family }
    #[must_use] pub fn uses_timeline_semaphore(&self) -> bool { self.shared.sync.uses_timeline_semaphore() }
    #[must_use] pub fn allocator_stats(&self) -> AllocatorStats { self.shared.allocator.stats() }
    #[must_use] pub fn has_incremental_present(&self) -> bool { self.shared.has_incremental_present }
    #[must_use] pub fn has_sampler_ycbcr_conversion(&self) -> bool { self.shared.has_sampler_ycbcr_conversion }
    #[must_use] pub fn has_queue_family_foreign(&self) -> bool { self.shared.has_queue_family_foreign }
    #[must_use] pub fn has_external_semaphore_fd(&self) -> bool { self.shared.has_external_semaphore_fd }
    #[must_use] pub fn has_external_memory_dma_buf(&self) -> bool { self.shared.has_external_memory_dma_buf }
    #[must_use] pub fn has_image_drm_format_modifier(&self) -> bool { self.shared.has_image_drm_format_modifier }
    #[must_use] pub fn has_android_hardware_buffer(&self) -> bool { self.shared.has_android_hardware_buffer }
    #[must_use] pub fn has_dual_src_blend(&self) -> bool { self.shared.has_dual_src_blend }
    #[must_use] pub fn has_independent_blend(&self) -> bool { self.shared.has_independent_blend }
    #[must_use] pub fn has_descriptor_indexing(&self) -> bool { self.shared.has_descriptor_indexing }
    #[must_use] pub fn strong_ref_count(&self) -> usize { Arc::strong_count(&self.shared) }

    pub fn create_buffer(&self, desc: &BufferDescriptor<Label<'_>>) -> Result<VulkanBuffer, VulkanError> {
        VulkanBuffer::new(&self.shared, desc)
    }

    pub fn create_texture(&self, desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>) -> Result<VulkanTexture, VulkanError> {
        let mut flags = vk::ImageCreateFlags::empty();
        if !desc.view_formats.is_empty() { flags |= vk::ImageCreateFlags::MUTABLE_FORMAT; }
        // P2-2: `CUBE_COMPATIBLE` requires square 2D images with >= 6 array layers.
        if desc.dimension == TextureDimension::D2
            && desc.size.width == desc.size.height
            && desc.size.depth_or_array_layers >= 6
        {
            flags |= vk::ImageCreateFlags::CUBE_COMPATIBLE;
        }
        let array_layers = if desc.dimension == TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers.max(1) };
        let depth = if desc.dimension == TextureDimension::D3 { desc.size.depth_or_array_layers.max(1) } else { 1 };
        let mip_levels = desc.mip_level_count.max(1);
        let info = vk::ImageCreateInfo::default()
            .flags(flags)
            .image_type(super::texture_dim_to_vk(desc.dimension))
            .format(super::texture_format_to_vk(desc.format))
            .extent(vk::Extent3D { width: desc.size.width.max(1), height: desc.size.height.max(1), depth })
            .mip_levels(mip_levels)
            .array_layers(array_layers)
            .samples(super::sample_count_to_vk(desc.sample_count))
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(super::texture_usage_to_vk(desc.usage, desc.format))
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);

        // SAFETY: `info` has valid dimensions, format, and usage flags.
        let raw = unsafe { self.shared.raw.create_image(&info, None) }
            .map_err(|e| VulkanError::from_vk("vkCreateImage", e))?;
        // SAFETY: `raw` is a live `VkImage` on `self.shared.raw`.
        let reqs = unsafe { self.shared.raw.get_image_memory_requirements(raw) };
        let alloc = match self.shared.allocator.allocate(&self.shared.raw, reqs, MemoryClass::GpuOnly, AllocationKind::Image(raw)) {
            Ok(a) => a,
            Err(err) => {
                // SAFETY: destroy unbound image on allocation failure.
                unsafe { self.shared.raw.destroy_image(raw, None) };
                return Err(err);
            }
        };
        // SAFETY: `alloc` satisfies `reqs` for `raw`.
        if let Err(err) = unsafe { self.shared.raw.bind_image_memory(raw, alloc.memory(), alloc.offset()) } {
            // SAFETY: destroy unbound image before freeing memory.
            unsafe { self.shared.raw.destroy_image(raw, None) };
            self.shared.allocator.free(&self.shared.raw, alloc);
            return Err(VulkanError::from_vk("vkBindImageMemory", err));
        }

        let subresources = (mip_levels as usize).saturating_mul(array_layers as usize).max(1);
        Ok(VulkanTexture {
            inner: Arc::new(VulkanTextureInner {
                shared: Arc::clone(&self.shared),
                raw,
                memory: TextureMemoryKind::Owned(Some(alloc)),
                format: desc.format,
                extent: desc.size,
                mip_level_count: mip_levels,
                array_layer_count: array_layers,
                sample_count: desc.sample_count.max(1),
                dimension: desc.dimension,
                usage: desc.usage,
                view_components: vk::ComponentMapping::default(),
                subresource_states: Mutex::new(vec![ImageAccessState::UNDEFINED; subresources]),
                last_used_serial: AtomicU64::new(0),
                _live: Some(super::query::VkLive::new(&self.shared.counters.textures)),
            }),
        })
    }

    /// Wraps an external `VkImage` (dmabuf / `AHardwareBuffer`) with identity component swizzle.
    ///
    /// # Safety
    ///
    /// `raw_image` must be a valid `VkImage` on `self` matching `desc`, kept alive until
    /// `drop_callback` runs.
    pub unsafe fn texture_from_raw(
        &self,
        raw_image: vk::Image,
        desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
        drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
    ) -> VulkanTexture {
        // SAFETY: delegates to `texture_from_raw_with_components` with identity mapping.
        unsafe { self.texture_from_raw_with_components(raw_image, desc, drop_callback, vk::ComponentMapping::default()) }
    }

    /// Wraps an external `VkImage`, attaching `view_components` to every `VkImageView`.
    ///
    /// # Safety
    ///
    /// Same as [`Self::texture_from_raw`], plus `view_components` must be valid for `desc.usage`.
    pub unsafe fn texture_from_raw_with_components(
        &self,
        raw_image: vk::Image,
        desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
        drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
        view_components: vk::ComponentMapping,
    ) -> VulkanTexture {
        let array_layers = if desc.dimension == TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers.max(1) };
        let mip_levels = desc.mip_level_count.max(1);
        let subresources = (mip_levels as usize).saturating_mul(array_layers as usize).max(1);
        VulkanTexture {
            inner: Arc::new(VulkanTextureInner {
                shared: Arc::clone(&self.shared),
                raw: raw_image,
                memory: TextureMemoryKind::External { drop_callback },
                format: desc.format,
                extent: desc.size,
                mip_level_count: mip_levels,
                array_layer_count: array_layers,
                sample_count: desc.sample_count.max(1),
                dimension: desc.dimension,
                usage: desc.usage,
                view_components,
                subresource_states: Mutex::new(vec![ImageAccessState::GENERAL; subresources]),
                last_used_serial: AtomicU64::new(0),
                _live: Some(super::query::VkLive::new(&self.shared.counters.textures)),
            }),
        }
    }

    pub fn create_sampler(&self, desc: &SamplerDescriptor<Label<'_>>) -> Result<VulkanSampler, VulkanError> {
        VulkanSampler::new(&self.shared, desc)
    }

    pub fn create_bind_group_layout(&self, entries: &[BindGroupLayoutEntry]) -> Result<Arc<VulkanBindGroupLayout>, VulkanError> {
        Ok(Arc::new(VulkanBindGroupLayout::new(&self.shared, entries)?))
    }

    pub fn create_bind_group(
        &self,
        layout: &Arc<VulkanBindGroupLayout>,
        entries: &[VulkanBindGroupEntry<'_>],
    ) -> Result<VulkanBindGroup, VulkanError> {
        VulkanBindGroup::new(&self.shared, layout, entries)
    }

    pub fn create_pipeline_layout(
        &self,
        layouts: &[&Arc<VulkanBindGroupLayout>],
        push_constants: &[vk::PushConstantRange],
    ) -> Result<Arc<VulkanPipelineLayout>, VulkanError> {
        Ok(Arc::new(VulkanPipelineLayout::new(&self.shared, layouts, push_constants)?))
    }

    pub fn create_shader_spv(&self, spirv: &[u32]) -> Result<VulkanShaderModule, ShaderError> {
        VulkanShaderModule::from_spv(&self.shared, spirv)
    }

    pub fn create_shader_spv_bytes(&self, bytes: &[u8]) -> Result<VulkanShaderModule, ShaderError> {
        VulkanShaderModule::from_spv_bytes(&self.shared, bytes)
    }

    /// Creates a shader module from WGSL via `builtin_spv` or the registered `rune_gpu::wgsl` hook.
    pub fn create_shader_wgsl(&self, wgsl: &str) -> Result<VulkanShaderModule, VulkanError> {
        self.create_shader_wgsl_with_constants(wgsl, &[])
    }

    /// Same as [`Self::create_shader_wgsl`] with optional pipeline override `constants`.
    pub fn create_shader_wgsl_with_constants(
        &self,
        wgsl: &str,
        constants: &[(&str, f64)],
    ) -> Result<VulkanShaderModule, VulkanError> {
        if let Some(words) = crate::builtin_spv::lookup_builtin_spv_with_constants(wgsl, constants) {
            return Ok(VulkanShaderModule::from_spv(&self.shared, words)?);
        }
        match crate::wgsl::compile_wgsl_to_spirv(wgsl, constants) {
            Some(Ok(words)) => Ok(VulkanShaderModule::from_spv(&self.shared, &words)?),
            Some(Err(err)) => Err(VulkanError::InvalidArgument(err)),
            None => Err(VulkanError::Unsupported(
                "WGSL source not found in precompiled builtin_spv archive",
            )),
        }
    }

    pub fn create_query_set(
        &self,
        desc: &QuerySetDescriptor<Label<'_>>,
    ) -> Result<super::query::VulkanQuerySet, VulkanError> {
        super::query::VulkanQuerySet::new(&self.shared, desc)
    }

    pub fn create_external_texture(
        &self,
        desc: &ExternalTextureDescriptor<Label<'_>>,
        planes: &[&VulkanTextureView],
    ) -> Result<super::query::VulkanExternalTexture, VulkanError> {
        super::query::VulkanExternalTexture::new(&self.shared, desc, planes)
    }

    pub fn create_pipeline_cache(&self, initial_data: Option<&[u8]>) -> Result<VulkanPipelineCache, VulkanError> {
        VulkanPipelineCache::new(&self.shared, initial_data)
    }

    pub fn create_render_pipeline(
        &self,
        desc: &RenderPipelineDesc<'_>,
        vertex: &VulkanShaderModule,
        fragment: Option<&VulkanShaderModule>,
    ) -> Result<VulkanRenderPipeline, VulkanError> {
        check_same_device(&self.shared, &vertex.shared)?;
        if let Some(f) = fragment { check_same_device(&self.shared, &f.shared)?; }
        VulkanRenderPipeline::from_modules(&self.shared, desc, vertex.raw(), fragment.map(VulkanShaderModule::raw))
    }

    pub fn create_render_pipeline_from_spv(
        &self,
        desc: &RenderPipelineDesc<'_>,
        vertex_spv: &[u32],
        fragment_spv: Option<&[u32]>,
    ) -> Result<VulkanRenderPipeline, VulkanError> {
        VulkanRenderPipeline::from_spv(&self.shared, desc, vertex_spv, fragment_spv)
    }

    pub fn create_compute_pipeline(
        &self,
        desc: &ComputePipelineDesc<'_>,
        module: &VulkanShaderModule,
    ) -> Result<VulkanComputePipeline, VulkanError> {
        check_same_device(&self.shared, &module.shared)?;
        VulkanComputePipeline::from_module(&self.shared, desc, module.raw())
    }

    pub fn create_compute_pipeline_from_spv(
        &self,
        desc: &ComputePipelineDesc<'_>,
        compute_spv: &[u32],
    ) -> Result<VulkanComputePipeline, VulkanError> {
        VulkanComputePipeline::from_spv(&self.shared, desc, compute_spv)
    }

    pub fn create_command_encoder(&self) -> Result<VulkanCommandEncoder, VulkanError> {
        VulkanCommandEncoder::new(&self.shared)
    }

    pub fn poll(&self, poll_type: PollType<u64>) -> Result<PollStatus, VulkanError> {
        self.shared.error_hub.fire_pending_destroy_on_poll();
        match poll_type {
            PollType::Poll => {
                let completed = self.shared.sync.poll_completed(&self.shared)?;
                if completed >= self.shared.sync.last_submitted_serial() {
                    Ok(PollStatus::QueueEmpty)
                } else {
                    Ok(PollStatus::Poll)
                }
            }
            PollType::Wait { submission_index, timeout } => {
                let target = submission_index.unwrap_or_else(|| self.shared.sync.last_submitted_serial());
                if self.shared.sync.wait_for_serial(&self.shared, target, timeout)? {
                    Ok(PollStatus::WaitSucceeded)
                } else {
                    Err(VulkanError::Vulkan { op: "poll(Wait)", code: vk::Result::TIMEOUT })
                }
            }
        }
    }
}

pub enum TextureMemoryKind {
    Owned(Option<VulkanAllocation>),
    External { drop_callback: Option<Box<dyn FnOnce() + Send + Sync>> },
    Swapchain,
}

pub(crate) struct VulkanTextureInner {
    pub(crate) shared: Arc<VulkanDeviceShared>,
    pub(crate) raw: vk::Image,
    pub(crate) memory: TextureMemoryKind,
    pub(crate) format: TextureFormat,
    pub(crate) extent: Extent3d,
    pub(crate) mip_level_count: u32,
    pub(crate) array_layer_count: u32,
    pub(crate) sample_count: u32,
    pub(crate) dimension: TextureDimension,
    pub(crate) usage: TextureUsages,
    pub(crate) view_components: vk::ComponentMapping,
    pub(crate) subresource_states: Mutex<Vec<ImageAccessState>>,
    pub(crate) last_used_serial: AtomicU64,
    pub(crate) _live: Option<super::query::VkLive>,
}

impl VulkanTextureInner {
    #[inline]
    pub(crate) fn subresource_index(&self, mip: u32, layer: u32) -> usize {
        (mip as usize)
            .saturating_mul(self.array_layer_count as usize)
            .saturating_add(layer as usize)
    }

    pub(crate) fn snapshot_subresource(&self, mip: u32, layer: u32) -> ImageAccessState {
        let idx = self.subresource_index(mip, layer);
        lock_unpoison(&self.subresource_states)
            .get(idx)
            .copied()
            .unwrap_or(ImageAccessState::UNDEFINED)
    }

    pub(crate) fn mark_used(&self, serial: u64) {
        self.last_used_serial.fetch_max(serial, Ordering::AcqRel);
    }
}

impl Drop for VulkanTextureInner {
    fn drop(&mut self) {
        let used = self.last_used_serial.load(Ordering::Acquire);
        match &mut self.memory {
            TextureMemoryKind::Owned(alloc) => {
                let obj = RetainedObject::Image { raw: self.raw, allocation: alloc.take() };
                self.shared.sync.retire_at(&self.shared, used, obj);
            }
            TextureMemoryKind::External { drop_callback } => {
                if let Some(cb) = drop_callback.take() {
                    self.shared.sync.retire_at(&self.shared, used, RetainedObject::Callback(cb));
                }
            }
            TextureMemoryKind::Swapchain => {}
        }
    }
}

#[derive(Clone)]
pub struct VulkanTexture {
    pub(crate) inner: Arc<VulkanTextureInner>,
}

impl VulkanTexture {
    #[must_use] pub fn raw(&self) -> vk::Image { self.inner.raw }
    #[must_use] pub fn format(&self) -> TextureFormat { self.inner.format }
    #[must_use] pub fn extent(&self) -> Extent3d { self.inner.extent }
    #[must_use] pub fn size(&self) -> Extent3d { self.inner.extent }
    #[must_use] pub fn width(&self) -> u32 { self.inner.extent.width }
    #[must_use] pub fn height(&self) -> u32 { self.inner.extent.height }
    #[must_use] pub fn depth_or_array_layers(&self) -> u32 { self.inner.extent.depth_or_array_layers }
    #[must_use] pub fn dimension(&self) -> TextureDimension { self.inner.dimension }
    #[must_use] pub fn as_image_copy(&self) -> TexelCopyTextureInfo<&Self> {
        TexelCopyTextureInfo { texture: self, mip_level: 0, origin: Origin3d::ZERO, aspect: TextureAspect::All }
    }
    pub fn destroy(&self) {}
    #[must_use] pub fn mip_level_count(&self) -> u32 { self.inner.mip_level_count }
    #[must_use] pub fn array_layer_count(&self) -> u32 { self.inner.array_layer_count }
    #[must_use] pub fn sample_count(&self) -> u32 { self.inner.sample_count }
    #[must_use] pub fn usage(&self) -> TextureUsages { self.inner.usage }
    pub fn view_components(&self) -> vk::ComponentMapping { self.inner.view_components }
    #[must_use] pub fn is_dedicated_allocation(&self) -> bool {
        matches!(&self.inner.memory, TextureMemoryKind::Owned(Some(a)) if a.is_dedicated())
    }

    /// Returns the globally committed layout for `(mip_level, array_layer)`.
    #[must_use]
    pub fn committed_layout(&self, mip_level: u32, array_layer: u32) -> vk::ImageLayout {
        self.inner.snapshot_subresource(mip_level, array_layer).layout
    }

    pub fn create_view(&self, desc: &TextureViewDescriptor<Label<'_>>) -> Result<VulkanTextureView, VulkanError> {
        let format = desc.format.unwrap_or(self.inner.format);
        let dim = desc.dimension.unwrap_or(match self.inner.dimension {
            TextureDimension::D1 => TextureViewDimension::D1,
            TextureDimension::D2 if self.inner.array_layer_count > 1 => TextureViewDimension::D2Array,
            TextureDimension::D2 => TextureViewDimension::D2,
            TextureDimension::D3 => TextureViewDimension::D3,
        });
        let level_count = desc.mip_level_count.unwrap_or(self.inner.mip_level_count.saturating_sub(desc.base_mip_level)).max(1);
        let layer_count = desc.array_layer_count.unwrap_or(self.inner.array_layer_count.saturating_sub(desc.base_array_layer)).max(1);
        let info = vk::ImageViewCreateInfo::default()
            .image(self.inner.raw)
            .view_type(super::texture_view_dim_to_vk(dim))
            .format(super::texture_format_to_vk(format))
            .components(self.inner.view_components)
            .subresource_range(vk::ImageSubresourceRange {
                aspect_mask: super::texture_aspect_flags(format, desc.aspect),
                base_mip_level: desc.base_mip_level,
                level_count,
                base_array_layer: desc.base_array_layer,
                layer_count,
            });
        // SAFETY: `self.inner.raw` is kept alive by the view's `Arc`.
        let raw = unsafe { self.inner.shared.raw.create_image_view(&info, None) }
            .map_err(|e| VulkanError::from_vk("vkCreateImageView", e))?;
        Ok(VulkanTextureView {
            inner: Arc::new(VulkanTextureViewInner {
                shared: Arc::clone(&self.inner.shared),
                raw,
                texture: Some(Arc::clone(&self.inner)),
                format,
                extent: self.inner.extent.mip_level_size(desc.base_mip_level, self.inner.dimension),
                sample_count: self.inner.sample_count,
                base_mip_level: desc.base_mip_level,
                mip_level_count: level_count,
                base_array_layer: desc.base_array_layer,
                array_layer_count: layer_count,
                last_used_serial: AtomicU64::new(0),
                _live: super::query::VkLive::new(&self.inner.shared.counters.texture_views),
            }),
        })
    }
}

