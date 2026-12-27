//! Pure, cross-platform bounds validation and slot mapping for Metal render pipelines.
//!
//! Kept free of `rune-objc` types so the color-attachment, vertex-buffer, and vertex-attribute
//! bounds checks compile and unit-test on every host target without Metal.

#![forbid(unsafe_code)]
#![cfg_attr(not(all(target_vendor = "apple", feature = "metal-backend")), allow(dead_code))]

/// Metal's buffer slots per stage (`0..31`), matching `MTLVertexBufferLayoutDescriptorArray`
/// and `MTLVertexAttributeDescriptorArray` capacity; vertex buffers count down from `30`.
pub(crate) const MAX_BUFFERS: usize = 31;

/// Metal's maximum color attachment descriptor slots (`0..8`), matching
/// `MTLRenderPipelineColorAttachmentDescriptorArray` and
/// `MTLRenderPassColorAttachmentDescriptorArray`.
pub(crate) const MAX_COLOR_ATTACHMENTS: usize = 8;

#[cold]
#[inline(never)]
fn bounds_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Maps WebGPU vertex buffer slot `index` (`0..MAX_BUFFERS`) to Metal's top-down vertex buffer
/// index (`MAX_BUFFERS - 1 - index`), returning `None` when `index >= MAX_BUFFERS`.
#[inline]
pub(crate) const fn try_vertex_slot(index: u32) -> Option<usize> {
    if index < MAX_BUFFERS as u32 {
        (MAX_BUFFERS - 1).checked_sub(index as usize)
    } else {
        None
    }
}

/// Validates Metal's fixed-size descriptor array bounds for a render pipeline before indexing
/// Objective-C `MTLRenderPipelineDescriptor` / `MTLVertexDescriptor` arrays:
///
/// - `color_target_count <= max_color_attachments.min(MAX_COLOR_ATTACHMENTS)` (`<= 8`)
/// - `vertex_buffers.len() <= MAX_BUFFERS` (`<= 31`)
/// - every vertex attribute's `shader_location < MAX_BUFFERS as u32` (`< 31`)
pub(crate) fn validate_render_pipeline_bounds(
    label: &str,
    color_target_count: usize,
    max_color_attachments: usize,
    vertex_buffers: &[Option<crate::types::VertexBufferLayout<'_>>],
) -> Result<(), String> {
    let max_targets = max_color_attachments.min(MAX_COLOR_ATTACHMENTS);
    if color_target_count > max_targets {
        return Err(bounds_err(format_args!(
            "{label}: render pipeline has {color_target_count} color targets (maximum {max_targets})"
        )));
    }
    if vertex_buffers.len() > MAX_BUFFERS {
        return Err(bounds_err(format_args!(
            "{label}: render pipeline has {} vertex buffers (maximum {MAX_BUFFERS})",
            vertex_buffers.len()
        )));
    }
    for (slot_idx, slot) in vertex_buffers.iter().enumerate() {
        let Some(vb) = slot.as_ref() else { continue };
        for attr in vb.attributes {
            if attr.shader_location >= MAX_BUFFERS as u32 {
                return Err(bounds_err(format_args!(
                    "{label}: vertex buffer slot {slot_idx} attribute shader_location {} exceeds maximum {}",
                    attr.shader_location,
                    MAX_BUFFERS - 1,
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "pipeline_check_tests.rs"]
mod tests;
