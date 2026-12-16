use super::COMPRESSED_TEXTURE_USAGES;

#[cold]
#[inline(never)]
fn texture_err(args: std::fmt::Arguments<'_>) -> String {
    std::fmt::format(args)
}

/// Validates a compressed `TextureDescriptor` against `device_features` and WebGPU/Metal rules so
/// unsupported formats, disallowed usages (`RENDER_ATTACHMENT`, `STORAGE_BINDING`, etc.),
/// multisampling, invalid dimensions, misaligned block extents, and incompatible `view_formats`
/// fail cleanly as validation errors instead of panicking or hitting Metal API assertions.
pub(crate) fn validate_compressed_texture(
    desc: &crate::TextureDescriptor<'_>,
    device_features: crate::types::Features,
) -> Result<(), String> {
    if !desc.format.is_compressed() {
        return Ok(());
    }
    let name = desc.label.unwrap_or("texture");
    let required = desc.format.required_features();
    if required.is_empty() || !device_features.contains(required) {
        return Err(texture_err(format_args!(
            "{name}: texture format {:?} requires {required:?}, which is not enabled on this Metal device",
            desc.format,
        )));
    }
    match desc.dimension {
        crate::types::TextureDimension::D2 => {}
        crate::types::TextureDimension::D3 => {
            let sliced = if desc.format.is_bcn() {
                Some(crate::types::Features::TEXTURE_COMPRESSION_BC_SLICED_3D)
            } else if desc.format.is_astc() {
                Some(crate::types::Features::TEXTURE_COMPRESSION_ASTC_SLICED_3D)
            } else {
                None
            };
            match sliced {
                Some(feat) if device_features.contains(feat) => {}
                Some(feat) => {
                    return Err(texture_err(format_args!(
                        "{name}: 3D compressed texture format {:?} requires {feat:?}, which is not enabled on this Metal device",
                        desc.format,
                    )));
                }
                None => {
                    return Err(texture_err(format_args!(
                        "{name}: compressed texture format {:?} cannot be created with dimension D3",
                        desc.format,
                    )));
                }
            }
        }
        crate::types::TextureDimension::D1 => {
            return Err(texture_err(format_args!(
                "{name}: compressed texture format {:?} cannot be created with dimension D1",
                desc.format,
            )));
        }
    }
    if desc.usage.is_empty() {
        return Err(texture_err(format_args!("{name}: texture usage must not be empty")));
    }
    let disallowed = desc.usage - COMPRESSED_TEXTURE_USAGES;
    if !disallowed.is_empty() {
        return Err(texture_err(format_args!(
            "{name}: compressed texture format {:?} does not allow usages {disallowed:?} (only COPY_SRC | COPY_DST | TEXTURE_BINDING)",
            desc.format,
        )));
    }
    if desc.sample_count > 1 {
        return Err(texture_err(format_args!(
            "{name}: compressed texture format {:?} cannot be multisampled (sample_count={})",
            desc.format, desc.sample_count,
        )));
    }
    if desc.size.width == 0 || desc.size.height == 0 || desc.size.depth_or_array_layers == 0 {
        return Err(texture_err(format_args!(
            "{name}: compressed texture format {:?} has zero extent {}x{}x{}",
            desc.format, desc.size.width, desc.size.height, desc.size.depth_or_array_layers,
        )));
    }
    let (bw, bh) = desc.format.block_dimensions();
    if !desc.size.width.is_multiple_of(bw) || !desc.size.height.is_multiple_of(bh) {
        return Err(texture_err(format_args!(
            "{name}: compressed texture format {:?} extent {}x{} must be a multiple of block size {bw}x{bh}",
            desc.format, desc.size.width, desc.size.height,
        )));
    }
    let max_mips = desc.size.max_mips(desc.dimension);
    if desc.mip_level_count == 0 || desc.mip_level_count > max_mips {
        return Err(texture_err(format_args!(
            "{name}: compressed texture format {:?} mip_level_count {} out of range 1..={max_mips}",
            desc.format, desc.mip_level_count,
        )));
    }
    for &vf in desc.view_formats {
        if vf.remove_srgb_suffix() != desc.format.remove_srgb_suffix() {
            return Err(texture_err(format_args!(
                "{name}: view format {vf:?} is incompatible with compressed texture format {:?}",
                desc.format,
            )));
        }
    }
    Ok(())
}

/// Clamps a block-aligned `(size.width, size.height)` to the remaining virtual extent of `mip`
/// from `origin`.
///
/// WebGPU specifies compressed texture copy extents in physical (block-rounded) texels, whereas
/// Metal's buffer↔texture blit encoders expect virtual mip extents (matching `wgpu-hal`'s
/// `max_copy_size().min()`). For texture→texture copies Metal takes physical sizes directly.
pub(crate) fn clamp_copy_size_to_mip_virtual(
    texture_size: crate::types::Extent3d,
    mip: u32,
    origin: crate::types::Origin3d,
    size: crate::types::Extent3d,
) -> (u32, u32) {
    let mip_w = texture_size.width.checked_shr(mip).unwrap_or(0).max(1);
    let mip_h = texture_size.height.checked_shr(mip).unwrap_or(0).max(1);
    let max_w = mip_w.saturating_sub(origin.x);
    let max_h = mip_h.saturating_sub(origin.y);
    (size.width.min(max_w), size.height.min(max_h))
}

/// Repacks compressed block rows into a tightly packed buffer when `row_stride` is not a multiple
/// of `format`'s block copy size, returning `(packed, row_bytes, image_bytes)`.
///
/// Returns `None` when `format` is uncompressed, when `row_stride` is already block-aligned, or
/// when only a single block row of a single slice is transferred (where no row stride is stepped).
pub(crate) fn pack_block_rows(
    data: &[u8],
    format: crate::types::TextureFormat,
    size: crate::types::Extent3d,
    row_stride: usize,
    image_stride: usize,
) -> Option<(Vec<u8>, usize, usize)> {
    if !format.is_compressed() {
        return None;
    }
    let block = usize::try_from(format.block_copy_size(None)?).ok()?;
    let (bw, bh) = format.block_dimensions();
    let width_blocks = usize::try_from(size.width.div_ceil(bw)).ok()?;
    let height_blocks = usize::try_from(size.height.div_ceil(bh)).ok()?;
    let slices = usize::try_from(size.depth_or_array_layers).ok()?;
    let row_bytes = width_blocks.checked_mul(block)?;
    if row_stride.is_multiple_of(block) || (height_blocks <= 1 && slices <= 1) {
        return None;
    }
    let image_bytes = row_bytes.checked_mul(height_blocks)?;
    let total = image_bytes.checked_mul(slices)?;
    let mut packed = Vec::with_capacity(total);
    for slice in 0..slices {
        let slice_base = slice.checked_mul(image_stride)?;
        for row in 0..height_blocks {
            let start = slice_base.checked_add(row.checked_mul(row_stride)?)?;
            let end = start.checked_add(row_bytes)?;
            packed.extend_from_slice(data.get(start..end)?);
        }
    }
    Some((packed, row_bytes, image_bytes))
}
