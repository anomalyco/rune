//! Vulkan 1.1 `Features::MULTIVIEW` probing, logical-device enablement, render-pass chaining,
//! validation, and SPIR-V `MultiView` capability gating.

use core::num::NonZeroU32;

use super::device::VulkanDevice;
use super::instance::VulkanInstanceShared;
use super::pipeline::{RenderPipelineDesc, VulkanRenderPipeline, VulkanShaderModule};
use super::vk_ffi as vk;
use super::{VulkanError, check_same_device};
use crate::builtin_spv::SPIRV_MAGIC;
use crate::types::{Features, Limits};

const SPIRV_HEADER_WORDS: usize = 5;
const OP_CAPABILITY: u16 = 17;
pub(crate) const CAP_MULTI_VIEW: u32 = 4439;

/// Queried Vulkan 1.1 multiview support from `vkGetPhysicalDeviceFeatures2` and
/// `vkGetPhysicalDeviceProperties2`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct VulkanMultiviewSupport {
    pub(crate) multiview: bool,
    pub(crate) max_view_count: u32,
}

impl VulkanMultiviewSupport {
    /// Returns `true` when the physical device advertises `multiview` with at least one view.
    #[inline]
    pub(crate) const fn supports_multiview(self) -> bool {
        self.multiview && self.max_view_count > 0
    }
}

/// Returns `true` when `device_api_version` is Vulkan 1.1+, where multiview and SPIR-V 1.3 are
/// core.
#[inline]
pub(crate) const fn can_query_multiview(device_api_version: u32) -> bool {
    device_api_version >= vk::API_VERSION_1_1
}

/// Queries multiview feature and view-count limit using caller-supplied `Features2` / `Properties2`
/// callbacks.
pub(crate) fn query_support_with<FF, FP>(
    device_api_version: u32,
    can_props2: bool,
    query_features2: FF,
    query_props2: FP,
) -> VulkanMultiviewSupport
where
    FF: FnOnce(&mut vk::PhysicalDeviceFeatures2),
    FP: FnOnce(&mut vk::PhysicalDeviceProperties2),
{
    if !can_props2 || !can_query_multiview(device_api_version) {
        return VulkanMultiviewSupport::default();
    }
    let mut f2 = vk::PhysicalDeviceFeatures2::default();
    let mut q_feat = vk::PhysicalDeviceMultiviewFeatures::default();
    // SAFETY: `f2` and `q_feat` are `#[repr(C)]` Vulkan output structs starting with
    // `(s_type, p_next)` and remain live and pinned on this stack frame across `query_features2`.
    unsafe {
        vk::push_next(&mut f2, &mut q_feat);
    }
    query_features2(&mut f2);
    if q_feat.multiview != vk::TRUE {
        return VulkanMultiviewSupport::default();
    }
    let mut p2 = vk::PhysicalDeviceProperties2::default();
    let mut q_props = vk::PhysicalDeviceMultiviewProperties::default();
    // SAFETY: `p2` and `q_props` are `#[repr(C)]` Vulkan output structs starting with
    // `(s_type, p_next)` and remain live and pinned on this stack frame across `query_props2`.
    unsafe {
        vk::push_next(&mut p2, &mut q_props);
    }
    query_props2(&mut p2);
    VulkanMultiviewSupport {
        multiview: true,
        max_view_count: q_props.max_multiview_view_count,
    }
}

/// Probes Vulkan 1.1 multiview support and updates `features` and `limits` in place.
pub(crate) fn probe_adapter(
    instance: &VulkanInstanceShared,
    physical_device: vk::PhysicalDevice,
    device_api_version: u32,
    features: &mut Features,
    limits: &mut Limits,
) {
    let support = query_support_with(
        device_api_version,
        instance.raw.has_props2(),
        |f2| {
            // SAFETY: `device_api_version >= 1.1` guarantees core 1.1 `vkGetPhysicalDeviceFeatures2`.
            unsafe { instance.raw.get_physical_device_features2(physical_device, f2) };
        },
        |p2| {
            // SAFETY: `device_api_version >= 1.1` guarantees core 1.1 `vkGetPhysicalDeviceProperties2`.
            unsafe { instance.raw.get_physical_device_properties2(physical_device, p2) };
        },
    );
    if support.supports_multiview() {
        *features |= Features::MULTIVIEW;
        limits.max_multiview_view_count = support.max_view_count;
    }
}

/// Validates whether `required_features` may request `Features::MULTIVIEW` on `adapter_features`.
pub(crate) const fn resolve_requested(
    adapter_features: Features,
    required_features: Features,
) -> Result<bool, &'static str> {
    if !required_features.contains(Features::MULTIVIEW) {
        return Ok(false);
    }
    if adapter_features.contains(Features::MULTIVIEW) {
        Ok(true)
    } else {
        Err("MULTIVIEW requested but not supported by this Vulkan adapter")
    }
}

/// Builds `VkPhysicalDeviceMultiviewFeatures` to chain into `VkDeviceCreateInfo::p_next` when
/// `Features::MULTIVIEW` is requested.
#[inline]
pub(crate) fn enable_feature_struct() -> vk::PhysicalDeviceMultiviewFeatures {
    vk::PhysicalDeviceMultiviewFeatures { multiview: vk::TRUE, ..Default::default() }
}

/// Resolves logical-device [`Limits`], zeroing `max_multiview_view_count` when `Features::MULTIVIEW`
/// is not enabled on the device.
#[must_use]
pub(crate) fn resolve_device_limits(
    required: &Limits,
    adapter: &Limits,
    enable_multiview: bool,
) -> Limits {
    let mut limits = super::pipeline_check::resolve_device_limits(required, adapter);
    if !enable_multiview {
        limits.max_multiview_view_count = 0;
    }
    limits
}

/// Validates an optional `multiview_mask` against enabled device features and
/// `max_multiview_view_count`, returning `(view_mask, rendered_layer_count)`.
///
/// Only contiguous bitmasks starting at bit 0 (`0b1`, `0b11`, `0b111`, ...) are accepted so
/// per-subresource layout and transient-attachment tracking cover the exact set of rendered layers.
pub(crate) fn validate_mask(
    mask: Option<NonZeroU32>,
    features: Features,
    max_view_count: u32,
) -> Result<(u32, u32), VulkanError> {
    let Some(nz) = mask else {
        return Ok((0, 1));
    };
    if !features.contains(Features::MULTIVIEW) {
        return Err(VulkanError::Unsupported("multiview_mask requires Features::MULTIVIEW"));
    }
    let raw = nz.get();
    let views = u32::BITS - raw.leading_zeros();
    if raw.trailing_ones() != views {
        return Err(VulkanError::InvalidArgument(
            "multiview_mask must be a contiguous bitmask starting at bit 0",
        ));
    }
    if views > max_view_count {
        return Err(VulkanError::InvalidArgument(
            "multiview_mask exceeds device max_multiview_view_count limit",
        ));
    }
    Ok((raw, views))
}

/// Rejects occlusion queries inside a multiview render pass (Vulkan consumes one query index per
/// view).
#[inline]
pub(crate) fn validate_pass_occlusion(
    mask: Option<NonZeroU32>,
    has_occlusion_query: bool,
) -> Result<(), VulkanError> {
    if mask.is_some() && has_occlusion_query {
        return Err(VulkanError::Unsupported(
            "occlusion queries are not supported in multiview render passes",
        ));
    }
    Ok(())
}

/// Validates that a multiview render-pass attachment view provides enough array layers for
/// `required_layers`. Non-multiview passes (`view_mask == 0`) keep their existing behavior.
#[inline]
pub(crate) fn validate_attachment_layers(
    view_layers: u32,
    required_layers: u32,
    view_mask: u32,
) -> Result<(), VulkanError> {
    if view_mask != 0 && view_layers < required_layers {
        return Err(VulkanError::InvalidArgument(
            "multiview render pass attachment view has fewer array layers than multiview_mask requires",
        ));
    }
    Ok(())
}

/// Validates that a bound render pipeline's `view_mask` matches the active render pass.
#[inline]
pub(crate) fn validate_pipeline_view_mask(
    pass_view_mask: u32,
    pipeline_view_mask: u32,
) -> Result<(), VulkanError> {
    if pass_view_mask != pipeline_view_mask {
        return Err(VulkanError::InvalidArgument(
            "render pipeline multiview_mask does not match render pass multiview_mask",
        ));
    }
    Ok(())
}

/// Rejects SPIR-V modules declaring `OpCapability MultiView` when `Features::MULTIVIEW` is not
/// enabled on the logical device. Malformed or short modules return `Ok(())` so header validation
/// reports the original error.
pub(crate) fn check_spv_multiview(words: &[u32], multiview: bool) -> Result<(), &'static str> {
    if multiview
        || words.len() < SPIRV_HEADER_WORDS
        || words[0] != SPIRV_MAGIC
        || (words[1] & 0xFF00_00FF) != 0
        || words[3] == 0
        || words[4] != 0
    {
        return Ok(());
    }
    let mut i = SPIRV_HEADER_WORDS;
    while i < words.len() {
        let w = words[i];
        let wc = (w >> 16) as usize;
        let op = (w & 0xFFFF) as u16;
        if wc == 0 || wc > words.len() - i || op != OP_CAPABILITY {
            break;
        }
        if wc >= 2 && words[i + 1] == CAP_MULTI_VIEW {
            return Err(
                "SPIR-V shader requires `MultiView` capability; enable `Features::MULTIVIEW` on the device",
            );
        }
        i += wc;
    }
    Ok(())
}

/// Calls `vkCreateRenderPass`, chaining `VkRenderPassMultiviewCreateInfo` with matching view and
/// correlation masks when `view_mask != 0`.
///
/// # Safety
/// All slices and pointers referenced by `info` must remain valid and live across
/// `vkCreateRenderPass`, and `info.subpass_count` must equal `1` when `view_mask != 0`.
pub(crate) unsafe fn create_render_pass(
    raw: &vk::Device,
    info: &mut vk::RenderPassCreateInfo,
    view_mask: u32,
) -> Result<vk::RenderPass, VulkanError> {
    let res = if view_mask == 0 {
        // SAFETY: caller guarantees all pointers in `info` remain live across the call.
        unsafe { raw.create_render_pass(info) }
    } else {
        let masks = [view_mask];
        let mut mv = vk::RenderPassMultiviewCreateInfo {
            subpass_count: 1,
            p_view_masks: masks.as_ptr(),
            dependency_count: 0,
            p_view_offsets: core::ptr::null(),
            correlation_mask_count: 1,
            p_correlation_masks: masks.as_ptr(),
            ..Default::default()
        };
        let prev_next = info.p_next;
        // SAFETY: `info` and `mv` begin with `(s_type, p_next)` and `mv` plus `masks` stay live
        // and pinned on this stack frame across `vkCreateRenderPass`; `info.p_next` is restored
        // immediately afterwards so no dangling pointer escapes.
        let created = unsafe {
            vk::push_next(info, &mut mv);
            raw.create_render_pass(info)
        };
        info.p_next = prev_next;
        created
    };
    res.map_err(|e| VulkanError::from_vk("vkCreateRenderPass", e))
}

/// Creates a [`VulkanRenderPipeline`] with an optional `multiview_mask` without changing the
/// public `RenderPipelineDesc` struct layout.
pub(crate) fn create_render_pipeline(
    device: &VulkanDevice,
    desc: &RenderPipelineDesc<'_>,
    multiview_mask: Option<NonZeroU32>,
    vertex: &VulkanShaderModule,
    fragment: Option<&VulkanShaderModule>,
    fragment_density_map: Option<vk::Format>,
) -> Result<VulkanRenderPipeline, VulkanError> {
    check_same_device(&device.shared, &vertex.shared)?;
    if let Some(f) = fragment {
        check_same_device(&device.shared, &f.shared)?;
    }
    VulkanRenderPipeline::from_modules(
        &device.shared,
        desc,
        multiview_mask,
        (vertex.raw(), vertex.renames()),
        fragment.map(|f| (f.raw(), f.renames())),
        fragment_density_map,
    )
}
