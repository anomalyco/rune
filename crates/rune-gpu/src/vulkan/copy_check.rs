//! Pure-Rust validation and `vk::BufferImageCopy` construction for Vulkan buffer-image copies.
//!
//! Accepts [`CopyTextureMeta`] rather than a live `VulkanTexture` so copy-bounds, aspect,
//! buffer-offset alignment, planar subsampling, and compressed-mip-edge rules can be tested
//! directly without a Vulkan device or `unsafe`.

use crate::types::{Extent3d, Origin3d, TextureAspect, TextureDimension, TextureFormat};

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
