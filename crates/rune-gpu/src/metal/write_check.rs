//! Checks a `Queue::write_texture`, a command encoder copy, a buffer clear or a query resolve
//! against its resources before anything is recorded: wgpu hands a custom backend these calls
//! without validating them, and the CPU `replaceRegion` and the Metal blits read and write every
//! byte the call spans. Each check refuses what wgpu-core's validation refuses for the same call.

use std::ops::Range;

use crate::types::{BufferUsages, Extent3d, Origin3d, TexelCopyBufferLayout, TextureAspect, TextureDimension, TextureFormat, TextureUsages};

use super::format::compact_format_of_mtl;
use super::resource::TextureRaw;

/// What a write is checked against: a texture's format and shape, its mip-0 extent (depth for a
/// 3D texture, layers otherwise), and its mip and sample counts.
#[derive(Clone, Copy, Debug)]
pub(super) struct Target {
    pub(super) format: TextureFormat,
    /// True when the backing `MTLTexture` is a 4-byte `BGR10_XR` / `BGR10_XR_sRGB` target
    /// masquerading under `Rgba16Float` in `crate::types::TextureFormat`.
    pub(super) compact_xr: bool,
    pub(super) dimension: TextureDimension,
    pub(super) size: Extent3d,
    pub(super) mips: u32,
    pub(super) samples: u32,
}

impl Target {
    pub(super) fn of(texture: &TextureRaw) -> Target {
        Target {
            format: texture.format,
            compact_xr: compact_format_of_mtl(texture.mtl_format).is_some(),
            dimension: texture.dimension,
            size: texture.size,
            mips: texture.mips,
            samples: texture.sample_count,
        }
    }

    pub(super) fn block_copy_size(self, aspect: TextureAspect) -> Option<u32> {
        if self.compact_xr {
            Some(4)
        } else {
            self.format.block_copy_size(Some(aspect))
        }
    }
}

/// The texture side of a queue write or an encoder copy: the texture, its usage, and the mip,
/// aspect and origin the call names.
#[derive(Clone, Copy, Debug)]
pub(super) struct Place {
    pub(super) target: Target,
    pub(super) usage: TextureUsages,
    pub(super) mip: u32,
    pub(super) aspect: TextureAspect,
    pub(super) origin: Origin3d,
}

/// The buffer side of an encoder copy, clear or resolve: its size in bytes and its usage.
#[derive(Clone, Copy, Debug)]
pub(super) struct BufferSide {
    pub(super) size: u64,
    pub(super) usage: BufferUsages,
}

/// Which way a buffer-texture encoder copy runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Direction {
    BufferToTexture,
    TextureToBuffer,
}

/// The bytes a checked copy reads or writes, `data[bytes]`, with `row` bytes between block rows
/// and `image` bytes between layers or depth slices. Only the checks here make one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Span {
    offset: usize,
    end: usize,
    row: usize,
    image: usize,
}

impl Span {
    pub(super) fn bytes(&self) -> Range<usize> { self.offset..self.end }
    pub(super) fn offset(&self) -> usize { self.offset }
    pub(super) fn row(&self) -> usize { self.row }
    pub(super) fn image(&self) -> usize { self.image }

    /// The same bytes once copied out of the data on their own, so they start at zero.
    pub(super) fn rebased(self) -> Span { Span { offset: 0, end: self.end - self.offset, ..self } }

    /// The same bytes once copied into a staging buffer slice starting at `offset`.
    pub(super) fn rebased_to(self, offset: usize) -> Option<Span> {
        let end = offset.checked_add(self.end - self.offset)?;
        Some(Span { offset, end, ..self })
    }

    /// A zero-based span for tightly packed or adjusted-stride staging bytes.
    pub(super) fn packed(len: usize, row: usize, image: usize) -> Span { Span { offset: 0, end: len, row, image } }
}

/// Why a write or copy was refused; wgpu-core reports each as a validation error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WriteError {
    /// The format and aspect have no copyable texel block.
    Format,
    Multisampled,
    Mip,
    /// The region runs past the mip's width or height, or its layers or depth; or a buffer
    /// copy, clear or resolve runs past its buffer.
    OutOfBounds,
    /// The origin or size isn't a whole number of texel blocks.
    Unaligned,
    /// `bytes_per_row` is shorter than one row of the region.
    BytesPerRow,
    /// `rows_per_image` is shorter than the region's height in block rows.
    RowsPerImage,
    /// The region's bytes run past the end of the data.
    DataTooShort,
    Overflow,
    /// The aspect isn't one the texture's format has.
    Aspect,
    /// A depth or stencil format or aspect that can't be copied this way.
    DepthStencil,
    /// Part of a depth, stencil or multisampled texture, which copies only whole.
    PartialCopy,
    /// An encoder copy's buffer offset isn't a multiple of the texel block (4 for depth or stencil).
    UnalignedOffset,
    /// An encoder copy's `bytes_per_row` isn't a multiple of `COPY_BYTES_PER_ROW_ALIGNMENT`.
    UnalignedBytesPerRow,
    /// A write or copy of more than one block row leaves `bytes_per_row` unset.
    UnspecifiedBytesPerRow,
    /// A write or copy of more than one layer or depth slice leaves `rows_per_image` unset.
    UnspecifiedRowsPerImage,
    /// A buffer copy's or clear's offsets or size aren't multiples of `COPY_BUFFER_ALIGNMENT`.
    UnalignedBuffer,
    /// A buffer or texture lacks the `COPY_SRC`, `COPY_DST` or `QUERY_RESOLVE` usage the call
    /// needs.
    Usage,
    SameBuffer,
    /// A texture copied onto the same mip and layers of itself.
    SameSubresource,
    /// Texture formats that differ by more than an sRGB suffix.
    Formats,
    /// A texture copy names one aspect of a texture that has two.
    PartialAspect,
    /// Texture sample counts that differ.
    Samples,
    /// A resolve's destination offset isn't a multiple of `QUERY_RESOLVE_BUFFER_ALIGNMENT`.
    UnalignedResolve,
    /// A resolve's queries run past the end of its query set.
    QueryRange,
}

use WriteError::*;

/// Checks a write of `size` at `place` from `len` bytes laid out as `layout`
/// (`Queue::write_texture`), as wgpu-core's `Queue::write_texture` does and in its order: an
/// encoder copy's checks without its 256-byte `bytes_per_row` and texel-size offset alignment. `None` for an
/// empty region, which writes nothing once the rest is valid. An unset `bytes_per_row` or
/// `rows_per_image` is tightly packed, and `rows_per_image` counts block rows, as
/// `wgpu_types::TexelCopyBufferLayout::get_buffer_texture_copy_info` has it.
pub(super) fn check_write(place: Place, size: Extent3d, layout: TexelCopyBufferLayout, len: usize) -> Result<Option<Span>, WriteError> {
    let (target, aspect) = (place.target, place.aspect);
    if !place.usage.contains(TextureUsages::COPY_DST) { return Err(Usage) }
    region(target, place.mip, place.origin, size, whole_only(target))?;
    if target.format.aspect_specific_format(aspect).is_none() { return Err(Aspect) }
    if !depth_stencil_copyable(target.format, aspect, Direction::BufferToTexture) { return Err(DepthStencil) }
    if target.samples > 1 { return Err(Multisampled) }
    let block = target.block_copy_size(aspect).ok_or(Format)?;
    let span = linear(target.format, block, layout, size, len as u64)?;
    Ok((!is_empty(size)).then_some(span))
}

/// Checks an encoder copy between `buffer` laid out as `layout` and `size` of `place`, either
/// way. `None` for an empty region, which copies nothing once the rest is valid.
pub(super) fn check_texel_copy(
    place: Place,
    direction: Direction,
    buffer: BufferSide,
    layout: TexelCopyBufferLayout,
    size: Extent3d,
) -> Result<Option<Span>, WriteError> {
    let (format, aspect) = (place.target.format, place.aspect);
    region(place.target, place.mip, place.origin, size, whole_only(place.target))?;
    if format.aspect_specific_format(aspect).is_none() { return Err(Aspect) }
    let (texture, buffer_usage) = match direction {
        Direction::BufferToTexture => (TextureUsages::COPY_DST, BufferUsages::COPY_SRC),
        Direction::TextureToBuffer => (TextureUsages::COPY_SRC, BufferUsages::COPY_DST),
    };
    if !place.usage.contains(texture) || !buffer.usage.contains(buffer_usage) { return Err(Usage) }
    if !depth_stencil_copyable(format, aspect, direction) { return Err(DepthStencil) }
    if place.target.samples != 1 { return Err(Multisampled) }
    let block = place.target.block_copy_size(aspect).ok_or(Format)?;
    let offset_alignment = if format.is_depth_stencil_format() { 4 } else { block };
    if !layout.offset.is_multiple_of(u64::from(offset_alignment)) { return Err(UnalignedOffset) }
    if layout.bytes_per_row.is_some_and(|row| !row.is_multiple_of(crate::types::COPY_BYTES_PER_ROW_ALIGNMENT)) {
        return Err(UnalignedBytesPerRow);
    }
    let span = linear(format, block, layout, size, buffer.size)?;
    Ok((!is_empty(size)).then_some(span))
}

/// Checks an encoder copy of `size` from `src` to `dst`; `same` when they are one texture.
/// False for an empty region, which copies nothing once the rest is valid.
pub(super) fn check_texture_copy(src: Place, dst: Place, same: bool, size: Extent3d) -> Result<bool, WriteError> {
    if src.target.format.remove_srgb_suffix() != dst.target.format.remove_srgb_suffix()
        || src.target.compact_xr != dst.target.compact_xr
    {
        return Err(Formats);
    }
    region(src.target, src.mip, src.origin, size, whole_only(src.target))?;
    region(dst.target, dst.mip, dst.origin, size, whole_only(dst.target))?;
    if same {
        // wgpu-core counts a 1D or 3D copy as one layer at `origin.z`.
        let layers = if src.target.dimension == TextureDimension::D2 { size.depth_or_array_layers } else { 1 };
        let apart = src.origin.z >= dst.origin.z.saturating_add(layers) || dst.origin.z >= src.origin.z.saturating_add(layers);
        if !apart && src.mip == dst.mip { return Err(SameSubresource) }
    }
    for place in [src, dst] {
        if place.target.format.aspect_specific_format(place.aspect).is_none() { return Err(Aspect) }
        if !whole_aspect(place.target.format, place.aspect) { return Err(PartialAspect) }
    }
    if src.target.samples != dst.target.samples { return Err(Samples) }
    if !src.usage.contains(TextureUsages::COPY_SRC) || !dst.usage.contains(TextureUsages::COPY_DST) { return Err(Usage) }
    Ok(size.width != 0 && size.height != 0 && size.depth_or_array_layers != 0)
}

/// Checks an encoder copy of `size` bytes (the rest of `src` when unset) from `from` in `src`
/// to `to` in `dst`; `same` when they are one buffer. Returns the size, which may be zero.
pub(super) fn check_buffer_copy(src: BufferSide, from: u64, dst: BufferSide, to: u64, size: Option<u64>, same: bool) -> Result<u64, WriteError> {
    if same { return Err(SameBuffer) }
    if !src.usage.contains(BufferUsages::COPY_SRC) || !dst.usage.contains(BufferUsages::COPY_DST) { return Err(Usage) }
    if from > src.size { return Err(OutOfBounds) }
    let size = size.unwrap_or(src.size - from);
    let align = crate::types::COPY_BUFFER_ALIGNMENT;
    if !(size.is_multiple_of(align) && from.is_multiple_of(align) && to.is_multiple_of(align)) { return Err(UnalignedBuffer) }
    if size > src.size - from || to > dst.size || size > dst.size - to { return Err(OutOfBounds) }
    Ok(size)
}

/// Checks a `Queue::write_buffer` of `len` bytes at `offset`, matching wgpu-core's
/// `validate_write_buffer_impl` (`COPY_DST` usage, 4-byte offset/length alignment, and bounds).
pub(super) fn check_write_buffer(buffer: BufferSide, offset: u64, len: u64) -> Result<(), WriteError> {
    if !buffer.usage.contains(BufferUsages::COPY_DST) { return Err(Usage) }
    let align = crate::types::COPY_BUFFER_ALIGNMENT;
    if !(offset.is_multiple_of(align) && len.is_multiple_of(align)) { return Err(UnalignedBuffer) }
    if offset.checked_add(len).is_none_or(|end| end > buffer.size) { return Err(OutOfBounds) }
    Ok(())
}

/// Checks an encoder clear of `size` bytes (the rest of `buffer` when unset) at `offset`, as
/// wgpu-core's `clear_buffer` does. Returns the size, which may be zero.
pub(super) fn check_clear_buffer(buffer: BufferSide, offset: u64, size: Option<u64>) -> Result<u64, WriteError> {
    if !buffer.usage.contains(BufferUsages::COPY_DST) { return Err(Usage) }
    let align = crate::types::COPY_BUFFER_ALIGNMENT;
    if !offset.is_multiple_of(align) { return Err(UnalignedBuffer) }
    let size = size.unwrap_or(buffer.size.saturating_sub(offset));
    if !size.is_multiple_of(align) { return Err(UnalignedBuffer) }
    if offset.checked_add(size).is_none_or(|end| end > buffer.size) { return Err(OutOfBounds) }
    Ok(size)
}

/// Checks an encoder resolve of `count` timestamp queries from `first` in a set of `queries`
/// into `destination` at `offset`, as wgpu-core's `resolve_query_set` does: an empty range is
/// checked too, then resolves nothing.
pub(super) fn check_resolve_query_set(queries: u32, first: u32, count: u32, destination: BufferSide, offset: u64) -> Result<(), WriteError> {
    if !offset.is_multiple_of(crate::types::QUERY_RESOLVE_BUFFER_ALIGNMENT) { return Err(UnalignedResolve) }
    if !destination.usage.contains(BufferUsages::QUERY_RESOLVE) { return Err(Usage) }
    // Sums and products of u32s widened to u64 can't overflow.
    if u64::from(first) + u64::from(count) > u64::from(queries) { return Err(QueryRange) }
    let bytes = u64::from(count) * u64::from(crate::types::QUERY_SIZE);
    if offset.checked_add(bytes).is_none_or(|end| end > destination.size) { return Err(OutOfBounds) }
    Ok(())
}

fn is_empty(size: Extent3d) -> bool { size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 }

/// Whether copies of `target` must cover whole mips: depth, stencil and multisampled textures.
fn whole_only(target: Target) -> bool { target.format.is_depth_stencil_format() || target.samples > 1 }

/// Whether `aspect` is every aspect `format` has, as a texture-to-texture copy needs.
fn whole_aspect(format: TextureFormat, aspect: TextureAspect) -> bool {
    match aspect {
        TextureAspect::All => true,
        TextureAspect::DepthOnly => !format.has_stencil_aspect(),
        TextureAspect::StencilOnly => !format.has_depth_aspect(),
        _ => false,
    }
}

/// wgpu-core's `validate_texture_copy_src_format` and `validate_texture_copy_dst_format`.
fn depth_stencil_copyable(format: TextureFormat, aspect: TextureAspect, direction: Direction) -> bool {
    use TextureFormat as F;
    let depth_only = aspect == TextureAspect::DepthOnly;
    match direction {
        Direction::TextureToBuffer => !(format == F::Depth24Plus || format == F::Depth24PlusStencil8 && depth_only),
        Direction::BufferToTexture => !(matches!(format, F::Depth24Plus | F::Depth32Float)
            || matches!(format, F::Depth24PlusStencil8 | F::Depth32FloatStencil8) && depth_only),
    }
}

/// Checks that `size` at `at` fits mip `mip` of `target` in whole texel blocks, and when
/// `whole`, that it covers the mip's width and height. As wgpu-core's
/// `validate_texture_copy_range`, x, y and z are checked in turn, each for a partial copy before
/// running past the edge, and the blocks after all three.
fn region(target: Target, mip: u32, at: Origin3d, size: Extent3d, whole: bool) -> Result<(), WriteError> {
    if mip >= target.mips { return Err(Mip) }
    let (bw, bh) = target.format.block_dimensions();
    let (bw, bh) = (u64::from(bw), u64::from(bh));
    let level = |n: u32| u64::from(n.checked_shr(mip).unwrap_or(0).max(1));
    let width = level(target.size.width).next_multiple_of(bw);
    let height = level(target.size.height).next_multiple_of(bh);
    let depth = if target.dimension == TextureDimension::D3 {
        level(target.size.depth_or_array_layers)
    } else {
        u64::from(target.size.depth_or_array_layers)
    };
    let (w, h, d) = (u64::from(size.width), u64::from(size.height), u64::from(size.depth_or_array_layers));
    let fits = |at: u32, len: u64, extent: u64, whole: bool| {
        if whole && (at != 0 || len != extent) { return Err(PartialCopy) }
        // A sum of two u32s widened to u64 can't overflow.
        if u64::from(at) + len > extent { return Err(OutOfBounds) }
        Ok(())
    };
    fits(at.x, w, width, whole)?;
    fits(at.y, h, height, whole)?;
    fits(at.z, d, depth, false)?;
    if !(u64::from(at.x).is_multiple_of(bw) && u64::from(at.y).is_multiple_of(bh) && w.is_multiple_of(bw) && h.is_multiple_of(bh)) {
        return Err(Unaligned);
    }
    Ok(())
}

/// The bytes `size` of `format` (`block` bytes a texel block) spans in `len` bytes laid out as
/// `layout`: `get_buffer_texture_copy_info`'s strides and `bytes_in_copy`, then the strides
/// `validate_linear_texture_data` requires set and the bounds it adds.
fn linear(format: TextureFormat, block: u32, layout: TexelCopyBufferLayout, size: Extent3d, len: u64) -> Result<Span, WriteError> {
    let (bw, bh) = format.block_dimensions();
    let width_blocks = u64::from(size.width.div_ceil(bw));
    let height_blocks = u64::from(size.height.div_ceil(bh));
    let layers = u64::from(size.depth_or_array_layers);
    let last_row = width_blocks.checked_mul(u64::from(block)).ok_or(Overflow)?;
    let row = match layout.bytes_per_row.map(u64::from) {
        Some(row) if row < last_row => return Err(BytesPerRow),
        Some(row) => row,
        None => last_row,
    };
    let rows = match layout.rows_per_image.map(u64::from) {
        Some(rows) if rows < height_blocks => return Err(RowsPerImage),
        Some(rows) => rows,
        None => height_blocks,
    };
    let last_image = match height_blocks.checked_sub(1) {
        Some(n) => n.checked_mul(row).and_then(|n| n.checked_add(last_row)).ok_or(Overflow)?,
        None => 0,
    };
    let image = row.checked_mul(rows).ok_or(Overflow)?;
    let need = match layers.checked_sub(1) {
        Some(0) | None => layers * last_image,
        Some(n) => n.checked_mul(image).and_then(|n| n.checked_add(last_image)).ok_or(Overflow)?,
    };
    if layout.bytes_per_row.is_none() && (layers > 1 || height_blocks > 1) { return Err(UnspecifiedBytesPerRow) }
    if layout.rows_per_image.is_none() && layers > 1 { return Err(UnspecifiedRowsPerImage) }
    let end = layout.offset.checked_add(need).ok_or(Overflow)?;
    if end > len { return Err(DataTooShort) }
    let usize_of = |n: u64| usize::try_from(n).map_err(|_| Overflow);
    Ok(Span { offset: usize_of(layout.offset)?, end: usize_of(end)?, row: usize_of(row)?, image: usize_of(image)? })
}
