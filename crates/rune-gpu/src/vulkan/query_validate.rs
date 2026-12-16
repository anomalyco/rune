//! Pure, GPU-free validation helpers for Vulkan clear, query, scissor, buffer-binding,
//! indirect-command, push-constant, and render-pass attachment calls.

#![forbid(unsafe_code)]

use core::ops::Range;
use std::sync::Arc;

use crate::types::{
    BufferUsages, COPY_BUFFER_ALIGNMENT, IMMEDIATE_DATA_ALIGNMENT, ImageSubresourceRange,
    IndexFormat, TextureFormat, TextureUsages,
};

use crate::vulkan::descriptors::VulkanTextureView;
use crate::vulkan::device::VulkanDeviceShared;
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanError, check_same_device, texture_aspect_flags, validate_buffer_span};

fn check_subresource_count(
    base: u32,
    count: Option<u32>,
    total: u32,
    msg: &'static str,
) -> Result<u32, VulkanError> {
    let resolved = match count {
        Some(0) if base <= total => Some(0),
        Some(n) if n > 0 && base.checked_add(n).is_some_and(|end| end <= total) => Some(n),
        None if base < total => Some(total - base),
        _ => None,
    };
    resolved.ok_or(VulkanError::InvalidArgument(msg))
}

/// Validates `clear_texture` format, sample count, usage, aspect, and subresource bounds.
///
/// Owned textures unconditionally include `TRANSFER_DST` at `vkCreateImage` time, whereas external
/// and swapchain textures require explicit `TextureUsages::COPY_DST`. Returns `Ok(None)` when the
/// validated mip or layer count is zero.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_clear_texture(
    format: TextureFormat,
    sample_count: u32,
    usage: TextureUsages,
    is_owned: bool,
    mip_level_count: u32,
    array_layer_count: u32,
    range: &ImageSubresourceRange,
) -> Result<Option<vk::ImageSubresourceRange>, VulkanError> {
    if format.is_compressed() {
        return Err(VulkanError::InvalidArgument(
            "clear_texture does not support compressed texture formats",
        ));
    }
    if format.is_multi_planar_format() {
        return Err(VulkanError::InvalidArgument(
            "clear_texture does not support multi-planar texture formats",
        ));
    }
    if sample_count != 1 {
        return Err(VulkanError::InvalidArgument(
            "clear_texture requires a single-sampled texture",
        ));
    }
    if !is_owned && !usage.contains(TextureUsages::COPY_DST) {
        return Err(VulkanError::InvalidArgument(
            "clear_texture external or swapchain texture lacks COPY_DST usage",
        ));
    }
    if format.aspect_specific_format(range.aspect).is_none() {
        return Err(VulkanError::InvalidArgument(
            "clear_texture aspect is invalid for texture format",
        ));
    }
    let mip_count = check_subresource_count(
        range.base_mip_level,
        range.mip_level_count,
        mip_level_count,
        "clear_texture mip range out of bounds",
    )?;
    let layer_count = check_subresource_count(
        range.base_array_layer,
        range.array_layer_count,
        array_layer_count,
        "clear_texture array layer range out of bounds",
    )?;
    if mip_count == 0 || layer_count == 0 {
        return Ok(None);
    }
    Ok(Some(vk::ImageSubresourceRange {
        aspect_mask: texture_aspect_flags(format, range.aspect),
        base_mip_level: range.base_mip_level,
        level_count: mip_count,
        base_array_layer: range.base_array_layer,
        layer_count,
    }))
}

/// Validates `range` against `pool_count` before computing its length, rejecting inverted
/// (`start > end`) and out-of-bounds empty (`pool_count + 1..pool_count + 1`) ranges.
pub(crate) fn validate_query_range(
    range: &Range<u32>,
    pool_count: u32,
) -> Result<u32, VulkanError> {
    if range.start > range.end || range.end > pool_count {
        return Err(VulkanError::InvalidArgument("query range inverted or out of bounds"));
    }
    Ok(range.end - range.start)
}

/// Validates a render-pass scissor rectangle against `i32` overflow (`VUID-00595`/`00596`/`00597`)
/// and the active render pass attachment extent.
pub(crate) fn validate_scissor_rect(
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    pass_extent: (u32, u32),
) -> Result<vk::Rect2D, VulkanError> {
    let ox = i32::try_from(x)
        .map_err(|_| VulkanError::InvalidArgument("scissor rect x offset exceeds i32::MAX"))?;
    let oy = i32::try_from(y)
        .map_err(|_| VulkanError::InvalidArgument("scissor rect y offset exceeds i32::MAX"))?;
    let right = x
        .checked_add(width)
        .filter(|&v| i32::try_from(v).is_ok())
        .ok_or(VulkanError::InvalidArgument("scissor rect x + width overflows i32"))?;
    let bottom = y
        .checked_add(height)
        .filter(|&v| i32::try_from(v).is_ok())
        .ok_or(VulkanError::InvalidArgument("scissor rect y + height overflows i32"))?;
    if right > pass_extent.0 || bottom > pass_extent.1 {
        return Err(VulkanError::InvalidArgument(
            "scissor rect exceeds active render pass attachment extent",
        ));
    }
    Ok(vk::Rect2D {
        offset: vk::Offset2D { x: ox, y: oy },
        extent: vk::Extent2D { width, height },
    })
}

/// Validates usage flags, distinctness, 4-byte alignment, and bounds for `copy_buffer_to_buffer`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn validate_copy_buffer_to_buffer(
    src_usage: BufferUsages,
    src_size: u64,
    src_offset: u64,
    dst_usage: BufferUsages,
    dst_size: u64,
    dst_offset: u64,
    size: u64,
    same_buf: bool,
) -> Result<(), VulkanError> {
    if !src_usage.contains(BufferUsages::COPY_SRC) {
        return Err(VulkanError::InvalidArgument(
            "copy_buffer_to_buffer source lacks COPY_SRC",
        ));
    }
    if !dst_usage.contains(BufferUsages::COPY_DST) {
        return Err(VulkanError::InvalidArgument(
            "copy_buffer_to_buffer destination lacks COPY_DST",
        ));
    }
    if same_buf {
        return Err(VulkanError::InvalidArgument(
            "copy_buffer_to_buffer source and destination must be distinct buffers",
        ));
    }
    if !src_offset.is_multiple_of(COPY_BUFFER_ALIGNMENT)
        || !dst_offset.is_multiple_of(COPY_BUFFER_ALIGNMENT)
        || !size.is_multiple_of(COPY_BUFFER_ALIGNMENT)
    {
        return Err(VulkanError::InvalidArgument(
            "copy_buffer_to_buffer offsets and size must be 4-byte aligned",
        ));
    }
    validate_buffer_span(src_size, src_offset, size)?;
    validate_buffer_span(dst_size, dst_offset, size)
}

/// Validates that a `clear_buffer` destination was created with `BufferUsages::COPY_DST`.
pub(crate) fn validate_clear_buffer_usage(usage: BufferUsages) -> Result<(), VulkanError> {
    if !usage.contains(BufferUsages::COPY_DST) {
        return Err(VulkanError::InvalidArgument("clear_buffer destination lacks COPY_DST"));
    }
    Ok(())
}

/// Validates vertex buffer slot (`VUID-vkCmdBindVertexBuffers-firstBinding-00624`),
/// usage (`BufferUsages::VERTEX`), and strict binding offset bounds
/// (`VUID-vkCmdBindVertexBuffers-pOffsets-00626`: `offset < size`).
pub(crate) fn validate_vertex_buffer(
    slot: u32,
    max_vertex_buffers: u32,
    usage: BufferUsages,
    size: u64,
    offset: u64,
) -> Result<(), VulkanError> {
    if slot >= max_vertex_buffers {
        return Err(VulkanError::InvalidArgument("vertex buffer slot out of bounds"));
    }
    if !usage.contains(BufferUsages::VERTEX) {
        return Err(VulkanError::InvalidArgument("vertex buffer lacks VERTEX usage"));
    }
    if offset >= size {
        return Err(VulkanError::InvalidArgument("vertex buffer offset out of bounds"));
    }
    Ok(())
}

/// Validates index buffer usage (`BufferUsages::INDEX`), 2/4-byte format alignment, and strict
/// binding offset bounds (`VUID-vkCmdBindIndexBuffer-offset-08782`: `offset < size`).
pub(crate) fn validate_index_buffer(
    usage: BufferUsages,
    size: u64,
    offset: u64,
    format: IndexFormat,
) -> Result<(), VulkanError> {
    if !usage.contains(BufferUsages::INDEX) {
        return Err(VulkanError::InvalidArgument("index buffer lacks INDEX usage"));
    }
    let align = u64::from(format.byte_size());
    if !offset.is_multiple_of(align) {
        return Err(VulkanError::InvalidArgument(
            "index buffer offset is not aligned to index format size",
        ));
    }
    if offset >= size {
        return Err(VulkanError::InvalidArgument("index buffer offset out of bounds"));
    }
    Ok(())
}

/// Validates indirect command buffer usage (`BufferUsages::INDIRECT`), 4-byte alignment, and span.
pub(crate) fn validate_indirect_buffer(
    usage: BufferUsages,
    size: u64,
    offset: u64,
    command_bytes: u64,
) -> Result<(), VulkanError> {
    if !usage.contains(BufferUsages::INDIRECT) {
        return Err(VulkanError::InvalidArgument("indirect buffer lacks INDIRECT usage"));
    }
    if !offset.is_multiple_of(4) {
        return Err(VulkanError::InvalidArgument(
            "indirect buffer offset must be 4-byte aligned",
        ));
    }
    validate_buffer_span(size, offset, command_bytes)
}

/// Validates a `vkCmdPushConstants` update `[offset..offset + size)` and resolves the exact
/// `ShaderStageFlags` covering every 4-byte word in the range (`VUID-01795` and `VUID-01796`).
///
/// Rejects misaligned offsets/sizes, ranges exceeding the layout or `max_immediate_size`,
/// uncovered gaps, and updates spanning words whose covering stage masks differ. Returns `Ok(None)`
/// for a validated zero-length update so callers skip `vkCmdPushConstants`.
pub(crate) fn resolve_push_constant_stages(
    ranges: &[vk::PushConstantRange],
    offset: u32,
    size: u32,
    max_immediate_size: u32,
) -> Result<Option<vk::ShaderStageFlags>, VulkanError> {
    if !offset.is_multiple_of(IMMEDIATE_DATA_ALIGNMENT)
        || !size.is_multiple_of(IMMEDIATE_DATA_ALIGNMENT)
    {
        return Err(VulkanError::InvalidArgument(
            "set_immediates offset and size must be 4-byte aligned",
        ));
    }
    let mut declared_end = 0u64;
    for r in ranges {
        if r.size > 0 && !r.stage_flags.is_empty() {
            declared_end = declared_end.max(u64::from(r.offset) + u64::from(r.size));
        }
    }
    if declared_end == 0 {
        return Err(VulkanError::InvalidArgument(
            "bound pipeline layout declares no immediate/push-constant range",
        ));
    }
    let Some(end) = offset.checked_add(size) else {
        return Err(VulkanError::InvalidArgument(
            "set_immediates range exceeds declared push-constant size or device max_immediate_size",
        ));
    };
    let limit = declared_end.min(u64::from(max_immediate_size));
    if u64::from(end) > limit {
        return Err(VulkanError::InvalidArgument(
            "set_immediates range exceeds declared push-constant size or device max_immediate_size",
        ));
    }
    let end_u64 = u64::from(end);
    let mut expected: Option<vk::ShaderStageFlags> = None;
    let mut cursor = offset;
    while cursor < end {
        let c = u64::from(cursor);
        let mut covered = vk::ShaderStageFlags::empty();
        let mut next = end;
        for r in ranges {
            if r.size == 0 {
                continue;
            }
            let r_start = u64::from(r.offset);
            let r_end = r_start + u64::from(r.size);
            if r_start <= c && c < r_end {
                covered |= r.stage_flags;
                next = next.min(r_end.min(end_u64) as u32);
            } else if r_start > c {
                next = next.min(r_start.min(end_u64) as u32);
            }
        }
        if covered.is_empty() {
            return Err(VulkanError::InvalidArgument(
                "set_immediates range is not fully covered by declared push-constant ranges",
            ));
        }
        if let Some(prev) = expected {
            if prev != covered {
                return Err(VulkanError::InvalidArgument(
                    "set_immediates range spans push-constant ranges with different shader stages",
                ));
            }
        } else {
            expected = Some(covered);
        }
        cursor = next;
    }
    Ok(expected)
}

/// Validates that a render-pass attachment view belongs to `shared` and has `RENDER_ATTACHMENT`.
pub(crate) fn check_attachment_view(
    shared: &Arc<VulkanDeviceShared>,
    view: &VulkanTextureView,
) -> Result<(), VulkanError> {
    check_same_device(shared, &view.inner.shared)?;
    if !view.usage().contains(TextureUsages::RENDER_ATTACHMENT) {
        return Err(VulkanError::InvalidArgument(
            "render pass attachment view lacks RENDER_ATTACHMENT usage",
        ));
    }
    Ok(())
}
