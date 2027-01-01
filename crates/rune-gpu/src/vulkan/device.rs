//! Direct Vulkan logical device (`VulkanDevice`), `DeviceKey`, per-subresource image access
//! tracking (`ImageAccessState`), concrete textures/views with cycle-free retirement (P1-4),
//! extension dependency gating (P1-9), and external dmabuf / AHardwareBuffer raw import.

use core::ffi::{CStr, c_char};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use rune_core::FxHashMap;

use super::vk_ffi as vk;

use super::{VulkanError, check_same_device, lock_unpoison};
use super::allocator::{AllocatorStats, VulkanAllocator};
use super::buffer::{UploadRing, VulkanBuffer};
use super::command::{CommandPoolRecycler, VulkanCommandEncoder, VulkanCommandPool, scratch::EncoderScratchPool};
use super::descriptors::{
    DescriptorArena, VulkanBindGroup, VulkanBindGroupEntry, VulkanBindGroupLayout,
    VulkanPipelineLayout, VulkanSampler, VulkanTextureView,
};
use super::instance::{VulkanAdapter, VulkanInstanceShared, VulkanPhysicalProperties, collect_device_extensions};
use super::pipeline::{
    ComputePipelineDesc, RenderPassKey, RenderPipelineDesc, ShaderError, VulkanComputePipeline,
    VulkanPipelineCache, VulkanRenderPipeline, VulkanShaderModule,
};
use super::sync::{VulkanQueue, VulkanSync};
use crate::error_hub::{DeviceLostCallback, ErrorHub, ErrorScopeGuard, UncapturedErrorHandler};
pub use crate::types::DeviceKey;
use crate::types::{
    AdapterInfo, BindGroupLayoutEntry, BufferDescriptor, DeviceDescriptor, DeviceLostReason,
    ErrorFilter, ExternalTextureDescriptor, Features, InternalCounters, Label, Limits,
    PollStatus, PollType, QuerySetDescriptor, SamplerDescriptor,
    TextureDescriptor, TextureDimension, TextureFormat, TextureUsages,
};

#[path = "framebuffer_cache.rs"]
pub(crate) mod framebuffer_cache;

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

#[must_use]
pub fn supports_dedicated_allocation(
    enabled_extensions: &[&CStr],
    instance_api_version: u32,
    device_api_version: u32,
) -> bool {
    enabled_extensions.contains(&vk::KHR_DEDICATED_ALLOCATION_NAME)
        || (instance_api_version >= vk::API_VERSION_1_1 && device_api_version >= vk::API_VERSION_1_1)
}

/// Shared Vulkan logical device state (zero `Arc` cycle with `sync::retained`, P1-4).
pub struct VulkanDeviceShared {
    pub key: DeviceKey,
    /// Dropped after `Drop::drop` destroys Rune's child objects and before `instance` drops.
    pub(crate) _keep_alive: Option<Box<dyn core::any::Any + Send + Sync>>,
    pub instance: Arc<VulkanInstanceShared>,
    pub physical_device: vk::PhysicalDevice,
    pub raw: vk::Device,
    pub graphics_queue: vk::Queue,
    pub graphics_queue_family: u32,
    pub physical_properties: VulkanPhysicalProperties,
    pub enabled_extensions: Vec<&'static CStr>,
    pub has_dedicated_allocation: bool,
    pub has_incremental_present: bool,
    pub has_display_timing: bool,
    pub has_sampler_ycbcr_conversion: bool,
    pub has_queue_family_foreign: bool,
    pub has_external_semaphore_fd: bool,
    pub has_external_fence_fd: bool,
    pub has_external_memory_dma_buf: bool,
    pub has_image_drm_format_modifier: bool,
    pub has_android_hardware_buffer: bool,
    pub has_dual_src_blend: bool,
    pub has_independent_blend: bool,
    pub has_depth_clamp: bool,
    pub has_fill_mode_non_solid: bool,
    pub has_descriptor_indexing: bool,
    pub has_descriptor_binding_partially_bound: bool,
    pub has_extended_usage: bool,
    pub has_image_format_list: bool,
    pub has_storage_push_constant_16: bool,
    pub(crate) externally_created: bool, pub(crate) owns_raw: bool,
    pub(crate) fdm_support: super::exports::density_map::VulkanFragmentDensityMapSupport,
    pub(crate) indirect_caps: super::indirect::VulkanIndirectCaps,
    pub(crate) pipeline_limits: super::pipeline_check::VulkanPipelineLimits,

    pub(crate) hardware_lost: AtomicBool,
    pub(crate) error_gen: AtomicU64,
    pub(crate) adapter_info: AdapterInfo,
    pub(crate) features: Features,
    pub(crate) limits: Limits,
    pub(crate) error_hub: Arc<ErrorHub>,
    pub(crate) counters: super::query::VulkanCounters,
    /// Active acquired swapchain frames keyed by swapchain `VkImage`, shared between `Surface`,
    /// `Device`, and `Queue` so unrelated submits never consume another surface's sync (P0-2).
    pub(crate) active_surfaces: Mutex<FxHashMap<vk::Image, Arc<Mutex<Option<super::swapchain::VulkanSurfaceTexture>>>>>,
    pub(crate) queue_lock: Mutex<()>,
    pub(crate) submit_lock: Mutex<()>,
    pub(crate) allocator: VulkanAllocator,
    pub(crate) render_pass_cache: Mutex<FxHashMap<(RenderPassKey, u32), vk::RenderPass>>,
    pub(crate) framebuffers: framebuffer_cache::FramebufferCache,
    pub(crate) command_pools: CommandPoolRecycler,
    pub(crate) encoder_scratch: EncoderScratchPool,
    pub(crate) descriptor_arena: DescriptorArena,
    pub(crate) upload_ring: UploadRing,
    pub(crate) pending_init_textures: Mutex<Vec<Weak<VulkanTextureInner>>>,
    pub(crate) pending_writes: super::sync::PendingWritesSlot,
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
        self.command_pools.recycle(&self.raw, pool);
    }
}

impl Drop for VulkanDeviceShared {
    fn drop(&mut self) {
        lock_unpoison(&self.pending_init_textures).clear();
        self.encoder_scratch.clear();
        if !self.sync.shutdown(self) {
            // Non-device-loss idle wait failure: conservatively leak the parent `VkInstance` ref
            // and skip destroying child pools/allocations/`VkDevice` while live children may run.
            core::mem::forget(self._keep_alive.take());
            core::mem::forget(Arc::clone(&self.instance));
            return;
        }
        self.upload_ring.destroy_all(&self.raw, &self.allocator);
        self.descriptor_arena.destroy_all(&self.raw);
        self.command_pools.destroy_all(&self.raw);
        self.framebuffers.destroy_all(&self.raw);
        let rps: Vec<vk::RenderPass> = lock_unpoison(&self.render_pass_cache).drain().map(|(_, rp)| rp).collect();
        for rp in rps {
            // SAFETY: all pipelines, framebuffers, and command pools are already destroyed.
            unsafe { self.raw.destroy_render_pass(rp) };
        }
        self.allocator.destroy_all(&self.raw);
        // SAFETY: zero child objects remain live; adopted devices stay caller-owned.
        if self.owns_raw { unsafe { self.raw.destroy_device() }; }
    }
}

/// Concrete direct Vulkan logical device handle.
pub struct VulkanDevice {
    pub(crate) shared: Arc<VulkanDeviceShared>,
}

impl VulkanDevice {
    pub(crate) fn open(adapter: &VulkanAdapter, desc: &DeviceDescriptor<Label<'_>>) -> Result<(Self, VulkanQueue), VulkanError> {
        // SAFETY: delegates directly to `Instance::create_device` with Rune's `DeviceCreateInfo`.
        unsafe { Self::open_with_create(adapter, desc, false, |inst, phd, info, ver, exts| inst.create_device(phd, info, ver, exts)) }
    }

    pub(crate) unsafe fn open_with_create(
        adapter: &VulkanAdapter,
        desc: &DeviceDescriptor<Label<'_>>,
        externally_created: bool,
        create: impl FnOnce(&vk::Instance, vk::PhysicalDevice, &vk::DeviceCreateInfo, u32, vk::DeviceExtensions) -> vk::VkResult<vk::Device>,
    ) -> Result<(Self, VulkanQueue), VulkanError> {
        let shader_f16_mode = super::format_features::validate_required_features(adapter.features(), desc.required_features)?;
        let enable_multiview = super::multiview::resolve_requested(adapter.features(), desc.required_features).map_err(VulkanError::Unsupported)?;
        let mut enabled_extensions = collect_device_extensions(adapter);
        if let Some(ext) = super::shader_f16::required_device_extension(shader_f16_mode, adapter.device_api_version) && !enabled_extensions.contains(&ext) {
            enabled_extensions.push(ext);
        }
        let fdm_support = if desc.required_features.contains(Features::VULKAN_FRAGMENT_DENSITY_MAP) { adapter.fdm_support } else { Default::default() };
        super::exports::density_map::push_device_extensions(&mut enabled_extensions, fdm_support);
        if desc.required_features.contains(Features::MULTI_DRAW_INDIRECT_COUNT) && !enabled_extensions.contains(&vk::KHR_DRAW_INDIRECT_COUNT_NAME) { enabled_extensions.push(vk::KHR_DRAW_INDIRECT_COUNT_NAME); }
        let dev_ver = adapter.device_api_version;
        let inst_ver = adapter.instance.api_version;

        // SAFETY: `adapter.physical_device` is valid on `adapter.instance.raw`.
        let sup_v10 = unsafe { adapter.instance.raw.get_physical_device_features(adapter.physical_device) };
        super::pipeline_check::check_requested_raster_features(desc.required_features, &sup_v10)?;
        let enabled_v10 = vk::PhysicalDeviceFeatures {
            dual_src_blend: sup_v10.dual_src_blend,
            independent_blend: sup_v10.independent_blend,
            sampler_anisotropy: sup_v10.sampler_anisotropy,
            image_cube_array: sup_v10.image_cube_array,
            depth_clamp: sup_v10.depth_clamp,
            fill_mode_non_solid: sup_v10.fill_mode_non_solid,
            fragment_stores_and_atomics: sup_v10.fragment_stores_and_atomics,
            vertex_pipeline_stores_and_atomics: sup_v10.vertex_pipeline_stores_and_atomics,
            multi_draw_indirect: sup_v10.multi_draw_indirect, shader_sampled_image_array_dynamic_indexing: sup_v10.shader_sampled_image_array_dynamic_indexing, shader_clip_distance: sup_v10.shader_clip_distance,
            ..Default::default()
        };

        let can_f2 = adapter.instance.raw.has_props2();
        let can_ycbcr = dev_ver >= vk::API_VERSION_1_1 || enabled_extensions.contains(&vk::KHR_SAMPLER_YCBCR_CONVERSION_NAME);
        let can_timeline = dev_ver >= vk::API_VERSION_1_2 || enabled_extensions.contains(&vk::KHR_TIMELINE_SEMAPHORE_NAME);
        let can_indexing = dev_ver >= vk::API_VERSION_1_2 || enabled_extensions.contains(&vk::EXT_DESCRIPTOR_INDEXING_NAME);

        let mut q_ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
        let mut q_timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
        let mut q_indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default();

        if can_f2 {
            let mut f2 = vk::PhysicalDeviceFeatures2::default();
            // SAFETY: chained feature query structs have Vulkan headers and stay live across the query.
            unsafe {
                if can_ycbcr { vk::push_next(&mut f2, &mut q_ycbcr); }
                if can_timeline { vk::push_next(&mut f2, &mut q_timeline); }
                if can_indexing { vk::push_next(&mut f2, &mut q_indexing); }
                adapter.instance.raw.get_physical_device_features2(adapter.physical_device, &mut f2);
            }
        }

        let has_ycbcr = can_ycbcr && q_ycbcr.sampler_ycbcr_conversion == vk::TRUE;
        let has_timeline = can_timeline && q_timeline.timeline_semaphore == vk::TRUE;
        let has_partially_bound = can_indexing && q_indexing.descriptor_binding_partially_bound == vk::TRUE;
        let has_indexing = can_indexing && (has_partially_bound || q_indexing.runtime_descriptor_array == vk::TRUE || q_indexing.shader_sampled_image_array_non_uniform_indexing == vk::TRUE);

        let mut en_ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures {
            sampler_ycbcr_conversion: vk::Bool32::from(has_ycbcr),
            ..Default::default()
        };
        let mut en_timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures {
            timeline_semaphore: vk::Bool32::from(has_timeline),
            ..Default::default()
        };
        let mut en_indexing = vk::PhysicalDeviceDescriptorIndexingFeatures {
            descriptor_binding_partially_bound: vk::Bool32::from(has_partially_bound),
            runtime_descriptor_array: q_indexing.runtime_descriptor_array,
            shader_sampled_image_array_non_uniform_indexing: q_indexing.shader_sampled_image_array_non_uniform_indexing, shader_storage_buffer_array_non_uniform_indexing: q_indexing.shader_storage_buffer_array_non_uniform_indexing,
            ..Default::default()
        };

        let priorities = [1.0f32];
        let queue_infos = [vk::DeviceQueueCreateInfo {
            queue_family_index: adapter.graphics_queue_family,
            queue_count: priorities.len() as u32,
            p_queue_priorities: priorities.as_ptr(),
            ..Default::default()
        }];
        let ext_ptrs: Vec<*const c_char> = enabled_extensions.iter().map(|c| c.as_ptr()).collect();

        let mut create_info = vk::DeviceCreateInfo {
            queue_create_info_count: queue_infos.len() as u32,
            p_queue_create_infos: queue_infos.as_ptr(),
            enabled_extension_count: ext_ptrs.len() as u32,
            pp_enabled_extension_names: ext_ptrs.as_ptr(),
            p_enabled_features: &enabled_v10,
            ..Default::default()
        };
        let (mut en_f16, mut en_16bit) = super::shader_f16::enable_feature_structs(shader_f16_mode, adapter.shader_f16_support);
        let mut en_multiview = super::multiview::enable_feature_struct();
        let (mut en_fdm, mut en_fdm2) = super::exports::density_map::enable_feature_structs(fdm_support);
        // SAFETY: all chained feature structs start with `(s_type, p_next)` and remain live and
        // pinned on this stack frame through `vkCreateDevice` below.
        unsafe {
            if has_ycbcr { vk::push_next(&mut create_info, &mut en_ycbcr); }
            if has_timeline { vk::push_next(&mut create_info, &mut en_timeline); }
            if has_indexing { vk::push_next(&mut create_info, &mut en_indexing); }
            if shader_f16_mode.allows_arithmetic() { vk::push_next(&mut create_info, &mut en_f16); }
            if shader_f16_mode.allows_storage() { vk::push_next(&mut create_info, &mut en_16bit); }
            if enable_multiview { vk::push_next(&mut create_info, &mut en_multiview); }
            if fdm_support.supported { vk::push_next(&mut create_info, &mut en_fdm); }
            if fdm_support.deferred { vk::push_next(&mut create_info, &mut en_fdm2); }
        }

        let dev_exts = vk::DeviceExtensions::from_enabled(&enabled_extensions);
        let raw = create(&adapter.instance.raw, adapter.physical_device, &create_info, dev_ver, dev_exts)
            .map_err(|e| VulkanError::from_vk("vkCreateDevice", e))?;
        // SAFETY: queue 0 on `graphics_queue_family` was requested in `queue_infos`.
        let graphics_queue = unsafe { raw.get_device_queue(adapter.graphics_queue_family, 0) };

        let has_dedicated = supports_dedicated_allocation(&enabled_extensions, inst_ver, dev_ver);
        let use_timeline = has_timeline && raw.has_timeline_semaphore();
        let has_display_timing = enabled_extensions.contains(&vk::GOOGLE_DISPLAY_TIMING_NAME) && raw.has_display_timing();
        // SAFETY: `raw` is stored alongside `sync` in `VulkanDeviceShared`, and `Drop` runs
        // `sync.shutdown` before `raw.destroy_device()`.
        let sync = match unsafe { VulkanSync::new(&raw, use_timeline) } {
            Ok(s) => s,
            Err(err) => {
                // SAFETY: clean up logical device on sync initialization error.
                unsafe { raw.destroy_device() };
                return Err(err);
            }
        };
        let allocator = VulkanAllocator::new(adapter.memory_properties, adapter.physical_properties.non_coherent_atom_size, adapter.physical_properties.max_memory_allocation_count, has_dedicated);

        let features = super::format_features::resolve_device_features(
            desc.required_features,
            &enabled_extensions,
            shader_f16_mode,
            &enabled_v10,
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
            has_incremental_present: enabled_extensions.contains(&vk::KHR_INCREMENTAL_PRESENT_NAME),
            has_display_timing,
            has_sampler_ycbcr_conversion: has_ycbcr,
            has_queue_family_foreign: enabled_extensions.contains(&vk::EXT_QUEUE_FAMILY_FOREIGN_NAME),
            has_external_semaphore_fd: enabled_extensions.contains(&vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME),
            has_external_fence_fd: enabled_extensions.contains(&vk::KHR_EXTERNAL_FENCE_FD_NAME),
            has_external_memory_dma_buf: enabled_extensions.contains(&vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME),
            has_image_drm_format_modifier: enabled_extensions.contains(&vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME),
            has_android_hardware_buffer: enabled_extensions.contains(&vk::ANDROID_EXTERNAL_MEMORY_ANDROID_HARDWARE_BUFFER_NAME),
            has_dual_src_blend: enabled_v10.dual_src_blend == vk::TRUE,
            has_independent_blend: enabled_v10.independent_blend == vk::TRUE,
            has_depth_clamp: enabled_v10.depth_clamp == vk::TRUE,
            has_fill_mode_non_solid: enabled_v10.fill_mode_non_solid == vk::TRUE,
            has_descriptor_indexing: has_indexing,
            has_descriptor_binding_partially_bound: has_partially_bound,
            has_extended_usage: dev_ver >= vk::API_VERSION_1_1,
            has_image_format_list: dev_ver >= vk::API_VERSION_1_2 || enabled_extensions.contains(&vk::KHR_IMAGE_FORMAT_LIST_NAME),
            has_storage_push_constant_16: shader_f16_mode.allows_storage() && adapter.shader_f16_support.storage_push_constant_16,
            externally_created, owns_raw: true, _keep_alive: None,
            fdm_support, indirect_caps: adapter.indirect_caps,
            pipeline_limits: adapter.pipeline_limits,
            features,
            enabled_extensions,
            hardware_lost: AtomicBool::new(false),
            error_gen: AtomicU64::new(0),
            adapter_info: adapter.get_info(),
            limits: super::multiview::resolve_device_limits(&desc.required_limits, adapter.limits(), enable_multiview),
            error_hub: ErrorHub::new(),
            counters: super::query::VulkanCounters::default(),
            active_surfaces: Mutex::new(FxHashMap::default()),
            queue_lock: Mutex::new(()),
            submit_lock: Mutex::new(()),
            allocator,
            render_pass_cache: Mutex::new(FxHashMap::default()),
            framebuffers: framebuffer_cache::FramebufferCache::new(),
            command_pools: CommandPoolRecycler::default(),
            encoder_scratch: EncoderScratchPool::default(),
            descriptor_arena: DescriptorArena::new(),
            upload_ring: UploadRing::new(),
            pending_init_textures: Mutex::new(Vec::new()),
            pending_writes: super::sync::PendingWritesSlot::default(),
            sync,
        });

        let queue = VulkanQueue::new(Arc::clone(&shared));
        Ok((Self::from_shared(shared), queue))
    }

    #[must_use] pub fn key(&self) -> DeviceKey { self.shared.key }
    #[must_use] pub fn is_lost(&self) -> bool { self.shared.is_lost() }
    #[must_use] pub fn is_hardware_lost(&self) -> bool { self.shared.is_hardware_lost() }
    #[must_use] pub fn error_gen(&self) -> u64 { self.shared.error_gen() }
    #[must_use] pub fn physical_properties(&self) -> &VulkanPhysicalProperties { &self.shared.physical_properties }
    #[must_use] pub fn raw(&self) -> &vk::Device { &self.shared.raw }
    #[must_use] pub fn raw_vk_get_instance_proc_addr(&self) -> vk::PFN_vkGetInstanceProcAddr { self.shared.instance.entry.get_instance_proc_addr() }
    #[must_use] pub fn raw_vk_instance(&self) -> &vk::Instance { &self.shared.instance.raw }
    #[must_use] pub fn raw_physical_device(&self) -> vk::PhysicalDevice { self.shared.physical_device }
    #[must_use] pub fn raw_vk_device(&self) -> &vk::Device { &self.shared.raw }
    #[must_use] pub fn instance_api_version(&self) -> u32 { self.shared.instance.api_version }
    #[must_use] pub fn raw_vk_device_api_version(&self) -> u32 { self.shared.physical_properties.api_version }
    #[must_use] pub fn features(&self) -> Features { self.shared.features }
    #[must_use] pub fn limits(&self) -> Limits { self.shared.limits.clone() }
    #[must_use] pub fn adapter_info(&self) -> AdapterInfo { self.shared.adapter_info.clone() }
    #[must_use] pub fn push_error_scope(&self, filter: ErrorFilter) -> ErrorScopeGuard { self.shared.error_hub.push_error_scope(filter) }
    pub fn on_uncaptured_error(&self, handler: Arc<dyn UncapturedErrorHandler>) { self.shared.error_hub.on_uncaptured_error(handler); }
    pub fn set_device_lost_callback(&self, cb: DeviceLostCallback) { self.shared.error_hub.set_device_lost_callback(cb); }
    pub fn destroy(&self) {
        self.shared.error_hub.destroy();
        super::sync::discard_pending_writes_shared(&self.shared);
        self.shared.encoder_scratch.clear();
        self.shared.sync.drain_pending_callbacks(&self.shared);
    }
    #[must_use] pub fn get_internal_counters(&self) -> InternalCounters { self.shared.counters.snapshot() }
    #[must_use] pub fn graphics_queue_family(&self) -> u32 { self.shared.graphics_queue_family }
    #[must_use] pub fn uses_timeline_semaphore(&self) -> bool { self.shared.sync.uses_timeline_semaphore() }
    #[must_use] pub fn allocator_stats(&self) -> AllocatorStats { self.shared.allocator.stats() }
    #[must_use] pub fn has_incremental_present(&self) -> bool { self.shared.has_incremental_present }
    #[must_use] pub fn has_sampler_ycbcr_conversion(&self) -> bool { self.shared.has_sampler_ycbcr_conversion }
    #[must_use] pub fn has_queue_family_foreign(&self) -> bool { self.shared.has_queue_family_foreign }
    #[must_use] pub fn has_external_semaphore_fd(&self) -> bool { self.shared.has_external_semaphore_fd }
    #[must_use] pub fn has_external_fence_fd(&self) -> bool { self.shared.has_external_fence_fd }
    #[must_use] pub fn has_external_memory_dma_buf(&self) -> bool { self.shared.has_external_memory_dma_buf }
    #[must_use] pub fn has_image_drm_format_modifier(&self) -> bool { self.shared.has_image_drm_format_modifier }
    #[must_use] pub fn has_image_format_list(&self) -> bool { self.shared.has_image_format_list }
    #[must_use] pub fn has_android_hardware_buffer(&self) -> bool { self.shared.has_android_hardware_buffer }
    #[must_use] pub fn has_dual_src_blend(&self) -> bool { self.shared.has_dual_src_blend }
    #[must_use] pub fn has_independent_blend(&self) -> bool { self.shared.has_independent_blend }
    #[must_use] pub fn has_depth_clamp(&self) -> bool { self.shared.has_depth_clamp }
    #[must_use] pub fn has_fill_mode_non_solid(&self) -> bool { self.shared.has_fill_mode_non_solid }
    #[must_use] pub fn has_descriptor_indexing(&self) -> bool { self.shared.has_descriptor_indexing }
    #[must_use] pub fn strong_ref_count(&self) -> usize { Arc::strong_count(&self.shared) }

    pub fn create_buffer(&self, desc: &BufferDescriptor<Label<'_>>) -> Result<VulkanBuffer, VulkanError> { VulkanBuffer::new(&self.shared, desc) }
    pub fn create_texture(&self, desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>) -> Result<VulkanTexture, VulkanError> { self.create_texture_inner(desc, false) }

    pub(crate) fn create_texture_inner(&self, desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>, subsampled: bool) -> Result<VulkanTexture, VulkanError> {
        if subsampled { super::exports::density_map::validate_subsampled_texture_desc(self.shared.fdm_support, desc)?; }
        super::texture::validate_texture_desc(&self.shared, desc)?;
        let vk_format = super::texture_format_to_vk(desc.format);
        let mut vk_view_formats = vec![vk_format];
        let mut has_distinct_alias = false;
        for &vf in desc.view_formats {
            if vf != desc.format { has_distinct_alias = true; }
            let vkf = super::texture_format_to_vk(vf);
            if !vk_view_formats.contains(&vkf) { vk_view_formats.push(vkf); }
        }
        let mut flags = if subsampled { vk::ImageCreateFlags::SUBSAMPLED_EXT } else { vk::ImageCreateFlags::empty() };
        if has_distinct_alias {
            flags |= vk::ImageCreateFlags::MUTABLE_FORMAT;
            if self.shared.has_extended_usage { flags |= vk::ImageCreateFlags::EXTENDED_USAGE; }
        }
        // P2-2: `CUBE_COMPATIBLE` requires non-subsampled single-sampled square 2D images with >= 6 layers.
        if !subsampled && desc.dimension == TextureDimension::D2 && desc.sample_count == 1
            && desc.size.width == desc.size.height && desc.size.depth_or_array_layers >= 6
        {
            flags |= vk::ImageCreateFlags::CUBE_COMPATIBLE;
        }
        let array_layers = if desc.dimension == TextureDimension::D3 { 1 } else { desc.size.depth_or_array_layers };
        let depth = if desc.dimension == TextureDimension::D3 { desc.size.depth_or_array_layers } else { 1 };
        let mip_levels = desc.mip_level_count;
        let mut info = vk::ImageCreateInfo {
            flags,
            image_type: super::texture_dim_to_vk(desc.dimension),
            format: vk_format,
            extent: vk::Extent3D { width: desc.size.width, height: desc.size.height, depth },
            mip_levels,
            array_layers,
            samples: super::try_sample_count_to_vk(desc.sample_count)
                .ok_or(VulkanError::InvalidArgument("texture sample_count must be 1, 2, 4, 8, or 16"))?,
            tiling: vk::ImageTiling::OPTIMAL,
            usage: if subsampled { super::texture_usage_to_vk(desc.usage, desc.format) } else { super::texture::owned_image_usage_to_vk(desc.usage, desc.format) },
            sharing_mode: vk::SharingMode::EXCLUSIVE,
            initial_layout: vk::ImageLayout::UNDEFINED,
            ..Default::default()
        };
        let mut format_list = vk::ImageFormatListCreateInfo {
            view_format_count: vk_view_formats.len() as u32,
            p_view_formats: vk_view_formats.as_ptr(),
            ..Default::default()
        };
        if has_distinct_alias && self.shared.has_image_format_list {
            // SAFETY: `info` and `format_list` have Vulkan headers and stay live across `vkCreateImage`.
            unsafe { vk::push_next(&mut info, &mut format_list) };
        }

        // SAFETY: `info` and any chained `format_list` have valid dimensions, format, and usage flags.
        let raw = unsafe { self.shared.raw.create_image(&info) }
            .map_err(|e| VulkanError::from_vk("vkCreateImage", e))?;
        let is_transient = desc.usage.contains(TextureUsages::TRANSIENT_ATTACHMENT);
        // SAFETY: `self.shared.raw` owns `self.shared.allocator` and unbound `OPTIMAL` image `raw`.
        let alloc = match unsafe { self.shared.allocator.allocate_image(&self.shared.raw, raw, desc.usage) } {
            Ok(a) => a,
            Err(err) => {
                // SAFETY: destroy unbound image on allocation failure.
                unsafe { self.shared.raw.destroy_image(raw) };
                return Err(err);
            }
        };
        // SAFETY: `alloc` satisfies `reqs` for `raw`.
        if let Err(err) = unsafe { self.shared.raw.bind_image_memory(raw, alloc.memory(), alloc.offset()) } {
            // SAFETY: destroy unbound image before freeing memory.
            unsafe { self.shared.raw.destroy_image(raw) };
            // SAFETY: `alloc` came from `self.shared.allocator` on `self.shared.raw`.
            unsafe { self.shared.allocator.free(&self.shared.raw, alloc) };
            return Err(VulkanError::from_vk("vkBindImageMemory", err));
        }

        let init_layout = if subsampled { vk::ImageLayout::UNDEFINED } else { super::texture::initial_texture_layout(desc.usage) };
        let init_state = super::state_for_layout(init_layout);
        let subresources = (mip_levels as usize).saturating_mul(array_layers as usize).max(1);
        let transient_valid_aspects = super::texture::initial_transient_valid_aspects(
            desc.usage, desc.format, init_layout, subresources,
        );
        let tex = VulkanTexture {
            inner: Arc::new(VulkanTextureInner {
                shared: Arc::clone(&self.shared),
                raw,
                memory: TextureMemoryKind::Owned(Some(alloc)),
                format: desc.format,
                extent: desc.size,
                mip_level_count: mip_levels,
                array_layer_count: array_layers,
                sample_count: desc.sample_count,
                dimension: desc.dimension,
                usage: desc.usage,
                subsampled,
                view_formats: Arc::from(desc.view_formats),
                view_components: vk::ComponentMapping::default(),
                view_aspect: None,
                ycbcr: None,
                subresource_states: Mutex::new(vec![init_state; subresources]),
                transient_valid_aspects,
                last_used_serial: AtomicU64::new(0),
                swapchain_frame: None,
                _live: Some(super::query::VkLive::new(&self.shared.counters.textures)),
            }),
        };
        if !is_transient && !subsampled {
            lock_unpoison(&self.shared.pending_init_textures).push(Arc::downgrade(&tex.inner));
        }
        Ok(tex)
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
        // SAFETY: delegates with default `GENERAL` initial layout.
        unsafe {
            self.texture_from_raw_with_layout(
                raw_image,
                desc,
                drop_callback,
                view_components,
                vk::ImageLayout::GENERAL,
            )
        }
    }

    /// Wraps an external `VkImage` with explicit component swizzle and initial `VkImageLayout`.
    ///
    /// # Safety
    /// Same as [`Self::texture_from_raw_with_components`], plus `initial_layout` must match the
    /// layout the image enters the first submission in.
    pub unsafe fn texture_from_raw_with_layout(
        &self,
        raw_image: vk::Image,
        desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
        drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
        view_components: vk::ComponentMapping,
        initial_layout: vk::ImageLayout,
    ) -> VulkanTexture {
        // SAFETY: caller upholds `raw_image`, `desc`, `view_components`, and `initial_layout`.
        unsafe {
            VulkanTexture::from_raw_external(
                &self.shared,
                raw_image,
                desc,
                drop_callback,
                view_components,
                None,
                None,
                initial_layout,
            )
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

    /// Creates a shader module from WGSL via `builtin_spv` or the registered `wgsl_hooks` table.
    pub fn create_shader_wgsl(&self, wgsl: &str) -> Result<VulkanShaderModule, VulkanError> {
        self.create_shader_wgsl_with_constants(wgsl, &[])
    }

    /// Same as [`Self::create_shader_wgsl`] with optional pipeline override `constants`.
    pub fn create_shader_wgsl_with_constants(
        &self,
        wgsl: &str,
        constants: &[(&str, f64)],
    ) -> Result<VulkanShaderModule, VulkanError> {
        let shader_f16 = super::subgroup::check_wgsl_features(self.shared.features, wgsl)?;
        let props = &self.shared.physical_properties;
        let bypass_builtin = super::spv_entry::needs_builtin_spv_bypass(
            props.vendor_id,
            props.device_id,
            props.driver_version,
        );
        if !bypass_builtin
            && let Some(words) = crate::builtin_spv::lookup_builtin_spv_with_constants(wgsl, constants)
        {
            return Ok(VulkanShaderModule::from_spv(&self.shared, words)?);
        }
        #[cfg(feature = "wgsl-compiler")]
        {
            let Some(table) = crate::wgsl_hooks::get() else {
                return Err(VulkanError::Unsupported(
                    "WGSL source not found in precompiled builtin_spv archive (enable `wgsl-compiler` and call `register_wgsl_compiler()` for runtime compilation)",
                ));
            };
            let req = crate::wgsl_hooks::SpvEmitRequest { source: wgsl, constants, entry_point: None, shader_f16 };
            match (table.emit_spv)(&req) {
                Ok(resp) => Ok(VulkanShaderModule::from_spv(&self.shared, &resp.words)?),
                Err(err) => Err(VulkanError::Shader(ShaderError::WgslCompile(err))),
            }
        }
        #[cfg(not(feature = "wgsl-compiler"))]
        Err(VulkanError::Unsupported(
            "WGSL source not found in precompiled builtin_spv archive (enable `rune-gpu/wgsl-compiler` for runtime compilation)",
        ))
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
        super::multiview::create_render_pipeline(self, desc, None, vertex, fragment, None)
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
        VulkanComputePipeline::from_module(&self.shared, desc, (module.raw(), module.renames()))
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
                if self.shared.is_hardware_lost() {
                    super::sync::discard_pending_writes_shared(&self.shared);
                } else if self.shared.pending_writes.has_pending() {
                    let _ = super::sync::flush_pending_writes_shared(&self.shared)?;
                }
                let completed = self.shared.sync.poll_completed(&self.shared)?;
                if completed >= self.shared.sync.last_submitted_serial() && !self.shared.pending_writes.has_pending() {
                    Ok(PollStatus::QueueEmpty)
                } else {
                    Ok(PollStatus::Poll)
                }
            }
            PollType::Wait { submission_index, timeout } => {
                let target = super::sync::resolve_wait_target(&self.shared, submission_index)?;
                if self.shared.sync.wait_for_serial(&self.shared, target, timeout)? {
                    if self.shared.sync.last_completed_serial() >= self.shared.sync.last_submitted_serial() && !self.shared.pending_writes.has_pending() {
                        Ok(PollStatus::QueueEmpty)
                    } else {
                        Ok(PollStatus::WaitSucceeded)
                    }
                } else {
                    Err(VulkanError::Vulkan { op: "poll(Wait)", code: vk::Result::TIMEOUT })
                }
            }
        }
    }
}

pub use super::texture::{TextureMemoryKind, VulkanTexture};
pub(crate) use super::texture::VulkanTextureInner;
