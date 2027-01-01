//! Vulkan physical-device probing for `TEXTURE_FORMAT_16BIT_NORM`, `TEXTURE_FORMAT_NV12`, and
//! `TEXTURE_FORMAT_P010`, plus `required_features` validation for `VulkanDevice::open`.

use core::ffi::CStr;
use std::ffi::CString;

use super::VulkanError;
use super::device::VulkanDeviceShared;
use super::instance::{VulkanAdapter, VulkanInstanceShared};
use super::pipeline_check::VulkanPipelineLimits;
use super::shader_f16::ShaderF16Mode;
use super::vk_ffi as vk;
use crate::types::{
    Features, Label, TextureDescriptor, TextureDimension, TextureFormat,
    TextureFormatFeatureFlags, TextureFormatFeatures, TextureUsages, TextureViewDimension,
};

/// All six 16-bit normalized formats gated by [`Features::TEXTURE_FORMAT_16BIT_NORM`].
pub(crate) const NORM16_FORMATS: [vk::Format; 6] = [
    vk::Format::R16_UNORM,
    vk::Format::R16_SNORM,
    vk::Format::R16G16_UNORM,
    vk::Format::R16G16_SNORM,
    vk::Format::R16G16B16A16_UNORM,
    vk::Format::R16G16B16A16_SNORM,
];

/// `DRM_FORMAT_MOD_INVALID` (`0x00ff_ffff_ffff_ffff`): implicit/invalid modifier sentinel, never
/// accepted for explicit `VK_EXT_image_drm_format_modifier` imports.
#[cfg(any(target_os = "linux", test))]
pub(crate) const DRM_FORMAT_MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;

/// Maximum memory planes permitted by `VK_EXT_image_drm_format_modifier` (`MEMORY_PLANE_0..3`).
#[cfg(any(target_os = "linux", test))]
const MAX_DMABUF_PLANES: u32 = 4;

/// Upper bound on DRM format modifiers read per format to guard against bogus driver counts.
#[cfg(target_os = "linux")]
const MAX_DRM_FORMAT_MODIFIERS: usize = 4096;

/// Returns `true` when every 16-bit normalized format supports linear-filtered sampling in optimal
/// tiling.
#[must_use]
pub(crate) fn supports_16bit_norm_with(
    mut optimal_features: impl FnMut(vk::Format) -> vk::FormatFeatureFlags,
) -> bool {
    let required =
        vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    NORM16_FORMATS
        .iter()
        .all(|&format| optimal_features(format).contains(required))
}

/// Returns `true` when the adapter exposes Vulkan 1.1+ `properties2` and every device extension
/// needed to enable explicit-modifier DMA-BUF image imports (matching
/// `collect_device_extensions_with`).
#[cfg(any(target_os = "linux", test))]
#[must_use]
pub(crate) fn can_query_dmabuf_modifiers(
    device_api_version: u32,
    has_props2: bool,
    supports: impl Fn(&CStr) -> bool,
) -> bool {
    device_api_version >= vk::API_VERSION_1_1
        && has_props2
        && supports(vk::KHR_EXTERNAL_MEMORY_FD_NAME)
        && supports(vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME)
        && supports(vk::EXT_IMAGE_DRM_FORMAT_MODIFIER_NAME)
        && (device_api_version >= vk::API_VERSION_1_2 || supports(vk::KHR_IMAGE_FORMAT_LIST_NAME))
}

/// Returns `true` when at least one explicit DRM format modifier in `modifiers` has `1..=4`
/// memory planes, advertises `TRANSFER_SRC`, and is importable as a `DMA_BUF_EXT` image (either
/// non-disjoint, or disjoint when multi-plane with `DISJOINT`).
#[cfg(any(target_os = "linux", test))]
#[must_use]
pub(crate) fn has_importable_dmabuf_modifier(
    modifiers: &[vk::DrmFormatModifierPropertiesEXT],
    mut is_importable: impl FnMut(u64, vk::ImageCreateFlags) -> bool,
) -> bool {
    modifiers.iter().any(|entry| {
        let modifier = entry.drm_format_modifier;
        let planes = entry.drm_format_modifier_plane_count;
        let tiling = entry.drm_format_modifier_tiling_features;
        if modifier == DRM_FORMAT_MOD_INVALID
            || planes == 0
            || planes > MAX_DMABUF_PLANES
            || !tiling.contains(vk::FormatFeatureFlags::TRANSFER_SRC)
        {
            return false;
        }
        if is_importable(modifier, vk::ImageCreateFlags::empty()) {
            return true;
        }
        planes > 1
            && tiling.contains(vk::FormatFeatureFlags::DISJOINT)
            && is_importable(modifier, vk::ImageCreateFlags::DISJOINT)
    })
}

/// Returns `true` when at least one explicit DRM format modifier in `modifiers` has `1..=4`
/// memory planes, advertises linear-filterable `SAMPLED_IMAGE`, and is importable as a
/// `DMA_BUF_EXT` image with `MUTABLE_FORMAT | EXTENDED_USAGE` for per-plane direct sampling
/// (either non-disjoint, or disjoint when multi-plane with `DISJOINT`).
#[cfg(any(target_os = "linux", test))]
#[must_use]
pub(crate) fn has_importable_sampled_planar_modifier(
    modifiers: &[vk::DrmFormatModifierPropertiesEXT],
    mut is_importable: impl FnMut(u64, vk::ImageCreateFlags) -> bool,
) -> bool {
    let sampled_linear =
        vk::FormatFeatureFlags::SAMPLED_IMAGE | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
    let base_flags = vk::ImageCreateFlags::MUTABLE_FORMAT | vk::ImageCreateFlags::EXTENDED_USAGE;
    modifiers.iter().any(|entry| {
        let modifier = entry.drm_format_modifier;
        let planes = entry.drm_format_modifier_plane_count;
        let tiling = entry.drm_format_modifier_tiling_features;
        if modifier == DRM_FORMAT_MOD_INVALID
            || planes == 0
            || planes > MAX_DMABUF_PLANES
            || !tiling.contains(sampled_linear)
        {
            return false;
        }
        if is_importable(modifier, base_flags) {
            return true;
        }
        planes > 1
            && tiling.contains(vk::FormatFeatureFlags::DISJOINT)
            && is_importable(modifier, base_flags | vk::ImageCreateFlags::DISJOINT)
    })
}

/// Probes optional format-backed [`Features`] (`TEXTURE_FORMAT_16BIT_NORM`, and on Linux
/// `TEXTURE_FORMAT_NV12` / `TEXTURE_FORMAT_P010` for explicit-modifier DMA-BUF import).
#[must_use]
pub(crate) fn probe(
    instance: &VulkanInstanceShared,
    physical_device: vk::PhysicalDevice,
    device_api_version: u32,
    supported_extensions: &[CString],
) -> Features {
    let mut features = Features::MULTISAMPLE_ARRAY;
    if instance.raw.has_props2() {
        features |= Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
    }
    if device_api_version < vk::API_VERSION_1_1 || !instance.raw.has_props2() {
        return features;
    }

    let optimal_features = |format: vk::Format| {
        let mut props2 = vk::FormatProperties2::default();
        // SAFETY: `device_api_version >= 1.1` guarantees core 1.1
        // `vkGetPhysicalDeviceFormatProperties2` on both instance and `physical_device`, and
        // `props2` is stack-allocated with a valid Vulkan header.
        unsafe {
            instance
                .raw
                .get_physical_device_format_properties2(physical_device, format, &mut props2);
        }
        props2.format_properties.optimal_tiling_features
    };
    if supports_16bit_norm_with(optimal_features) {
        features |= Features::TEXTURE_FORMAT_16BIT_NORM;
    }

    #[cfg(target_os = "linux")]
    if can_query_dmabuf_modifiers(device_api_version, true, |ext| {
        supported_extensions.iter().any(|e| e.as_c_str() == ext)
    }) {
        let has_ycbcr = query_sampler_ycbcr_conversion(&instance.raw, physical_device);
        let sampled_linear = vk::FormatFeatureFlags::SAMPLED_IMAGE
            | vk::FormatFeatureFlags::SAMPLED_IMAGE_FILTER_LINEAR;
        let nv12_planes = [vk::Format::R8_UNORM, vk::Format::R8G8_UNORM];
        let can_sample_nv12 =
            has_ycbcr && nv12_planes.iter().all(|&f| optimal_features(f).contains(sampled_linear));
        if query_dmabuf_format_importable(
            &instance.raw,
            physical_device,
            vk::Format::G8_B8R8_2PLANE_420_UNORM,
            if can_sample_nv12 { &nv12_planes } else { &[] },
        ) {
            features |= Features::TEXTURE_FORMAT_NV12;
        }
        let p010_planes = [vk::Format::R16_UNORM, vk::Format::R16G16_UNORM];
        let can_sample_p010 =
            has_ycbcr && p010_planes.iter().all(|&f| optimal_features(f).contains(sampled_linear));
        if query_dmabuf_format_importable(
            &instance.raw,
            physical_device,
            vk::Format::G10X6_B10X6R10X6_2PLANE_420_UNORM_3PACK16,
            if can_sample_p010 { &p010_planes } else { &[] },
        ) {
            features |= Features::TEXTURE_FORMAT_P010;
        }
    }
    #[cfg(not(target_os = "linux"))]
    let _ = supported_extensions;

    features
}

#[cfg(target_os = "linux")]
fn query_sampler_ycbcr_conversion(
    instance: &vk::Instance,
    physical_device: vk::PhysicalDevice,
) -> bool {
    let mut ycbcr = vk::PhysicalDeviceSamplerYcbcrConversionFeatures::default();
    let mut features2 = vk::PhysicalDeviceFeatures2::default();
    // SAFETY: caller verified Vulkan 1.1+ and `has_props2()`; both structs stay live on the stack.
    unsafe {
        vk::push_next(&mut features2, &mut ycbcr);
        instance.get_physical_device_features2(physical_device, &mut features2);
    }
    ycbcr.sampler_ycbcr_conversion == vk::TRUE
}

#[cfg(target_os = "linux")]
fn query_dmabuf_format_importable(
    instance: &vk::Instance,
    physical_device: vk::PhysicalDevice,
    format: vk::Format,
    sampled_plane_formats: &[vk::Format],
) -> bool {
    let mut list_count = vk::DrmFormatModifierPropertiesListEXT::default();
    let mut props2 = vk::FormatProperties2::default();
    // SAFETY: Vulkan 1.1+ read-only count query (`p_drm_format_modifier_properties` is null) on
    // live handles with `VK_EXT_image_drm_format_modifier` supported.
    unsafe {
        vk::push_next(&mut props2, &mut list_count);
        instance.get_physical_device_format_properties2(physical_device, format, &mut props2);
    }
    let count = (list_count.drm_format_modifier_count as usize).min(MAX_DRM_FORMAT_MODIFIERS);
    if count == 0 {
        return false;
    }
    let mut raw = vec![vk::DrmFormatModifierPropertiesEXT::default(); count];
    let mut list = vk::DrmFormatModifierPropertiesListEXT {
        drm_format_modifier_count: raw.len() as u32,
        p_drm_format_modifier_properties: raw.as_mut_ptr(),
        ..Default::default()
    };
    let mut props2 = vk::FormatProperties2::default();
    // SAFETY: `raw` holds `count` writable entries and `props2`/`list` stay live across the call.
    unsafe {
        vk::push_next(&mut props2, &mut list);
        instance.get_physical_device_format_properties2(physical_device, format, &mut props2);
    }
    raw.truncate((list.drm_format_modifier_count as usize).min(count));

    if has_importable_dmabuf_modifier(&raw, |modifier, flags| {
        query_dmabuf_modifier_importable(
            instance,
            physical_device,
            format,
            modifier,
            vk::ImageUsageFlags::TRANSFER_SRC,
            flags,
            &[],
        )
    }) {
        return true;
    }
    !sampled_plane_formats.is_empty()
        && has_importable_sampled_planar_modifier(&raw, |modifier, flags| {
            query_dmabuf_modifier_importable(
                instance,
                physical_device,
                format,
                modifier,
                vk::ImageUsageFlags::SAMPLED,
                flags,
                sampled_plane_formats,
            )
        })
}

#[cfg(target_os = "linux")]
fn query_dmabuf_modifier_importable(
    instance: &vk::Instance,
    physical_device: vk::PhysicalDevice,
    format: vk::Format,
    modifier: u64,
    usage: vk::ImageUsageFlags,
    flags: vk::ImageCreateFlags,
    view_formats: &[vk::Format],
) -> bool {
    let mut ext_info = vk::PhysicalDeviceExternalImageFormatInfo {
        handle_type: vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
        ..Default::default()
    };
    let mut mod_info = vk::PhysicalDeviceImageDrmFormatModifierInfoEXT {
        drm_format_modifier: modifier,
        sharing_mode: vk::SharingMode::EXCLUSIVE,
        ..Default::default()
    };
    let mut format_list = vk::ImageFormatListCreateInfo {
        view_format_count: view_formats.len() as u32,
        p_view_formats: view_formats.as_ptr(),
        ..Default::default()
    };
    let mut fmt_info = vk::PhysicalDeviceImageFormatInfo2 {
        format,
        ty: vk::ImageType::TYPE_2D,
        tiling: vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT,
        usage,
        flags,
        ..Default::default()
    };
    let mut ext_props = vk::ExternalImageFormatProperties::default();
    let mut img_props = vk::ImageFormatProperties2::default();
    // SAFETY: Vulkan 1.1+ read-only image format query; all chained structs stay live on the stack.
    let res = unsafe {
        vk::push_next(&mut fmt_info, &mut ext_info);
        vk::push_next(&mut fmt_info, &mut mod_info);
        if !view_formats.is_empty() {
            vk::push_next(&mut fmt_info, &mut format_list);
        }
        vk::push_next(&mut img_props, &mut ext_props);
        instance.get_physical_device_image_format_properties2(
            physical_device,
            &fmt_info,
            &mut img_props,
        )
    };
    res.is_ok()
        && ext_props
            .external_memory_properties
            .external_memory_features
            .contains(vk::ExternalMemoryFeatureFlags::IMPORTABLE)
}

/// Validates that `adapter_features` satisfies every bit in `required_features` and returns
/// the [`ShaderF16Mode`] to enable on the logical device.
pub(crate) fn validate_required_features(
    adapter_features: Features,
    required_features: Features,
) -> Result<ShaderF16Mode, VulkanError> {
    let shader_f16_mode = super::shader_f16::resolve_requested(adapter_features, required_features)
        .map_err(VulkanError::Unsupported)?;
    if !(required_features - adapter_features).is_empty() {
        return Err(VulkanError::Unsupported(
            "required feature is not supported by this Vulkan adapter",
        ));
    }
    Ok(shader_f16_mode)
}

/// Selects the Vulkan 1.0 `VkPhysicalDeviceFeatures` enabled when opening a logical device.
///
/// Enables `robustBufferAccess` whenever supported so out-of-bounds buffer accesses via shader
/// descriptors or vertex/index bindings are clamped or discarded instead of faulting GPU memory.
#[must_use]
pub(crate) fn build_enabled_v10_features(
    sup_v10: &vk::PhysicalDeviceFeatures,
) -> vk::PhysicalDeviceFeatures {
    vk::PhysicalDeviceFeatures {
        robust_buffer_access: sup_v10.robust_buffer_access,
        dual_src_blend: sup_v10.dual_src_blend,
        independent_blend: sup_v10.independent_blend,
        sampler_anisotropy: sup_v10.sampler_anisotropy,
        image_cube_array: sup_v10.image_cube_array,
        depth_clamp: sup_v10.depth_clamp,
        fill_mode_non_solid: sup_v10.fill_mode_non_solid,
        fragment_stores_and_atomics: sup_v10.fragment_stores_and_atomics,
        vertex_pipeline_stores_and_atomics: sup_v10.vertex_pipeline_stores_and_atomics,
        multi_draw_indirect: sup_v10.multi_draw_indirect,
        shader_sampled_image_array_dynamic_indexing: sup_v10.shader_sampled_image_array_dynamic_indexing,
        shader_clip_distance: sup_v10.shader_clip_distance,
        ..Default::default()
    }
}

/// Resolves the enabled [`Features`] reported by a logical Vulkan device from the caller's
/// validated `required_features`, masking out bits whose underlying Vulkan extension or
/// logical-device feature was not enabled.
#[must_use]
pub(crate) fn resolve_device_features(
    required_features: Features,
    enabled_extensions: &[&CStr],
    shader_f16_mode: ShaderF16Mode,
    enabled_v10: &vk::PhysicalDeviceFeatures,
) -> Features {
    let mut features = required_features;
    if !(enabled_extensions.contains(&vk::EXT_EXTERNAL_MEMORY_DMA_BUF_NAME)
        && enabled_extensions.contains(&vk::KHR_EXTERNAL_MEMORY_FD_NAME))
    {
        features.remove(Features::VULKAN_EXTERNAL_MEMORY_DMA_BUF);
    }
    if !enabled_extensions.contains(&vk::EXT_FRAGMENT_DENSITY_MAP_NAME) {
        features.remove(Features::VULKAN_FRAGMENT_DENSITY_MAP);
    }
    if !enabled_extensions.contains(&vk::KHR_DRAW_INDIRECT_COUNT_NAME) {
        features.remove(Features::MULTI_DRAW_INDIRECT_COUNT);
    }
    if !shader_f16_mode.allows_storage() {
        features.remove(Features::SHADER_F16);
    }
    if !shader_f16_mode.allows_arithmetic() {
        features.remove(Features::SHADER_F16_ARITHMETIC);
    }
    super::pipeline_check::mask_unsupported_raster_features(
        &mut features,
        enabled_v10.depth_clamp == vk::TRUE,
        enabled_v10.fill_mode_non_solid == vk::TRUE,
    );
    features
}

/// Sentinel error message returned when a Vulkan device does not report a requested texture
/// `sample_count`; `exports::resources::report_texture_error` enriches it with format and count.
pub(crate) const UNSUPPORTED_SAMPLE_COUNT_ERR: &str =
    "device does not support requested sample_count for texture";

/// Formats the validation error message for an unsupported `(format, sample_count)` pair.
#[must_use]
pub(crate) fn format_unsupported_sample_count_error(
    label: Option<&str>,
    format: TextureFormat,
    sample_count: u32,
) -> String {
    let detail = format!(
        "unsupported Vulkan feature: device does not support sample_count {sample_count} for texture format {format:?}",
    );
    match label {
        Some(label) if !label.is_empty() => format!("{label}: {detail}"),
        _ => detail,
    }
}

const ALL_MULTISAMPLE_FLAGS: TextureFormatFeatureFlags = TextureFormatFeatureFlags::MULTISAMPLE_X2
    .union(TextureFormatFeatureFlags::MULTISAMPLE_X4)
    .union(TextureFormatFeatureFlags::MULTISAMPLE_X8)
    .union(TextureFormatFeatureFlags::MULTISAMPLE_X16);

/// Converts Vulkan `VkSampleCountFlags` into `TextureFormatFeatureFlags::MULTISAMPLE_X*` bits.
#[must_use]
pub(crate) fn sample_counts_to_format_flags(
    counts: vk::SampleCountFlags,
) -> TextureFormatFeatureFlags {
    let mut flags = TextureFormatFeatureFlags::empty();
    if counts.contains(vk::SampleCountFlags::TYPE_2) {
        flags |= TextureFormatFeatureFlags::MULTISAMPLE_X2;
    }
    if counts.contains(vk::SampleCountFlags::TYPE_4) {
        flags |= TextureFormatFeatureFlags::MULTISAMPLE_X4;
    }
    if counts.contains(vk::SampleCountFlags::TYPE_8) {
        flags |= TextureFormatFeatureFlags::MULTISAMPLE_X8;
    }
    if counts.contains(vk::SampleCountFlags::TYPE_16) {
        flags |= TextureFormatFeatureFlags::MULTISAMPLE_X16;
    }
    flags
}

/// Returns the `VkPhysicalDeviceLimits::framebuffer*SampleCounts` mask applicable to `format`.
#[must_use]
pub(crate) fn framebuffer_sample_counts_for_format(
    format: TextureFormat,
    limits: VulkanPipelineLimits,
) -> vk::SampleCountFlags {
    if !format.is_depth_stencil_format() {
        return limits.framebuffer_color_sample_counts;
    }
    let mut mask = vk::SampleCountFlags::TYPE_1
        | vk::SampleCountFlags::TYPE_2
        | vk::SampleCountFlags::TYPE_4
        | vk::SampleCountFlags::TYPE_8
        | vk::SampleCountFlags::TYPE_16;
    if format.has_depth_aspect() {
        mask &= limits.framebuffer_depth_sample_counts;
    }
    if format.has_stencil_aspect() {
        mask &= limits.framebuffer_stencil_sample_counts;
    }
    mask
}

/// Queries `vkGetPhysicalDeviceImageFormatProperties2` for an owned optimal-tiling image.
///
/// Returns `None` when the `properties2` entry point is unavailable, and
/// `Some(ImageFormatProperties::default())` (empty `sample_counts`) when the driver rejects the
/// `(format, dimension, usage)` combination (such as `VK_ERROR_FORMAT_NOT_SUPPORTED`).
pub(crate) fn query_image_format_properties(
    instance: &VulkanInstanceShared,
    physical_device: vk::PhysicalDevice,
    format: TextureFormat,
    dimension: TextureDimension,
    usage: TextureUsages,
) -> Option<vk::ImageFormatProperties> {
    if !instance.raw.has_props2() {
        return None;
    }
    let info = vk::PhysicalDeviceImageFormatInfo2 {
        format: super::texture_format_to_vk(format),
        ty: super::texture_dim_to_vk(dimension),
        tiling: vk::ImageTiling::OPTIMAL,
        usage: super::texture::owned_image_usage_to_vk(usage, format),
        flags: vk::ImageCreateFlags::empty(),
        ..Default::default()
    };
    let mut props = vk::ImageFormatProperties2::default();
    // SAFETY: `info` and `props` are stack-allocated with valid Vulkan headers.
    match unsafe {
        instance.raw.get_physical_device_image_format_properties2(
            physical_device,
            &info,
            &mut props,
        )
    } {
        Ok(()) => Some(props.image_format_properties),
        Err(vk::Result::ERROR_EXTENSION_NOT_PRESENT) => None,
        Err(_) => Some(vk::ImageFormatProperties::default()),
    }
}

/// Computes adapter-reported [`TextureFormatFeatures`] for `format`, updating `MULTISAMPLE_X*`
/// from `query_image_props` intersected with `limits` for renderable uncompressed formats.
#[must_use]
pub(crate) fn texture_format_features_with(
    format: TextureFormat,
    adapter_features: Features,
    limits: VulkanPipelineLimits,
    query_image_props: impl FnOnce() -> Option<vk::ImageFormatProperties>,
) -> TextureFormatFeatures {
    let mut out = format.guaranteed_format_features(adapter_features);
    if !out.allowed_usages.contains(TextureUsages::RENDER_ATTACHMENT)
        || format.is_compressed()
        || format.is_multi_planar_format()
    {
        return out;
    }
    let Some(props) = query_image_props() else {
        return out;
    };
    let supported = props.sample_counts & framebuffer_sample_counts_for_format(format, limits);
    let msaa_flags = sample_counts_to_format_flags(supported);
    out.flags.remove(ALL_MULTISAMPLE_FLAGS);
    out.flags |= msaa_flags;
    if msaa_flags.is_empty() {
        out.flags.remove(TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE);
    }
    out
}

/// Returns adapter-reported [`TextureFormatFeatures`] for `format` on `adapter`.
#[must_use]
pub(crate) fn texture_format_features(
    adapter: &VulkanAdapter,
    format: TextureFormat,
) -> TextureFormatFeatures {
    texture_format_features_with(format, adapter.features, adapter.pipeline_limits, || {
        query_image_format_properties(
            &adapter.instance,
            adapter.physical_device,
            format,
            TextureDimension::D2,
            TextureUsages::RENDER_ATTACHMENT,
        )
    })
}

/// Validates `desc.sample_count` and multisampled texture constraints against `features`,
/// `limits`, and `query_image_props`.
pub(crate) fn validate_sample_count_with(
    features: Features,
    limits: VulkanPipelineLimits,
    desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
    query_image_props: impl FnOnce() -> Option<vk::ImageFormatProperties>,
) -> Result<(), VulkanError> {
    if desc.sample_count == 1 {
        return Ok(());
    }
    let adapter_specific = features.contains(Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);
    let allow_array = features.contains(Features::MULTISAMPLE_ARRAY);
    let sample = if adapter_specific {
        super::try_sample_count_to_vk(desc.sample_count).ok_or(VulkanError::InvalidArgument(
            "texture sample_count must be 1, 2, 4, 8, or 16",
        ))?
    } else {
        if desc.sample_count != 4 {
            return Err(VulkanError::InvalidArgument("texture sample_count must be 1 or 4"));
        }
        vk::SampleCountFlags::TYPE_4
    };
    let bad_layers = !allow_array && desc.size.depth_or_array_layers != 1;
    if desc.dimension != TextureDimension::D2
        || desc.mip_level_count != 1
        || bad_layers
        || !desc.usage.contains(TextureUsages::RENDER_ATTACHMENT)
        || desc.usage.intersects(TextureUsages::STORAGE_BINDING | TextureUsages::STORAGE_ATOMIC)
        || desc.format.is_compressed()
    {
        return Err(VulkanError::InvalidArgument(if allow_array {
            "multisampled texture must be 2D, 1 mip, uncompressed, with RENDER_ATTACHMENT and no STORAGE_BINDING"
        } else {
            "multisampled texture must be 2D, 1 mip, 1 layer, uncompressed, with RENDER_ATTACHMENT and no STORAGE_BINDING"
        }));
    }
    let guaranteed = desc.format.guaranteed_format_features(
        features | Features::DEPTH32FLOAT_STENCIL8 | Features::TEXTURE_FORMAT_16BIT_NORM,
    );
    let format_ok = if adapter_specific {
        guaranteed.allowed_usages.contains(TextureUsages::RENDER_ATTACHMENT)
    } else {
        guaranteed.flags.contains(TextureFormatFeatureFlags::MULTISAMPLE_X4)
    };
    if !format_ok {
        return Err(VulkanError::InvalidArgument("texture format does not support multisampling"));
    }
    if adapter_specific
        && !framebuffer_sample_counts_for_format(desc.format, limits).contains(sample)
    {
        return Err(VulkanError::Unsupported(UNSUPPORTED_SAMPLE_COUNT_ERR));
    }
    match query_image_props() {
        Some(props) => {
            if !props.sample_counts.contains(sample) {
                return Err(VulkanError::Unsupported(UNSUPPORTED_SAMPLE_COUNT_ERR));
            }
            if desc.size.depth_or_array_layers > props.max_array_layers {
                return Err(VulkanError::Unsupported(
                    "device does not support requested array layer count for multisampled texture",
                ));
            }
        }
        None if adapter_specific => {
            return Err(VulkanError::Unsupported(UNSUPPORTED_SAMPLE_COUNT_ERR));
        }
        None => {}
    }
    Ok(())
}

/// Validates `desc.sample_count` and multisampled texture constraints for `shared`.
pub(crate) fn validate_sample_count(
    shared: &VulkanDeviceShared,
    desc: &TextureDescriptor<Label<'_>, &[TextureFormat]>,
) -> Result<(), VulkanError> {
    validate_sample_count_with(shared.features, shared.pipeline_limits, desc, || {
        query_image_format_properties(
            &shared.instance,
            shared.physical_device,
            desc.format,
            desc.dimension,
            desc.usage,
        )
    })
}

/// Validates `view_dim` for a multisampled texture, allowing `D2Array` only when
/// `Features::MULTISAMPLE_ARRAY` is enabled.
pub(crate) fn validate_multisampled_view_dim(
    sample_count: u32,
    view_dim: TextureViewDimension,
    features: Features,
) -> Result<(), VulkanError> {
    if sample_count <= 1 || view_dim == TextureViewDimension::D2 {
        return Ok(());
    }
    let allow_array = features.contains(Features::MULTISAMPLE_ARRAY);
    if allow_array && view_dim == TextureViewDimension::D2Array {
        return Ok(());
    }
    Err(VulkanError::InvalidArgument(if allow_array {
        "multisampled texture view must have dimension D2 or D2Array"
    } else {
        "multisampled texture view must have dimension D2"
    }))
}
