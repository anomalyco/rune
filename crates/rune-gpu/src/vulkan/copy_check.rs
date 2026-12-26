//! Pure-Rust validation and Vulkan copy-region construction (`vk::BufferImageCopy` and
//! `vk::ImageCopy`) for buffer-image and texture-to-texture copies.
//!
//! Accepts [`CopyTextureMeta`] rather than a live `VulkanTexture` so copy-bounds, aspect,
//! buffer-offset alignment, planar subsampling, and compressed-mip-edge rules can be tested
//! directly without a Vulkan device or `unsafe`.

use crate::types::{
    Extent3d, Origin3d, TextureAspect, TextureDimension, TextureFormat, TextureUsages,
};

use super::device::VulkanTexture;
use super::vk_ffi as vk;
use super::{VulkanError, texture_aspect_flags, validate_buffer_span};

/// Texture format and shape metadata required to validate a buffer-image copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CopyTextureMeta {
    pub(crate) format: TextureFormat,
    pub(crate) dimension: TextureDimension,
    pub(crate) size: Extent3d,
    pub(crate) mip_level_count: u32,
    pub(crate) array_layer_count: u32,
    pub(crate) sample_count: u32,
}

impl CopyTextureMeta {
    /// Extracts pure copy-validation metadata from a `VulkanTexture`.
    #[must_use]
    pub(crate) fn from_texture(tex: &VulkanTexture) -> Self {
        Self {
            format: tex.format(),
            dimension: tex.dimension(),
            size: tex.extent(),
            mip_level_count: tex.mip_level_count(),
            array_layer_count: tex.array_layer_count(),
            sample_count: tex.sample_count(),
        }
    }
}

/// Validates and converts `bytes_per_row` (in bytes, `0` for tightly packed) into Vulkan's
/// texel-unit `bufferRowLength`.
pub(crate) fn checked_texel_row_length(
    bytes_per_row: u32,
    block_bytes: u32,
    block_width: u32,
) -> Result<u32, VulkanError> {
    if bytes_per_row == 0 {
        return Ok(0);
    }
    if block_bytes == 0 || !bytes_per_row.is_multiple_of(block_bytes) {
        return Err(VulkanError::InvalidArgument("invalid bytes_per_row for texture format"));
    }
    (bytes_per_row / block_bytes)
        .checked_mul(block_width)
        .ok_or(VulkanError::InvalidArgument("bytes_per_row overflowed buffer_row_length"))
}

fn validate_copy_aspect(format: TextureFormat, aspect: TextureAspect) -> Result<u32, VulkanError> {
    match aspect {
        TextureAspect::All => {
            if format.is_combined_depth_stencil_format() || format.is_multi_planar_format() {
                return Err(VulkanError::InvalidArgument(
                    "buffer-image copy requires a single aspect for combined depth-stencil or multi-planar formats",
                ));
            }
        }
        TextureAspect::DepthOnly if !format.has_depth_aspect() => {
            return Err(VulkanError::InvalidArgument(
                "DepthOnly copy requires a texture format with a depth aspect",
            ));
        }
        TextureAspect::StencilOnly if !format.has_stencil_aspect() => {
            return Err(VulkanError::InvalidArgument(
                "StencilOnly copy requires a texture format with a stencil aspect",
            ));
        }
        TextureAspect::Plane0 | TextureAspect::Plane1 | TextureAspect::Plane2
            if format.aspect_specific_format(aspect).is_none() =>
        {
            return Err(VulkanError::InvalidArgument(
                "planar copy aspect is not valid for texture format",
            ));
        }
        _ => {}
    }
    let aspect_key = if matches!(aspect, TextureAspect::All)
        && matches!(
            format,
            TextureFormat::Depth16Unorm | TextureFormat::Depth32Float | TextureFormat::Stencil8
        ) {
        None
    } else {
        Some(aspect)
    };
    format.block_copy_size(aspect_key).filter(|&b| b > 0).ok_or(VulkanError::InvalidArgument(
        "texture format and aspect cannot be copied to or from a buffer",
    ))
}

fn mip_level_extent(size: Extent3d, level: u32, dim: TextureDimension) -> (u32, u32, u32) {
    let shrink = |n: u32| n.checked_shr(level).unwrap_or(0).max(1);
    let width = shrink(size.width);
    let height = match dim {
        TextureDimension::D1 => 1,
        TextureDimension::D2 | TextureDimension::D3 => shrink(size.height),
    };
    let depth = match dim {
        TextureDimension::D1 => 1,
        TextureDimension::D2 => size.depth_or_array_layers,
        TextureDimension::D3 => shrink(size.depth_or_array_layers),
    };
    (width, height, depth)
}

fn plane_mip_extent(
    format: TextureFormat,
    aspect: TextureAspect,
    mip_w: u32,
    mip_h: u32,
) -> Result<(u32, u32), VulkanError> {
    if !format.is_multi_planar_format() {
        return Ok((mip_w, mip_h));
    }
    let (req_w, req_h) = format.size_multiple_requirement();
    if !mip_w.is_multiple_of(req_w) || !mip_h.is_multiple_of(req_h) {
        return Err(VulkanError::InvalidArgument(
            "multi-planar texture mip dimensions must be multiples of subsampling requirement",
        ));
    }
    let (sub_w, sub_h) = format.subsampling_factors(aspect.to_plane());
    if !mip_w.is_multiple_of(sub_w) || !mip_h.is_multiple_of(sub_h) {
        return Err(VulkanError::InvalidArgument(
            "multi-planar texture mip dimensions must be evenly divisible by plane subsampling",
        ));
    }
    Ok((mip_w / sub_w, mip_h / sub_h))
}

/// Validates a buffer-image copy against Vulkan single-sample (`VUID-00179`), single-aspect
/// (`VUID-00212`), buffer-offset alignment (`VUID-00193`, `VUID-09104`), compressed-mip-edge
/// (`VUID-00207`, `VUID-00208`), non-zero-extent (`VUID-06659`), and bounds (`VUID-01700`) rules.
///
/// Returns `Ok(None)` when any extent dimension is zero after validating metadata, plane/block
/// bounds, `buffer_offset` bounds and alignment, `bytes_per_row`, and `rows_per_image`. For
/// block-compressed mips whose logical extent is smaller than a full block multiple, callers may
/// pass the rounded-up physical extent (WebGPU convention) or the exact logical edge extent; the
/// returned `vk::BufferImageCopy::image_extent` is clamped to `plane_extent - origin`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_buf_img_copy_checked(
    buf_size: u64,
    buffer_offset: u64,
    bytes_per_row: u32,
    rows_per_image: u32,
    tex: CopyTextureMeta,
    mip_level: u32,
    origin: Origin3d,
    extent: Extent3d,
    aspect: TextureAspect,
) -> Result<Option<vk::BufferImageCopy>, VulkanError> {
    if tex.sample_count != 1 {
        return Err(VulkanError::InvalidArgument(
            "cannot copy between a buffer and a multisampled texture",
        ));
    }
    if tex.size.width == 0 || tex.size.height == 0 || tex.size.depth_or_array_layers == 0 {
        return Err(VulkanError::InvalidArgument("copy texture dimensions must be non-zero"));
    }
    let format = tex.format;
    let block_bytes = validate_copy_aspect(format, aspect)?;
    if mip_level >= tex.mip_level_count {
        return Err(VulkanError::InvalidArgument("copy mip_level out of bounds"));
    }
    let is_3d = tex.dimension == TextureDimension::D3;
    let (mip_w, mip_h, mip_d) = mip_level_extent(tex.size, mip_level, tex.dimension);
    let (plane_w, plane_h) = plane_mip_extent(format, aspect, mip_w, mip_h)?;
    let (bw, bh) = format.block_dimensions();
    let logical_w = u64::from(plane_w);
    let logical_h = u64::from(plane_h);
    let physical_w = logical_w.next_multiple_of(u64::from(bw));
    let physical_h = logical_h.next_multiple_of(u64::from(bh));
    let z_limit = u64::from(if is_3d { mip_d } else { tex.array_layer_count });
    let end_x = u64::from(origin.x) + u64::from(extent.width);
    let end_y = u64::from(origin.y) + u64::from(extent.height);
    let end_z = u64::from(origin.z) + u64::from(extent.depth_or_array_layers);
    if end_x > physical_w || end_y > physical_h || end_z > z_limit {
        return Err(VulkanError::InvalidArgument("copy texture extent out of bounds"));
    }
    if !origin.x.is_multiple_of(bw)
        || !origin.y.is_multiple_of(bh)
        || (!extent.width.is_multiple_of(bw) && end_x != logical_w)
        || (!extent.height.is_multiple_of(bh) && end_y != logical_h)
    {
        return Err(VulkanError::InvalidArgument(
            "copy origin or extent is not aligned to texture block dimensions",
        ));
    }
    let offset_align = if format.is_depth_stencil_format() { 4 } else { u64::from(block_bytes) };
    if !buffer_offset.is_multiple_of(offset_align) {
        return Err(VulkanError::InvalidArgument("buffer_offset is not aligned for texture format"));
    }
    if buffer_offset > buf_size {
        return Err(VulkanError::InvalidArgument("buffer copy range out of bounds"));
    }
    let copy_blocks_w = u64::from(extent.width.div_ceil(bw));
    let copy_blocks_h = u64::from(extent.height.div_ceil(bh));
    let min_row_bytes = copy_blocks_w
        .checked_mul(u64::from(block_bytes))
        .ok_or(VulkanError::InvalidArgument("copy row byte size overflowed"))?;
    let buffer_row_length = checked_texel_row_length(bytes_per_row, block_bytes, bw)?;
    let row_stride = if bytes_per_row == 0 {
        min_row_bytes
    } else if u64::from(bytes_per_row) < min_row_bytes {
        return Err(VulkanError::InvalidArgument("invalid bytes_per_row for texture format"));
    } else {
        u64::from(bytes_per_row)
    };
    let (img_rows_blocks, buffer_image_height) = if rows_per_image == 0 {
        (copy_blocks_h, 0u32)
    } else if u64::from(rows_per_image) < copy_blocks_h {
        return Err(VulkanError::InvalidArgument(
            "rows_per_image is smaller than copy height in blocks",
        ));
    } else {
        let height_texels = rows_per_image
            .checked_mul(bh)
            .ok_or(VulkanError::InvalidArgument("rows_per_image overflowed"))?;
        (u64::from(rows_per_image), height_texels)
    };
    if extent.width == 0 || extent.height == 0 || extent.depth_or_array_layers == 0 {
        return Ok(None);
    }
    let slices = u64::from(extent.depth_or_array_layers);
    let last_slice_bytes = (copy_blocks_h - 1)
        .checked_mul(row_stride)
        .and_then(|v| v.checked_add(min_row_bytes))
        .ok_or(VulkanError::InvalidArgument("buffer copy range overflowed"))?;
    let total_bytes = if slices == 1 {
        last_slice_bytes
    } else {
        (slices - 1)
            .checked_mul(img_rows_blocks)
            .and_then(|v| v.checked_mul(row_stride))
            .and_then(|v| v.checked_add(last_slice_bytes))
            .ok_or(VulkanError::InvalidArgument("buffer copy range overflowed"))?
    };
    validate_buffer_span(buf_size, buffer_offset, total_bytes)?;
    let offset_i32 = |v: u32| {
        i32::try_from(v).map_err(|_| VulkanError::InvalidArgument("copy origin out of range"))
    };
    Ok(Some(vk::BufferImageCopy {
        buffer_offset,
        buffer_row_length,
        buffer_image_height,
        image_subresource: vk::ImageSubresourceLayers {
            aspect_mask: texture_aspect_flags(format, aspect),
            mip_level,
            base_array_layer: if is_3d { 0 } else { origin.z },
            layer_count: if is_3d { 1 } else { extent.depth_or_array_layers },
        },
        image_offset: vk::Offset3D {
            x: offset_i32(origin.x)?,
            y: offset_i32(origin.y)?,
            z: if is_3d { offset_i32(origin.z)? } else { 0 },
        },
        image_extent: vk::Extent3D {
            width: extent.width.min(plane_w.saturating_sub(origin.x)),
            height: extent.height.min(plane_h.saturating_sub(origin.y)),
            depth: if is_3d { extent.depth_or_array_layers } else { 1 },
        },
    }))
}

/// Validates `src_aspect` and `dst_aspect` for a texture-to-texture copy against their respective
/// texture formats (`VUID-vkCmdCopyImage-aspectMask-00142` / `01551`) and requires matching
/// Vulkan `VkImageAspectFlags` (`VUID-VkImageCopy-srcSubresource-07966`).
pub(crate) fn validate_img_copy_aspects(
    src_format: TextureFormat,
    src_aspect: TextureAspect,
    dst_format: TextureFormat,
    dst_aspect: TextureAspect,
) -> Result<vk::ImageAspectFlags, VulkanError> {
    if src_format.aspect_specific_format(src_aspect).is_none() {
        return Err(VulkanError::InvalidArgument(
            "copy_texture_to_texture source aspect is invalid for texture format",
        ));
    }
    if dst_format.aspect_specific_format(dst_aspect).is_none() {
        return Err(VulkanError::InvalidArgument(
            "copy_texture_to_texture destination aspect is invalid for texture format",
        ));
    }
    let src_mask = texture_aspect_flags(src_format, src_aspect);
    let dst_mask = texture_aspect_flags(dst_format, dst_aspect);
    if src_mask != dst_mask {
        return Err(VulkanError::InvalidArgument(
            "copy_texture_to_texture source and destination aspect masks must match",
        ));
    }
    Ok(src_mask)
}

/// Validates a texture-to-texture copy (`vkCmdCopyImage`) and builds its `vk::ImageCopy` region.
///
/// Checks `COPY_SRC`/`COPY_DST` usage, sample counts, format compatibility, valid per-format
/// aspects and matching `VkImageAspectFlags`, mip bounds, block alignment, plane-adjusted bounds,
/// and same-subresource overlap. Returns `Ok(None)` when any extent dimension is zero after
/// validating usage, sample count, formats, aspects, and mip bounds.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_img_copy_checked(
    src: CopyTextureMeta,
    src_usage: TextureUsages,
    src_mip: u32,
    src_origin: Origin3d,
    src_aspect: TextureAspect,
    dst: CopyTextureMeta,
    dst_usage: TextureUsages,
    dst_mip: u32,
    dst_origin: Origin3d,
    dst_aspect: TextureAspect,
    extent: Extent3d,
    same_texture: bool,
) -> Result<Option<vk::ImageCopy>, VulkanError> {
    if !src_usage.contains(TextureUsages::COPY_SRC) {
        return Err(VulkanError::InvalidArgument("copy_texture_to_texture source lacks COPY_SRC"));
    }
    if !dst_usage.contains(TextureUsages::COPY_DST) {
        return Err(VulkanError::InvalidArgument("copy_texture_to_texture destination lacks COPY_DST"));
    }
    if src.sample_count != dst.sample_count {
        return Err(VulkanError::InvalidArgument("copy_texture_to_texture sample counts differ"));
    }
    if src.format.remove_srgb_suffix() != dst.format.remove_srgb_suffix() {
        return Err(VulkanError::InvalidArgument("copy_texture_to_texture formats are incompatible"));
    }
    let aspect_mask = validate_img_copy_aspects(src.format, src_aspect, dst.format, dst_aspect)?;
    if src_mip >= src.mip_level_count || dst_mip >= dst.mip_level_count {
        return Err(VulkanError::InvalidArgument("copy mip_level out of bounds"));
    }
    if extent.width == 0 || extent.height == 0 || extent.depth_or_array_layers == 0 {
        return Ok(None);
    }
    let (bw, bh) = src.format.block_dimensions();
    if !src_origin.x.is_multiple_of(bw)
        || !src_origin.y.is_multiple_of(bh)
        || !dst_origin.x.is_multiple_of(bw)
        || !dst_origin.y.is_multiple_of(bh)
        || !extent.width.is_multiple_of(bw)
        || !extent.height.is_multiple_of(bh)
    {
        return Err(VulkanError::InvalidArgument("copy_texture_to_texture origin/extent not block-aligned"));
    }
    let (src_mip_w, src_mip_h, src_mip_d) = mip_level_extent(src.size, src_mip, src.dimension);
    let (dst_mip_w, dst_mip_h, dst_mip_d) = mip_level_extent(dst.size, dst_mip, dst.dimension);
    let (src_plane_w, src_plane_h) = plane_mip_extent(src.format, src_aspect, src_mip_w, src_mip_h)?;
    let (dst_plane_w, dst_plane_h) = plane_mip_extent(dst.format, dst_aspect, dst_mip_w, dst_mip_h)?;
    let src_is_3d = src.dimension == TextureDimension::D3;
    let dst_is_3d = dst.dimension == TextureDimension::D3;
    let slices = extent.depth_or_array_layers;
    let src_z_limit = if src_is_3d { src_mip_d } else { src.array_layer_count };
    let dst_z_limit = if dst_is_3d { dst_mip_d } else { dst.array_layer_count };
    if src_origin.x.checked_add(extent.width).is_none_or(|e| e > src_plane_w)
        || src_origin.y.checked_add(extent.height).is_none_or(|e| e > src_plane_h)
        || src_origin.z.checked_add(slices).is_none_or(|e| e > src_z_limit)
        || dst_origin.x.checked_add(extent.width).is_none_or(|e| e > dst_plane_w)
        || dst_origin.y.checked_add(extent.height).is_none_or(|e| e > dst_plane_h)
        || dst_origin.z.checked_add(slices).is_none_or(|e| e > dst_z_limit)
    {
        return Err(VulkanError::InvalidArgument("copy_texture_to_texture region out of bounds"));
    }
    if same_texture && src_mip == dst_mip {
        let z_overlap = src_origin.z < dst_origin.z.saturating_add(slices)
            && dst_origin.z < src_origin.z.saturating_add(slices);
        if z_overlap {
            return Err(VulkanError::InvalidArgument("copy_texture_to_texture overlapping copy on same subresource"));
        }
    }
    let offset_i32 = |v: u32| {
        i32::try_from(v).map_err(|_| VulkanError::InvalidArgument("copy origin out of range"))
    };
    let src_base_layer = if src_is_3d { 0 } else { src_origin.z };
    let dst_base_layer = if dst_is_3d { 0 } else { dst_origin.z };
    let src_layer_count = if src_is_3d { 1 } else { slices };
    let dst_layer_count = if dst_is_3d { 1 } else { slices };
    Ok(Some(vk::ImageCopy {
        src_subresource: vk::ImageSubresourceLayers {
            aspect_mask,
            mip_level: src_mip,
            base_array_layer: src_base_layer,
            layer_count: src_layer_count,
        },
        src_offset: vk::Offset3D {
            x: offset_i32(src_origin.x)?,
            y: offset_i32(src_origin.y)?,
            z: if src_is_3d { offset_i32(src_origin.z)? } else { 0 },
        },
        dst_subresource: vk::ImageSubresourceLayers {
            aspect_mask,
            mip_level: dst_mip,
            base_array_layer: dst_base_layer,
            layer_count: dst_layer_count,
        },
        dst_offset: vk::Offset3D {
            x: offset_i32(dst_origin.x)?,
            y: offset_i32(dst_origin.y)?,
            z: if dst_is_3d { offset_i32(dst_origin.z)? } else { 0 },
        },
        extent: vk::Extent3D {
            width: extent.width,
            height: extent.height,
            depth: if src_is_3d || dst_is_3d { slices } else { 1 },
        },
    }))
}

/// Maximum number of consecutive independent buffer copies/clears tracked before flushing conservatively.
pub(crate) const MAX_PENDING_SPANS: usize = 32;

/// Half-open byte range `[start, end)` within a single `VkBuffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub(crate) struct BufferSpan {
    pub(crate) buffer: vk::Buffer,
    pub(crate) start: u64,
    pub(crate) end: u64,
}

impl BufferSpan {
    /// Creates a half-open `[start, end)` span for `buffer`.
    #[inline]
    #[must_use]
    pub(crate) const fn new(buffer: vk::Buffer, start: u64, end: u64) -> Self {
        Self { buffer, start, end }
    }

    /// Returns an empty `[0, 0)` sentinel span that never overlaps any buffer span.
    #[inline]
    #[must_use]
    pub(crate) const fn empty() -> Self {
        Self::new(vk::Buffer::null(), 0, 0)
    }

    /// Returns `true` when `self` and `other` share a buffer handle and have non-empty overlap.
    #[inline]
    #[must_use]
    pub(crate) const fn overlaps(self, other: Self) -> bool {
        self.buffer.as_raw() == other.buffer.as_raw()
            && self.start < self.end
            && other.start < other.end
            && self.start < other.end
            && other.start < self.end
    }
}

/// Bounded inline tracker for consecutive independent buffer copies and clears whose trailing
/// global `TRANSFER -> ALL_COMMANDS | HOST` barrier has been deferred.
///
/// # Non-aliasing invariant
/// Every `VulkanBuffer` and `UploadSlab` is allocated exclusively through `VulkanAllocator`
/// (disjoint TLSF subranges or dedicated `VkDeviceMemory` allocations) and retained in
/// `EncoderUses` until submission completes, so distinct live `vk::Buffer` handles on the same
/// device cannot alias or be recycled within a recording encoder.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PendingTransferBatch {
    reads: [BufferSpan; MAX_PENDING_SPANS],
    writes: [BufferSpan; MAX_PENDING_SPANS],
    len: u8,
}

impl Default for PendingTransferBatch {
    fn default() -> Self {
        Self::new()
    }
}

impl PendingTransferBatch {
    /// Creates an empty pending batch with zero heap allocation.
    #[inline]
    #[must_use]
    pub(crate) const fn new() -> Self {
        const EMPTY: BufferSpan = BufferSpan::empty();
        Self { reads: [EMPTY; MAX_PENDING_SPANS], writes: [EMPTY; MAX_PENDING_SPANS], len: 0 }
    }

    /// Returns `true` when no copies or clears await a deferred transfer-write barrier.
    #[inline]
    #[must_use]
    pub(crate) const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns `true` when recording a copy from `src` to `dst` requires flushing the deferred
    /// barrier first due to a RAW, WAW, or WAR hazard against the pending run, or because the
    /// inline span cap is full.
    #[must_use]
    pub(crate) fn needs_flush_before(&self, src: BufferSpan, dst: BufferSpan) -> bool {
        let count = usize::from(self.len);
        if count >= MAX_PENDING_SPANS {
            return true;
        }
        for i in 0..count {
            if src.overlaps(self.writes[i])
                || dst.overlaps(self.writes[i])
                || dst.overlaps(self.reads[i])
            {
                return true;
            }
        }
        false
    }

    /// Returns `true` when recording a write-only transfer to `dst` (such as `vkCmdFillBuffer`)
    /// requires flushing the deferred barrier first due to a WAW or WAR hazard against the
    /// pending run, or because the inline span cap is full.
    #[cfg(test)]
    #[inline]
    #[must_use]
    pub(crate) fn needs_flush_before_write(&self, dst: BufferSpan) -> bool {
        self.needs_flush_before(BufferSpan::empty(), dst)
    }

    /// Records a non-conflicting transfer after verifying `needs_flush_before*` returned `false`.
    pub(crate) fn record(&mut self, src: BufferSpan, dst: BufferSpan) {
        let idx = usize::from(self.len);
        debug_assert!(idx < MAX_PENDING_SPANS, "caller must flush before reaching MAX_PENDING_SPANS");
        self.reads[idx] = src;
        self.writes[idx] = dst;
        self.len += 1;
    }

    /// Clears all pending spans and returns `true` if at least one copy was deferred.
    #[inline]
    pub(crate) fn clear(&mut self) -> bool {
        let had_pending = !self.is_empty();
        self.len = 0;
        had_pending
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;

    use crate::types::{
        BufferDescriptor, BufferTransition, BufferUsages, BufferUses, CommandEncoderDescriptor,
        DeviceDescriptor, Extent3d, InstanceDescriptor, MapMode, Origin3d, RequestAdapterOptions,
        TextureAspect, TextureDimension, TextureFormat, TextureUsages,
    };

    use super::super::VulkanError;
    use super::super::command::VulkanCommandEncoder;
    use super::super::exports;
    use super::super::vk_ffi as vk;
    use super::{
        BufferSpan, CopyTextureMeta, MAX_PENDING_SPANS, PendingTransferBatch,
        build_img_copy_checked,
    };

    fn span(buf: u64, start: u64, end: u64) -> BufferSpan {
        BufferSpan::new(vk::Buffer::from_raw(buf), start, end)
    }

    fn push_copy(batch: &mut PendingTransferBatch, src: BufferSpan, dst: BufferSpan, barriers: &mut u32) {
        if batch.needs_flush_before(src, dst) && batch.clear() {
            *barriers += 1;
        }
        batch.record(src, dst);
    }

    fn open_device() -> Option<(exports::Device, exports::Queue)> {
        let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
                .ok()?;
        rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
    }

    #[test]
    fn pending_transfer_batch_groups_independent_and_disjoint_copies() {
        let mut batch = PendingTransferBatch::default();
        let mut barriers = 0;
        assert!(batch.is_empty());
        assert!(!batch.clear());

        for (i, dst) in [2u64, 3, 4].into_iter().enumerate() {
            let off = (i as u64) * 64;
            push_copy(&mut batch, span(1, off, off + 64), span(dst, 0, 64), &mut barriers);
        }
        assert_eq!(barriers, 0);
        assert!(!batch.is_empty());
        assert!(batch.clear());
        barriers += 1;
        assert_eq!(barriers, 1);
        assert!(batch.is_empty());

        // Adjacent, non-overlapping ranges on the same destination stay grouped.
        for i in 0..3u64 {
            push_copy(&mut batch, span(1, i * 64, (i + 1) * 64), span(2, i * 64, (i + 1) * 64), &mut barriers);
        }
        assert_eq!(barriers, 1);
        assert!(batch.clear());
    }

    #[test]
    fn pending_transfer_batch_flushes_on_raw_waw_war_and_capacity() {
        for (a_src, a_dst, b_src, b_dst) in [
            // RAW (dependent copy)
            (span(1, 0, 64), span(2, 0, 64), span(2, 32, 96), span(3, 0, 64)),
            // WAW (overlapping write)
            (span(1, 0, 64), span(2, 0, 64), span(1, 64, 128), span(2, 32, 96)),
            // WAR (overwrite prior source)
            (span(2, 0, 64), span(3, 0, 64), span(1, 0, 64), span(2, 32, 96)),
        ] {
            let mut batch = PendingTransferBatch::new();
            let mut barriers = 0;
            push_copy(&mut batch, a_src, a_dst, &mut barriers);
            assert!(batch.needs_flush_before(b_src, b_dst));
            push_copy(&mut batch, b_src, b_dst, &mut barriers);
            assert_eq!(barriers, 1);
            assert!(batch.clear());
        }

        // Capacity flush at MAX_PENDING_SPANS + 1.
        let mut batch = PendingTransferBatch::new();
        let mut barriers = 0;
        for i in 0..=(MAX_PENDING_SPANS as u64) {
            push_copy(&mut batch, span(1, i * 4, (i + 1) * 4), span(2, i * 4, (i + 1) * 4), &mut barriers);
        }
        assert_eq!(barriers, 1);
        assert!(batch.clear());
    }

    #[test]
    fn live_vulkan_transfer_barrier_coalescing_counts_and_controls() {
        let Some((edev, equeue)) = open_device() else { return };
        let (dev, queue) = (&edev.0, &equeue.0);
        let mk = |size, usage| {
            dev.create_buffer(&BufferDescriptor { label: None, size, usage, mapped_at_creation: false })
                .expect("create buffer")
        };
        let cmds = |enc: &VulkanCommandEncoder| enc.pool.as_ref().expect("pool").current_submission_commands;

        let rw = BufferUsages::COPY_SRC | BufferUsages::COPY_DST;
        let uniform = BufferUsages::COPY_DST | BufferUsages::COPY_SRC | BufferUsages::UNIFORM;
        let src = mk(256, rw);
        let (u0, u1, u2) = (mk(64, uniform), mk(64, uniform), mk(64, uniform));
        let rb = mk(64, BufferUsages::COPY_DST | BufferUsages::MAP_READ);
        let mut payload = [0u8; 256];
        for (i, b) in payload.iter_mut().enumerate() {
            *b = i as u8;
        }
        queue.write_buffer(&src, 0, &payload).expect("seed src");

        // 3 independent copies + zero-size + invalid copy + callback stay at 0 barriers until flush.
        let mut enc = dev.create_command_encoder().expect("enc");
        assert_eq!((enc.transfer_write_barriers, cmds(&enc)), (0, 1));
        enc.copy_buffer_to_buffer(&src, 0, &u0, 0, 64).expect("c0");
        enc.copy_buffer_to_buffer(&src, 64, &u1, 0, 64).expect("c1");
        enc.copy_buffer_to_buffer(&src, 128, &u2, 0, 64).expect("c2");
        assert_eq!((enc.transfer_write_barriers, cmds(&enc)), (0, 4));
        enc.copy_buffer_to_buffer(&src, 0, &u0, 0, 0).expect("zero");
        assert!(enc.copy_buffer_to_buffer(&u0, 0, &u0, 0, 4).is_err());
        enc.on_submitted_work_done(|| {});
        assert_eq!((enc.transfer_write_barriers, cmds(&enc)), (0, 4));
        let cp = enc.begin_compute_pass();
        drop(cp);
        assert_eq!((enc.transfer_write_barriers, cmds(&enc)), (1, 5));
        assert!(enc.pending_transfer.is_empty());
        queue.submit(vec![enc.finish().expect("finish")]).expect("submit");

        // Disjoint same-buffer writes stay grouped; WAW/RAW/WAR each emit an intermediate barrier.
        let mut enc_dj = dev.create_command_encoder().expect("enc_dj");
        enc_dj.copy_buffer_to_buffer(&src, 0, &u0, 0, 32).expect("dj0");
        enc_dj.copy_buffer_to_buffer(&src, 32, &u0, 32, 32).expect("dj1");
        assert_eq!(enc_dj.transfer_write_barriers, 0);
        enc_dj.flush_pending_transfer_barrier();
        assert_eq!((enc_dj.pre_transfer.emitted, enc_dj.transfer_write_barriers, cmds(&enc_dj)), (1, 1, 5));
        drop(enc_dj);

        for (s0, d0, o0, s1, d1, o1) in [
            (&src, &u0, 0, &src, &u0, 16), // WAW
            (&src, &u0, 0, &u0, &u1, 0),   // RAW
            (&u0, &u1, 0, &src, &u0, 0),   // WAR
        ] {
            let mut e = dev.create_command_encoder().expect("enc_haz");
            e.copy_buffer_to_buffer(s0, 0, d0, o0, 32).expect("h0");
            e.copy_buffer_to_buffer(s1, 0, d1, o1, 32).expect("h1");
            assert_eq!(e.transfer_write_barriers, 1);
            e.flush_pending_transfer_barrier();
            assert_eq!(e.transfer_write_barriers, 2);
        }

        // MAP_READ destination flushes immediately and reads back the submitted bytes.
        let mut enc_rb = dev.create_command_encoder().expect("enc_rb");
        enc_rb.copy_buffer_to_buffer(&u1, 0, &rb, 0, 64).expect("rb");
        assert_eq!(enc_rb.transfer_write_barriers, 1);
        assert!(enc_rb.pending_transfer.is_empty());
        queue.submit(vec![enc_rb.finish().expect("finish rb")]).expect("submit rb");
        rb.map_sync(MapMode::Read, 0..64, Some(Duration::from_secs(5))).expect("map");
        assert_eq!(&*rb.get_mapped_range(0..64).expect("lease"), &payload[64..128]);
        rb.unmap().expect("unmap");

        // copy_upload_to_buffer shares the deferred barrier path.
        let (ur0, mut g0) = queue.alloc_upload_slice(64, 4).expect("ur0");
        g0.copy_from_slice(&[0x33; 64]);
        g0.flush().expect("f0");
        let (ur1, mut g1) = queue.alloc_upload_slice(64, 4).expect("ur1");
        g1.copy_from_slice(&[0x44; 64]);
        g1.flush().expect("f1");
        let mut enc_up = dev.create_command_encoder().expect("enc_up");
        enc_up.copy_upload_to_buffer(&ur0, &u0, 0, 64).expect("up0");
        enc_up.copy_upload_to_buffer(&ur1, &u1, 0, 64).expect("up1");
        assert_eq!((enc_up.transfer_write_barriers, cmds(&enc_up)), (0, 3));
        enc_up.flush_pending_transfer_barrier();
        assert_eq!((enc_up.transfer_write_barriers, cmds(&enc_up)), (1, 4));
        drop(enc_up);

        // finish() flushes a pending deferred barrier once before vkEndCommandBuffer.
        let mut enc_fin = dev.create_command_encoder().expect("enc_fin");
        enc_fin.copy_buffer_to_buffer(&src, 0, &u0, 0, 64).expect("fin0");
        enc_fin.copy_buffer_to_buffer(&src, 64, &u1, 0, 64).expect("fin1");
        assert_eq!(enc_fin.transfer_write_barriers, 0);
        let cb_fin = enc_fin.finish().expect("finish_fin");
        assert_eq!(cb_fin.pool.as_ref().expect("pool").current_submission_commands, 4);
        drop(cb_fin);

        // Abandoned encoder discards pending state without emitting a barrier.
        let mut enc_drop = dev.create_command_encoder().expect("enc_drop");
        enc_drop.copy_buffer_to_buffer(&src, 0, &u0, 0, 64).expect("d0");
        enc_drop.copy_buffer_to_buffer(&src, 64, &u1, 0, 64).expect("d1");
        enc_drop.discard_with(|_, _| Ok(()));
        assert_eq!(enc_drop.transfer_write_barriers, 0);
        assert!(enc_drop.pending_transfer.is_empty());

        // exports::CommandEncoder::begin_compute_pass and transition_resources both flush.
        let esrc = edev.create_buffer(&BufferDescriptor { label: None, size: 128, usage: rw, mapped_at_creation: false });
        let edst = edev.create_buffer(&BufferDescriptor { label: None, size: 128, usage: uniform, mapped_at_creation: false });
        let mut eenc = edev.create_command_encoder(&CommandEncoderDescriptor { label: None });
        eenc.copy_buffer_to_buffer(&esrc, 0, &edst, 0, Some(64));
        let ecp = eenc.begin_compute_pass(&exports::ComputePassDescriptor::default());
        drop(ecp);
        assert_eq!(eenc.slot().enc.lock().unwrap().as_ref().unwrap().transfer_write_barriers, 1);
        eenc.copy_buffer_to_buffer(&esrc, 64, &edst, 64, Some(64));
        eenc.transition_resources(
            [BufferTransition { buffer: &edst, state: BufferUses::UNIFORM }].into_iter(),
            core::iter::empty(),
        );
        assert_eq!(eenc.slot().enc.lock().unwrap().as_ref().unwrap().transfer_write_barriers, 2);
    }

    #[test]
    fn copy_texture_to_texture_validates_aspects_and_matching_masks() {
        let meta_2d = |w, h, format| CopyTextureMeta {
            format,
            dimension: TextureDimension::D2,
            size: Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            array_layer_count: 1,
            sample_count: 1,
        };
        let copy = |src, src_aspect, dst, dst_aspect, extent| {
            build_img_copy_checked(
                src,
                TextureUsages::COPY_SRC,
                0,
                Origin3d::ZERO,
                src_aspect,
                dst,
                TextureUsages::COPY_DST,
                0,
                Origin3d::ZERO,
                dst_aspect,
                extent,
                false,
            )
        };
        let ext4 = Extent3d { width: 4, height: 4, depth_or_array_layers: 1 };
        let ext2 = Extent3d { width: 2, height: 2, depth_or_array_layers: 1 };
        let zero = Extent3d { width: 0, height: 4, depth_or_array_layers: 1 };

        // Color formats accept All (including sRGB alias) and reject depth/stencil/planar aspects.
        let rgba = meta_2d(4, 4, TextureFormat::Rgba8Unorm);
        let rgba_srgb = meta_2d(4, 4, TextureFormat::Rgba8UnormSrgb);
        let color_reg = copy(rgba, TextureAspect::All, rgba_srgb, TextureAspect::All, ext4)
            .expect("Rgba8Unorm -> Rgba8UnormSrgb All")
            .expect("non-empty");
        assert_eq!(color_reg.src_subresource.aspect_mask, vk::ImageAspectFlags::COLOR);
        assert_eq!(color_reg.dst_subresource.aspect_mask, vk::ImageAspectFlags::COLOR);
        assert!(copy(rgba, TextureAspect::All, rgba, TextureAspect::All, zero).unwrap().is_none());

        for bad in [
            TextureAspect::DepthOnly,
            TextureAspect::StencilOnly,
            TextureAspect::Plane0,
            TextureAspect::Plane1,
            TextureAspect::Plane2,
        ] {
            assert!(matches!(
                copy(rgba, bad, rgba, TextureAspect::All, ext4),
                Err(VulkanError::InvalidArgument(_))
            ));
            assert!(matches!(
                copy(rgba, TextureAspect::All, rgba, bad, ext4),
                Err(VulkanError::InvalidArgument(_))
            ));
            assert!(matches!(
                copy(rgba, bad, rgba, bad, ext4),
                Err(VulkanError::InvalidArgument(_))
            ));
            assert!(matches!(
                copy(rgba, bad, rgba, TextureAspect::All, zero),
                Err(VulkanError::InvalidArgument(_))
            ));
        }

        // Depth-only and stencil-only formats normalize All and single aspect to the same mask.
        let d32 = meta_2d(4, 4, TextureFormat::Depth32Float);
        for (sa, da) in [
            (TextureAspect::All, TextureAspect::All),
            (TextureAspect::DepthOnly, TextureAspect::DepthOnly),
            (TextureAspect::All, TextureAspect::DepthOnly),
            (TextureAspect::DepthOnly, TextureAspect::All),
        ] {
            let reg = copy(d32, sa, d32, da, ext4).expect("depth-only").expect("non-empty");
            assert_eq!(reg.src_subresource.aspect_mask, vk::ImageAspectFlags::DEPTH);
            assert_eq!(reg.dst_subresource.aspect_mask, vk::ImageAspectFlags::DEPTH);
        }
        for bad in [TextureAspect::StencilOnly, TextureAspect::Plane0] {
            assert!(matches!(copy(d32, bad, d32, TextureAspect::DepthOnly, ext4), Err(VulkanError::InvalidArgument(_))));
            assert!(matches!(copy(d32, TextureAspect::DepthOnly, d32, bad, ext4), Err(VulkanError::InvalidArgument(_))));
        }

        let s8 = meta_2d(4, 4, TextureFormat::Stencil8);
        for (sa, da) in [
            (TextureAspect::All, TextureAspect::All),
            (TextureAspect::StencilOnly, TextureAspect::StencilOnly),
            (TextureAspect::All, TextureAspect::StencilOnly),
            (TextureAspect::StencilOnly, TextureAspect::All),
        ] {
            let reg = copy(s8, sa, s8, da, ext4).expect("stencil-only").expect("non-empty");
            assert_eq!(reg.src_subresource.aspect_mask, vk::ImageAspectFlags::STENCIL);
            assert_eq!(reg.dst_subresource.aspect_mask, vk::ImageAspectFlags::STENCIL);
        }
        assert!(matches!(
            copy(s8, TextureAspect::DepthOnly, s8, TextureAspect::StencilOnly, ext4),
            Err(VulkanError::InvalidArgument(_))
        ));

        // Combined depth-stencil requires matching masks (VUID-VkImageCopy-srcSubresource-07966).
        for fmt in [TextureFormat::Depth24PlusStencil8, TextureFormat::Depth32FloatStencil8] {
            let ds = meta_2d(4, 4, fmt);
            let all = copy(ds, TextureAspect::All, ds, TextureAspect::All, ext4).unwrap().unwrap();
            assert_eq!(
                all.src_subresource.aspect_mask,
                vk::ImageAspectFlags::DEPTH | vk::ImageAspectFlags::STENCIL,
            );
            assert_eq!(all.dst_subresource.aspect_mask, all.src_subresource.aspect_mask);

            let depth = copy(ds, TextureAspect::DepthOnly, ds, TextureAspect::DepthOnly, ext4)
                .unwrap()
                .unwrap();
            assert_eq!(depth.src_subresource.aspect_mask, vk::ImageAspectFlags::DEPTH);
            assert_eq!(depth.dst_subresource.aspect_mask, vk::ImageAspectFlags::DEPTH);

            let stencil = copy(ds, TextureAspect::StencilOnly, ds, TextureAspect::StencilOnly, ext4)
                .unwrap()
                .unwrap();
            assert_eq!(stencil.src_subresource.aspect_mask, vk::ImageAspectFlags::STENCIL);
            assert_eq!(stencil.dst_subresource.aspect_mask, vk::ImageAspectFlags::STENCIL);

            for (sa, da) in [
                (TextureAspect::DepthOnly, TextureAspect::StencilOnly),
                (TextureAspect::StencilOnly, TextureAspect::DepthOnly),
                (TextureAspect::All, TextureAspect::DepthOnly),
                (TextureAspect::All, TextureAspect::StencilOnly),
                (TextureAspect::DepthOnly, TextureAspect::All),
                (TextureAspect::StencilOnly, TextureAspect::All),
                (TextureAspect::Plane0, TextureAspect::Plane0),
            ] {
                assert!(
                    matches!(copy(ds, sa, ds, da, ext4), Err(VulkanError::InvalidArgument(_))),
                    "combined depth-stencil {fmt:?} must reject ({sa:?}, {da:?})",
                );
                assert!(
                    matches!(copy(ds, sa, ds, da, zero), Err(VulkanError::InvalidArgument(_))),
                    "zero-extent combined depth-stencil {fmt:?} must reject ({sa:?}, {da:?})",
                );
            }
        }

        // Multi-planar NV12/P010 reject All/Plane2/cross-plane and enforce Plane1 2x2 subsampling.
        for fmt in [TextureFormat::NV12, TextureFormat::P010] {
            let mp = meta_2d(4, 4, fmt);
            let p0 = copy(mp, TextureAspect::Plane0, mp, TextureAspect::Plane0, ext4)
                .unwrap()
                .unwrap();
            assert_eq!(p0.src_subresource.aspect_mask, vk::ImageAspectFlags::PLANE_0);
            assert_eq!(p0.dst_subresource.aspect_mask, vk::ImageAspectFlags::PLANE_0);

            let p1 = copy(mp, TextureAspect::Plane1, mp, TextureAspect::Plane1, ext2)
                .unwrap()
                .unwrap();
            assert_eq!(p1.src_subresource.aspect_mask, vk::ImageAspectFlags::PLANE_1);
            assert_eq!(p1.dst_subresource.aspect_mask, vk::ImageAspectFlags::PLANE_1);
            assert!(matches!(
                copy(mp, TextureAspect::Plane1, mp, TextureAspect::Plane1, ext4),
                Err(VulkanError::InvalidArgument(_))
            ));

            for (sa, da) in [
                (TextureAspect::All, TextureAspect::All),
                (TextureAspect::Plane0, TextureAspect::Plane1),
                (TextureAspect::Plane1, TextureAspect::Plane0),
                (TextureAspect::Plane2, TextureAspect::Plane2),
                (TextureAspect::DepthOnly, TextureAspect::DepthOnly),
            ] {
                assert!(
                    matches!(copy(mp, sa, mp, da, ext2), Err(VulkanError::InvalidArgument(_))),
                    "multi-planar {fmt:?} must reject ({sa:?}, {da:?})",
                );
            }
        }
    }
}
