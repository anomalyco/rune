//! Pure, GPU-free validation helpers for Vulkan render pipelines and rasterizer feature guards.

#![forbid(unsafe_code)]

use crate::types::{
    Features, IMMEDIATE_DATA_ALIGNMENT, Limits, PolygonMode, PrimitiveState, TextureFormat,
    VERTEX_ALIGNMENT, VertexStepMode,
};

use super::VulkanError;
use super::device::VulkanDeviceShared;
use super::pipeline::{ColorTargetDesc, VertexBufferDesc};
use super::vk_ffi as vk;

/// Hardware vertex-input and framebuffer MSAA limits queried from `VkPhysicalDeviceLimits`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VulkanPipelineLimits {
    pub max_vertex_input_attribute_offset: u32,
    pub framebuffer_color_sample_counts: vk::SampleCountFlags,
    pub framebuffer_depth_sample_counts: vk::SampleCountFlags,
    pub framebuffer_stencil_sample_counts: vk::SampleCountFlags,
    pub framebuffer_no_attachments_sample_counts: vk::SampleCountFlags,
}

impl VulkanPipelineLimits {
    #[must_use]
    pub(crate) const fn from_vk_limits(limits: &vk::PhysicalDeviceLimits) -> Self {
        Self {
            max_vertex_input_attribute_offset: limits.max_vertex_input_attribute_offset,
            framebuffer_color_sample_counts: limits.framebuffer_color_sample_counts,
            framebuffer_depth_sample_counts: limits.framebuffer_depth_sample_counts,
            framebuffer_stencil_sample_counts: limits.framebuffer_stencil_sample_counts,
            framebuffer_no_attachments_sample_counts: limits.framebuffer_no_attachments_sample_counts,
        }
    }
}

/// Resolves a logical device's effective [`Limits`] from `DeviceDescriptor::required_limits`,
/// clamped to what the Vulkan adapter supports so lowered `max_*` limits and stricter `min_*`
/// alignments take effect without ever exceeding hardware bounds.
#[must_use]
pub(crate) fn resolve_device_limits(required: &Limits, adapter: &Limits) -> Limits {
    required.clone().or_worse_values_from(adapter)
}

/// Returns the first active color-target slot whose format is not WebGPU color-renderable under
/// `features`.
#[must_use]
pub(crate) fn first_non_renderable_color_target(
    targets: &[Option<ColorTargetDesc>],
    features: Features,
) -> Option<(usize, TextureFormat)> {
    targets.iter().enumerate().find_map(|(index, slot)| {
        let format = slot.as_ref()?.format;
        (!format.is_color_renderable(features)).then_some((index, format))
    })
}

/// Validates color-target slot count and rejects formats that are not WebGPU color-renderable
/// under `caps.features` (such as `Rgba8Snorm`), even when a Vulkan driver would accept them.
pub(crate) fn validate_color_targets(
    targets: &[Option<ColorTargetDesc>],
    caps: &RenderPipelineCaps,
) -> Result<(), VulkanError> {
    if targets.len() > caps.max_color_attachments as usize {
        return Err(VulkanError::InvalidArgument("color targets exceed max_color_attachments"));
    }
    if first_non_renderable_color_target(targets, caps.features).is_some() {
        return Err(VulkanError::InvalidArgument(
            "render pipeline color target format is not color-renderable",
        ));
    }
    Ok(())
}

/// Clamps adapter pipeline limits against the physical device's Vulkan limits.
pub(crate) fn clamp_pipeline_limits(limits: &mut Limits, props: &vk::PhysicalDeviceLimits) {
    limits.max_color_attachments = limits.max_color_attachments.min(props.max_color_attachments);
    limits.max_vertex_buffers = limits.max_vertex_buffers.min(props.max_vertex_input_bindings);
    limits.max_vertex_attributes = limits.max_vertex_attributes.min(props.max_vertex_input_attributes);
    limits.max_vertex_buffer_array_stride =
        limits.max_vertex_buffer_array_stride.min(props.max_vertex_input_binding_stride);
}

/// Maps optional Vulkan 1.0 rasterizer physical-device features to `Features` flags.
#[must_use]
pub(crate) fn probe_raster_features(vk_features: &vk::PhysicalDeviceFeatures) -> Features {
    let mut features = Features::empty();
    if vk_features.depth_clamp == vk::TRUE {
        features |= Features::DEPTH_CLIP_CONTROL;
    }
    if vk_features.fill_mode_non_solid == vk::TRUE {
        features |= Features::POLYGON_MODE_LINE | Features::POLYGON_MODE_POINT;
    }
    features
}

/// Maps Vulkan push-constant capacity (`VkPhysicalDeviceLimits::maxPushConstantsSize`) to
/// [`Features::IMMEDIATES`].
///
/// Conformant Vulkan 1.0+ devices guarantee `maxPushConstantsSize >= 128` without any extension or
/// logical-device feature flag; gating on [`IMMEDIATE_DATA_ALIGNMENT`] avoids advertising
/// `IMMEDIATES` on a degenerate driver that cannot hold a single 4-byte immediate.
#[must_use]
pub(crate) const fn probe_immediate_features(max_push_constants_size: u32) -> Features {
    if max_push_constants_size >= IMMEDIATE_DATA_ALIGNMENT {
        Features::IMMEDIATES
    } else {
        Features::empty()
    }
}

/// Rejects explicit `required_features` requests for rasterizer features unsupported by the GPU.
pub(crate) fn check_requested_raster_features(
    required: Features,
    sup_v10: &vk::PhysicalDeviceFeatures,
) -> Result<(), VulkanError> {
    if required.contains(Features::DEPTH_CLIP_CONTROL) && sup_v10.depth_clamp != vk::TRUE {
        return Err(VulkanError::Unsupported(
            "DEPTH_CLIP_CONTROL requested but not supported by this Vulkan adapter",
        ));
    }
    if required.intersects(Features::POLYGON_MODE_LINE | Features::POLYGON_MODE_POINT)
        && sup_v10.fill_mode_non_solid != vk::TRUE
    {
        return Err(VulkanError::Unsupported(
            "POLYGON_MODE_LINE/POINT requested but not supported by this Vulkan adapter",
        ));
    }
    Ok(())
}

/// Removes rasterizer `Features` bits whenever the logical device did not enable them.
pub(crate) fn mask_unsupported_raster_features(
    features: &mut Features,
    has_depth_clamp: bool,
    has_fill_mode_non_solid: bool,
) {
    if !has_depth_clamp {
        features.remove(Features::DEPTH_CLIP_CONTROL);
    }
    if !has_fill_mode_non_solid {
        features.remove(Features::POLYGON_MODE_LINE | Features::POLYGON_MODE_POINT);
    }
}

/// Snapshot of device limits and rasterizer feature flags used to validate graphics pipelines.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RenderPipelineCaps {
    pub max_vertex_buffers: u32,
    pub max_vertex_attributes: u32,
    pub max_vertex_buffer_array_stride: u32,
    pub max_color_attachments: u32,
    pub has_depth_clamp: bool,
    pub has_fill_mode_non_solid: bool,
    pub features: Features,
    pub pipeline_limits: VulkanPipelineLimits,
}

impl RenderPipelineCaps {
    #[must_use]
    pub(crate) fn from_shared(shared: &VulkanDeviceShared) -> Self {
        Self {
            max_vertex_buffers: shared.limits.max_vertex_buffers,
            max_vertex_attributes: shared.limits.max_vertex_attributes,
            max_vertex_buffer_array_stride: shared.limits.max_vertex_buffer_array_stride,
            max_color_attachments: shared.limits.max_color_attachments,
            has_depth_clamp: shared.has_depth_clamp,
            has_fill_mode_non_solid: shared.has_fill_mode_non_solid,
            features: shared.features,
            pipeline_limits: shared.pipeline_limits,
        }
    }
}

/// Validated Vulkan vertex-input binding/attribute descriptions and required-slot bitmask.
#[derive(Debug)]
pub(crate) struct ValidatedVertexInput {
    pub bindings: Vec<vk::VertexInputBindingDescription>,
    pub attributes: Vec<vk::VertexInputAttributeDescription>,
    pub required_vertex_slots: u32,
}

/// Validates vertex buffer slots, 4-byte stride alignment, `u32` / hardware stride and offset
/// bounds (`VUID-00619`, `VUID-00622`), attribute count/location (`VUID-00620`), and uniqueness
/// (`VUID-00617`).
pub(crate) fn validate_vertex_input(
    vertex_buffers: &[Option<VertexBufferDesc<'_>>],
    caps: &RenderPipelineCaps,
) -> Result<ValidatedVertexInput, VulkanError> {
    if vertex_buffers.len() > caps.max_vertex_buffers as usize {
        return Err(VulkanError::InvalidArgument(
            "vertex buffer slots exceed max_vertex_buffers",
        ));
    }
    let max_attr_offset = caps
        .pipeline_limits
        .max_vertex_input_attribute_offset
        .min(caps.max_vertex_buffer_array_stride);
    let mut bindings = Vec::with_capacity(vertex_buffers.len());
    let mut attributes: Vec<vk::VertexInputAttributeDescription> = Vec::new();
    let mut required_vertex_slots = 0u32;

    for (slot, vb_opt) in vertex_buffers.iter().enumerate() {
        let Some(vb) = vb_opt else { continue };
        if !vb.array_stride.is_multiple_of(VERTEX_ALIGNMENT) {
            return Err(VulkanError::InvalidArgument(
                "vertex buffer array_stride must be 4-byte aligned",
            ));
        }
        let stride = u32::try_from(vb.array_stride)
            .ok()
            .filter(|&s| s <= caps.max_vertex_buffer_array_stride)
            .ok_or(VulkanError::InvalidArgument(
                "vertex buffer array_stride exceeds max_vertex_buffer_array_stride",
            ))?;
        if slot < 32 {
            required_vertex_slots |= 1u32 << slot;
        }
        bindings.push(vk::VertexInputBindingDescription {
            binding: slot as u32,
            stride,
            input_rate: match vb.step_mode {
                VertexStepMode::Vertex => vk::VertexInputRate::VERTEX,
                VertexStepMode::Instance => vk::VertexInputRate::INSTANCE,
            },
        });
        for attr in vb.attributes {
            if attributes.len() >= caps.max_vertex_attributes as usize {
                return Err(VulkanError::InvalidArgument(
                    "vertex attributes exceed max_vertex_attributes",
                ));
            }
            if attr.shader_location >= caps.max_vertex_attributes {
                return Err(VulkanError::InvalidArgument(
                    "vertex attribute shader_location exceeds max_vertex_attributes",
                ));
            }
            if attributes.iter().any(|existing| existing.location == attr.shader_location) {
                return Err(VulkanError::InvalidArgument(
                    "duplicate vertex attribute shader_location",
                ));
            }
            let offset = u32::try_from(attr.offset)
                .ok()
                .filter(|&o| o <= max_attr_offset)
                .ok_or(VulkanError::InvalidArgument(
                    "vertex attribute offset exceeds max_vertex_input_attribute_offset",
                ))?;
            attributes.push(vk::VertexInputAttributeDescription {
                location: attr.shader_location,
                binding: slot as u32,
                format: super::vertex_format_to_vk(attr.format),
                offset,
            });
        }
    }

    Ok(ValidatedVertexInput { bindings, attributes, required_vertex_slots })
}

/// Validates optional Vulkan rasterizer features (`depthClamp`, `fillModeNonSolid`) against both
/// logical device enablement and `Features` flags (`VUID-00782`, `VUID-01507`).
pub(crate) fn validate_primitive_features(
    primitive: &PrimitiveState,
    caps: &RenderPipelineCaps,
) -> Result<(), VulkanError> {
    if primitive.unclipped_depth
        && (!caps.has_depth_clamp || !caps.features.contains(Features::DEPTH_CLIP_CONTROL))
    {
        return Err(VulkanError::Unsupported(
            "unclipped_depth requires Vulkan depthClamp / Features::DEPTH_CLIP_CONTROL",
        ));
    }
    match primitive.polygon_mode {
        PolygonMode::Fill => {}
        PolygonMode::Line => {
            if !caps.has_fill_mode_non_solid
                || !caps.features.contains(Features::POLYGON_MODE_LINE)
            {
                return Err(VulkanError::Unsupported(
                    "PolygonMode::Line requires Vulkan fillModeNonSolid / Features::POLYGON_MODE_LINE",
                ));
            }
        }
        PolygonMode::Point => {
            if !caps.has_fill_mode_non_solid
                || !caps.features.contains(Features::POLYGON_MODE_POINT)
            {
                return Err(VulkanError::Unsupported(
                    "PolygonMode::Point requires Vulkan fillModeNonSolid / Features::POLYGON_MODE_POINT",
                ));
            }
        }
    }
    Ok(())
}

/// Validates `multisample.count` against Vulkan's supported power-of-two sample counts and the
/// physical device's framebuffer sample-count masks for the active attachment set.
pub(crate) fn validate_multisample_count(
    count: u32,
    has_color_targets: bool,
    depth_stencil_format: Option<TextureFormat>,
    limits: VulkanPipelineLimits,
) -> Result<vk::SampleCountFlags, VulkanError> {
    let flag = super::try_sample_count_to_vk(count).ok_or(VulkanError::InvalidArgument(
        "multisample count must be 1, 2, 4, 8, or 16",
    ))?;
    if has_color_targets && !limits.framebuffer_color_sample_counts.contains(flag) {
        return Err(VulkanError::Unsupported(
            "multisample count is not supported for color attachments on this Vulkan device",
        ));
    }
    if let Some(ds_format) = depth_stencil_format {
        if ds_format.has_depth_aspect() && !limits.framebuffer_depth_sample_counts.contains(flag) {
            return Err(VulkanError::Unsupported(
                "multisample count is not supported for depth attachments on this Vulkan device",
            ));
        }
        if ds_format.has_stencil_aspect() && !limits.framebuffer_stencil_sample_counts.contains(flag) {
            return Err(VulkanError::Unsupported(
                "multisample count is not supported for stencil attachments on this Vulkan device",
            ));
        }
    }
    if !has_color_targets
        && depth_stencil_format.is_none()
        && !limits.framebuffer_no_attachments_sample_counts.contains(flag)
    {
        return Err(VulkanError::Unsupported(
            "multisample count is not supported for attachmentless pipelines on this Vulkan device",
        ));
    }
    Ok(flag)
}
