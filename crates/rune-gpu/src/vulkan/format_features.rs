//! Vulkan physical-device probing for `TEXTURE_FORMAT_16BIT_NORM`, `TEXTURE_FORMAT_NV12`, and
//! `TEXTURE_FORMAT_P010`, plus `required_features` validation for `VulkanDevice::open`.

use core::ffi::CStr;
use std::ffi::CString;

use super::VulkanError;
use super::instance::VulkanInstanceShared;
use super::shader_f16::ShaderF16Mode;
use super::vk_ffi as vk;
use crate::types::Features;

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
    if device_api_version < vk::API_VERSION_1_1 || !instance.raw.has_props2() {
        return Features::empty();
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

    let mut features = Features::empty();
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
