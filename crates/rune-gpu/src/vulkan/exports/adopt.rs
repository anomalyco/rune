//! Raw-handle (`u64`) Vulkan interop for adopting an externally owned `VkInstance`,
//! `VkPhysicalDevice`, `VkDevice`, and graphics `VkQueue` without transferring teardown, borrowing
//! raw handles, importing external `VkImage` textures, and serializing external host access to the
//! shared `VkQueue` without coupling callers to Rune's internal Vulkan FFI types.

#![allow(unsafe_code)]

use core::any::Any;
use core::ffi::CStr;
use core::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

use rune_core::FxHashMap;

use crate::error_hub::ErrorHub;
use crate::types::{
    DeviceDescriptor, DeviceKey, Features, InstanceFlags, Label, RequestDeviceError,
};
use crate::vulkan::allocator::VulkanAllocator;
use crate::vulkan::buffer::UploadRing;
use crate::vulkan::command::{CommandPoolRecycler, scratch::EncoderScratchPool};
use crate::vulkan::descriptors::DescriptorArena;
use crate::vulkan::device::{
    VulkanDevice, VulkanDeviceShared, framebuffer_cache, supports_dedicated_allocation,
};
use crate::vulkan::instance::{
    VulkanAdapter, VulkanInstance, VulkanInstanceShared, collect_device_extensions_with,
};
use crate::vulkan::query::VulkanCounters;
use crate::vulkan::sync::{PendingWritesSlot, VulkanQueue, VulkanSync};
use crate::vulkan::{
    VulkanError, format_features, multiview, pipeline_check, shader_f16, surface_cache,
    vk_ffi as vk,
};

use super::raw_create::VkCreateInstanceError;
use super::{Adapter, Device, Instance, Queue, Texture, TextureDescriptor};

const KNOWN_INSTANCE_EXTENSIONS: &[&CStr] = &[
    vk::KHR_SURFACE_NAME,
    vk::KHR_WAYLAND_SURFACE_NAME,
    vk::KHR_XCB_SURFACE_NAME,
    vk::KHR_XLIB_SURFACE_NAME,
    vk::KHR_ANDROID_SURFACE_NAME,
    vk::KHR_GET_PHYSICAL_DEVICE_PROPERTIES2_NAME,
    vk::EXT_SWAPCHAIN_COLORSPACE_NAME,
    vk::EXT_DEBUG_UTILS_NAME,
    vk::LUNARG_DIRECT_DRIVER_LOADING_NAME,
];

fn intern_instance_extensions(enabled: &[&CStr]) -> Vec<&'static CStr> {
    let mut out = Vec::new();
    for &known in KNOWN_INSTANCE_EXTENSIONS {
        if enabled.contains(&known) {
            out.push(known);
        }
    }
    out
}

fn intern_device_extensions(dev_ver: u32, enabled: &[&CStr]) -> Vec<&'static CStr> {
    let has = |ext: &CStr| enabled.contains(&ext);
    let mut out = collect_device_extensions_with(dev_ver, has);
    for &extra in &[
        vk::KHR_16BIT_STORAGE_NAME,
        vk::KHR_SHADER_FLOAT16_INT8_NAME,
        vk::KHR_DRAW_INDIRECT_COUNT_NAME,
        vk::EXT_FRAGMENT_DENSITY_MAP_NAME,
        vk::EXT_FRAGMENT_DENSITY_MAP_2_NAME,
        vk::KHR_IMAGE_FORMAT_LIST_NAME,
    ] {
        if has(extra) && !out.contains(&extra) {
            out.push(extra);
        }
    }
    out
}

#[inline]
fn check_dispatchable(raw: u64, label: &'static str) -> Result<u64, VulkanError> {
    if raw == 0 || usize::try_from(raw).is_err() {
        return Err(VulkanError::InvalidArgument(label));
    }
    Ok(raw)
}

/// Descriptor for adopting an externally owned `VkInstance` without transferring teardown.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct VkAdoptInstanceDesc<'a> {
    /// Raw `VkInstance` handle (for example `ash::vk::Handle::as_raw()`). Must be non-zero.
    pub raw_instance: u64,
    /// Vulkan API version `raw_instance` was created with (must be at least Vulkan 1.0).
    pub api_version: u32,
    /// Instance flags describing `raw_instance`.
    pub flags: InstanceFlags,
    /// Instance extension names actually enabled when `raw_instance` was created.
    pub enabled_extensions: &'a [&'a CStr],
}

impl<'a> VkAdoptInstanceDesc<'a> {
    /// Creates a descriptor for an existing `VkInstance`.
    #[must_use]
    pub const fn new(
        raw_instance: u64,
        api_version: u32,
        enabled_extensions: &'a [&'a CStr],
    ) -> Self {
        Self {
            raw_instance,
            api_version,
            flags: InstanceFlags::empty(),
            enabled_extensions,
        }
    }

    /// Sets the [`InstanceFlags`] associated with `raw_instance`.
    #[must_use]
    pub const fn with_flags(mut self, flags: InstanceFlags) -> Self {
        self.flags = flags;
        self
    }
}

/// Descriptor for adopting an externally owned `VkDevice` and graphics `VkQueue` without
/// transferring teardown.
///
/// All optional Vulkan feature flags default to `false` so Rune never invokes features that were
/// not enabled in the external `VkDeviceCreateInfo`. Enable a flag only when the corresponding
/// Vulkan feature was genuinely enabled on `raw_device`.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct VkAdoptDeviceDesc<'a> {
    /// Raw `VkDevice` handle (for example `ash::vk::Handle::as_raw()`). Must be non-zero.
    pub raw_device: u64,
    /// Raw graphics-capable `VkQueue` handle belonging to `raw_device`. Must be non-zero.
    pub raw_queue: u64,
    /// Queue family index of `raw_queue` on the adapter's `VkPhysicalDevice`.
    pub queue_family_index: u32,
    /// Device extension names actually enabled when `raw_device` was created.
    pub enabled_extensions: &'a [&'a CStr],
    /// Whether `VkPhysicalDeviceTimelineSemaphoreFeatures::timelineSemaphore` is enabled.
    /// When `false`, Rune synchronizes with binary semaphores and `VkFence`s.
    pub timeline_semaphore: bool,
    /// Whether `VkPhysicalDeviceSamplerYcbcrConversionFeatures::samplerYcbcrConversion` is enabled.
    pub sampler_ycbcr_conversion: bool,
    /// Whether `VkPhysicalDeviceFeatures::independentBlend` is enabled.
    pub independent_blend: bool,
    /// Whether `VkPhysicalDeviceFeatures::dualSrcBlend` is enabled.
    pub dual_src_blend: bool,
    /// Whether `VkPhysicalDeviceFeatures::depthClamp` is enabled.
    pub depth_clamp: bool,
    /// Whether `VkPhysicalDeviceFeatures::fillModeNonSolid` is enabled.
    pub fill_mode_non_solid: bool,
    /// Whether `VkPhysicalDeviceDescriptorIndexingFeatures::descriptorBindingPartiallyBound` is
    /// enabled.
    pub descriptor_binding_partially_bound: bool,
}

impl<'a> VkAdoptDeviceDesc<'a> {
    /// Creates a descriptor with all optional Vulkan feature flags set to `false`.
    #[must_use]
    pub const fn new(
        raw_device: u64,
        raw_queue: u64,
        queue_family_index: u32,
        enabled_extensions: &'a [&'a CStr],
    ) -> Self {
        Self {
            raw_device,
            raw_queue,
            queue_family_index,
            enabled_extensions,
            timeline_semaphore: false,
            sampler_ycbcr_conversion: false,
            independent_blend: false,
            dual_src_blend: false,
            depth_clamp: false,
            fill_mode_non_solid: false,
            descriptor_binding_partially_bound: false,
        }
    }

    /// Declares whether `timelineSemaphore` was enabled on `raw_device`.
    #[must_use]
    pub const fn with_timeline_semaphore(mut self, enabled: bool) -> Self {
        self.timeline_semaphore = enabled;
        self
    }

    /// Declares whether `samplerYcbcrConversion` was enabled on `raw_device`.
    #[must_use]
    pub const fn with_sampler_ycbcr_conversion(mut self, enabled: bool) -> Self {
        self.sampler_ycbcr_conversion = enabled;
        self
    }

    /// Declares whether `independentBlend` was enabled on `raw_device`.
    #[must_use]
    pub const fn with_independent_blend(mut self, enabled: bool) -> Self {
        self.independent_blend = enabled;
        self
    }

    /// Declares whether `dualSrcBlend` was enabled on `raw_device`.
    #[must_use]
    pub const fn with_dual_src_blend(mut self, enabled: bool) -> Self {
        self.dual_src_blend = enabled;
        self
    }

    /// Declares whether `depthClamp` was enabled on `raw_device`.
    #[must_use]
    pub const fn with_depth_clamp(mut self, enabled: bool) -> Self {
        self.depth_clamp = enabled;
        self
    }

    /// Declares whether `fillModeNonSolid` was enabled on `raw_device`.
    #[must_use]
    pub const fn with_fill_mode_non_solid(mut self, enabled: bool) -> Self {
        self.fill_mode_non_solid = enabled;
        self
    }

    /// Declares whether `descriptorBindingPartiallyBound` was enabled on `raw_device`.
    #[must_use]
    pub const fn with_descriptor_binding_partially_bound(mut self, enabled: bool) -> Self {
        self.descriptor_binding_partially_bound = enabled;
        self
    }
}

unsafe fn adopt_vulkan_device(
    adapter: &VulkanAdapter,
    adopt: &VkAdoptDeviceDesc<'_>,
    desc: &DeviceDescriptor<Label<'_>>,
    keep_alive: Option<Box<dyn Any + Send + Sync>>,
) -> Result<(VulkanDevice, VulkanQueue), VulkanError> {
    let raw_dev_u64 = check_dispatchable(adopt.raw_device, "raw VkDevice handle is null or invalid")?;
    let raw_q_u64 = check_dispatchable(adopt.raw_queue, "raw VkQueue handle is null or invalid")?;

    let shader_f16_mode =
        format_features::validate_required_features(adapter.features(), desc.required_features)?;
    let enable_multiview = multiview::resolve_requested(adapter.features(), desc.required_features)
        .map_err(VulkanError::Unsupported)?;

    // SAFETY: `adapter.physical_device` is valid on `adapter.instance.raw`.
    let qfamilies = unsafe {
        adapter
            .instance
            .raw
            .get_physical_device_queue_family_properties(adapter.physical_device)
    };
    let Some(qf) = qfamilies.get(adopt.queue_family_index as usize) else {
        return Err(VulkanError::InvalidArgument("queue_family_index is out of range"));
    };
    if !qf.queue_flags.contains(vk::QueueFlags::GRAPHICS) {
        return Err(VulkanError::InvalidArgument(
            "adopted Vulkan queue family must support VK_QUEUE_GRAPHICS_BIT",
        ));
    }

    let dev_ver = adapter.device_api_version;
    let inst_ver = adapter.instance.api_version;
    let enabled_extensions = intern_device_extensions(dev_ver, adopt.enabled_extensions);

    if dev_ver < vk::API_VERSION_1_1 && !enabled_extensions.contains(&vk::KHR_MAINTENANCE1_NAME) {
        return Err(VulkanError::Unsupported(
            "adopted Vulkan 1.0 device must enable VK_KHR_maintenance1",
        ));
    }
    if let Some(ext) = shader_f16::required_device_extension(shader_f16_mode, dev_ver)
        && !enabled_extensions.contains(&ext)
    {
        return Err(VulkanError::Unsupported(
            "adopted Vulkan device is missing required shader-f16 extension",
        ));
    }
    if desc.required_features.contains(Features::MULTI_DRAW_INDIRECT_COUNT)
        && !enabled_extensions.contains(&vk::KHR_DRAW_INDIRECT_COUNT_NAME)
    {
        return Err(VulkanError::Unsupported(
            "adopted Vulkan device is missing VK_KHR_draw_indirect_count",
        ));
    }
    let fdm_support = if desc.required_features.contains(Features::VULKAN_FRAGMENT_DENSITY_MAP) {
        if !enabled_extensions.contains(&vk::EXT_FRAGMENT_DENSITY_MAP_NAME) {
            return Err(VulkanError::Unsupported(
                "adopted Vulkan device is missing VK_EXT_fragment_density_map",
            ));
        }
        let mut s = adapter.fdm_support;
        if !enabled_extensions.contains(&vk::EXT_FRAGMENT_DENSITY_MAP_2_NAME) {
            s.deferred = false;
        }
        s
    } else {
        Default::default()
    };

    // SAFETY: `adapter.physical_device` is valid on `adapter.instance.raw`.
    let sup_v10 =
        unsafe { adapter.instance.raw.get_physical_device_features(adapter.physical_device) };
    let enabled_v10 = vk::PhysicalDeviceFeatures {
        dual_src_blend: vk::Bool32::from(adopt.dual_src_blend && sup_v10.dual_src_blend == vk::TRUE),
        independent_blend: vk::Bool32::from(
            adopt.independent_blend && sup_v10.independent_blend == vk::TRUE,
        ),
        depth_clamp: vk::Bool32::from(adopt.depth_clamp && sup_v10.depth_clamp == vk::TRUE),
        fill_mode_non_solid: vk::Bool32::from(
            adopt.fill_mode_non_solid && sup_v10.fill_mode_non_solid == vk::TRUE,
        ),
        ..Default::default()
    };
    pipeline_check::check_requested_raster_features(desc.required_features, &enabled_v10)?;

    let can_f2 = adapter.instance.raw.has_props2();
    let can_ycbcr = adopt.sampler_ycbcr_conversion
        && (dev_ver >= vk::API_VERSION_1_1
            || enabled_extensions.contains(&vk::KHR_SAMPLER_YCBCR_CONVERSION_NAME));
    let can_timeline = adopt.timeline_semaphore
        && (dev_ver >= vk::API_VERSION_1_2
            || enabled_extensions.contains(&vk::KHR_TIMELINE_SEMAPHORE_NAME));
    let can_indexing = adopt.descriptor_binding_partially_bound
        && (dev_ver >= vk::API_VERSION_1_2
            || enabled_extensions.contains(&vk::EXT_DESCRIPTOR_INDEXING_NAME));

    let mut q_ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
    let mut q_timeline = vk::PhysicalDeviceTimelineSemaphoreFeatures::default();
    let mut q_indexing = vk::PhysicalDeviceDescriptorIndexingFeatures::default();
    if can_f2 && (can_ycbcr || can_timeline || can_indexing) {
        let mut f2 = vk::PhysicalDeviceFeatures2::default();
        // SAFETY: chained feature query structs have Vulkan headers and stay live across the query.
        unsafe {
            if can_ycbcr {
                vk::push_next(&mut f2, &mut q_ycbcr);
            }
            if can_timeline {
                vk::push_next(&mut f2, &mut q_timeline);
            }
            if can_indexing {
                vk::push_next(&mut f2, &mut q_indexing);
            }
            adapter
                .instance
                .raw
                .get_physical_device_features2(adapter.physical_device, &mut f2);
        }
    }

    let has_ycbcr = can_ycbcr && q_ycbcr.sampler_ycbcr_conversion == vk::TRUE;
    let has_timeline = can_timeline && q_timeline.timeline_semaphore == vk::TRUE;
    let has_partially_bound =
        can_indexing && q_indexing.descriptor_binding_partially_bound == vk::TRUE;

    let dev_exts = vk::DeviceExtensions::from_enabled(&enabled_extensions);
    let dev_handle = vk::DeviceHandle::from_raw(raw_dev_u64);
    // SAFETY: caller guarantees `dev_handle` is a live `VkDevice` from `adapter.physical_device`
    // with `enabled_extensions` enabled. `load_device` does not destroy `dev_handle` on failure.
    let raw = unsafe { adapter.instance.raw.load_device(dev_handle, dev_ver, dev_exts) }
        .map_err(|e| VulkanError::from_vk("vkGetDeviceProcAddr", e))?;

    let graphics_queue = vk::Queue::from_raw(raw_q_u64);
    let has_dedicated = supports_dedicated_allocation(&enabled_extensions, inst_ver, dev_ver);
    let use_timeline = has_timeline && raw.has_timeline_semaphore();
    let has_display_timing =
        enabled_extensions.contains(&vk::GOOGLE_DISPLAY_TIMING_NAME) && raw.has_display_timing();

    // SAFETY: `raw` is live and outlives `sync`; on error we intentionally do NOT destroy `raw`
    // because the caller owns its teardown.
    let sync = unsafe { VulkanSync::new(&raw, use_timeline) }?;
    let allocator = VulkanAllocator::with_memory_hints(
        adapter.memory_properties,
        adapter.physical_properties.non_coherent_atom_size,
        adapter.physical_properties.max_memory_allocation_count,
        has_dedicated,
        &desc.memory_hints,
    );
    let features = format_features::resolve_device_features(
        desc.required_features,
        &enabled_extensions,
        shader_f16_mode,
        &enabled_v10,
    );

    let shared = Arc::new(VulkanDeviceShared {
        key: DeviceKey::next(),
        _keep_alive: keep_alive,
        instance: Arc::clone(&adapter.instance),
        physical_device: adapter.physical_device,
        raw,
        graphics_queue,
        graphics_queue_family: adopt.queue_family_index,
        physical_properties: adapter.physical_properties,
        has_dedicated_allocation: has_dedicated,
        has_incremental_present: enabled_extensions.contains(&vk::KHR_INCREMENTAL_PRESENT_NAME),
        has_display_timing,
        has_sampler_ycbcr_conversion: has_ycbcr,
        has_queue_family_foreign: enabled_extensions.contains(&vk::EXT_QUEUE_FAMILY_FOREIGN_NAME),
        has_external_semaphore_fd: enabled_extensions.contains(&vk::KHR_EXTERNAL_SEMAPHORE_FD_NAME),
        has_external_fence_fd: enabled_extensions.contains(&vk::KHR_EXTERNAL_FENCE_FD_NAME),
        has_external_memory_dma_buf: enabled_extensions
            .contains(&vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME),
        has_image_drm_format_modifier: enabled_extensions
            .contains(&vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME),
        has_android_hardware_buffer: enabled_extensions
            .contains(&vk::ANDROID_EXTERNAL_MEMORY_ANDROID_HARDWARE_BUFFER_NAME),
        has_dual_src_blend: enabled_v10.dual_src_blend == vk::TRUE,
        has_independent_blend: enabled_v10.independent_blend == vk::TRUE,
        has_depth_clamp: enabled_v10.depth_clamp == vk::TRUE,
        has_fill_mode_non_solid: enabled_v10.fill_mode_non_solid == vk::TRUE,
        has_descriptor_indexing: has_partially_bound,
        has_descriptor_binding_partially_bound: has_partially_bound,
        has_extended_usage: dev_ver >= vk::API_VERSION_1_1,
        has_image_format_list: dev_ver >= vk::API_VERSION_1_2
            || enabled_extensions.contains(&vk::KHR_IMAGE_FORMAT_LIST_NAME),
        has_storage_push_constant_16: shader_f16_mode.allows_storage()
            && adapter.shader_f16_support.storage_push_constant_16,
        externally_created: true,
        owns_raw: false,
        fdm_support,
        indirect_caps: adapter.indirect_caps,
        pipeline_limits: adapter.pipeline_limits,
        features,
        enabled_extensions,
        hardware_lost: AtomicBool::new(false),
        error_gen: AtomicU64::new(0),
        adapter_info: adapter.get_info(),
        limits: multiview::resolve_device_limits(
            &desc.required_limits,
            adapter.limits(),
            enable_multiview,
        ),
        error_hub: ErrorHub::new(),
        counters: VulkanCounters::default(),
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
        pending_writes: PendingWritesSlot::default(),
        sync,
    });

    let queue = VulkanQueue::new(Arc::clone(&shared));
    Ok((VulkanDevice::from_shared(shared), queue))
}

impl Instance {
    /// Adopts an externally owned `VkInstance` without calling `vkDestroyInstance` on drop.
    ///
    /// `keep_alive`, if provided, is dropped only after every Rune adapter, surface, device, and
    /// GPU resource referencing this instance has dropped (and before Rune releases its
    /// `libvulkan` handle).
    ///
    /// # Safety
    /// `desc.raw_instance` must be `0` (rejected with `Err`) or a valid, live `VkInstance` created
    /// through the process's system Vulkan loader (`libvulkan.so.1` / `libvulkan.so`) with at
    /// least `desc.api_version` and every extension listed in `desc.enabled_extensions`. The caller
    /// must keep `raw_instance` alive until all Rune handles and resources derived from the
    /// returned [`Instance`] have dropped (which `keep_alive` can enforce).
    pub unsafe fn from_raw_vk_instance(
        desc: &VkAdoptInstanceDesc<'_>,
        keep_alive: Option<Box<dyn Any + Send + Sync>>,
    ) -> Result<Self, VkCreateInstanceError> {
        if desc.api_version < vk::API_VERSION_1_0 {
            return Err(VkCreateInstanceError::InvalidApiVersion(desc.api_version));
        }
        let raw_u64 = check_dispatchable(
            desc.raw_instance,
            "raw VkInstance handle is null or invalid",
        )?;
        // SAFETY: loads the platform Vulkan loader (`libvulkan.so.1` / `libvulkan.so`).
        let entry = unsafe { vk::Entry::load() }
            .map_err(|e| VulkanError::Loader(format!("failed to load Vulkan loader: {e}")))?;
        let enabled_extensions = intern_instance_extensions(desc.enabled_extensions);
        let inst_exts = vk::InstanceExtensions::from_enabled(&enabled_extensions);
        let handle = vk::InstanceHandle::from_raw(raw_u64);
        // SAFETY: caller guarantees `handle` is live with `desc.api_version` and
        // `enabled_extensions`. `load_instance` never destroys `handle` on error.
        let raw = unsafe { entry.load_instance(handle, desc.api_version, inst_exts) }
            .map_err(|e| VulkanError::from_vk("vkGetInstanceProcAddr", e))?;

        #[cfg(target_os = "linux")]
        crate::vulkan::icd_pin::pin_loaded_icds();

        let shared = Arc::new(VulkanInstanceShared {
            raw,
            api_version: desc.api_version,
            flags: desc.flags,
            enabled_extensions,
            owns_raw: false,
            wayland_surface_cache: surface_cache::WaylandSurfaceCache::new(),
            #[cfg(target_os = "linux")]
            _direct_drivers: Vec::new(),
            _keep_alive: keep_alive,
            entry,
        });
        Ok(Self {
            id: DeviceKey::next(),
            raw: Some(VulkanInstance { shared }),
            init_error: None,
        })
    }

    /// Returns the raw `VkInstance` handle as a `u64`, or `None` if Vulkan is not loaded (or on
    /// the `noop` backend).
    #[inline]
    #[must_use]
    pub fn try_raw_vk_instance_handle(&self) -> Option<u64> {
        self.raw.as_ref().map(|i| i.raw().handle().as_raw())
    }

    /// Wraps a raw `VkPhysicalDevice` handle (`u64`) belonging to this instance as an [`Adapter`].
    ///
    /// Returns `None` if Vulkan is not loaded, `raw_physical_device` is `0` or does not fit in a
    /// pointer, probing fails, or the device lacks a graphics queue family or Vulkan 1.1 /
    /// `VK_KHR_maintenance1`.
    ///
    /// # Safety
    /// If non-zero, `raw_physical_device` must be a valid `VkPhysicalDevice` belonging to this
    /// [`Instance`].
    #[must_use]
    pub unsafe fn adapter_from_raw_vk_physical_device(
        &self,
        raw_physical_device: u64,
    ) -> Option<Adapter> {
        let raw = check_dispatchable(raw_physical_device, "").ok()?;
        // SAFETY: caller guarantees `raw` belongs to `self` when non-zero.
        unsafe { self.adapter_from_vk_physical_device(vk::PhysicalDevice::from_raw(raw)) }
    }
}

impl Adapter {
    /// Returns the raw `VkPhysicalDevice` handle as a `u64` (`None` only on the `noop` backend).
    #[inline]
    #[must_use]
    pub fn try_raw_vk_physical_device_handle(&self) -> Option<u64> {
        Some(self.0.raw_physical_device().as_raw())
    }

    /// Adopts an externally owned `VkDevice` and graphics `VkQueue` without calling
    /// `vkDestroyDevice` on drop.
    ///
    /// Rune allocates and destroys only its own child objects (command pools, descriptor pools,
    /// memory allocations, render passes, framebuffers, and sync primitives). `keep_alive`, if
    /// provided, drops strictly after Rune destroys all of those child objects and before Rune
    /// drops its reference to the parent [`Instance`].
    ///
    /// [`Device::is_externally_created_vk_device`] returns `true` for adopted devices. Pass the
    /// returned handles to `Gpu::try_from_wgpu` and `App::with_gpu` / `WindowSpec::with_gpu`.
    ///
    /// # Safety
    /// - If non-zero, `adopt.raw_device` must be a valid, live `VkDevice` created from this
    ///   adapter's `VkPhysicalDevice` with every extension in `adopt.enabled_extensions`, every
    ///   `true` feature flag in `adopt`, and every Vulkan feature required by
    ///   `desc.required_features` enabled.
    /// - If non-zero, `adopt.raw_queue` must be a valid `VkQueue` retrieved from `adopt.raw_device`
    ///   for `adopt.queue_family_index`.
    /// - All external host operations on `adopt.raw_queue` (submissions, presents, and queue-idle
    ///   waits) must be serialized against Rune by running inside
    ///   [`Queue::with_raw_vk_queue_locked`] (and never calling back into Rune while holding that
    ///   non-reentrant lock).
    /// - `adopt.raw_device` must remain alive until the returned [`Device`], [`Queue`], and every
    ///   Rune resource created from them have dropped (which `keep_alive` can enforce).
    pub unsafe fn adopt_raw_vk_device(
        &self,
        adopt: &VkAdoptDeviceDesc<'_>,
        desc: &DeviceDescriptor<Label<'_>>,
        keep_alive: Option<Box<dyn Any + Send + Sync>>,
    ) -> Result<(Device, Queue), RequestDeviceError> {
        let unsupported = desc.required_features - self.0.features();
        if !unsupported.is_empty() {
            return Err(RequestDeviceError::from_message(format!(
                "Vulkan device does not support required features: {unsupported:?}",
            )));
        }
        // SAFETY: caller upholds `adopt`'s handle validity, enabled extensions/features, queue
        // synchronization, and lifetime invariants.
        match unsafe { adopt_vulkan_device(&self.0, adopt, desc, keep_alive) } {
            Ok((dev, queue)) => Ok((Device(dev, Arc::default()), Queue(queue))),
            Err(err) => Err(RequestDeviceError::from_message(err.to_string())),
        }
    }
}

impl Device {
    /// Returns the raw `VkDevice` handle as a `u64` (`None` only on the `noop` backend).
    #[inline]
    #[must_use]
    pub fn try_raw_vk_device_handle(&self) -> Option<u64> {
        Some(self.0.raw_vk_device().handle().as_raw())
    }

    /// Imports an externally owned `VkImage` (`u64`) with an explicit raw `VkImageLayout` (`u32`,
    /// for example `5` for `VK_IMAGE_LAYOUT_SHADER_READ_ONLY_OPTIMAL`).
    ///
    /// Rune does not call `vkDestroyImage` on `raw_image`. Instead, `drop_callback` runs once the
    /// returned [`Texture`] and every Rune GPU submission referencing it have finished. On `Err`,
    /// `drop_callback` is dropped without being invoked.
    ///
    /// # Safety
    /// If non-zero, `raw_image` must be a valid, live `VkImage` belonging to this device whose
    /// format, extent, mip/layer counts, sample count, and usage match `desc`, and whose
    /// subresources are in `initial_layout` (a valid `VkImageLayout`) when Rune first accesses it
    /// (and restored to Rune's last tracked layout before subsequent Rune submissions).
    /// `raw_image` and its bound memory must stay alive until `drop_callback` runs.
    pub unsafe fn texture_from_raw_vk_image(
        &self,
        raw_image: u64,
        desc: &TextureDescriptor<'_>,
        initial_layout: u32,
        drop_callback: Option<Box<dyn FnOnce() + Send + Sync>>,
    ) -> Result<Texture, String> {
        if raw_image == 0 {
            return Err("raw VkImage handle is null".to_owned());
        }
        let layout = vk::ImageLayout::from_raw(initial_layout as i32);
        // SAFETY: caller upholds `raw_image`, `desc`, `initial_layout`, and `drop_callback`.
        Ok(unsafe {
            self.texture_from_vk_image_with_components(
                vk::Image::from_raw(raw_image),
                desc,
                drop_callback,
                vk::ComponentMapping::default(),
                layout,
            )
        })
    }
}

impl Queue {
    /// Runs `f` with Rune's raw graphics `VkQueue` handle (`u64`) while holding Rune's internal
    /// non-reentrant queue lock (the same lock used for Rune submissions, presentation, and
    /// queue-idle waits).
    ///
    /// Returns `None` only on the `noop` backend. `f` must release the lock (return) before
    /// calling back into Rune queue submission, `wait_idle`, `with_raw_vk_queue_locked`,
    /// `with_vk_queue_locked`, or swapchain presentation/configuration on the same device, or it
    /// will deadlock.
    ///
    /// # Safety
    /// `f` must uphold Vulkan valid-usage rules for all operations performed on the `VkQueue` and
    /// must not assume exclusive host access persists after `f` returns.
    pub unsafe fn with_raw_vk_queue_locked<R>(&self, f: impl FnOnce(u64) -> R) -> Option<R> {
        // SAFETY: caller upholds Vulkan queue valid-usage and non-reentrancy.
        unsafe { self.with_vk_queue_locked(|q| f(q.as_raw())) }
    }
}

impl Texture {
    /// Returns the raw `VkImage` handle as a `u64`, or `None` if this texture is invalid or backed
    /// by the `noop` backend.
    #[inline]
    #[must_use]
    pub fn try_raw_vk_image_handle(&self) -> Option<u64> {
        self.raw_vk_image().map(vk::Image::as_raw)
    }
}
