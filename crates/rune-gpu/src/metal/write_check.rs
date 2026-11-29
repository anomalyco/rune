//! Checks a `Queue::write_texture` against its texture and data before anything is copied:
//! wgpu hands a custom backend's queue the call without validating it, and both the CPU
//! `replaceRegion` and the staged blit read every byte the region spans.

use std::ops::Range;

use objc2_metal::MTLTexture;

use super::resource::TextureRaw;

/// What a write is checked against: a texture's format and shape, its mip-0 extent (depth for a
/// 3D texture, layers otherwise), and its mip and sample counts.
#[derive(Clone, Copy, Debug)]
pub(super) struct Target {
    pub(super) format: wgpu::TextureFormat,
    pub(super) dimension: wgpu::TextureDimension,
    pub(super) size: wgpu::Extent3d,
    pub(super) mips: u32,
    pub(super) samples: u32,
}

impl Target {
    pub(super) fn of(texture: &TextureRaw) -> Target {
        let raw = &texture.raw;
        let clamp = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
        let three = texture.dimension == wgpu::TextureDimension::D3;
        Target {
            format: texture.format,
            dimension: texture.dimension,
            size: wgpu::Extent3d {
                width: clamp(raw.width()),
                height: clamp(raw.height()),
                depth_or_array_layers: if three { clamp(raw.depth()) } else { texture.layers },
            },
            mips: texture.mips,
            samples: texture.sample_count,
        }
    }
}

/// The bytes a checked write reads, `data[bytes]`, with `row` bytes between block rows and
/// `image` bytes between layers or depth slices. Only `check_write` makes one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Span {
    offset: usize,
    end: usize,
    row: usize,
    image: usize,
}

impl Span {
    pub(super) fn bytes(&self) -> Range<usize> { self.offset..self.end }
    pub(super) fn row(&self) -> usize { self.row }
    pub(super) fn image(&self) -> usize { self.image }
}

/// Why a write was refused; wgpu-core reports each as a validation error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WriteError {
    /// The format and aspect have no copyable texel block.
    Format,
    Multisampled,
    Mip,
    /// The region runs past the mip's width or height, or its layers or depth.
    OutOfBounds,
    /// The origin or size isn't a whole number of texel blocks.
    Unaligned,
    /// `bytes_per_row` is shorter than one row of the region.
    BytesPerRow,
    /// `rows_per_image` is shorter than the region's height.
    RowsPerImage,
    /// The region's bytes run past the end of the data.
    DataTooShort,
    Overflow,
}

/// Checks a write of `size` at `at` in mip `mip` of `target` from `len` bytes laid out as
/// `layout`. `None` for an empty region, which writes nothing. The strides are the ones
/// `encode::strides` gives the staged blit: an unset `bytes_per_row` or `rows_per_image` is
/// tightly packed, and `rows_per_image` counts texel rows.
pub(super) fn check_write(
    target: Target,
    mip: u32,
    aspect: wgpu::TextureAspect,
    at: wgpu::Origin3d,
    size: wgpu::Extent3d,
    layout: wgpu::TexelCopyBufferLayout,
    len: usize,
) -> Result<Option<Span>, WriteError> {
    use WriteError::*;
    if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 { return Ok(None) }
    let block = u64::from(target.format.block_copy_size(Some(aspect)).ok_or(Format)?);
    if target.samples > 1 { return Err(Multisampled) }
    if mip >= target.mips { return Err(Mip) }
    let (bw, bh) = target.format.block_dimensions();
    let (bw, bh) = (u64::from(bw), u64::from(bh));
    let level = |n: u32| u64::from(n.checked_shr(mip).unwrap_or(0).max(1));
    let width = level(target.size.width).next_multiple_of(bw);
    let height = level(target.size.height).next_multiple_of(bh);
    let depth = if target.dimension == wgpu::TextureDimension::D3 {
        level(target.size.depth_or_array_layers)
    } else {
        u64::from(target.size.depth_or_array_layers)
    };
    let (w, h, d) = (u64::from(size.width), u64::from(size.height), u64::from(size.depth_or_array_layers));
    // Sums of two u32s widened to u64 can't overflow.
    if u64::from(at.x) + w > width || u64::from(at.y) + h > height || u64::from(at.z) + d > depth {
        return Err(OutOfBounds);
    }
    if !(u64::from(at.x).is_multiple_of(bw) && u64::from(at.y).is_multiple_of(bh) && w.is_multiple_of(bw) && h.is_multiple_of(bh)) {
        return Err(Unaligned);
    }
    let block_rows = h / bh;
    let last_row = (w / bw).checked_mul(block).ok_or(Overflow)?;
    let row = match layout.bytes_per_row.map(u64::from) {
        Some(row) if row < last_row => return Err(BytesPerRow),
        Some(row) => row,
        None => last_row,
    };
    let rows = match layout.rows_per_image.map(|rows| u64::from(rows).div_ceil(bh)) {
        Some(rows) if rows < block_rows => return Err(RowsPerImage),
        Some(rows) => rows,
        None => block_rows,
    };
    let image = row.checked_mul(rows).ok_or(Overflow)?;
    let need = image
        .checked_mul(d - 1)
        .and_then(|n| n.checked_add(row.checked_mul(block_rows - 1)?))
        .and_then(|n| n.checked_add(last_row))
        .ok_or(Overflow)?;
    let end = layout.offset.checked_add(need).ok_or(Overflow)?;
    if end > len as u64 { return Err(DataTooShort) }
    let usize_of = |n: u64| usize::try_from(n).map_err(|_| Overflow);
    Ok(Some(Span { offset: usize_of(layout.offset)?, end: usize_of(end)?, row: usize_of(row)?, image: usize_of(image)? }))
}
