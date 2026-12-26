//! Pure-Rust pass validation helpers for Metal render and compute passes: cross-device pipeline
//! ownership checks and render-pipeline to render-pass attachment compatibility checks.
//!
//! Buffer-binding, dynamic-offset, and argument-table slot checks live in [`crate::bind_check`].

#![forbid(unsafe_code)]

use core::num::NonZeroU32;

use crate::types::TextureFormat;

/// Maximum color attachments tracked inline (matching WebGPU core and Metal).
pub(crate) const MAX_COLOR_ATTACHMENTS: usize = 8;

/// Attachment compatibility signature shared by Metal render passes and render pipelines.
///
/// Unused trailing color slots are `None` so passes and pipelines with different slice lengths
/// that only differ in trailing `None` entries compare identically (matching WebGPU §13.2.1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PassSignature {
    pub(crate) colors: [Option<TextureFormat>; MAX_COLOR_ATTACHMENTS],
    pub(crate) depth_stencil: Option<TextureFormat>,
    pub(crate) sample_count: u32,
    pub(crate) multiview: Option<NonZeroU32>,
    pub(crate) depth_read_only: bool,
    pub(crate) stencil_read_only: bool,
}

#[cold]
#[inline(never)]
fn check_err(args: core::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Validates that a render pipeline belongs to the pass's device (used for failed/invalid pipeline
/// handles whose `PipelineRaw` is absent).
pub(crate) fn validate_render_pipeline_device(
    pass_device_id: usize,
    pipeline_device_id: usize,
) -> Result<(), String> {
    if pipeline_device_id != pass_device_id {
        return Err(check_err(format_args!(
            "RenderPass::set_pipeline: render pipeline belongs to a different device"
        )));
    }
    Ok(())
}

/// Validates that a compute pipeline belongs to the pass's device.
pub(crate) fn validate_compute_pipeline_device(
    pass_device_id: usize,
    pipeline_device_id: usize,
) -> Result<(), String> {
    if pipeline_device_id != pass_device_id {
        return Err(check_err(format_args!(
            "ComputePass::set_pipeline: compute pipeline belongs to a different device"
        )));
    }
    Ok(())
}

/// Validates render-pipeline device ownership, color/depth-stencil attachment formats, sample
/// count, multiview mask, and read-only depth/stencil compatibility against an active render pass.
pub(crate) fn validate_render_pipeline_for_pass(
    pass_device_id: usize,
    pass: &PassSignature,
    pipeline_device_id: usize,
    pipeline: &PassSignature,
    writes_depth: bool,
    writes_stencil: bool,
) -> Result<(), String> {
    validate_render_pipeline_device(pass_device_id, pipeline_device_id)?;
    for i in 0..MAX_COLOR_ATTACHMENTS {
        if pass.colors[i] != pipeline.colors[i] {
            return Err(check_err(format_args!(
                "RenderPass::set_pipeline: color attachment {i} format {:?} does not match render pass format {:?}",
                pipeline.colors[i], pass.colors[i],
            )));
        }
    }
    if pass.depth_stencil != pipeline.depth_stencil {
        return Err(check_err(format_args!(
            "RenderPass::set_pipeline: depth-stencil format {:?} does not match render pass format {:?}",
            pipeline.depth_stencil, pass.depth_stencil,
        )));
    }
    if pass.sample_count != pipeline.sample_count {
        return Err(check_err(format_args!(
            "RenderPass::set_pipeline: sample_count {} does not match render pass sample_count {}",
            pipeline.sample_count, pass.sample_count,
        )));
    }
    if pass.multiview != pipeline.multiview {
        return Err(check_err(format_args!(
            "RenderPass::set_pipeline: multiview {:?} does not match render pass multiview {:?}",
            pipeline.multiview, pass.multiview,
        )));
    }
    if pass.depth_stencil.is_some() {
        if pass.depth_read_only && writes_depth {
            return Err(check_err(format_args!(
                "RenderPass::set_pipeline: pipeline writes depth, but render pass depth attachment is read-only"
            )));
        }
        if pass.stencil_read_only && writes_stencil {
            return Err(check_err(format_args!(
                "RenderPass::set_pipeline: pipeline writes stencil, but render pass stencil attachment is read-only"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "pass_check_tests.rs"]
mod tests;
