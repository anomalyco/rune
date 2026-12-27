//! Pure-Rust WebGPU/Metal render-pass attachment validation.
//!
//! Kept outside `metal/` so every attachment invariant (empty passes, cross-device ownership,
//! `RENDER_ATTACHMENT` usage, single-mip/single-layer views, color vs depth-stencil format
//! compatibility, `depth_slice` bounds on 3D views, matching extents and sample counts, MSAA
//! `resolve_target` rules, and color-target byte budgets) is unit-tested on every host.

#![forbid(unsafe_code)]

use core::fmt;
use core::num::NonZeroU32;

use crate::CompactWideColorFormat;
use crate::types::{
    Extent3d, Features, LoadOp, Operations, TextureAspect, TextureFormat,
    TextureFormatFeatureFlags, TextureUsages, TextureViewDimension,
};

/// Whether `format` is a WebGPU color-renderable target format under `features`.
///
/// Metal natively accepts several non-renderable WebGPU formats (such as `Rgba8Snorm`) as render
/// target pixel formats, so validate against `TextureFormat::guaranteed_format_features` before
/// configuring render pipelines or render passes.
pub(crate) fn is_color_renderable(format: TextureFormat, features: Features) -> bool {
    format.has_color_aspect()
        && !format.is_depth_stencil_format()
        && !format.is_compressed()
        && !format.is_multi_planar_format()
        && format
            .guaranteed_format_features(features)
            .allowed_usages
            .contains(TextureUsages::RENDER_ATTACHMENT)
}

/// Device limits and features checked when opening a render pass.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RenderPassLimits {
    pub(crate) max_color_attachments: usize,
    pub(crate) max_color_attachment_bytes_per_sample: u32,
    pub(crate) device_features: Features,
}

/// Attachment metadata extracted from a texture view for render-pass validation.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AttachmentViewInfo {
    pub(crate) format: TextureFormat,
    pub(crate) aspect: TextureAspect,
    pub(crate) dimension: TextureViewDimension,
    pub(crate) sample_count: u32,
    pub(crate) usage: TextureUsages,
    pub(crate) mip_level_count: u32,
    pub(crate) array_layer_count: u32,
    /// View extent at `base_mip_level` (`depth_or_array_layers` is mip depth for 3D views, else 1).
    pub(crate) mip_extent: Extent3d,
    pub(crate) same_device: bool,
    /// Backing compact wide-color format (`BGR10_XR` / `BGR10_XR_sRGB`), if any.
    pub(crate) compact_format: Option<CompactWideColorFormat>,
    /// Whether the underlying parent texture uses a combined depth-stencil format (catches
    /// aspect-specific view formats such as `Stencil8`/`Depth32Float`/`Depth24Plus` backed by
    /// `Depth32Float_Stencil8` or non-renderable `X32_Stencil8`).
    pub(crate) parent_is_combined_depth_stencil: bool,
}

/// Color attachment inputs checked before opening a render pass.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ColorAttachmentCheck {
    pub(crate) view: AttachmentViewInfo,
    pub(crate) depth_slice: Option<u32>,
    pub(crate) resolve_target: Option<AttachmentViewInfo>,
}

/// Depth-stencil attachment inputs checked before opening a render pass.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DepthStencilAttachmentCheck {
    pub(crate) view: AttachmentViewInfo,
    pub(crate) depth_ops: Option<Operations<f32>>,
    pub(crate) stencil_ops: Option<Operations<u32>>,
}

#[cold]
#[inline(never)]
fn fail(label: Option<&str>, args: fmt::Arguments<'_>) -> Result<(), String> {
    Err(format!("{}: {args}", label.unwrap_or("render pass")))
}

fn check_extent(
    label: Option<&str>,
    role: fmt::Arguments<'_>,
    extent: Extent3d,
    expected: &mut Option<(u32, u32)>,
) -> Result<(u32, u32), String> {
    let size = (extent.width, extent.height);
    if size.0 == 0 || size.1 == 0 {
        fail(label, format_args!("{role} has zero extent {}x{}", size.0, size.1))?;
    }
    match *expected {
        Some(prev) if prev != size => {
            fail(
                label,
                format_args!(
                    "{role} extent {}x{} does not match pass extent {}x{}",
                    size.0, size.1, prev.0, prev.1
                ),
            )?;
        }
        None => *expected = Some(size),
        Some(_) => {}
    }
    Ok(size)
}

fn check_sample_count(
    label: Option<&str>,
    role: fmt::Arguments<'_>,
    sample_count: u32,
    expected: &mut Option<u32>,
) -> Result<(), String> {
    if sample_count == 0 {
        return fail(label, format_args!("{role} sample_count must be > 0"));
    }
    match *expected {
        Some(prev) if prev != sample_count => fail(
            label,
            format_args!("{role} sample_count {sample_count} does not match pass sample_count {prev}"),
        ),
        None => {
            *expected = Some(sample_count);
            Ok(())
        }
        Some(_) => Ok(()),
    }
}

fn check_color_attachment(
    label: Option<&str>,
    index: usize,
    att: &ColorAttachmentCheck,
    limits: RenderPassLimits,
    expected_extent: &mut Option<(u32, u32)>,
    expected_samples: &mut Option<u32>,
    total_color_bytes: &mut u32,
) -> Result<(), String> {
    let view = att.view;
    if !view.same_device {
        return fail(label, format_args!("color attachment {index} belongs to a different device"));
    }
    if !view.usage.contains(TextureUsages::RENDER_ATTACHMENT) {
        return fail(label, format_args!("color attachment {index} lacks RENDER_ATTACHMENT usage"));
    }
    if view.mip_level_count != 1 {
        return fail(
            label,
            format_args!(
                "color attachment {index} must have exactly 1 mip level (got {})",
                view.mip_level_count
            ),
        );
    }
    if view.array_layer_count != 1 {
        return fail(
            label,
            format_args!(
                "color attachment {index} must have exactly 1 array layer (got {})",
                view.array_layer_count
            ),
        );
    }
    if view.aspect != TextureAspect::All {
        return fail(
            label,
            format_args!("color attachment {index} aspect {:?} must be All", view.aspect),
        );
    }
    match view.dimension {
        TextureViewDimension::D2 | TextureViewDimension::D2Array => {
            if att.depth_slice.is_some() {
                return fail(
                    label,
                    format_args!(
                        "color attachment {index} specifies depth_slice on a {:?} texture view",
                        view.dimension
                    ),
                );
            }
        }
        TextureViewDimension::D3 => match att.depth_slice {
            None => {
                return fail(
                    label,
                    format_args!("color attachment {index} is a 3D texture view and requires depth_slice"),
                );
            }
            Some(slice) if slice >= view.mip_extent.depth_or_array_layers => {
                return fail(
                    label,
                    format_args!(
                        "color attachment {index} depth_slice {slice} is out of bounds for 3D mip depth {}",
                        view.mip_extent.depth_or_array_layers
                    ),
                );
            }
            Some(_) => {}
        },
        other => {
            return fail(
                label,
                format_args!(
                    "color attachment {index} has unsupported view dimension {other:?} (expected D2, D2Array, or D3)"
                ),
            );
        }
    }
    if !is_color_renderable(view.format, limits.device_features) {
        return fail(
            label,
            format_args!(
                "color attachment {index} format {:?} is not a color-renderable format",
                view.format
            ),
        );
    }
    if let (Some(align), Some(cost)) = (
        view.format.target_component_alignment(),
        view.format.target_pixel_byte_cost(),
    ) {
        *total_color_bytes = total_color_bytes.next_multiple_of(align).saturating_add(cost);
    }
    let ext = check_extent(
        label,
        format_args!("color attachment {index}"),
        view.mip_extent,
        expected_extent,
    )?;
    check_sample_count(
        label,
        format_args!("color attachment {index}"),
        view.sample_count,
        expected_samples,
    )?;

    if let Some(res) = att.resolve_target {
        check_resolve_target(label, index, view, res, ext, limits.device_features)?;
    }
    Ok(())
}

fn check_resolve_target(
    label: Option<&str>,
    index: usize,
    color: AttachmentViewInfo,
    res: AttachmentViewInfo,
    color_ext: (u32, u32),
    features: Features,
) -> Result<(), String> {
    if !res.same_device {
        return fail(
            label,
            format_args!("color attachment {index} resolve_target belongs to a different device"),
        );
    }
    if !res.usage.contains(TextureUsages::RENDER_ATTACHMENT) {
        return fail(
            label,
            format_args!("color attachment {index} resolve_target lacks RENDER_ATTACHMENT usage"),
        );
    }
    if !matches!(color.dimension, TextureViewDimension::D2 | TextureViewDimension::D2Array) {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target requires a D2 or D2Array color attachment (got {:?})",
                color.dimension
            ),
        );
    }
    if !matches!(res.dimension, TextureViewDimension::D2 | TextureViewDimension::D2Array) {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target must be a D2 or D2Array texture view (got {:?})",
                res.dimension
            ),
        );
    }
    if res.mip_level_count != 1 {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target must have exactly 1 mip level (got {})",
                res.mip_level_count
            ),
        );
    }
    if res.array_layer_count != 1 {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target must have exactly 1 array layer (got {})",
                res.array_layer_count
            ),
        );
    }
    if res.aspect != TextureAspect::All {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target aspect {:?} must be All",
                res.aspect
            ),
        );
    }
    if color.sample_count <= 1 {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target requires a multisampled color attachment (sample_count > 1)"
            ),
        );
    }
    if res.sample_count != 1 {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target must have sample_count == 1 (got {})",
                res.sample_count
            ),
        );
    }
    if res.format != color.format || res.compact_format != color.compact_format {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target format {:?} does not match color attachment format {:?}",
                res.format, color.format
            ),
        );
    }
    if !color
        .format
        .guaranteed_format_features(features)
        .flags
        .contains(TextureFormatFeatureFlags::MULTISAMPLE_RESOLVE)
    {
        return fail(
            label,
            format_args!(
                "color attachment {index} format {:?} does not support multisample resolve",
                color.format
            ),
        );
    }
    let res_ext = (res.mip_extent.width, res.mip_extent.height);
    if res_ext != color_ext {
        return fail(
            label,
            format_args!(
                "color attachment {index} resolve_target extent {}x{} does not match color attachment extent {}x{}",
                res_ext.0, res_ext.1, color_ext.0, color_ext.1
            ),
        );
    }
    Ok(())
}

fn check_depth_stencil_attachment(
    label: Option<&str>,
    ds: &DepthStencilAttachmentCheck,
    limits: RenderPassLimits,
    expected_extent: &mut Option<(u32, u32)>,
    expected_samples: &mut Option<u32>,
) -> Result<(), String> {
    let view = ds.view;
    if !view.same_device {
        return fail(label, format_args!("depth-stencil attachment belongs to a different device"));
    }
    if !view.usage.contains(TextureUsages::RENDER_ATTACHMENT) {
        return fail(label, format_args!("depth-stencil attachment lacks RENDER_ATTACHMENT usage"));
    }
    if !matches!(view.dimension, TextureViewDimension::D2 | TextureViewDimension::D2Array) {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment must be a D2 or D2Array texture view (got {:?})",
                view.dimension
            ),
        );
    }
    if view.mip_level_count != 1 {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment must have exactly 1 mip level (got {})",
                view.mip_level_count
            ),
        );
    }
    if view.array_layer_count != 1 {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment must have exactly 1 array layer (got {})",
                view.array_layer_count
            ),
        );
    }
    if !view.format.is_depth_stencil_format() {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment format {:?} is not a depth-stencil format",
                view.format
            ),
        );
    }
    if !view
        .format
        .guaranteed_format_features(limits.device_features)
        .allowed_usages
        .contains(TextureUsages::RENDER_ATTACHMENT)
    {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment format {:?} is not supported by enabled device features",
                view.format
            ),
        );
    }
    let is_combined =
        view.format.is_combined_depth_stencil_format() || view.parent_is_combined_depth_stencil;
    let aspect_ok = if is_combined {
        view.aspect == TextureAspect::All && view.format.is_combined_depth_stencil_format()
    } else if view.format.has_depth_aspect() {
        matches!(view.aspect, TextureAspect::All | TextureAspect::DepthOnly)
    } else {
        matches!(view.aspect, TextureAspect::All | TextureAspect::StencilOnly)
    };
    if !aspect_ok {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment aspect {:?} is invalid for format {:?}",
                view.aspect, view.format
            ),
        );
    }
    if ds.depth_ops.is_some() && !view.format.has_depth_aspect() {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment specifies depth_ops for stencil-only format {:?}",
                view.format
            ),
        );
    }
    if ds.stencil_ops.is_some() && !view.format.has_stencil_aspect() {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment specifies stencil_ops for depth-only format {:?}",
                view.format
            ),
        );
    }
    if let Some(ops) = ds.depth_ops
        && let LoadOp::Clear(value) = ops.load
        && !(0.0..=1.0).contains(&value)
    {
        return fail(
            label,
            format_args!(
                "depth-stencil attachment depth clear value {value} must be within 0.0..=1.0"
            ),
        );
    }
    let _ = check_extent(
        label,
        format_args!("depth-stencil attachment"),
        view.mip_extent,
        expected_extent,
    )?;
    check_sample_count(
        label,
        format_args!("depth-stencil attachment"),
        view.sample_count,
        expected_samples,
    )?;
    Ok(())
}

/// Validates all WebGPU/Metal render-pass attachment invariants before configuring
/// `MTLRenderPassDescriptor` or opening `MTLRenderCommandEncoder`.
pub(crate) fn validate_render_pass_attachments(
    label: Option<&str>,
    limits: RenderPassLimits,
    color_attachments: &[Option<ColorAttachmentCheck>],
    depth_stencil_attachment: Option<DepthStencilAttachmentCheck>,
    multiview_mask: Option<NonZeroU32>,
) -> Result<(), String> {
    if color_attachments.len() > limits.max_color_attachments {
        return fail(
            label,
            format_args!(
                "more than {} color attachments (got {})",
                limits.max_color_attachments,
                color_attachments.len()
            ),
        );
    }
    if multiview_mask.is_some() && !limits.device_features.contains(Features::MULTIVIEW) {
        return fail(label, format_args!("multiview_mask requires Features::MULTIVIEW"));
    }

    let mut has_any = false;
    let mut expected_extent = None;
    let mut expected_samples = None;
    let mut total_color_bytes = 0u32;

    for (index, slot) in color_attachments.iter().enumerate() {
        let Some(att) = slot else { continue };
        has_any = true;
        check_color_attachment(
            label,
            index,
            att,
            limits,
            &mut expected_extent,
            &mut expected_samples,
            &mut total_color_bytes,
        )?;
    }

    if total_color_bytes > limits.max_color_attachment_bytes_per_sample {
        return fail(
            label,
            format_args!(
                "color attachments require {total_color_bytes} bytes per sample, exceeding device limit {}",
                limits.max_color_attachment_bytes_per_sample
            ),
        );
    }

    if let Some(ds) = depth_stencil_attachment.as_ref() {
        has_any = true;
        check_depth_stencil_attachment(
            label,
            ds,
            limits,
            &mut expected_extent,
            &mut expected_samples,
        )?;
    }

    if !has_any {
        return fail(label, format_args!("render pass requires at least one color or depth-stencil attachment"));
    }

    Ok(())
}

#[cfg(test)]
#[path = "render_pass_check_tests.rs"]
mod tests;
