//! Pure, GPU-free validation helpers for Vulkan clear, query, scissor, buffer-binding,
//! indirect-command, push-constant, and render-pass attachment calls.

#![forbid(unsafe_code)]

use core::ops::Range;
use std::sync::Arc;

use rune_alloc::SmallBuf;

use crate::types::{
    BufferUsages, COPY_BUFFER_ALIGNMENT, Extent3d, Features, IMMEDIATE_DATA_ALIGNMENT,
    ImageSubresourceRange, IndexFormat, QUERY_SET_MAX_QUERIES, QueryType, TextureFormat,
    TextureUsages,
};

use super::VulkanQuerySet;
use crate::vulkan::copy_check::CopyTextureMeta;
use crate::vulkan::descriptors::VulkanTextureView;
use crate::vulkan::sync::pending_init::is_full_attachment_clear;
use crate::vulkan::device::{VulkanDeviceShared, VulkanTexture};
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
/// Non-transient owned textures unconditionally include `TRANSFER_DST` at `vkCreateImage` time, whereas external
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
    if usage.contains(TextureUsages::TRANSIENT_ATTACHMENT) {
        return Err(VulkanError::InvalidArgument(
            "clear_texture does not support TRANSIENT_ATTACHMENT textures",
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

/// Validates query-set creation count (`1..=QUERY_SET_MAX_QUERIES`) and device timestamp support.
pub(crate) fn validate_query_set_desc(
    ty: QueryType,
    count: u32,
    features: Features,
) -> Result<vk::QueryType, VulkanError> {
    if count == 0 {
        return Err(VulkanError::InvalidArgument("query set count must be > 0"));
    }
    if count > QUERY_SET_MAX_QUERIES {
        return Err(VulkanError::InvalidArgument("query set count exceeds QUERY_SET_MAX_QUERIES"));
    }
    match ty {
        QueryType::Occlusion => Ok(vk::QueryType::OCCLUSION),
        QueryType::Timestamp => {
            if !features.contains(Features::TIMESTAMP_QUERY) {
                return Err(VulkanError::Unsupported(
                    "timestamp queries are not supported by this device",
                ));
            }
            Ok(vk::QueryType::TIMESTAMP)
        }
    }
}

/// Validates timestamp capability, query type, and index bounds for a single timestamp write.
pub(crate) fn validate_timestamp_write(
    ty: QueryType,
    count: u32,
    index: u32,
    features: Features,
) -> Result<(), VulkanError> {
    if !features.contains(Features::TIMESTAMP_QUERY) {
        return Err(VulkanError::Unsupported("timestamp queries are not supported by this device"));
    }
    if !matches!(ty, QueryType::Timestamp) {
        return Err(VulkanError::InvalidArgument(
            "write_timestamp requires a QueryType::Timestamp query set",
        ));
    }
    if index >= count {
        return Err(VulkanError::InvalidArgument("query_index out of bounds"));
    }
    Ok(())
}

/// Validates pass-boundary timestamp writes before any query commands are recorded.
pub(crate) fn validate_pass_timestamp_writes(
    ty: QueryType,
    count: u32,
    beginning: Option<u32>,
    end: Option<u32>,
    features: Features,
) -> Result<(), VulkanError> {
    if !features.contains(Features::TIMESTAMP_QUERY) {
        return Err(VulkanError::Unsupported("timestamp queries are not supported by this device"));
    }
    if !matches!(ty, QueryType::Timestamp) {
        return Err(VulkanError::InvalidArgument(
            "pass timestamp_writes requires a QueryType::Timestamp query set",
        ));
    }
    if beginning.is_some_and(|i| i >= count) {
        return Err(VulkanError::InvalidArgument("beginning_of_pass_write_index out of bounds"));
    }
    if end.is_some_and(|i| i >= count) {
        return Err(VulkanError::InvalidArgument("end_of_pass_write_index out of bounds"));
    }
    if let (Some(b), Some(e)) = (beginning, end) {
        if b == e {
            return Err(VulkanError::InvalidArgument(
                "beginning_of_pass_write_index and end_of_pass_write_index must differ",
            ));
        }
    }
    Ok(())
}

/// Validates that a render-pass occlusion query pool has `QueryType::Occlusion`.
pub(crate) fn validate_occlusion_query_set(ty: QueryType) -> Result<(), VulkanError> {
    if !matches!(ty, QueryType::Occlusion) {
        return Err(VulkanError::InvalidArgument(
            "render pass occlusion_query_set requires a QueryType::Occlusion query set",
        ));
    }
    Ok(())
}

/// Validates a pass `timestamp_writes` descriptor against `shared` and splits out begin/end targets.
pub(crate) fn resolve_pass_timestamps<'a>(
    shared: &Arc<VulkanDeviceShared>,
    ts: Option<(Option<&'a VulkanQuerySet>, Option<u32>, Option<u32>)>,
) -> Result<(Option<(&'a VulkanQuerySet, u32)>, Option<(VulkanQuerySet, u32)>), VulkanError> {
    let Some((raw_opt, begin, end)) = ts else { return Ok((None, None)) };
    let raw = raw_opt
        .ok_or(VulkanError::InvalidArgument("pass timestamp_writes query_set is invalid"))?;
    check_same_device(shared, &raw.inner.shared)?;
    validate_pass_timestamp_writes(raw.query_type(), raw.count(), begin, end, shared.features)?;
    Ok((begin.map(|i| (raw, i)), end.map(|i| (raw.clone(), i))))
}

/// Validates a render-pass `occlusion_query_set` descriptor against `shared` before reset or retain.
pub(crate) fn resolve_pass_occlusion(
    shared: &Arc<VulkanDeviceShared>,
    qs: Option<Option<&VulkanQuerySet>>,
) -> Result<Option<VulkanQuerySet>, VulkanError> {
    let Some(raw_opt) = qs else { return Ok(None) };
    let raw = raw_opt
        .ok_or(VulkanError::InvalidArgument("render pass occlusion_query_set is invalid"))?;
    check_same_device(shared, &raw.inner.shared)?;
    validate_occlusion_query_set(raw.query_type())?;
    Ok(Some(raw.clone()))
}

/// Validates that a render-pass attachment extent is non-zero and matches prior attachments.
pub(crate) fn check_attachment_extent(
    expected: &mut Option<(u32, u32)>,
    ext: Extent3d,
) -> Result<(), VulkanError> {
    let pair = (ext.width, ext.height);
    if pair.0 == 0 || pair.1 == 0 {
        return Err(VulkanError::InvalidArgument("render pass attachment has zero extent"));
    }
    if let Some(prev) = *expected {
        // P2-2: require all render-pass attachments to have matching extents.
        if prev != pair {
            return Err(VulkanError::InvalidArgument("mismatched render pass attachment extents"));
        }
    } else {
        *expected = Some(pair);
    }
    Ok(())
}

/// Validates that a color or depth-stencil attachment sample count is a valid Vulkan sample count
/// and matches prior attachments in the same render pass.
pub(crate) fn check_attachment_samples(
    expected: &mut Option<u32>,
    samples: u32,
) -> Result<(), VulkanError> {
    if crate::vulkan::try_sample_count_to_vk(samples).is_none() {
        return Err(VulkanError::InvalidArgument(
            "render pass attachment sample count must be 1, 2, 4, 8, or 16",
        ));
    }
    if let Some(prev) = *expected {
        if prev != samples {
            return Err(VulkanError::InvalidArgument(
                "mismatched render pass attachment sample counts",
            ));
        }
    } else {
        *expected = Some(samples);
    }
    Ok(())
}

/// Validates that a resolve target resolves a multisampled color attachment into a single-sampled
/// view with matching format and non-zero array layer count.
pub(crate) fn validate_resolve_target(
    color_format: TextureFormat,
    color_samples: u32,
    color_layers: u32,
    resolve_format: TextureFormat,
    resolve_samples: u32,
    resolve_layers: u32,
) -> Result<(), VulkanError> {
    if color_samples <= 1 {
        return Err(VulkanError::InvalidArgument(
            "resolve target requires a multisampled color attachment",
        ));
    }
    if resolve_samples != 1 {
        return Err(VulkanError::InvalidArgument("resolve target must have sample_count == 1"));
    }
    if resolve_format != color_format {
        return Err(VulkanError::InvalidArgument(
            "resolve target format must match color attachment format",
        ));
    }
    if color_layers == 0 || resolve_layers != color_layers {
        return Err(VulkanError::InvalidArgument(
            "resolve target layer count must match color attachment layer count",
        ));
    }
    Ok(())
}

fn check_attachment_view(
    shared: &Arc<VulkanDeviceShared>,
    view: &VulkanTextureView,
) -> Result<(), VulkanError> {
    check_same_device(shared, &view.inner.shared)?;
    if !view.usage().contains(TextureUsages::RENDER_ATTACHMENT)
        || view.raw() == vk::ImageView::null()
    {
        return Err(VulkanError::InvalidArgument(
            "render pass attachment view lacks RENDER_ATTACHMENT usage",
        ));
    }
    Ok(())
}

/// Validates ownership, usage, color-renderability, extent, and sample count for a color attachment.
pub(crate) fn check_color_attachment(
    shared: &Arc<VulkanDeviceShared>,
    view: &VulkanTextureView,
    expected_extent: &mut Option<(u32, u32)>,
    expected_samples: &mut Option<u32>,
) -> Result<(), VulkanError> {
    check_render_attachment(shared, view, expected_extent, expected_samples)?;
    if !view.format().is_color_renderable(shared.features) {
        return Err(VulkanError::InvalidArgument(
            "color attachment format is not color-renderable",
        ));
    }
    Ok(())
}

/// Validates ownership, usage, extent, and sample count for a color or depth-stencil attachment.
pub(crate) fn check_render_attachment(
    shared: &Arc<VulkanDeviceShared>,
    view: &VulkanTextureView,
    expected_extent: &mut Option<(u32, u32)>,
    expected_samples: &mut Option<u32>,
) -> Result<(), VulkanError> {
    check_attachment_view(shared, view)?;
    check_attachment_extent(expected_extent, view.extent())?;
    check_attachment_samples(expected_samples, view.sample_count())
}

/// Validates ownership, usage, extent, format, sample count, and layer count for a resolve target.
pub(crate) fn check_resolve_attachment(
    shared: &Arc<VulkanDeviceShared>,
    color: &VulkanTextureView,
    resolve: &VulkanTextureView,
    expected_extent: &mut Option<(u32, u32)>,
) -> Result<(), VulkanError> {
    check_attachment_view(shared, resolve)?;
    check_attachment_extent(expected_extent, resolve.extent())?;
    validate_resolve_target(
        color.format(),
        color.sample_count(),
        color.inner.array_layer_count,
        resolve.format(),
        resolve.sample_count(),
        resolve.inner.array_layer_count,
    )
}

/// Inline scratch capacity for render-pass attachment collections (up to 4 color + 1 depth/stencil).
pub(crate) const INLINE_PASS_ATTACHMENTS: usize = 5;

/// Subresource transition staged during `begin_render_pass` validation and emitted after creation.
pub(crate) type StagedViewTransition =
    (VulkanTexture, u32, u32, u32, u32, vk::ImageLayout, bool, bool);

/// Stages a subresource layout transition for an attachment view's backing texture, if owned/known.
pub(crate) fn stage_view_transition(
    view: &VulkanTextureView,
    layout: vk::ImageLayout,
    preserve_contents: bool,
    clears_all_aspects: bool,
    out: &mut SmallBuf<StagedViewTransition, INLINE_PASS_ATTACHMENTS>,
) {
    if let Some(tex) = view.texture() {
        let full_overwrite = clears_all_aspects
            && !preserve_contents
            && is_full_attachment_clear(
                CopyTextureMeta::from_texture(&tex),
                view.format(),
                view.inner.base_mip_level,
                view.inner.mip_level_count,
                view.inner.base_array_layer,
                view.inner.array_layer_count,
                view.extent(),
                true,
            );
        // Framebuffers are created with `layers: 1` (single mip, single layer).
        out.push((
            tex,
            view.inner.base_mip_level,
            view.inner.mip_level_count.min(1),
            view.inner.base_array_layer,
            view.inner.array_layer_count.min(1),
            layout,
            preserve_contents,
            full_overwrite,
        ));
    }
}

/// Transient attachment aspect-validity update staged during `begin_render_pass` validation and
/// applied only after all fallible pass-creation steps succeed.
pub(crate) struct StagedTransient {
    pub(crate) tex_key: usize,
    pub(crate) base_mip: u32,
    pub(crate) mip_count: u32,
    pub(crate) base_layer: u32,
    pub(crate) layer_count: u32,
    pub(crate) layout: vk::ImageLayout,
    pub(crate) required: vk::ImageAspectFlags,
    pub(crate) stored: vk::ImageAspectFlags,
}

/// Stages a transient attachment's required and stored aspect masks for post-pass local tracking.
pub(crate) fn stage_transient_view(
    view: &VulkanTextureView,
    layout: vk::ImageLayout,
    required: vk::ImageAspectFlags,
    stored: vk::ImageAspectFlags,
    out: &mut SmallBuf<StagedTransient, INLINE_PASS_ATTACHMENTS>,
) {
    if let Some(tex) = view.inner.texture.as_ref() {
        out.push(StagedTransient {
            tex_key: Arc::as_ptr(tex).addr(),
            base_mip: view.inner.base_mip_level,
            mip_count: view.inner.mip_level_count.min(1),
            base_layer: view.inner.base_array_layer,
            layer_count: view.inner.array_layer_count.min(1),
            layout,
            required,
            stored,
        });
    }
}
