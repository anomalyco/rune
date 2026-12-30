//! Audited `#[repr(C)]` Vulkan structs and unions (zero phantom lifetimes).

#![allow(unsafe_code, non_camel_case_types)]

use core::ffi::{CStr, FromBytesUntilNulError, c_char, c_int, c_void};
use core::mem::{self, size_of};

use super::*;

macro_rules! vk_plain_struct {
    ($name:ident, { $($field:ident: $ty:ty),* $(,)? }) => {
        #[repr(C)]
        #[derive(Clone, Copy, Debug)]
        pub struct $name { $(pub $field: $ty,)* }
        impl Default for $name {
            #[inline]
            fn default() -> Self {
                // SAFETY: all fields are primitive integers, floats, pointers, handles, or repr(C) composites valid when zeroed.
                unsafe { mem::zeroed() }
            }
        }
    };
}

macro_rules! vk_val_struct {
    ($name:ident, { $($field:ident: $ty:ty),* $(,)? }) => {
        #[repr(C)]
        #[derive(Clone, Copy, PartialEq, Debug)]
        pub struct $name { $(pub $field: $ty,)* }
        impl Default for $name {
            #[inline]
            fn default() -> Self {
                // SAFETY: all fields are primitive integers, floats, enums, or bitflags valid when zeroed.
                unsafe { mem::zeroed() }
            }
        }
    };
}

macro_rules! vk_in_struct {
    ($name:ident, $stype:ident, { $($field:ident: $ty:ty),* $(,)? }) => {
        #[repr(C)]
        #[derive(Clone, Copy, Debug)]
        pub struct $name { pub s_type: StructureType, pub p_next: *const c_void, $(pub $field: $ty,)* }
        impl Default for $name {
            #[inline]
            fn default() -> Self {
                // SAFETY: all fields are primitive/pointer/handle/repr(C) types valid when zeroed.
                let mut s: Self = unsafe { mem::zeroed() };
                s.s_type = StructureType::$stype;
                s
            }
        }
    };
}

macro_rules! vk_out_struct {
    ($name:ident, $stype:ident, { $($field:ident: $ty:ty),* $(,)? }) => {
        #[repr(C)]
        #[derive(Clone, Copy, Debug)]
        pub struct $name { pub s_type: StructureType, pub p_next: *mut c_void, $(pub $field: $ty,)* }
        impl Default for $name {
            #[inline]
            fn default() -> Self {
                // SAFETY: all fields are primitive/pointer/handle/repr(C) types valid when zeroed.
                let mut s: Self = unsafe { mem::zeroed() };
                s.s_type = StructureType::$stype;
                s
            }
        }
    };
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union ClearColorValue { pub float32: [f32; 4], pub int32: [i32; 4], pub uint32: [u32; 4] }

#[repr(C)]
#[derive(Clone, Copy)]
pub union ClearValue { pub color: ClearColorValue, pub depth_stencil: ClearDepthStencilValue }

impl Default for ClearValue {
    #[inline]
    fn default() -> Self {
        // SAFETY: all union variants are plain numeric arrays/structs valid when zeroed.
        unsafe { mem::zeroed() }
    }
}

vk_val_struct!(Offset2D, { x: i32, y: i32, });
vk_val_struct!(Offset3D, { x: i32, y: i32, z: i32, });
vk_val_struct!(Extent2D, { width: u32, height: u32, });
vk_val_struct!(Extent3D, { width: u32, height: u32, depth: u32, });
vk_val_struct!(Rect2D, { offset: Offset2D, extent: Extent2D, });
vk_val_struct!(Viewport, { x: f32, y: f32, width: f32, height: f32, min_depth: f32, max_depth: f32, });
vk_plain_struct!(ClearDepthStencilValue, { depth: f32, stencil: u32, });
vk_val_struct!(ComponentMapping, {
    r: ComponentSwizzle, g: ComponentSwizzle, b: ComponentSwizzle, a: ComponentSwizzle,
});
vk_val_struct!(SubresourceLayout, {
    offset: DeviceSize, size: DeviceSize, row_pitch: DeviceSize, array_pitch: DeviceSize,
    depth_pitch: DeviceSize,
});
vk_in_struct!(ApplicationInfo, APPLICATION_INFO, {
    p_application_name: *const c_char, application_version: u32, p_engine_name: *const c_char,
    engine_version: u32, api_version: u32,
});
vk_in_struct!(InstanceCreateInfo, INSTANCE_CREATE_INFO, {
    flags: Flags, p_application_info: *const ApplicationInfo, enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char, enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
});
vk_plain_struct!(ExtensionProperties, {
    extension_name: [c_char; MAX_EXTENSION_NAME_SIZE], spec_version: u32,
});
vk_out_struct!(DirectDriverLoadingInfoLUNARG, DIRECT_DRIVER_LOADING_INFO_LUNARG, {
    flags: Flags, pfn_get_instance_proc_addr: Option<PFN_vkGetInstanceProcAddr>,
});
vk_in_struct!(DirectDriverLoadingListLUNARG, DIRECT_DRIVER_LOADING_LIST_LUNARG, {
    mode: DirectDriverLoadingModeLUNARG, driver_count: u32, p_drivers: *const DirectDriverLoadingInfoLUNARG,
});
vk_plain_struct!(PhysicalDeviceLimits, {
    max_image_dimension1_d: u32, max_image_dimension2_d: u32, max_image_dimension3_d: u32,
    max_image_dimension_cube: u32, max_image_array_layers: u32, max_texel_buffer_elements: u32,
    max_uniform_buffer_range: u32, max_storage_buffer_range: u32, max_push_constants_size: u32,
    max_memory_allocation_count: u32, max_sampler_allocation_count: u32,
    buffer_image_granularity: DeviceSize, sparse_address_space_size: DeviceSize,
    max_bound_descriptor_sets: u32, max_per_stage_descriptor_samplers: u32,
    max_per_stage_descriptor_uniform_buffers: u32, max_per_stage_descriptor_storage_buffers: u32,
    max_per_stage_descriptor_sampled_images: u32, max_per_stage_descriptor_storage_images: u32,
    max_per_stage_descriptor_input_attachments: u32, max_per_stage_resources: u32,
    max_descriptor_set_samplers: u32, max_descriptor_set_uniform_buffers: u32,
    max_descriptor_set_uniform_buffers_dynamic: u32, max_descriptor_set_storage_buffers: u32,
    max_descriptor_set_storage_buffers_dynamic: u32, max_descriptor_set_sampled_images: u32,
    max_descriptor_set_storage_images: u32, max_descriptor_set_input_attachments: u32,
    max_vertex_input_attributes: u32, max_vertex_input_bindings: u32,
    max_vertex_input_attribute_offset: u32, max_vertex_input_binding_stride: u32,
    max_vertex_output_components: u32, max_tessellation_generation_level: u32,
    max_tessellation_patch_size: u32, max_tessellation_control_per_vertex_input_components: u32,
    max_tessellation_control_per_vertex_output_components: u32,
    max_tessellation_control_per_patch_output_components: u32,
    max_tessellation_control_total_output_components: u32,
    max_tessellation_evaluation_input_components: u32, max_tessellation_evaluation_output_components: u32,
    max_geometry_shader_invocations: u32, max_geometry_input_components: u32,
    max_geometry_output_components: u32, max_geometry_output_vertices: u32,
    max_geometry_total_output_components: u32, max_fragment_input_components: u32,
    max_fragment_output_attachments: u32, max_fragment_dual_src_attachments: u32,
    max_fragment_combined_output_resources: u32, max_compute_shared_memory_size: u32,
    max_compute_work_group_count: [u32; 3], max_compute_work_group_invocations: u32,
    max_compute_work_group_size: [u32; 3], sub_pixel_precision_bits: u32, sub_texel_precision_bits: u32,
    mipmap_precision_bits: u32, max_draw_indexed_index_value: u32, max_draw_indirect_count: u32,
    max_sampler_lod_bias: f32, max_sampler_anisotropy: f32, max_viewports: u32,
    max_viewport_dimensions: [u32; 2], viewport_bounds_range: [f32; 2], viewport_sub_pixel_bits: u32,
    min_memory_map_alignment: usize, min_texel_buffer_offset_alignment: DeviceSize,
    min_uniform_buffer_offset_alignment: DeviceSize, min_storage_buffer_offset_alignment: DeviceSize,
    min_texel_offset: i32, max_texel_offset: u32, min_texel_gather_offset: i32,
    max_texel_gather_offset: u32, min_interpolation_offset: f32, max_interpolation_offset: f32,
    sub_pixel_interpolation_offset_bits: u32, max_framebuffer_width: u32, max_framebuffer_height: u32,
    max_framebuffer_layers: u32, framebuffer_color_sample_counts: SampleCountFlags,
    framebuffer_depth_sample_counts: SampleCountFlags, framebuffer_stencil_sample_counts: SampleCountFlags,
    framebuffer_no_attachments_sample_counts: SampleCountFlags, max_color_attachments: u32,
    sampled_image_color_sample_counts: SampleCountFlags,
    sampled_image_integer_sample_counts: SampleCountFlags,
    sampled_image_depth_sample_counts: SampleCountFlags,
    sampled_image_stencil_sample_counts: SampleCountFlags, storage_image_sample_counts: SampleCountFlags,
    max_sample_mask_words: u32, timestamp_compute_and_graphics: Bool32, timestamp_period: f32,
    max_clip_distances: u32, max_cull_distances: u32, max_combined_clip_and_cull_distances: u32,
    discrete_queue_priorities: u32, point_size_range: [f32; 2], line_width_range: [f32; 2],
    point_size_granularity: f32, line_width_granularity: f32, strict_lines: Bool32,
    standard_sample_locations: Bool32, optimal_buffer_copy_offset_alignment: DeviceSize,
    optimal_buffer_copy_row_pitch_alignment: DeviceSize, non_coherent_atom_size: DeviceSize,
});
vk_plain_struct!(PhysicalDeviceSparseProperties, {
    residency_standard2_d_block_shape: Bool32, residency_standard2_d_multisample_block_shape: Bool32,
    residency_standard3_d_block_shape: Bool32, residency_aligned_mip_size: Bool32,
    residency_non_resident_strict: Bool32,
});
vk_plain_struct!(PhysicalDeviceProperties, {
    api_version: u32, driver_version: u32, vendor_id: u32, device_id: u32, device_type: PhysicalDeviceType,
    device_name: [c_char; MAX_PHYSICAL_DEVICE_NAME_SIZE], pipeline_cache_uuid: [u8; UUID_SIZE],
    limits: PhysicalDeviceLimits, sparse_properties: PhysicalDeviceSparseProperties,
});
vk_out_struct!(PhysicalDeviceProperties2, PHYSICAL_DEVICE_PROPERTIES_2, {
    properties: PhysicalDeviceProperties,
});
vk_out_struct!(PhysicalDeviceIDProperties, PHYSICAL_DEVICE_ID_PROPERTIES, {
    device_uuid: [u8; UUID_SIZE], driver_uuid: [u8; UUID_SIZE], device_luid: [u8; LUID_SIZE],
    device_node_mask: u32, device_luid_valid: Bool32,
});
vk_out_struct!(PhysicalDeviceDrmPropertiesEXT, PHYSICAL_DEVICE_DRM_PROPERTIES_EXT, {
    has_primary: Bool32, has_render: Bool32, primary_major: i64, primary_minor: i64, render_major: i64,
    render_minor: i64,
});
vk_out_struct!(PhysicalDevicePCIBusInfoPropertiesEXT, PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT, {
    pci_domain: u32, pci_bus: u32, pci_device: u32, pci_function: u32,
});
vk_out_struct!(PhysicalDeviceSubgroupProperties, PHYSICAL_DEVICE_SUBGROUP_PROPERTIES, {
    subgroup_size: u32,
    supported_stages: ShaderStageFlags,
    supported_operations: SubgroupFeatureFlags,
    quad_operations_in_all_stages: Bool32,
});
vk_plain_struct!(PhysicalDeviceFeatures, {
    robust_buffer_access: Bool32, full_draw_index_uint32: Bool32, image_cube_array: Bool32,
    independent_blend: Bool32, geometry_shader: Bool32, tessellation_shader: Bool32,
    sample_rate_shading: Bool32, dual_src_blend: Bool32, logic_op: Bool32, multi_draw_indirect: Bool32,
    draw_indirect_first_instance: Bool32, depth_clamp: Bool32, depth_bias_clamp: Bool32,
    fill_mode_non_solid: Bool32, depth_bounds: Bool32, wide_lines: Bool32, large_points: Bool32,
    alpha_to_one: Bool32, multi_viewport: Bool32, sampler_anisotropy: Bool32,
    texture_compression_etc2: Bool32, texture_compression_astc_ldr: Bool32, texture_compression_bc: Bool32,
    occlusion_query_precise: Bool32, pipeline_statistics_query: Bool32,
    vertex_pipeline_stores_and_atomics: Bool32, fragment_stores_and_atomics: Bool32,
    shader_tessellation_and_geometry_point_size: Bool32, shader_image_gather_extended: Bool32,
    shader_storage_image_extended_formats: Bool32, shader_storage_image_multisample: Bool32,
    shader_storage_image_read_without_format: Bool32, shader_storage_image_write_without_format: Bool32,
    shader_uniform_buffer_array_dynamic_indexing: Bool32,
    shader_sampled_image_array_dynamic_indexing: Bool32,
    shader_storage_buffer_array_dynamic_indexing: Bool32,
    shader_storage_image_array_dynamic_indexing: Bool32, shader_clip_distance: Bool32,
    shader_cull_distance: Bool32, shader_float64: Bool32, shader_int64: Bool32, shader_int16: Bool32,
    shader_resource_residency: Bool32, shader_resource_min_lod: Bool32, sparse_binding: Bool32,
    sparse_residency_buffer: Bool32, sparse_residency_image2_d: Bool32, sparse_residency_image3_d: Bool32,
    sparse_residency2_samples: Bool32, sparse_residency4_samples: Bool32, sparse_residency8_samples: Bool32,
    sparse_residency16_samples: Bool32, sparse_residency_aliased: Bool32, variable_multisample_rate: Bool32,
    inherited_queries: Bool32,
});
vk_out_struct!(PhysicalDeviceFeatures2, PHYSICAL_DEVICE_FEATURES_2, { features: PhysicalDeviceFeatures, });
vk_out_struct!(PhysicalDeviceTimelineSemaphoreFeatures, PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES, {
    timeline_semaphore: Bool32,
});
vk_out_struct!(PhysicalDeviceSamplerYcbcrConversionFeatures, PHYSICAL_DEVICE_SAMPLER_YCBCR_CONVERSION_FEATURES, {
    sampler_ycbcr_conversion: Bool32,
});
vk_out_struct!(PhysicalDevice16BitStorageFeatures, PHYSICAL_DEVICE_16BIT_STORAGE_FEATURES, {
    storage_buffer16_bit_access: Bool32,
    uniform_and_storage_buffer16_bit_access: Bool32,
    storage_push_constant16: Bool32,
    storage_input_output16: Bool32,
});
vk_out_struct!(PhysicalDeviceShaderFloat16Int8Features, PHYSICAL_DEVICE_SHADER_FLOAT16_INT8_FEATURES, {
    shader_float16: Bool32,
    shader_int8: Bool32,
});
vk_out_struct!(PhysicalDeviceMultiviewFeatures, PHYSICAL_DEVICE_MULTIVIEW_FEATURES, {
    multiview: Bool32,
    multiview_geometry_shader: Bool32,
    multiview_tessellation_shader: Bool32,
});
vk_out_struct!(PhysicalDeviceMultiviewProperties, PHYSICAL_DEVICE_MULTIVIEW_PROPERTIES, {
    max_multiview_view_count: u32,
    max_multiview_instance_index: u32,
});
vk_out_struct!(PhysicalDeviceDescriptorIndexingFeatures, PHYSICAL_DEVICE_DESCRIPTOR_INDEXING_FEATURES, {
    shader_input_attachment_array_dynamic_indexing: Bool32,
    shader_uniform_texel_buffer_array_dynamic_indexing: Bool32,
    shader_storage_texel_buffer_array_dynamic_indexing: Bool32,
    shader_uniform_buffer_array_non_uniform_indexing: Bool32,
    shader_sampled_image_array_non_uniform_indexing: Bool32,
    shader_storage_buffer_array_non_uniform_indexing: Bool32,
    shader_storage_image_array_non_uniform_indexing: Bool32,
    shader_input_attachment_array_non_uniform_indexing: Bool32,
    shader_uniform_texel_buffer_array_non_uniform_indexing: Bool32,
    shader_storage_texel_buffer_array_non_uniform_indexing: Bool32,
    descriptor_binding_uniform_buffer_update_after_bind: Bool32,
    descriptor_binding_sampled_image_update_after_bind: Bool32,
    descriptor_binding_storage_image_update_after_bind: Bool32,
    descriptor_binding_storage_buffer_update_after_bind: Bool32,
    descriptor_binding_uniform_texel_buffer_update_after_bind: Bool32,
    descriptor_binding_storage_texel_buffer_update_after_bind: Bool32,
    descriptor_binding_update_unused_while_pending: Bool32, descriptor_binding_partially_bound: Bool32,
    descriptor_binding_variable_descriptor_count: Bool32, runtime_descriptor_array: Bool32,
});
vk_val_struct!(MemoryType, { property_flags: MemoryPropertyFlags, heap_index: u32, });
vk_val_struct!(MemoryHeap, { size: DeviceSize, flags: Flags, });
vk_plain_struct!(PhysicalDeviceMemoryProperties, {
    memory_type_count: u32, memory_types: [MemoryType; MAX_MEMORY_TYPES], memory_heap_count: u32,
    memory_heaps: [MemoryHeap; MAX_MEMORY_HEAPS],
});
vk_plain_struct!(QueueFamilyProperties, {
    queue_flags: QueueFlags, queue_count: u32, timestamp_valid_bits: u32,
    min_image_transfer_granularity: Extent3D,
});
vk_in_struct!(DeviceQueueCreateInfo, DEVICE_QUEUE_CREATE_INFO, {
    flags: Flags, queue_family_index: u32, queue_count: u32, p_queue_priorities: *const f32,
});
vk_in_struct!(DeviceCreateInfo, DEVICE_CREATE_INFO, {
    flags: Flags, queue_create_info_count: u32, p_queue_create_infos: *const DeviceQueueCreateInfo,
    enabled_layer_count: u32, pp_enabled_layer_names: *const *const c_char, enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char, p_enabled_features: *const PhysicalDeviceFeatures,
});
vk_plain_struct!(FormatProperties, {
    linear_tiling_features: FormatFeatureFlags, optimal_tiling_features: FormatFeatureFlags,
    buffer_features: FormatFeatureFlags,
});
vk_out_struct!(FormatProperties2, FORMAT_PROPERTIES_2, { format_properties: FormatProperties, });
vk_plain_struct!(DrmFormatModifierPropertiesEXT, {
    drm_format_modifier: u64, drm_format_modifier_plane_count: u32,
    drm_format_modifier_tiling_features: FormatFeatureFlags,
});
vk_out_struct!(DrmFormatModifierPropertiesListEXT, DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT, {
    drm_format_modifier_count: u32, p_drm_format_modifier_properties: *mut DrmFormatModifierPropertiesEXT,
});
vk_in_struct!(PhysicalDeviceImageFormatInfo2, PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2, {
    format: Format, ty: ImageType, tiling: ImageTiling, usage: ImageUsageFlags, flags: ImageCreateFlags,
});
vk_in_struct!(PhysicalDeviceExternalImageFormatInfo, PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO, {
    handle_type: ExternalMemoryHandleTypeFlags,
});
vk_in_struct!(PhysicalDeviceImageDrmFormatModifierInfoEXT, PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT, {
    drm_format_modifier: u64, sharing_mode: SharingMode, queue_family_index_count: u32,
    p_queue_family_indices: *const u32,
});
vk_plain_struct!(ImageFormatProperties, {
    max_extent: Extent3D, max_mip_levels: u32, max_array_layers: u32, sample_counts: SampleCountFlags,
    max_resource_size: DeviceSize,
});
vk_out_struct!(ImageFormatProperties2, IMAGE_FORMAT_PROPERTIES_2, {
    image_format_properties: ImageFormatProperties,
});
vk_plain_struct!(ExternalMemoryProperties, {
    external_memory_features: ExternalMemoryFeatureFlags,
    export_from_imported_handle_types: ExternalMemoryHandleTypeFlags,
    compatible_handle_types: ExternalMemoryHandleTypeFlags,
});
vk_out_struct!(ExternalImageFormatProperties, EXTERNAL_IMAGE_FORMAT_PROPERTIES, {
    external_memory_properties: ExternalMemoryProperties,
});
vk_plain_struct!(MemoryRequirements, { size: DeviceSize, alignment: DeviceSize, memory_type_bits: u32, });
vk_out_struct!(MemoryRequirements2, MEMORY_REQUIREMENTS_2, { memory_requirements: MemoryRequirements, });
vk_out_struct!(MemoryDedicatedRequirements, MEMORY_DEDICATED_REQUIREMENTS, {
    prefers_dedicated_allocation: Bool32, requires_dedicated_allocation: Bool32,
});
vk_in_struct!(MemoryAllocateInfo, MEMORY_ALLOCATE_INFO, {
    allocation_size: DeviceSize, memory_type_index: u32,
});
vk_in_struct!(MemoryDedicatedAllocateInfo, MEMORY_DEDICATED_ALLOCATE_INFO, { image: Image, buffer: Buffer, });
vk_in_struct!(MappedMemoryRange, MAPPED_MEMORY_RANGE, {
    memory: DeviceMemory, offset: DeviceSize, size: DeviceSize,
});
vk_in_struct!(ImportMemoryFdInfoKHR, IMPORT_MEMORY_FD_INFO_KHR, {
    handle_type: ExternalMemoryHandleTypeFlags, fd: c_int,
});
vk_out_struct!(MemoryFdPropertiesKHR, MEMORY_FD_PROPERTIES_KHR, { memory_type_bits: u32, });
vk_in_struct!(BufferCreateInfo, BUFFER_CREATE_INFO, {
    flags: Flags, size: DeviceSize, usage: BufferUsageFlags, sharing_mode: SharingMode,
    queue_family_index_count: u32, p_queue_family_indices: *const u32,
});
vk_in_struct!(ImageCreateInfo, IMAGE_CREATE_INFO, {
    flags: ImageCreateFlags, image_type: ImageType, format: Format, extent: Extent3D, mip_levels: u32,
    array_layers: u32, samples: SampleCountFlags, tiling: ImageTiling, usage: ImageUsageFlags,
    sharing_mode: SharingMode, queue_family_index_count: u32, p_queue_family_indices: *const u32,
    initial_layout: ImageLayout,
});
vk_in_struct!(ImageFormatListCreateInfo, IMAGE_FORMAT_LIST_CREATE_INFO, {
    view_format_count: u32, p_view_formats: *const Format,
});
vk_in_struct!(ExternalMemoryImageCreateInfo, EXTERNAL_MEMORY_IMAGE_CREATE_INFO, {
    handle_types: ExternalMemoryHandleTypeFlags,
});
vk_in_struct!(ImageDrmFormatModifierExplicitCreateInfoEXT, IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT, {
    drm_format_modifier: u64, drm_format_modifier_plane_count: u32,
    p_plane_layouts: *const SubresourceLayout,
});
vk_in_struct!(ImageMemoryRequirementsInfo2, IMAGE_MEMORY_REQUIREMENTS_INFO_2, { image: Image, });
vk_in_struct!(ImagePlaneMemoryRequirementsInfo, IMAGE_PLANE_MEMORY_REQUIREMENTS_INFO, {
    plane_aspect: ImageAspectFlags,
});
vk_in_struct!(BindImageMemoryInfo, BIND_IMAGE_MEMORY_INFO, {
    image: Image, memory: DeviceMemory, memory_offset: DeviceSize,
});
vk_in_struct!(BindImagePlaneMemoryInfo, BIND_IMAGE_PLANE_MEMORY_INFO, { plane_aspect: ImageAspectFlags, });
vk_val_struct!(ImageSubresourceRange, {
    aspect_mask: ImageAspectFlags, base_mip_level: u32, level_count: u32, base_array_layer: u32,
    layer_count: u32,
});
vk_val_struct!(ImageSubresourceLayers, {
    aspect_mask: ImageAspectFlags, mip_level: u32, base_array_layer: u32, layer_count: u32,
});
vk_in_struct!(ImageViewCreateInfo, IMAGE_VIEW_CREATE_INFO, {
    flags: Flags, image: Image, view_type: ImageViewType, format: Format, components: ComponentMapping,
    subresource_range: ImageSubresourceRange,
});
vk_in_struct!(ImageViewUsageCreateInfo, IMAGE_VIEW_USAGE_CREATE_INFO, {
    usage: ImageUsageFlags,
});
vk_out_struct!(ExternalFormatANDROID, EXTERNAL_FORMAT_ANDROID, { external_format: u64, });
vk_in_struct!(ImportAndroidHardwareBufferInfoANDROID, IMPORT_ANDROID_HARDWARE_BUFFER_INFO_ANDROID, {
    buffer: *mut AHardwareBuffer,
});
vk_out_struct!(AndroidHardwareBufferPropertiesANDROID, ANDROID_HARDWARE_BUFFER_PROPERTIES_ANDROID, {
    allocation_size: DeviceSize, memory_type_bits: u32,
});
vk_out_struct!(AndroidHardwareBufferFormatPropertiesANDROID, ANDROID_HARDWARE_BUFFER_FORMAT_PROPERTIES_ANDROID, {
    format: Format, external_format: u64, format_features: FormatFeatureFlags,
    sampler_ycbcr_conversion_components: ComponentMapping,
    suggested_ycbcr_model: SamplerYcbcrModelConversion, suggested_ycbcr_range: SamplerYcbcrRange,
    suggested_x_chroma_offset: ChromaLocation, suggested_y_chroma_offset: ChromaLocation,
});
vk_in_struct!(AndroidSurfaceCreateInfoKHR, ANDROID_SURFACE_CREATE_INFO_KHR, {
    flags: Flags, window: *mut c_void,
});
vk_in_struct!(SamplerCreateInfo, SAMPLER_CREATE_INFO, {
    flags: Flags, mag_filter: Filter, min_filter: Filter, mipmap_mode: SamplerMipmapMode,
    address_mode_u: SamplerAddressMode, address_mode_v: SamplerAddressMode,
    address_mode_w: SamplerAddressMode, mip_lod_bias: f32, anisotropy_enable: Bool32, max_anisotropy: f32,
    compare_enable: Bool32, compare_op: CompareOp, min_lod: f32, max_lod: f32, border_color: BorderColor,
    unnormalized_coordinates: Bool32,
});
vk_in_struct!(SamplerYcbcrConversionCreateInfo, SAMPLER_YCBCR_CONVERSION_CREATE_INFO, {
    format: Format, ycbcr_model: SamplerYcbcrModelConversion, ycbcr_range: SamplerYcbcrRange,
    components: ComponentMapping, x_chroma_offset: ChromaLocation, y_chroma_offset: ChromaLocation,
    chroma_filter: Filter, force_explicit_reconstruction: Bool32,
});
vk_in_struct!(SamplerYcbcrConversionInfo, SAMPLER_YCBCR_CONVERSION_INFO, {
    conversion: SamplerYcbcrConversion,
});
vk_in_struct!(ShaderModuleCreateInfo, SHADER_MODULE_CREATE_INFO, {
    flags: Flags, code_size: usize, p_code: *const u32,
});
vk_plain_struct!(DescriptorSetLayoutBinding, {
    binding: u32, descriptor_type: DescriptorType, descriptor_count: u32, stage_flags: ShaderStageFlags,
    p_immutable_samplers: *const Sampler,
});
vk_in_struct!(DescriptorSetLayoutBindingFlagsCreateInfo, DESCRIPTOR_SET_LAYOUT_BINDING_FLAGS_CREATE_INFO, {
    binding_count: u32, p_binding_flags: *const DescriptorBindingFlags,
});
vk_in_struct!(DescriptorSetLayoutCreateInfo, DESCRIPTOR_SET_LAYOUT_CREATE_INFO, {
    flags: Flags, binding_count: u32, p_bindings: *const DescriptorSetLayoutBinding,
});
vk_plain_struct!(DescriptorPoolSize, { ty: DescriptorType, descriptor_count: u32, });
vk_in_struct!(DescriptorPoolCreateInfo, DESCRIPTOR_POOL_CREATE_INFO, {
    flags: DescriptorPoolCreateFlags, max_sets: u32, pool_size_count: u32,
    p_pool_sizes: *const DescriptorPoolSize,
});
vk_in_struct!(DescriptorSetAllocateInfo, DESCRIPTOR_SET_ALLOCATE_INFO, {
    descriptor_pool: DescriptorPool, descriptor_set_count: u32, p_set_layouts: *const DescriptorSetLayout,
});
vk_plain_struct!(DescriptorBufferInfo, { buffer: Buffer, offset: DeviceSize, range: DeviceSize, });
vk_plain_struct!(DescriptorImageInfo, { sampler: Sampler, image_view: ImageView, image_layout: ImageLayout, });
vk_in_struct!(WriteDescriptorSet, WRITE_DESCRIPTOR_SET, {
    dst_set: DescriptorSet, dst_binding: u32, dst_array_element: u32, descriptor_count: u32,
    descriptor_type: DescriptorType, p_image_info: *const DescriptorImageInfo,
    p_buffer_info: *const DescriptorBufferInfo, p_texel_buffer_view: *const u64,
});
vk_in_struct!(CopyDescriptorSet, COPY_DESCRIPTOR_SET, {
    src_set: DescriptorSet, src_binding: u32, src_array_element: u32, dst_set: DescriptorSet,
    dst_binding: u32, dst_array_element: u32, descriptor_count: u32,
});
vk_plain_struct!(PushConstantRange, { stage_flags: ShaderStageFlags, offset: u32, size: u32, });
vk_in_struct!(PipelineLayoutCreateInfo, PIPELINE_LAYOUT_CREATE_INFO, {
    flags: Flags, set_layout_count: u32, p_set_layouts: *const DescriptorSetLayout,
    push_constant_range_count: u32, p_push_constant_ranges: *const PushConstantRange,
});
vk_in_struct!(PipelineCacheCreateInfo, PIPELINE_CACHE_CREATE_INFO, {
    flags: Flags, initial_data_size: usize, p_initial_data: *const c_void,
});
vk_plain_struct!(SpecializationMapEntry, { constant_id: u32, offset: u32, size: usize, });
vk_plain_struct!(SpecializationInfo, {
    map_entry_count: u32, p_map_entries: *const SpecializationMapEntry, data_size: usize,
    p_data: *const c_void,
});
vk_in_struct!(PipelineShaderStageCreateInfo, PIPELINE_SHADER_STAGE_CREATE_INFO, {
    flags: Flags, stage: ShaderStageFlags, module: ShaderModule, p_name: *const c_char,
    p_specialization_info: *const SpecializationInfo,
});
vk_plain_struct!(VertexInputBindingDescription, { binding: u32, stride: u32, input_rate: VertexInputRate, });
vk_plain_struct!(VertexInputAttributeDescription, {
    location: u32, binding: u32, format: Format, offset: u32,
});
vk_in_struct!(PipelineVertexInputStateCreateInfo, PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO, {
    flags: Flags, vertex_binding_description_count: u32,
    p_vertex_binding_descriptions: *const VertexInputBindingDescription,
    vertex_attribute_description_count: u32,
    p_vertex_attribute_descriptions: *const VertexInputAttributeDescription,
});
vk_in_struct!(PipelineInputAssemblyStateCreateInfo, PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, {
    flags: Flags, topology: PrimitiveTopology, primitive_restart_enable: Bool32,
});
vk_in_struct!(PipelineTessellationStateCreateInfo, PIPELINE_TESSELLATION_STATE_CREATE_INFO, {
    flags: Flags, patch_control_points: u32,
});
vk_in_struct!(PipelineViewportStateCreateInfo, PIPELINE_VIEWPORT_STATE_CREATE_INFO, {
    flags: Flags, viewport_count: u32, p_viewports: *const Viewport, scissor_count: u32,
    p_scissors: *const Rect2D,
});
vk_in_struct!(PipelineRasterizationStateCreateInfo, PIPELINE_RASTERIZATION_STATE_CREATE_INFO, {
    flags: Flags, depth_clamp_enable: Bool32, rasterizer_discard_enable: Bool32, polygon_mode: PolygonMode,
    cull_mode: CullModeFlags, front_face: FrontFace, depth_bias_enable: Bool32,
    depth_bias_constant_factor: f32, depth_bias_clamp: f32, depth_bias_slope_factor: f32, line_width: f32,
});
vk_in_struct!(PipelineMultisampleStateCreateInfo, PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, {
    flags: Flags, rasterization_samples: SampleCountFlags, sample_shading_enable: Bool32,
    min_sample_shading: f32, p_sample_mask: *const SampleMask, alpha_to_coverage_enable: Bool32,
    alpha_to_one_enable: Bool32,
});
vk_plain_struct!(StencilOpState, {
    fail_op: StencilOp, pass_op: StencilOp, depth_fail_op: StencilOp, compare_op: CompareOp,
    compare_mask: u32, write_mask: u32, reference: u32,
});
vk_in_struct!(PipelineDepthStencilStateCreateInfo, PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO, {
    flags: Flags, depth_test_enable: Bool32, depth_write_enable: Bool32, depth_compare_op: CompareOp,
    depth_bounds_test_enable: Bool32, stencil_test_enable: Bool32, front: StencilOpState,
    back: StencilOpState, min_depth_bounds: f32, max_depth_bounds: f32,
});
vk_plain_struct!(PipelineColorBlendAttachmentState, {
    blend_enable: Bool32, src_color_blend_factor: BlendFactor, dst_color_blend_factor: BlendFactor,
    color_blend_op: BlendOp, src_alpha_blend_factor: BlendFactor, dst_alpha_blend_factor: BlendFactor,
    alpha_blend_op: BlendOp, color_write_mask: ColorComponentFlags,
});
vk_in_struct!(PipelineColorBlendStateCreateInfo, PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, {
    flags: Flags, logic_op_enable: Bool32, logic_op: i32, attachment_count: u32,
    p_attachments: *const PipelineColorBlendAttachmentState, blend_constants: [f32; 4],
});
vk_in_struct!(PipelineDynamicStateCreateInfo, PIPELINE_DYNAMIC_STATE_CREATE_INFO, {
    flags: Flags, dynamic_state_count: u32, p_dynamic_states: *const DynamicState,
});
vk_in_struct!(GraphicsPipelineCreateInfo, GRAPHICS_PIPELINE_CREATE_INFO, {
    flags: Flags, stage_count: u32, p_stages: *const PipelineShaderStageCreateInfo,
    p_vertex_input_state: *const PipelineVertexInputStateCreateInfo,
    p_input_assembly_state: *const PipelineInputAssemblyStateCreateInfo,
    p_tessellation_state: *const PipelineTessellationStateCreateInfo,
    p_viewport_state: *const PipelineViewportStateCreateInfo,
    p_rasterization_state: *const PipelineRasterizationStateCreateInfo,
    p_multisample_state: *const PipelineMultisampleStateCreateInfo,
    p_depth_stencil_state: *const PipelineDepthStencilStateCreateInfo,
    p_color_blend_state: *const PipelineColorBlendStateCreateInfo,
    p_dynamic_state: *const PipelineDynamicStateCreateInfo, layout: PipelineLayout, render_pass: RenderPass,
    subpass: u32, base_pipeline_handle: Pipeline, base_pipeline_index: i32,
});
vk_in_struct!(ComputePipelineCreateInfo, COMPUTE_PIPELINE_CREATE_INFO, {
    flags: Flags, stage: PipelineShaderStageCreateInfo, layout: PipelineLayout,
    base_pipeline_handle: Pipeline, base_pipeline_index: i32,
});
vk_plain_struct!(AttachmentDescription, {
    flags: Flags, format: Format, samples: SampleCountFlags, load_op: AttachmentLoadOp,
    store_op: AttachmentStoreOp, stencil_load_op: AttachmentLoadOp, stencil_store_op: AttachmentStoreOp,
    initial_layout: ImageLayout, final_layout: ImageLayout,
});
vk_plain_struct!(AttachmentReference, { attachment: u32, layout: ImageLayout, });
vk_plain_struct!(SubpassDescription, {
    flags: Flags, pipeline_bind_point: PipelineBindPoint, input_attachment_count: u32,
    p_input_attachments: *const AttachmentReference, color_attachment_count: u32,
    p_color_attachments: *const AttachmentReference, p_resolve_attachments: *const AttachmentReference,
    p_depth_stencil_attachment: *const AttachmentReference, preserve_attachment_count: u32,
    p_preserve_attachments: *const u32,
});
vk_plain_struct!(SubpassDependency, {
    src_subpass: u32, dst_subpass: u32, src_stage_mask: PipelineStageFlags,
    dst_stage_mask: PipelineStageFlags, src_access_mask: AccessFlags, dst_access_mask: AccessFlags,
    dependency_flags: DependencyFlags,
});
vk_in_struct!(RenderPassCreateInfo, RENDER_PASS_CREATE_INFO, {
    flags: Flags, attachment_count: u32, p_attachments: *const AttachmentDescription, subpass_count: u32,
    p_subpasses: *const SubpassDescription, dependency_count: u32, p_dependencies: *const SubpassDependency,
});
vk_in_struct!(RenderPassMultiviewCreateInfo, RENDER_PASS_MULTIVIEW_CREATE_INFO, {
    subpass_count: u32, p_view_masks: *const u32, dependency_count: u32, p_view_offsets: *const i32,
    correlation_mask_count: u32, p_correlation_masks: *const u32,
});
vk_out_struct!(PhysicalDeviceFragmentDensityMapFeaturesEXT, PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_FEATURES_EXT, {
    fragment_density_map: Bool32, fragment_density_map_dynamic: Bool32,
    fragment_density_map_non_subsampled_images: Bool32,
});
vk_out_struct!(PhysicalDeviceFragmentDensityMap2FeaturesEXT, PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_2_FEATURES_EXT, {
    fragment_density_map_deferred: Bool32,
});
vk_out_struct!(PhysicalDeviceFragmentDensityMapPropertiesEXT, PHYSICAL_DEVICE_FRAGMENT_DENSITY_MAP_PROPERTIES_EXT, {
    min_fragment_density_texel_size: Extent2D, max_fragment_density_texel_size: Extent2D,
    fragment_density_invocations: Bool32,
});
vk_in_struct!(RenderPassFragmentDensityMapCreateInfoEXT, RENDER_PASS_FRAGMENT_DENSITY_MAP_CREATE_INFO_EXT, {
    fragment_density_map_attachment: AttachmentReference,
});
vk_in_struct!(FramebufferCreateInfo, FRAMEBUFFER_CREATE_INFO, {
    flags: Flags, render_pass: RenderPass, attachment_count: u32, p_attachments: *const ImageView,
    width: u32, height: u32, layers: u32,
});
vk_in_struct!(RenderPassBeginInfo, RENDER_PASS_BEGIN_INFO, {
    render_pass: RenderPass, framebuffer: Framebuffer, render_area: Rect2D, clear_value_count: u32,
    p_clear_values: *const ClearValue,
});
vk_in_struct!(CommandPoolCreateInfo, COMMAND_POOL_CREATE_INFO, {
    flags: CommandPoolCreateFlags, queue_family_index: u32,
});
vk_in_struct!(CommandBufferAllocateInfo, COMMAND_BUFFER_ALLOCATE_INFO, {
    command_pool: CommandPool, level: CommandBufferLevel, command_buffer_count: u32,
});
vk_in_struct!(CommandBufferBeginInfo, COMMAND_BUFFER_BEGIN_INFO, {
    flags: CommandBufferUsageFlags, p_inheritance_info: *const c_void,
});
vk_plain_struct!(BufferCopy, { src_offset: DeviceSize, dst_offset: DeviceSize, size: DeviceSize, });
vk_plain_struct!(ImageCopy, {
    src_subresource: ImageSubresourceLayers, src_offset: Offset3D, dst_subresource: ImageSubresourceLayers,
    dst_offset: Offset3D, extent: Extent3D,
});
vk_plain_struct!(BufferImageCopy, {
    buffer_offset: DeviceSize, buffer_row_length: u32, buffer_image_height: u32,
    image_subresource: ImageSubresourceLayers, image_offset: Offset3D, image_extent: Extent3D,
});
vk_in_struct!(MemoryBarrier, MEMORY_BARRIER, { src_access_mask: AccessFlags, dst_access_mask: AccessFlags, });
vk_in_struct!(BufferMemoryBarrier, BUFFER_MEMORY_BARRIER, {
    src_access_mask: AccessFlags, dst_access_mask: AccessFlags, src_queue_family_index: u32,
    dst_queue_family_index: u32, buffer: Buffer, offset: DeviceSize, size: DeviceSize,
});
vk_in_struct!(ImageMemoryBarrier, IMAGE_MEMORY_BARRIER, {
    src_access_mask: AccessFlags, dst_access_mask: AccessFlags, old_layout: ImageLayout,
    new_layout: ImageLayout, src_queue_family_index: u32, dst_queue_family_index: u32, image: Image,
    subresource_range: ImageSubresourceRange,
});
vk_in_struct!(QueryPoolCreateInfo, QUERY_POOL_CREATE_INFO, {
    flags: Flags, query_type: QueryType, query_count: u32, pipeline_statistics: Flags,
});
vk_in_struct!(FenceCreateInfo, FENCE_CREATE_INFO, { flags: Flags, });
vk_in_struct!(SemaphoreCreateInfo, SEMAPHORE_CREATE_INFO, { flags: Flags, });
vk_in_struct!(SemaphoreTypeCreateInfo, SEMAPHORE_TYPE_CREATE_INFO, {
    semaphore_type: SemaphoreType, initial_value: u64,
});
vk_in_struct!(SemaphoreWaitInfo, SEMAPHORE_WAIT_INFO, {
    flags: Flags, semaphore_count: u32, p_semaphores: *const Semaphore, p_values: *const u64,
});
vk_in_struct!(ImportSemaphoreFdInfoKHR, IMPORT_SEMAPHORE_FD_INFO_KHR, {
    semaphore: Semaphore, flags: SemaphoreImportFlags, handle_type: ExternalSemaphoreHandleTypeFlags,
    fd: c_int,
});
vk_in_struct!(TimelineSemaphoreSubmitInfo, TIMELINE_SEMAPHORE_SUBMIT_INFO, {
    wait_semaphore_value_count: u32, p_wait_semaphore_values: *const u64, signal_semaphore_value_count: u32,
    p_signal_semaphore_values: *const u64,
});
vk_in_struct!(SubmitInfo, SUBMIT_INFO, {
    wait_semaphore_count: u32, p_wait_semaphores: *const Semaphore,
    p_wait_dst_stage_mask: *const PipelineStageFlags, command_buffer_count: u32,
    p_command_buffers: *const CommandBuffer, signal_semaphore_count: u32,
    p_signal_semaphores: *const Semaphore,
});
vk_in_struct!(WaylandSurfaceCreateInfoKHR, WAYLAND_SURFACE_CREATE_INFO_KHR, {
    flags: Flags, display: *mut c_void, surface: *mut c_void,
});
vk_in_struct!(XcbSurfaceCreateInfoKHR, XCB_SURFACE_CREATE_INFO_KHR, {
    flags: Flags, connection: *mut c_void, window: u32,
});
vk_in_struct!(XlibSurfaceCreateInfoKHR, XLIB_SURFACE_CREATE_INFO_KHR, {
    flags: Flags, dpy: *mut c_void, window: core::ffi::c_ulong,
});
vk_plain_struct!(SurfaceCapabilitiesKHR, {
    min_image_count: u32, max_image_count: u32, current_extent: Extent2D, min_image_extent: Extent2D,
    max_image_extent: Extent2D, max_image_array_layers: u32, supported_transforms: SurfaceTransformFlagsKHR,
    current_transform: SurfaceTransformFlagsKHR, supported_composite_alpha: CompositeAlphaFlagsKHR,
    supported_usage_flags: ImageUsageFlags,
});
vk_val_struct!(SurfaceFormatKHR, { format: Format, color_space: ColorSpaceKHR, });
vk_in_struct!(SwapchainCreateInfoKHR, SWAPCHAIN_CREATE_INFO_KHR, {
    flags: SwapchainCreateFlagsKHR, surface: SurfaceKHR, min_image_count: u32, image_format: Format,
    image_color_space: ColorSpaceKHR, image_extent: Extent2D, image_array_layers: u32,
    image_usage: ImageUsageFlags, image_sharing_mode: SharingMode, queue_family_index_count: u32,
    p_queue_family_indices: *const u32, pre_transform: SurfaceTransformFlagsKHR,
    composite_alpha: CompositeAlphaFlagsKHR, present_mode: PresentModeKHR, clipped: Bool32,
    old_swapchain: SwapchainKHR,
});
vk_plain_struct!(RectLayerKHR, { offset: Offset2D, extent: Extent2D, layer: u32, });
vk_plain_struct!(PresentRegionKHR, { rectangle_count: u32, p_rectangles: *const RectLayerKHR, });
vk_in_struct!(PresentRegionsKHR, PRESENT_REGIONS_KHR, {
    swapchain_count: u32, p_regions: *const PresentRegionKHR,
});
vk_val_struct!(RefreshCycleDurationGOOGLE, { refresh_duration: u64, });
vk_val_struct!(PastPresentationTimingGOOGLE, {
    present_id: u32, desired_present_time: u64, actual_present_time: u64,
    earliest_present_time: u64, present_margin: u64,
});
vk_val_struct!(PresentTimeGOOGLE, { present_id: u32, desired_present_time: u64, });
vk_in_struct!(PresentTimesInfoGOOGLE, PRESENT_TIMES_INFO_GOOGLE, {
    swapchain_count: u32, p_times: *const PresentTimeGOOGLE,
});
vk_in_struct!(PresentInfoKHR, PRESENT_INFO_KHR, {
    wait_semaphore_count: u32, p_wait_semaphores: *const Semaphore, swapchain_count: u32,
    p_swapchains: *const SwapchainKHR, p_image_indices: *const u32, p_results: *mut Result,
});

impl ExtensionProperties {
    #[inline]
    pub fn extension_name_as_c_str(&self) -> core::result::Result<&CStr, FromBytesUntilNulError> {
        // SAFETY: `extension_name` is `[c_char; 256]`, same layout and alignment as `[u8; 256]`.
        let bytes: &[u8] = unsafe {
            core::slice::from_raw_parts(self.extension_name.as_ptr().cast::<u8>(), self.extension_name.len())
        };
        CStr::from_bytes_until_nul(bytes)
    }
}

impl PhysicalDeviceMemoryProperties {
    #[inline]
    #[must_use]
    pub fn memory_types_as_slice(&self) -> &[MemoryType] {
        let len = (self.memory_type_count as usize).min(self.memory_types.len());
        &self.memory_types[..len]
    }
}

// Compile-time Vulkan C ABI size locks on fixed-array / driver-written output structs.
// Gated on pointer width and `u64` alignment (i686 SysV ABI uses `align_of::<u64>() == 4`).
#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(mem::align_of::<u64>() == 8);
    assert!(size_of::<PhysicalDeviceLimits>() == 504);
    assert!(size_of::<PhysicalDeviceSparseProperties>() == 20);
    assert!(size_of::<PhysicalDeviceProperties>() == 824);
    assert!(size_of::<PhysicalDeviceFeatures>() == 220);
    assert!(size_of::<PhysicalDeviceMemoryProperties>() == 520);
    assert!(size_of::<PhysicalDeviceDescriptorIndexingFeatures>() == 96);
    assert!(size_of::<PhysicalDevice16BitStorageFeatures>() == 32);
    assert!(size_of::<PhysicalDeviceShaderFloat16Int8Features>() == 24);
};
#[cfg(all(target_pointer_width = "32", not(target_arch = "x86")))]
const _: () = {
    assert!(mem::align_of::<u64>() == 8);
    assert!(size_of::<PhysicalDeviceLimits>() == 496);
    assert!(size_of::<PhysicalDeviceSparseProperties>() == 20);
    assert!(size_of::<PhysicalDeviceProperties>() == 816);
    assert!(size_of::<PhysicalDeviceFeatures>() == 220);
    assert!(size_of::<PhysicalDeviceMemoryProperties>() == 520);
    assert!(size_of::<PhysicalDeviceDescriptorIndexingFeatures>() == 88);
    assert!(size_of::<PhysicalDevice16BitStorageFeatures>() == 24);
    assert!(size_of::<PhysicalDeviceShaderFloat16Int8Features>() == 16);
};
#[cfg(target_arch = "x86")]
const _: () = {
    assert!(mem::align_of::<u64>() == 4);
    assert!(size_of::<PhysicalDeviceLimits>() == 488);
    assert!(size_of::<PhysicalDeviceSparseProperties>() == 20);
    assert!(size_of::<PhysicalDeviceProperties>() == 800);
    assert!(size_of::<PhysicalDeviceFeatures>() == 220);
    assert!(size_of::<PhysicalDeviceMemoryProperties>() == 456);
    assert!(size_of::<PhysicalDeviceDescriptorIndexingFeatures>() == 88);
    assert!(size_of::<PhysicalDevice16BitStorageFeatures>() == 24);
    assert!(size_of::<PhysicalDeviceShaderFloat16Int8Features>() == 16);
};
