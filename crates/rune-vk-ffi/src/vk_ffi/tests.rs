//! Vulkan C ABI layout, alignment, field-offset, and `p_next` chain lock tests for `vk_ffi`.

use core::ffi::c_void;
use core::mem::{align_of, offset_of, size_of};

use super::*;

#[test]
fn dispatchable_and_nondispatchable_handle_abi() {
    // Dispatchable handles are pointer-sized; non-dispatchable handles are always u64 per spec.
    assert_eq!(size_of::<InstanceHandle>(), size_of::<*mut c_void>());
    assert_eq!(size_of::<PhysicalDevice>(), size_of::<*mut c_void>());
    assert_eq!(size_of::<DeviceHandle>(), size_of::<*mut c_void>());
    assert_eq!(size_of::<Queue>(), size_of::<*mut c_void>());
    assert_eq!(size_of::<CommandBuffer>(), size_of::<*mut c_void>());

    assert_eq!(size_of::<Buffer>(), 8);
    assert_eq!(size_of::<DeviceMemory>(), 8);
    assert_eq!(size_of::<Image>(), 8);
    assert_eq!(size_of::<ImageView>(), 8);
    assert_eq!(size_of::<Sampler>(), 8);
    assert_eq!(size_of::<SamplerYcbcrConversion>(), 8);
    assert_eq!(size_of::<ShaderModule>(), 8);
    assert_eq!(size_of::<Pipeline>(), 8);
    assert_eq!(size_of::<PipelineCache>(), 8);
    assert_eq!(size_of::<PipelineLayout>(), 8);
    assert_eq!(size_of::<RenderPass>(), 8);
    assert_eq!(size_of::<Framebuffer>(), 8);
    assert_eq!(size_of::<DescriptorSetLayout>(), 8);
    assert_eq!(size_of::<DescriptorPool>(), 8);
    assert_eq!(size_of::<DescriptorSet>(), 8);
    assert_eq!(size_of::<CommandPool>(), 8);
    assert_eq!(size_of::<Fence>(), 8);
    assert_eq!(size_of::<Semaphore>(), 8);
    assert_eq!(size_of::<QueryPool>(), 8);
    assert_eq!(size_of::<SurfaceKHR>(), 8);
    assert_eq!(size_of::<SwapchainKHR>(), 8);

    // Dispatchable handles and loader tables are Send + Sync automatically.
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<InstanceHandle>();
    assert_send_sync::<PhysicalDevice>();
    assert_send_sync::<DeviceHandle>();
    assert_send_sync::<Queue>();
    assert_send_sync::<CommandBuffer>();
    assert_send_sync::<DynLib>();
    assert_send_sync::<Entry>();
    assert_send_sync::<Instance>();
    assert_send_sync::<Device>();
}

#[test]
fn fixed_array_driver_output_struct_sizes_and_alignments() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<PhysicalDeviceLimits>(), 504);
        assert_eq!(align_of::<PhysicalDeviceLimits>(), 8);
        assert_eq!(size_of::<PhysicalDeviceProperties>(), 824);
        assert_eq!(align_of::<PhysicalDeviceProperties>(), 8);
        assert_eq!(size_of::<PhysicalDeviceDescriptorIndexingFeatures>(), 96);
        assert_eq!(align_of::<PhysicalDeviceDescriptorIndexingFeatures>(), 8);
        assert_eq!(size_of::<PhysicalDevice16BitStorageFeatures>(), 32);
        assert_eq!(align_of::<PhysicalDevice16BitStorageFeatures>(), 8);
        assert_eq!(size_of::<PhysicalDeviceShaderFloat16Int8Features>(), 24);
        assert_eq!(align_of::<PhysicalDeviceShaderFloat16Int8Features>(), 8);
        assert_eq!(size_of::<PhysicalDeviceDrmPropertiesEXT>(), 56);
        assert_eq!(size_of::<PhysicalDevicePCIBusInfoPropertiesEXT>(), 32);
        assert_eq!(size_of::<AndroidHardwareBufferPropertiesANDROID>(), 32);
        assert_eq!(size_of::<AndroidHardwareBufferFormatPropertiesANDROID>(), 72);
    }
    #[cfg(all(target_pointer_width = "32", not(target_arch = "x86")))]
    {
        assert_eq!(align_of::<u64>(), 8);
        assert_eq!(size_of::<PhysicalDeviceLimits>(), 496);
        assert_eq!(align_of::<PhysicalDeviceLimits>(), 8);
        assert_eq!(size_of::<PhysicalDeviceProperties>(), 816);
        assert_eq!(align_of::<PhysicalDeviceProperties>(), 8);
        assert_eq!(size_of::<PhysicalDeviceDescriptorIndexingFeatures>(), 88);
    }
    #[cfg(target_arch = "x86")]
    {
        assert_eq!(align_of::<u64>(), 4);
        assert_eq!(size_of::<PhysicalDeviceLimits>(), 488);
        assert_eq!(align_of::<PhysicalDeviceLimits>(), 4);
        assert_eq!(size_of::<PhysicalDeviceProperties>(), 800);
        assert_eq!(align_of::<PhysicalDeviceProperties>(), 4);
        assert_eq!(size_of::<PhysicalDeviceMemoryProperties>(), 456);
        assert_eq!(align_of::<PhysicalDeviceMemoryProperties>(), 4);
        assert_eq!(size_of::<PhysicalDeviceDescriptorIndexingFeatures>(), 88);
    }
    #[cfg(not(target_arch = "x86"))]
    {
        assert_eq!(size_of::<PhysicalDeviceMemoryProperties>(), 520);
        assert_eq!(align_of::<PhysicalDeviceMemoryProperties>(), 8);
    }

    assert_eq!(size_of::<PhysicalDeviceSparseProperties>(), 20);
    assert_eq!(align_of::<PhysicalDeviceSparseProperties>(), 4);
    assert_eq!(size_of::<PhysicalDeviceFeatures>(), 220);
    assert_eq!(align_of::<PhysicalDeviceFeatures>(), 4);
    assert_eq!(size_of::<ExtensionProperties>(), 260);
    assert_eq!(size_of::<ClearColorValue>(), 16);
    assert_eq!(size_of::<ClearValue>(), 16);
}

#[test]
fn critical_struct_field_offsets_match_vulkan_c_spec() {
    assert_eq!(offset_of!(PhysicalDeviceProperties, device_name), 20);
    assert_eq!(offset_of!(PhysicalDeviceProperties, pipeline_cache_uuid), 276);
    #[cfg(not(target_arch = "x86"))]
    {
        assert_eq!(offset_of!(PhysicalDeviceProperties, limits), 296);
        assert_eq!(offset_of!(PhysicalDeviceLimits, buffer_image_granularity), 48);
        assert_eq!(offset_of!(PhysicalDeviceLimits, max_compute_work_group_count), 220);
        assert_eq!(offset_of!(PhysicalDeviceLimits, max_compute_work_group_size), 236);
    }
    #[cfg(target_arch = "x86")]
    {
        assert_eq!(offset_of!(PhysicalDeviceProperties, limits), 292);
        assert_eq!(offset_of!(PhysicalDeviceProperties, sparse_properties), 780);
        assert_eq!(offset_of!(PhysicalDeviceLimits, buffer_image_granularity), 44);
        assert_eq!(offset_of!(PhysicalDeviceLimits, max_compute_work_group_count), 216);
        assert_eq!(offset_of!(PhysicalDeviceLimits, max_compute_work_group_size), 232);
        assert_eq!(offset_of!(PhysicalDeviceLimits, min_memory_map_alignment), 296);
        assert_eq!(offset_of!(PhysicalDeviceLimits, min_uniform_buffer_offset_alignment), 308);
        assert_eq!(offset_of!(PhysicalDeviceLimits, non_coherent_atom_size), 480);
    }
    #[cfg(all(target_pointer_width = "32", not(target_arch = "x86")))]
    {
        assert_eq!(offset_of!(PhysicalDeviceProperties, sparse_properties), 792);
        assert_eq!(offset_of!(PhysicalDeviceLimits, min_memory_map_alignment), 300);
        assert_eq!(offset_of!(PhysicalDeviceLimits, min_uniform_buffer_offset_alignment), 312);
        assert_eq!(offset_of!(PhysicalDeviceLimits, non_coherent_atom_size), 488);
    }
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(offset_of!(PhysicalDeviceProperties, sparse_properties), 800);
        assert_eq!(offset_of!(PhysicalDeviceLimits, min_memory_map_alignment), 304);
        assert_eq!(offset_of!(PhysicalDeviceLimits, min_uniform_buffer_offset_alignment), 320);
        assert_eq!(offset_of!(PhysicalDeviceLimits, non_coherent_atom_size), 496);
    }

    assert_eq!(offset_of!(PhysicalDeviceMemoryProperties, memory_types), 4);
    assert_eq!(offset_of!(PhysicalDeviceMemoryProperties, memory_heap_count), 260);
    assert_eq!(offset_of!(PhysicalDeviceMemoryProperties, memory_heaps), 264);
}

#[test]
fn physical_device_id_properties_abi_matches_vulkan_spec() {
    assert_eq!(UUID_SIZE, 16);
    assert_eq!(LUID_SIZE, 8);
    assert_eq!(StructureType::PHYSICAL_DEVICE_ID_PROPERTIES.as_raw(), 1_000_071_004);
    let props = PhysicalDeviceIDProperties::default();
    assert_eq!(props.s_type, StructureType::PHYSICAL_DEVICE_ID_PROPERTIES);
    assert!(props.p_next.is_null());
    assert_eq!(props.device_uuid, [0; 16]);
    assert_eq!(props.driver_uuid, [0; 16]);
    assert_eq!(props.device_luid, [0; 8]);
    assert_eq!(props.device_node_mask, 0);
    assert_eq!(props.device_luid_valid, FALSE);
    assert_eq!(align_of::<PhysicalDeviceIDProperties>(), align_of::<*mut c_void>());
    assert_eq!(offset_of!(PhysicalDeviceIDProperties, s_type), 0);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<PhysicalDeviceIDProperties>(), 64);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, p_next), 8);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, device_uuid), 16);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, driver_uuid), 32);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, device_luid), 48);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, device_node_mask), 56);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, device_luid_valid), 60);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(size_of::<PhysicalDeviceIDProperties>(), 56);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, p_next), 4);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, device_uuid), 8);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, driver_uuid), 24);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, device_luid), 40);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, device_node_mask), 48);
        assert_eq!(offset_of!(PhysicalDeviceIDProperties, device_luid_valid), 52);
    }
}

#[test]
fn default_s_types_and_push_next_chain_order() {
    let mut props2 = PhysicalDeviceProperties2::default();
    let mut pci = PhysicalDevicePCIBusInfoPropertiesEXT::default();
    let mut drm = PhysicalDeviceDrmPropertiesEXT::default();

    assert_eq!(props2.s_type, StructureType::PHYSICAL_DEVICE_PROPERTIES_2);
    assert_eq!(pci.s_type, StructureType::PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT);
    assert_eq!(drm.s_type, StructureType::PHYSICAL_DEVICE_DRM_PROPERTIES_EXT);
    assert_eq!(PhysicalDevice16BitStorageFeatures::default().s_type, StructureType::PHYSICAL_DEVICE_16BIT_STORAGE_FEATURES);
    assert_eq!(PhysicalDeviceShaderFloat16Int8Features::default().s_type, StructureType::PHYSICAL_DEVICE_SHADER_FLOAT16_INT8_FEATURES);
    assert_eq!(PhysicalDeviceMultiviewFeatures::default().s_type, StructureType::PHYSICAL_DEVICE_MULTIVIEW_FEATURES);
    assert_eq!(PhysicalDeviceMultiviewProperties::default().s_type, StructureType::PHYSICAL_DEVICE_MULTIVIEW_PROPERTIES);
    assert_eq!(RenderPassMultiviewCreateInfo::default().s_type, StructureType::RENDER_PASS_MULTIVIEW_CREATE_INFO);
    assert_eq!(StructureType::PHYSICAL_DEVICE_SUBGROUP_PROPERTIES.as_raw(), 1_000_094_000);
    assert_eq!(PhysicalDeviceSubgroupProperties::default().s_type, StructureType::PHYSICAL_DEVICE_SUBGROUP_PROPERTIES);
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<PhysicalDeviceMultiviewFeatures>(), 32);
        assert_eq!(offset_of!(PhysicalDeviceMultiviewFeatures, multiview), 16);
        assert_eq!(size_of::<PhysicalDeviceMultiviewProperties>(), 24);
        assert_eq!(offset_of!(PhysicalDeviceMultiviewProperties, max_multiview_view_count), 16);
        assert_eq!(offset_of!(PhysicalDeviceMultiviewProperties, max_multiview_instance_index), 20);
        assert_eq!(size_of::<RenderPassMultiviewCreateInfo>(), 64);
        assert_eq!(offset_of!(RenderPassMultiviewCreateInfo, p_view_masks), 24);
        assert_eq!(offset_of!(RenderPassMultiviewCreateInfo, p_view_offsets), 40);
        assert_eq!(offset_of!(RenderPassMultiviewCreateInfo, p_correlation_masks), 56);
        assert_eq!(size_of::<PhysicalDeviceSubgroupProperties>(), 32);
        assert_eq!(offset_of!(PhysicalDeviceSubgroupProperties, subgroup_size), 16);
        assert_eq!(offset_of!(PhysicalDeviceSubgroupProperties, supported_stages), 20);
        assert_eq!(offset_of!(PhysicalDeviceSubgroupProperties, supported_operations), 24);
        assert_eq!(offset_of!(PhysicalDeviceSubgroupProperties, quad_operations_in_all_stages), 28);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(size_of::<PhysicalDeviceMultiviewFeatures>(), 20);
        assert_eq!(size_of::<PhysicalDeviceMultiviewProperties>(), 16);
        assert_eq!(size_of::<RenderPassMultiviewCreateInfo>(), 32);
    }
    let ded_req = MemoryDedicatedRequirements::default();
    assert_eq!(ded_req.s_type, StructureType::MEMORY_DEDICATED_REQUIREMENTS);
    assert_eq!((ded_req.prefers_dedicated_allocation, ded_req.requires_dedicated_allocation), (FALSE, FALSE));
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<MemoryDedicatedRequirements>(), 24);
        assert_eq!(offset_of!(MemoryDedicatedRequirements, prefers_dedicated_allocation), 16);
        assert_eq!(offset_of!(MemoryDedicatedRequirements, requires_dedicated_allocation), 20);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(size_of::<MemoryDedicatedRequirements>(), 16);
        assert_eq!(offset_of!(MemoryDedicatedRequirements, prefers_dedicated_allocation), 8);
        assert_eq!(offset_of!(MemoryDedicatedRequirements, requires_dedicated_allocation), 12);
    }
    assert!(props2.p_next.is_null());

    // SAFETY: all three structs start with `(StructureType, *mut c_void)` and live on stack.
    unsafe {
        push_next(&mut props2, &mut pci);
        push_next(&mut props2, &mut drm);
    }

    // Prepends in LIFO order: props2 -> drm -> pci -> null.
    let first = props2.p_next.cast::<BaseOutStructure>();
    assert!(!first.is_null());
    // SAFETY: `first` points to live stack-allocated `drm`.
    unsafe {
        assert_eq!((*first).s_type, StructureType::PHYSICAL_DEVICE_DRM_PROPERTIES_EXT);
        let second = (*first).p_next;
        assert!(!second.is_null());
        assert_eq!((*second).s_type, StructureType::PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT);
        assert!((*second).p_next.is_null());
    }
}

#[test]
fn loader_gates_promoted_and_extension_commands_on_negotiated_version_and_exts() {
    use core::ffi::{CStr, c_char};
    use std::sync::{Arc, Mutex};

    static QUERIED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    unsafe extern "system" fn dummy_fn() {}
    unsafe extern "system" fn fake_gipa(_inst: InstanceHandle, name: *const c_char) -> PFN_vkVoidFunction {
        // SAFETY: loader passes static NUL-terminated C string literals.
        let s = unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned();
        QUERIED.lock().unwrap().push(s);
        Some(dummy_fn)
    }
    unsafe extern "system" fn fake_gdpa(_dev: DeviceHandle, name: *const c_char) -> PFN_vkVoidFunction {
        // SAFETY: loader passes static NUL-terminated C string literals.
        let s = unsafe { CStr::from_ptr(name) }.to_string_lossy().into_owned();
        QUERIED.lock().unwrap().push(s);
        Some(dummy_fn)
    }

    let lib = Arc::new(DynLib::open_self());
    let h_inst = InstanceHandle::from_raw(1);
    let h_dev = DeviceHandle::from_raw(1);

    // Instance 1.0 with no extensions: must NOT trust non-null core 1.1 or KHR symbols.
    QUERIED.lock().unwrap().clear();
    // SAFETY: `fake_gipa` returns valid non-null function pointers for inspection without invocation.
    let i10 = unsafe { Instance::load(Arc::clone(&lib), fake_gipa, h_inst, API_VERSION_1_0, InstanceExtensions::default()) }.unwrap();
    assert!(!i10.has_props2());
    assert!(!i10.has_props2_khr());
    assert!(!i10.has_surface());
    assert_eq!(Arc::strong_count(&lib), 2);
    let i10_clone = i10.clone();
    assert_eq!(Arc::strong_count(&lib), 3);
    drop(i10_clone);
    assert_eq!(Arc::strong_count(&lib), 2);
    let q = QUERIED.lock().unwrap().clone();
    assert!(!q.iter().any(|s| s == "vkGetPhysicalDeviceProperties2" || s == "vkGetPhysicalDeviceProperties2KHR"));

    // Instance 1.0 with KHR_get_physical_device_properties2: resolves KHR only, never core 1.1.
    QUERIED.lock().unwrap().clear();
    let exts = InstanceExtensions { khr_get_physical_device_properties2: true, khr_surface: true, ..Default::default() };
    // SAFETY: `fake_gipa` returns valid non-null function pointers for inspection without invocation.
    let i10_khr = unsafe { Instance::load(Arc::clone(&lib), fake_gipa, h_inst, API_VERSION_1_0, exts) }.unwrap();
    assert!(i10_khr.has_props2());
    assert!(i10_khr.has_props2_khr());
    assert!(i10_khr.has_surface());
    let q = QUERIED.lock().unwrap().clone();
    assert!(!q.iter().any(|s| s == "vkGetPhysicalDeviceProperties2"));
    assert!(q.iter().any(|s| s == "vkGetPhysicalDeviceProperties2KHR"));

    // Device 1.0 with no extensions: ignores non-null core 1.1/1.2 and KHR symbols.
    QUERIED.lock().unwrap().clear();
    // SAFETY: `fake_gdpa` returns valid non-null function pointers for inspection without invocation.
    let d10 = unsafe { Device::load(Arc::clone(&lib), fake_gdpa, h_dev, API_VERSION_1_0, DeviceExtensions::default()) }.unwrap();
    assert!(!d10.has_trim_command_pool());
    assert!(!d10.has_bind_image_memory2());
    assert!(!d10.has_get_image_memory_requirements2());
    assert!(!d10.has_timeline_semaphore());
    assert!(!d10.has_swapchain());
    assert!(!d10.has_display_timing());
    let q = QUERIED.lock().unwrap().clone();
    assert!(!q.iter().any(|s| s == "vkTrimCommandPool" || s == "vkTrimCommandPoolKHR" || s == "vkWaitSemaphores" || s == "vkWaitSemaphoresKHR"));

    // Device 1.1 with KHR_timeline_semaphore: core 1.1 trim/bind2, KHR timeline (never core 1.2).
    QUERIED.lock().unwrap().clear();
    let dexts = DeviceExtensions { khr_timeline_semaphore: true, khr_swapchain: true, google_display_timing: true, ..Default::default() };
    // SAFETY: `fake_gdpa` returns valid non-null function pointers for inspection without invocation.
    let d11 = unsafe { Device::load(Arc::clone(&lib), fake_gdpa, h_dev, API_VERSION_1_1, dexts) }.unwrap();
    assert!(d11.has_trim_command_pool());
    assert!(d11.has_bind_image_memory2());
    assert!(d11.has_get_image_memory_requirements2());
    assert!(d11.has_timeline_semaphore());
    assert!(d11.has_swapchain());
    assert!(d11.has_display_timing());
    let q = QUERIED.lock().unwrap().clone();
    assert!(q.iter().any(|s| s == "vkTrimCommandPool"));
    assert!(!q.iter().any(|s| s == "vkWaitSemaphores"));
    assert!(q.iter().any(|s| s == "vkWaitSemaphoresKHR"));

    // Device 1.2 with no extensions: core 1.2 timeline resolves without KHR.
    QUERIED.lock().unwrap().clear();
    // SAFETY: `fake_gdpa` returns valid non-null function pointers for inspection without invocation.
    let d12 = unsafe { Device::load(Arc::clone(&lib), fake_gdpa, h_dev, API_VERSION_1_2, DeviceExtensions::default()) }.unwrap();
    assert!(d12.has_timeline_semaphore());
    let q = QUERIED.lock().unwrap().clone();
    assert!(q.iter().any(|s| s == "vkWaitSemaphores"));
    assert!(!q.iter().any(|s| s == "vkWaitSemaphoresKHR"));

    drop((i10, i10_khr, d10, d11, d12));
    assert_eq!(Arc::strong_count(&lib), 1);
}

#[test]
fn surface_transform_flags_match_vulkan_spec() {
    assert_eq!(size_of::<SurfaceTransformFlagsKHR>(), 4);
    let expected = [
        (SurfaceTransformFlagsKHR::IDENTITY, 0x0000_0001),
        (SurfaceTransformFlagsKHR::ROTATE_90, 0x0000_0002),
        (SurfaceTransformFlagsKHR::ROTATE_180, 0x0000_0004),
        (SurfaceTransformFlagsKHR::ROTATE_270, 0x0000_0008),
        (SurfaceTransformFlagsKHR::HORIZONTAL_MIRROR, 0x0000_0010),
        (SurfaceTransformFlagsKHR::HORIZONTAL_MIRROR_ROTATE_90, 0x0000_0020),
        (SurfaceTransformFlagsKHR::HORIZONTAL_MIRROR_ROTATE_180, 0x0000_0040),
        (SurfaceTransformFlagsKHR::HORIZONTAL_MIRROR_ROTATE_270, 0x0000_0080),
        (SurfaceTransformFlagsKHR::INHERIT, 0x0000_0100),
    ];
    let mut all = SurfaceTransformFlagsKHR::empty();
    assert!(all.is_empty());
    for (flag, raw) in expected {
        assert_eq!(flag.as_raw(), raw);
        assert_eq!(SurfaceTransformFlagsKHR::from_raw(raw), flag);
        assert!(!all.intersects(flag));
        all |= flag;
        assert!(all.contains(flag));
    }
    assert_eq!(all.as_raw(), 0x0000_01ff);
    let rot = SurfaceTransformFlagsKHR::IDENTITY | SurfaceTransformFlagsKHR::ROTATE_90;
    assert_eq!(rot & SurfaceTransformFlagsKHR::ROTATE_90, SurfaceTransformFlagsKHR::ROTATE_90);
    assert_eq!(rot & !SurfaceTransformFlagsKHR::ROTATE_90, SurfaceTransformFlagsKHR::IDENTITY);
}

#[test]
fn google_display_timing_abi_matches_vulkan_spec() {
    assert_eq!(GOOGLE_DISPLAY_TIMING_NAME, c"VK_GOOGLE_display_timing");
    assert_eq!(StructureType::PRESENT_TIMES_INFO_GOOGLE.as_raw(), 1_000_092_000);
    assert_eq!(size_of::<RefreshCycleDurationGOOGLE>(), 8);
    assert_eq!(offset_of!(RefreshCycleDurationGOOGLE, refresh_duration), 0);
    let info = PresentTimesInfoGOOGLE::default();
    assert_eq!(info.s_type, StructureType::PRESENT_TIMES_INFO_GOOGLE);
    assert!(info.p_next.is_null());
    #[cfg(not(target_arch = "x86"))]
    {
        assert_eq!(size_of::<PresentTimeGOOGLE>(), 16);
        assert_eq!(align_of::<PresentTimeGOOGLE>(), 8);
        assert_eq!(offset_of!(PresentTimeGOOGLE, desired_present_time), 8);
        assert_eq!(size_of::<PastPresentationTimingGOOGLE>(), 40);
        assert_eq!(align_of::<PastPresentationTimingGOOGLE>(), 8);
        assert_eq!(offset_of!(PastPresentationTimingGOOGLE, desired_present_time), 8);
        assert_eq!(offset_of!(PastPresentationTimingGOOGLE, actual_present_time), 16);
        assert_eq!(offset_of!(PastPresentationTimingGOOGLE, earliest_present_time), 24);
        assert_eq!(offset_of!(PastPresentationTimingGOOGLE, present_margin), 32);
    }
    #[cfg(target_arch = "x86")]
    {
        assert_eq!(size_of::<PresentTimeGOOGLE>(), 12);
        assert_eq!(size_of::<PastPresentationTimingGOOGLE>(), 36);
        assert_eq!(offset_of!(PastPresentationTimingGOOGLE, actual_present_time), 12);
    }
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<PresentTimesInfoGOOGLE>(), 32);
        assert_eq!(offset_of!(PresentTimesInfoGOOGLE, swapchain_count), 16);
        assert_eq!(offset_of!(PresentTimesInfoGOOGLE, p_times), 24);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(size_of::<PresentTimesInfoGOOGLE>(), 16);
        assert_eq!(offset_of!(PresentTimesInfoGOOGLE, swapchain_count), 8);
        assert_eq!(offset_of!(PresentTimesInfoGOOGLE, p_times), 12);
    }
}

#[test]
fn transient_attachment_and_lazy_memory_flags_match_vulkan_spec() {
    assert_eq!(ImageUsageFlags::TRANSIENT_ATTACHMENT.as_raw(), 0x0000_0040);
    let other_usage = ImageUsageFlags::TRANSFER_SRC
        | ImageUsageFlags::TRANSFER_DST
        | ImageUsageFlags::SAMPLED
        | ImageUsageFlags::STORAGE
        | ImageUsageFlags::COLOR_ATTACHMENT
        | ImageUsageFlags::DEPTH_STENCIL_ATTACHMENT;
    assert!(!other_usage.intersects(ImageUsageFlags::TRANSIENT_ATTACHMENT));

    assert_eq!(MemoryPropertyFlags::LAZILY_ALLOCATED.as_raw(), 0x0000_0010);
    let other_mem = MemoryPropertyFlags::DEVICE_LOCAL
        | MemoryPropertyFlags::HOST_VISIBLE
        | MemoryPropertyFlags::HOST_COHERENT
        | MemoryPropertyFlags::HOST_CACHED;
    assert!(!other_mem.intersects(MemoryPropertyFlags::LAZILY_ALLOCATED));
}

#[test]
fn entry_exposes_get_instance_proc_addr_and_external_fence_fd_name() {
    use core::ffi::{CStr, c_char};
    use core::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    static CALLED: AtomicBool = AtomicBool::new(false);
    unsafe extern "system" fn dummy_fn() {}
    unsafe extern "system" fn fake_gipa(_inst: InstanceHandle, name: *const c_char) -> PFN_vkVoidFunction {
        // SAFETY: caller passes a static NUL-terminated C string literal.
        if unsafe { CStr::from_ptr(name) } == c"vkCreateInstance" {
            CALLED.store(true, Ordering::SeqCst);
            Some(dummy_fn)
        } else {
            None
        }
    }
    unsafe extern "system" fn fake_enum_ext(
        _layer: *const c_char,
        _count: *mut u32,
        _props: *mut ExtensionProperties,
    ) -> Result {
        Result::SUCCESS
    }
    unsafe extern "system" fn fake_create_inst(
        _info: *const InstanceCreateInfo,
        _alloc: *const c_void,
        _out: *mut InstanceHandle,
    ) -> Result {
        Result::SUCCESS
    }

    assert_eq!(KHR_EXTERNAL_FENCE_FD_NAME, c"VK_KHR_external_fence_fd");

    let lib = Arc::new(DynLib::open_self());
    let entry = Entry::from_raw_for_test(lib, fake_gipa, fake_enum_ext, fake_create_inst);
    let gipa: PFN_vkGetInstanceProcAddr = entry.get_instance_proc_addr();
    CALLED.store(false, Ordering::SeqCst);
    // SAFETY: invokes `fake_gipa` with null instance and a static C string literal.
    let resolved = unsafe { gipa(InstanceHandle::null(), c"vkCreateInstance".as_ptr()) };
    assert!(resolved.is_some());
    assert!(CALLED.load(Ordering::SeqCst));
}

#[test]
fn create_with_and_load_handle_errors_null_and_cleanup() {
    use core::ffi::{CStr, c_char};
    use core::mem;
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;

    static FAIL_INST_LOAD: AtomicBool = AtomicBool::new(false);
    static FAIL_DEV_LOAD: AtomicBool = AtomicBool::new(false);
    static DESTROYED_INST: AtomicU64 = AtomicU64::new(0);
    static DESTROYED_DEV: AtomicU64 = AtomicU64::new(0);

    unsafe extern "system" fn dummy_fn() {}
    unsafe extern "system" fn fake_destroy_inst(h: InstanceHandle, _alloc: *const c_void) {
        DESTROYED_INST.store(h.as_raw(), Ordering::SeqCst);
    }
    unsafe extern "system" fn fake_destroy_dev(h: DeviceHandle, _alloc: *const c_void) {
        DESTROYED_DEV.store(h.as_raw(), Ordering::SeqCst);
    }
    unsafe extern "system" fn fake_gdpa(_dev: DeviceHandle, name: *const c_char) -> PFN_vkVoidFunction {
        // SAFETY: loader passes static NUL-terminated C string literals.
        let s = unsafe { CStr::from_ptr(name) };
        if s == c"vkDestroyDevice" {
            // SAFETY: type-erasing `fake_destroy_dev` for `PFN_vkVoidFunction`.
            return Some(unsafe {
                mem::transmute::<
                    unsafe extern "system" fn(DeviceHandle, *const c_void),
                    unsafe extern "system" fn(),
                >(fake_destroy_dev)
            });
        }
        if FAIL_DEV_LOAD.load(Ordering::SeqCst) && s == c"vkGetDeviceQueue" {
            return None;
        }
        Some(dummy_fn)
    }
    unsafe extern "system" fn fake_gipa(_inst: InstanceHandle, name: *const c_char) -> PFN_vkVoidFunction {
        // SAFETY: loader passes static NUL-terminated C string literals.
        let s = unsafe { CStr::from_ptr(name) };
        if s == c"vkDestroyInstance" {
            // SAFETY: type-erasing `fake_destroy_inst` for `PFN_vkVoidFunction`.
            return Some(unsafe {
                mem::transmute::<
                    unsafe extern "system" fn(InstanceHandle, *const c_void),
                    unsafe extern "system" fn(),
                >(fake_destroy_inst)
            });
        }
        if s == c"vkGetDeviceProcAddr" {
            // SAFETY: type-erasing `fake_gdpa` for `PFN_vkVoidFunction`.
            return Some(unsafe {
                mem::transmute::<PFN_vkGetDeviceProcAddr, unsafe extern "system" fn()>(fake_gdpa)
            });
        }
        if FAIL_INST_LOAD.load(Ordering::SeqCst) && s == c"vkCreateDevice" {
            return None;
        }
        Some(dummy_fn)
    }
    unsafe extern "system" fn fake_enum_ext(
        _layer: *const c_char,
        _count: *mut u32,
        _props: *mut ExtensionProperties,
    ) -> Result {
        Result::SUCCESS
    }
    unsafe extern "system" fn fake_create_inst(
        _info: *const InstanceCreateInfo,
        _alloc: *const c_void,
        _out: *mut InstanceHandle,
    ) -> Result {
        Result::SUCCESS
    }

    let entry = Entry::from_raw_for_test(
        Arc::new(DynLib::open_self()),
        fake_gipa,
        fake_enum_ext,
        fake_create_inst,
    );
    let ici = InstanceCreateInfo::default();
    let iexts = InstanceExtensions::default();

    DESTROYED_INST.store(0, Ordering::SeqCst);
    FAIL_INST_LOAD.store(false, Ordering::SeqCst);
    // SAFETY: fake loader never dereferences `ici` or invokes returned dummy symbols.
    let err = unsafe {
        entry.create_instance_with(&ici, API_VERSION_1_0, iexts, |_, _| {
            Err(Result::ERROR_EXTENSION_NOT_PRESENT)
        })
    }
    .err();
    assert_eq!(err, Some(Result::ERROR_EXTENSION_NOT_PRESENT));
    assert_eq!(DESTROYED_INST.load(Ordering::SeqCst), 0);

    // SAFETY: fake loader rejects null handle without calling `vkDestroyInstance`.
    let null_err = unsafe {
        entry.create_instance_with(&ici, API_VERSION_1_0, iexts, |_, _| Ok(InstanceHandle::null()))
    }
    .err();
    assert_eq!(null_err, Some(Result::ERROR_INITIALIZATION_FAILED));
    assert_eq!(DESTROYED_INST.load(Ordering::SeqCst), 0);

    FAIL_INST_LOAD.store(true, Ordering::SeqCst);
    // SAFETY: `load_instance` does not destroy a caller-owned handle on load failure.
    let load_err = unsafe { entry.load_instance(InstanceHandle::from_raw(0x11), API_VERSION_1_0, iexts) }.err();
    assert_eq!(load_err, Some(Result::ERROR_INITIALIZATION_FAILED));
    assert_eq!(DESTROYED_INST.load(Ordering::SeqCst), 0);

    // SAFETY: `create_instance_with` destroys the newly created handle when table loading fails.
    let fail_err = unsafe {
        entry.create_instance_with(&ici, API_VERSION_1_0, iexts, |_, _| {
            Ok(InstanceHandle::from_raw(0x42))
        })
    }
    .err();
    assert_eq!(fail_err, Some(Result::ERROR_INITIALIZATION_FAILED));
    assert_eq!(DESTROYED_INST.load(Ordering::SeqCst), 0x42);

    FAIL_INST_LOAD.store(false, Ordering::SeqCst);
    // SAFETY: fake loader resolves all required instance symbols.
    let inst = unsafe {
        entry.create_instance_with(&ici, API_VERSION_1_0, iexts, |_, _| {
            Ok(InstanceHandle::from_raw(0x99))
        })
    }
    .expect("instance load succeeds");
    assert_eq!(inst.handle().as_raw(), 0x99);

    let phd = PhysicalDevice::from_raw(0x7);
    let dci = DeviceCreateInfo::default();
    let dexts = DeviceExtensions::default();

    DESTROYED_DEV.store(0, Ordering::SeqCst);
    FAIL_DEV_LOAD.store(false, Ordering::SeqCst);
    // SAFETY: fake loader propagates callback error without calling `vkDestroyDevice`.
    let derr = unsafe {
        inst.create_device_with(phd, &dci, API_VERSION_1_0, dexts, |_, _| {
            Err(Result::ERROR_FEATURE_NOT_PRESENT)
        })
    }
    .err();
    assert_eq!(derr, Some(Result::ERROR_FEATURE_NOT_PRESENT));
    assert_eq!(DESTROYED_DEV.load(Ordering::SeqCst), 0);

    // SAFETY: fake loader rejects null device handle without calling `vkDestroyDevice`.
    let dnull = unsafe {
        inst.create_device_with(phd, &dci, API_VERSION_1_0, dexts, |_, _| Ok(DeviceHandle::null()))
    }
    .err();
    assert_eq!(dnull, Some(Result::ERROR_INITIALIZATION_FAILED));
    assert_eq!(DESTROYED_DEV.load(Ordering::SeqCst), 0);

    FAIL_DEV_LOAD.store(true, Ordering::SeqCst);
    // SAFETY: `load_device` does not destroy a caller-owned handle on load failure.
    let dload = unsafe { inst.load_device(DeviceHandle::from_raw(0x22), API_VERSION_1_0, dexts) }.err();
    assert_eq!(dload, Some(Result::ERROR_INITIALIZATION_FAILED));
    assert_eq!(DESTROYED_DEV.load(Ordering::SeqCst), 0);

    // SAFETY: `create_device_with` destroys the newly created handle when table loading fails.
    let dfail = unsafe {
        inst.create_device_with(phd, &dci, API_VERSION_1_0, dexts, |_, _| {
            Ok(DeviceHandle::from_raw(0x55))
        })
    }
    .err();
    assert_eq!(dfail, Some(Result::ERROR_INITIALIZATION_FAILED));
    assert_eq!(DESTROYED_DEV.load(Ordering::SeqCst), 0x55);

    FAIL_DEV_LOAD.store(false, Ordering::SeqCst);
    // SAFETY: fake loader resolves all required device symbols.
    let dev = unsafe {
        inst.create_device_with(phd, &dci, API_VERSION_1_0, dexts, |_, _| {
            Ok(DeviceHandle::from_raw(0x88))
        })
    }
    .expect("device load succeeds");
    assert_eq!(dev.handle().as_raw(), 0x88);
}

#[test]
fn fragment_density_map_abi_matches_vulkan_spec() {
    assert_eq!(EXT_FRAGMENT_DENSITY_MAP_NAME, c"VK_EXT_fragment_density_map");
    assert_eq!(EXT_FRAGMENT_DENSITY_MAP_2_NAME, c"VK_EXT_fragment_density_map2");
    assert_eq!(StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_FEATURES_EXT.as_raw(), 1_000_218_000);
    assert_eq!(StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_PROPERTIES_EXT.as_raw(), 1_000_218_001);
    assert_eq!(StructureType::RENDER_PASS_FRAGMENT_DENSITY_MAP_CREATE_INFO_EXT.as_raw(), 1_000_218_002);
    assert_eq!(StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_2_FEATURES_EXT.as_raw(), 1_000_332_000);
    assert_eq!(ImageLayout::FRAGMENT_DENSITY_MAP_OPTIMAL_EXT.as_raw(), 1_000_218_000);
    assert_eq!(ImageCreateFlags::SUBSAMPLED_EXT.as_raw(), 0x0000_4000);
    assert_eq!(ImageUsageFlags::FRAGMENT_DENSITY_MAP_EXT.as_raw(), 0x0000_0200);
    assert_eq!(ImageViewCreateFlags::FRAGMENT_DENSITY_MAP_DYNAMIC_EXT.as_raw(), 0x0000_0001);
    assert_eq!(ImageViewCreateFlags::FRAGMENT_DENSITY_MAP_DEFERRED_EXT.as_raw(), 0x0000_0002);
    assert_eq!(AccessFlags::FRAGMENT_DENSITY_MAP_READ_EXT.as_raw(), 0x0100_0000);
    assert_eq!(FormatFeatureFlags::FRAGMENT_DENSITY_MAP_EXT.as_raw(), 0x0100_0000);
    assert_eq!(PipelineStageFlags::FRAGMENT_DENSITY_PROCESS_EXT.as_raw(), 0x0080_0000);

    let f1 = PhysicalDeviceFragmentDensityMapFeaturesEXT::default();
    let f2 = PhysicalDeviceFragmentDensityMap2FeaturesEXT::default();
    let props = PhysicalDeviceFragmentDensityMapPropertiesEXT::default();
    let rp = RenderPassFragmentDensityMapCreateInfoEXT::default();
    assert_eq!(f1.s_type, StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_FEATURES_EXT);
    assert_eq!(f2.s_type, StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_2_FEATURES_EXT);
    assert_eq!(props.s_type, StructureType::PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_PROPERTIES_EXT);
    assert_eq!(rp.s_type, StructureType::RENDER_PASS_FRAGMENT_DENSITY_MAP_CREATE_INFO_EXT);
    assert!(f1.p_next.is_null() && f2.p_next.is_null() && props.p_next.is_null() && rp.p_next.is_null());

    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<PhysicalDeviceFragmentDensityMapFeaturesEXT>(), 32);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapFeaturesEXT, fragment_density_map), 16);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapFeaturesEXT, fragment_density_map_dynamic), 20);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapFeaturesEXT, fragment_density_map_non_subsampled_images), 24);
        assert_eq!(size_of::<PhysicalDeviceFragmentDensityMap2FeaturesEXT>(), 24);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMap2FeaturesEXT, fragment_density_map_deferred), 16);
        assert_eq!(size_of::<PhysicalDeviceFragmentDensityMapPropertiesEXT>(), 40);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapPropertiesEXT, min_fragment_density_texel_size), 16);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapPropertiesEXT, max_fragment_density_texel_size), 24);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapPropertiesEXT, fragment_density_invocations), 32);
        assert_eq!(size_of::<RenderPassFragmentDensityMapCreateInfoEXT>(), 24);
        assert_eq!(offset_of!(RenderPassFragmentDensityMapCreateInfoEXT, fragment_density_map_attachment), 16);
    }
    #[cfg(target_pointer_width = "32")]
    {
        assert_eq!(size_of::<PhysicalDeviceFragmentDensityMapFeaturesEXT>(), 20);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapFeaturesEXT, fragment_density_map), 8);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapFeaturesEXT, fragment_density_map_non_subsampled_images), 16);
        assert_eq!(size_of::<PhysicalDeviceFragmentDensityMap2FeaturesEXT>(), 12);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMap2FeaturesEXT, fragment_density_map_deferred), 8);
        assert_eq!(size_of::<PhysicalDeviceFragmentDensityMapPropertiesEXT>(), 28);
        assert_eq!(offset_of!(PhysicalDeviceFragmentDensityMapPropertiesEXT, fragment_density_invocations), 24);
        assert_eq!(size_of::<RenderPassFragmentDensityMapCreateInfoEXT>(), 16);
        assert_eq!(offset_of!(RenderPassFragmentDensityMapCreateInfoEXT, fragment_density_map_attachment), 8);
    }
}
