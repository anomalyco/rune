//! Pure-Rust pass validation helpers for Metal render and compute passes: dynamic buffer offset
//! count/alignment/bounds checks, cross-device bind-group and pipeline ownership checks, and
//! render-pipeline to render-pass attachment compatibility checks.

#![forbid(unsafe_code)]

use core::num::NonZeroU32;

use crate::types::TextureFormat;

/// Minimum uniform and storage buffer offset alignment advertised by Metal / WebGPU defaults.
pub(crate) const MIN_METAL_BUFFER_OFFSET_ALIGNMENT: u32 = 256;

/// Maximum color attachments tracked inline (matching WebGPU core and Metal).
pub(crate) const MAX_COLOR_ATTACHMENTS: usize = 8;

/// Metadata for one dynamic uniform/storage buffer binding inside a Metal `GroupRaw`,
/// stored in ascending `binding` order matching WebGPU `set_bind_group` dynamic offset order
/// (mirroring `vulkan::pass_state::DynamicBufferBinding`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DynamicBufferBinding {
    pub(crate) binding: u32,
    pub(crate) is_storage: bool,
    pub(crate) base_offset: u64,
    pub(crate) bound_size: u64,
    pub(crate) buffer_size: u64,
}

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

/// Validates a buffer binding's offset alignment, bounds, non-zero size, and `min_binding_size`
/// at bind-group creation time (matching WebGPU `GPUDevice.createBindGroup` and
/// `vulkan::descriptors::bind_group`), returning the resolved bound byte length.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_buffer_binding(
    label: &str,
    binding: u32,
    is_storage: bool,
    offset: u64,
    size: Option<u64>,
    buffer_size: u64,
    min_binding_size: Option<u64>,
    min_uniform_align: u32,
    min_storage_align: u32,
) -> Result<u64, String> {
    let align = u64::from(if is_storage {
        min_storage_align
    } else {
        min_uniform_align
    })
    .max(1);
    if !offset.is_multiple_of(align) {
        return Err(check_err(format_args!(
            "{label}: buffer binding {binding} offset {offset} is not a multiple of {align} bytes",
        )));
    }
    if offset >= buffer_size {
        return Err(check_err(format_args!(
            "{label}: buffer binding {binding} offset {offset} is out of bounds for buffer size {buffer_size}",
        )));
    }
    let bound_size = match size {
        Some(sz) => {
            if sz == 0 {
                return Err(check_err(format_args!(
                    "{label}: buffer binding {binding} size must be non-zero",
                )));
            }
            let end = offset.checked_add(sz).ok_or_else(|| {
                check_err(format_args!(
                    "{label}: buffer binding {binding} range {offset} + {sz} overflows",
                ))
            })?;
            if end > buffer_size {
                return Err(check_err(format_args!(
                    "{label}: buffer binding {binding} range {offset}..{end} exceeds buffer size {buffer_size}",
                )));
            }
            sz
        }
        None => buffer_size - offset,
    };
    if let Some(min_sz) = min_binding_size
        && bound_size < min_sz
    {
        return Err(check_err(format_args!(
            "{label}: buffer binding {binding} size {bound_size} is smaller than min_binding_size {min_sz}",
        )));
    }
    Ok(bound_size)
}

/// Validates that unbinding a bind group (`None`) carries no dynamic offsets.
pub(crate) fn validate_unbind_dynamic_offsets(dynamic_offsets: &[u32]) -> Result<(), String> {
    if dynamic_offsets.is_empty() {
        Ok(())
    } else {
        Err(check_err(format_args!(
            "set_bind_group: expected 0 dynamic offsets when unbinding a bind group, got {}",
            dynamic_offsets.len(),
        )))
    }
}

/// Validates dynamic offset count, alignment against device uniform/storage buffer offset
/// alignment limits, and `base_offset + dynamic_offset + bound_size <= buffer_size` without
/// integer overflow.
pub(crate) fn validate_dynamic_offsets(
    bindings: &[DynamicBufferBinding],
    dynamic_offsets: &[u32],
    min_uniform_align: u32,
    min_storage_align: u32,
) -> Result<(), String> {
    if dynamic_offsets.len() != bindings.len() {
        return Err(check_err(format_args!(
            "set_bind_group: bind group expects {} dynamic offsets, got {}",
            bindings.len(),
            dynamic_offsets.len(),
        )));
    }
    for (binding, &dyn_off) in bindings.iter().zip(dynamic_offsets) {
        let align = u64::from(if binding.is_storage {
            min_storage_align
        } else {
            min_uniform_align
        })
        .max(1);
        let dyn_u64 = u64::from(dyn_off);
        if !dyn_u64.is_multiple_of(align) {
            return Err(check_err(format_args!(
                "set_bind_group: dynamic offset {dyn_off} for binding {} is not a multiple of {align} bytes",
                binding.binding,
            )));
        }
        let effective = binding.base_offset.checked_add(dyn_u64).ok_or_else(|| {
            check_err(format_args!(
                "set_bind_group: offset {} + dynamic offset {dyn_off} for binding {} overflows",
                binding.base_offset, binding.binding,
            ))
        })?;
        if !effective.is_multiple_of(align) {
            return Err(check_err(format_args!(
                "set_bind_group: effective offset {effective} for binding {} is not a multiple of {align} bytes",
                binding.binding,
            )));
        }
        let end = effective.checked_add(binding.bound_size).ok_or_else(|| {
            check_err(format_args!(
                "set_bind_group: binding {} range {effective} + {} overflows",
                binding.binding, binding.bound_size,
            ))
        })?;
        if end > binding.buffer_size {
            return Err(check_err(format_args!(
                "set_bind_group: binding {} range {effective}..{end} exceeds buffer size {}",
                binding.binding, binding.buffer_size,
            )));
        }
        if usize::try_from(effective).is_err() {
            return Err(check_err(format_args!(
                "set_bind_group: binding {} offset {effective} exceeds platform pointer width",
                binding.binding,
            )));
        }
    }
    Ok(())
}

/// Validates bind-group device ownership and (for valid bind groups) dynamic buffer offsets.
///
/// Cross-device ownership is checked even when `group_invalid` is `true` so a foreign device's
/// invalid bind group still reports a cross-device error on the pass's device; for a same-device
/// already-invalid bind group, dynamic offset checks are skipped so creation errors are not
/// duplicated.
pub(crate) fn validate_bind_group_for_pass(
    pass_device_id: usize,
    group_device_id: usize,
    group_invalid: bool,
    dynamic_bindings: &[DynamicBufferBinding],
    dynamic_offsets: &[u32],
    min_uniform_align: u32,
    min_storage_align: u32,
) -> Result<(), String> {
    if group_device_id != pass_device_id {
        return Err(check_err(format_args!(
            "set_bind_group: bind group belongs to a different device"
        )));
    }
    if group_invalid {
        return Ok(());
    }
    validate_dynamic_offsets(
        dynamic_bindings,
        dynamic_offsets,
        min_uniform_align,
        min_storage_align,
    )
}

/// Defense-in-depth checked offset calculation before passing a bound buffer to Metal's
/// `setVertexBuffer:offset:atIndex:`, `setFragmentBuffer:offset:atIndex:`, or
/// `setBuffer:offset:atIndex:`.
#[inline]
pub(crate) fn checked_buffer_bind_offset(
    base_offset: u64,
    dyn_offset: u64,
    bound_size: u64,
    buffer_size: u64,
) -> Option<usize> {
    let effective = base_offset.checked_add(dyn_offset)?;
    let end = effective.checked_add(bound_size)?;
    if end > buffer_size {
        return None;
    }
    usize::try_from(effective).ok()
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
