//! Direct CPU-side buffer/texture write, texture layout validation, and shared texture row-copy
//! hooks for [`Staging`].

use std::sync::atomic::Ordering;

pub use rune_gpu::direct::{
    Direct, DirectCopyTextureRows, DirectTexture, DirectTextureRect, set_direct,
    set_direct_copy_texture_rows, set_direct_texture, set_direct_texture_rect,
};

use crate::{Dst, Inner, Pending, ROW_ALIGN, Staging, TEX_OFFSET_ALIGN};

/// Pixel transform applied per row while staging a 4-byte-per-pixel uncompressed texture rect.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowTransform {
    /// Copy each row's bytes verbatim.
    #[default]
    Copy,
    /// Swap bytes 0 and 2 of each 4-byte pixel (`BGRA` <-> `RGBA`).
    SwapRb,
    /// Force byte 3 of each 4-byte pixel to `0xFF` (`RGBX` -> `RGBA`, `BGRX` -> `BGRA`).
    ForceOpaqueAlpha,
    /// Swap bytes 0 and 2 and force byte 3 to `0xFF` (`BGRX` -> `RGBA`).
    SwapRbForceOpaqueAlpha,
}

/// L1-cache-resident stack chunk used when transforming rows into write-combined staging memory
/// without allocating or reading back mapped GPU bytes. Always a multiple of 4 bytes.
const TRANSFORM_CHUNK_BYTES: usize = 4096;

/// Stack-resident strip budget for streaming strided or pixel-transformed texture writes without
/// heap allocation. Holds at least one full row for 4-byte-per-pixel textures up to 4,096 pixels
/// wide; wider rows reuse a single-row heap buffer.
pub(crate) const STACK_STRIP_BYTES: usize = 16 * 1024;

#[inline]
fn transform_bytes(src: &[u8], dst: &mut [u8], transform: RowTransform) {
    debug_assert_eq!(src.len(), dst.len());
    match transform {
        RowTransform::Copy => dst.copy_from_slice(src),
        RowTransform::SwapRb => {
            for (d, &[b, g, r, a]) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                *d = [r, g, b, a];
            }
        }
        RowTransform::ForceOpaqueAlpha => {
            for (d, &[c0, c1, c2, _]) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                *d = [c0, c1, c2, 255];
            }
        }
        RowTransform::SwapRbForceOpaqueAlpha => {
            for (d, &[b, g, r, _]) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
                *d = [r, g, b, 255];
            }
        }
    }
}

/// Copies `rows` rows of `row_bytes` separated by `src_stride_bytes` from `data` into `out`
/// (clearing `out` first), applying `transform` in one pass without reading padding bytes.
///
/// Callers must ensure `src_stride_bytes >= row_bytes`,
/// `rows == 0 || (rows - 1) * src_stride_bytes + row_bytes <= data.len()`, and
/// `row_bytes % 4 == 0` whenever `transform != RowTransform::Copy`.
pub fn pack_rows_transformed(
    out: &mut Vec<u8>,
    data: &[u8],
    src_stride_bytes: usize,
    row_bytes: usize,
    rows: usize,
    transform: RowTransform,
) {
    out.clear();
    if rows == 0 || row_bytes == 0 {
        return;
    }
    let total = row_bytes.checked_mul(rows).expect("packed row byte length overflow");
    out.reserve(total);
    if transform == RowTransform::Copy {
        for r in 0..rows {
            let start = r * src_stride_bytes;
            out.extend_from_slice(&data[start..start + row_bytes]);
        }
        return;
    }
    let mut buf = [0u8; TRANSFORM_CHUNK_BYTES];
    for r in 0..rows {
        let src_row = &data[r * src_stride_bytes..r * src_stride_bytes + row_bytes];
        let mut off = 0;
        while off < row_bytes {
            let n = (row_bytes - off).min(TRANSFORM_CHUNK_BYTES);
            transform_bytes(&src_row[off..off + n], &mut buf[..n], transform);
            out.extend_from_slice(&buf[..n]);
            off += n;
        }
    }
}

/// Streams `rows` rows of `row_bytes` separated by `src_stride_bytes` from `data` into `emit` as
/// contiguous tightly packed strips, applying `transform` without reading inter-row padding or
/// allocating when `row_bytes <= STACK_STRIP_BYTES` (wider rows reuse one single-row heap buffer).
///
/// Calls `emit(row_off, chunk_rows, strip)` with `strip.len() == chunk_rows * row_bytes`, stopping
/// early without counting `chunk_rows` when `emit` returns `false`. Returns the count of accepted
/// rows. Callers must uphold the same layout bounds as [`pack_rows_transformed`].
pub(crate) fn stream_transformed_strips(
    data: &[u8],
    src_stride_bytes: usize,
    row_bytes: usize,
    rows: usize,
    transform: RowTransform,
    mut emit: impl FnMut(usize, usize, &[u8]) -> bool,
) -> usize {
    if rows == 0 || row_bytes == 0 {
        return 0;
    }
    let mut stack = [0u8; STACK_STRIP_BYTES];
    let mut heap: Vec<u8> = Vec::new();
    let (buf, strip_rows) = if row_bytes <= STACK_STRIP_BYTES {
        (stack.as_mut_slice(), (STACK_STRIP_BYTES / row_bytes).min(rows))
    } else {
        heap.resize(row_bytes, 0);
        (heap.as_mut_slice(), 1)
    };
    let mut written_rows = 0usize;
    while written_rows < rows {
        let chunk_h = (rows - written_rows).min(strip_rows);
        for r in 0..chunk_h {
            let src_start = (written_rows + r) * src_stride_bytes;
            let dst_start = r * row_bytes;
            transform_bytes(
                &data[src_start..src_start + row_bytes],
                &mut buf[dst_start..dst_start + row_bytes],
                transform,
            );
        }
        if !emit(written_rows, chunk_h, &buf[..chunk_h * row_bytes]) {
            break;
        }
        written_rows += chunk_h;
    }
    written_rows
}

#[inline]
fn write_row_to_view(
    view: &mut rune_gpu::WriteOnly<'_, [u8]>,
    dst_start: usize,
    src_row: &[u8],
    transform: RowTransform,
    buf: &mut [u8; TRANSFORM_CHUNK_BYTES],
) {
    let mut off = 0;
    while off < src_row.len() {
        let n = (src_row.len() - off).min(TRANSFORM_CHUNK_BYTES);
        transform_bytes(&src_row[off..off + n], &mut buf[..n], transform);
        view.slice(dst_start + off..dst_start + off + n).copy_from_slice(&buf[..n]);
        off += n;
    }
}

/// Validated byte geometry for staging a 2D texture rectangle (uncompressed or block-compressed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextureWriteLayout {
    pub(crate) row_bytes: u32,
    pub(crate) padded_bytes_per_row: u32,
    pub(crate) block_rows: u32,
    pub(crate) byte_len: usize,
    pub(crate) staged_size: u64,
}

/// Returns the texel height covered by the whole block rows in `rows_len` bytes for a full-width
/// write to a `tex_width`-wide texture of `format`, or `None` when the format has no single block
/// copy size, `tex_width` is zero or block-misaligned, or no valid non-zero block-row count fits.
pub(crate) fn checked_texture_rows_height(
    format: rune_gpu::TextureFormat,
    tex_width: u32,
    rows_len: usize,
) -> Option<u32> {
    if tex_width == 0 {
        return None;
    }
    let block_bytes = format.block_copy_size(None)?;
    let (block_w, block_h) = format.block_dimensions();
    if block_bytes == 0 || block_w == 0 || block_h == 0 || tex_width % block_w != 0 {
        return None;
    }
    let row_bytes = (tex_width / block_w).checked_mul(block_bytes)?;
    let row_bytes_usize = usize::try_from(row_bytes).ok()?;
    let block_rows = u32::try_from(rows_len / row_bytes_usize).ok()?;
    if block_rows == 0 {
        return None;
    }
    block_rows.checked_mul(block_h)
}

/// Validates and computes tightly packed and `ROW_ALIGN`-padded staging layout for a `width × height`
/// rectangle at `(x, y)` inside a `tex_width × tex_height` mip-0 texture of `format`.
///
/// Returns `None` for formats without a single block copy size, zero dimensions, block-misaligned
/// `x`/`y`/`width`/`height`, out-of-bounds rectangles, `padded_bytes_per_row > u32::MAX`, or
/// `staged_size > usize::MAX`.
pub(crate) fn checked_texture_write_layout(
    format: rune_gpu::TextureFormat,
    tex_width: u32,
    tex_height: u32,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
) -> Option<TextureWriteLayout> {
    if width == 0 || height == 0 {
        return None;
    }
    let block_bytes = format.block_copy_size(None)?;
    let (block_w, block_h) = format.block_dimensions();
    if block_bytes == 0 || block_w == 0 || block_h == 0 {
        return None;
    }
    if x % block_w != 0 || y % block_h != 0 || width % block_w != 0 || height % block_h != 0 {
        return None;
    }
    if !x.checked_add(width).is_some_and(|end| end <= tex_width)
        || !y.checked_add(height).is_some_and(|end| end <= tex_height)
    {
        return None;
    }
    let blocks_w = width / block_w;
    let blocks_h = height / block_h;
    let row_bytes = blocks_w.checked_mul(block_bytes)?;
    let row_bytes_usize = usize::try_from(row_bytes).ok()?;
    let blocks_h_usize = usize::try_from(blocks_h).ok()?;
    let byte_len = row_bytes_usize.checked_mul(blocks_h_usize)?;
    let padded_u64 = u64::from(row_bytes).checked_next_multiple_of(ROW_ALIGN)?;
    let padded_bytes_per_row = u32::try_from(padded_u64).ok()?;
    let staged_size = padded_u64.checked_mul(u64::from(blocks_h))?;
    if usize::try_from(staged_size).is_err() {
        return None;
    }
    Some(TextureWriteLayout {
        row_bytes,
        padded_bytes_per_row,
        block_rows: blocks_h,
        byte_len,
        staged_size,
    })
}

/// Validates format compatibility, block alignment, and mip-0 bounds for copying a non-empty
/// `width × height` row band from `(0, src_y)` in `src` to `(0, dst_y)` in `dst`.
pub(crate) fn checked_copy_texture_rows_geometry(
    src_format: rune_gpu::TextureFormat,
    dst_format: rune_gpu::TextureFormat,
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
    src_y: u32,
    dst_y: u32,
    width: u32,
    height: u32,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    if src_format.remove_srgb_suffix() != dst_format.remove_srgb_suffix() {
        return false;
    }
    let (bw, bh) = src_format.block_dimensions();
    if bw == 0 || bh == 0 || dst_format.block_dimensions() != (bw, bh) {
        return false;
    }
    if src_y % bh != 0 || dst_y % bh != 0 || width % bw != 0 || height % bh != 0 {
        return false;
    }
    width <= src_width
        && width <= dst_width
        && src_y.checked_add(height).is_some_and(|end| end <= src_height)
        && dst_y.checked_add(height).is_some_and(|end| end <= dst_height)
}

impl Inner {
    pub(crate) fn has_pending_texture(&self, texture: &rune_gpu::Texture) -> bool {
        self.recorded_textures.contains(texture)
            || self.pending.iter().any(|p| match p {
                Pending::Write { dst: Dst::Rect { texture: t, .. }, .. } => t == texture,
                Pending::CopyTexture { src, dst, .. } => src == texture || dst == texture,
                Pending::Write { dst: Dst::Buffer(..), .. } => false,
            })
    }

    pub(crate) fn note_recorded_textures(&mut self) {
        let recorded = &mut self.recorded_textures;
        let mut push_unique = |texture: &rune_gpu::Texture| {
            if !recorded.contains(texture) {
                recorded.push(texture.clone());
            }
        };
        for p in &self.pending {
            match p {
                Pending::Write { dst: Dst::Rect { texture, .. }, .. } => push_unique(texture),
                Pending::CopyTexture { src, dst, .. } => {
                    push_unique(src);
                    push_unique(dst);
                }
                Pending::Write { dst: Dst::Buffer(..), .. } => {}
            }
        }
    }
}

impl Staging {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn write_texture_wasm(
        &self,
        texture: &rune_gpu::Texture,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        row: u32,
        data: &[u8],
    ) {
        #[cfg(target_arch = "wasm32")]
        self.shared.wasm_queue.write_texture(
            rune_gpu::TexelCopyTextureInfo { texture, mip_level: 0, origin: rune_gpu::Origin3d { x, y, z: 0 }, aspect: rune_gpu::TextureAspect::All },
            data,
            rune_gpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
            rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        );
        #[cfg(not(target_arch = "wasm32"))]
        let _ = (texture, x, y, width, height, row, data);
    }

    /// Stages a write of full-width rows of `texture` from row `y`. `rows` holds them tightly
    /// packed; its length is a whole number of texel (or texel-block) rows. A format without a
    /// single block size (combined depth-stencil), or misaligned dimensions/origin, writes nothing.
    pub fn write_texture_rows(&self, texture: &rune_gpu::Texture, y: u32, rows: &[u8]) {
        let Some(height) = checked_texture_rows_height(texture.format(), texture.width(), rows.len()) else {
            return;
        };
        self.write_texture_rect(texture, 0, y, texture.width(), height, rows);
    }

    /// Stages a write of a tightly packed `width × height` rectangle into `texture` at `(x, y)`.
    /// A rectangle past the texture's mip 0, misaligned for a block-compressed format, whose padded
    /// row stride overflows `u32`, or a format without a single block size (combined depth-stencil),
    /// writes nothing.
    pub fn write_texture_rect(&self, texture: &rune_gpu::Texture, x: u32, y: u32, width: u32, height: u32, data: &[u8]) {
        let Some(layout) = checked_texture_write_layout(
            texture.format(),
            texture.width(),
            texture.height(),
            x,
            y,
            width,
            height,
        ) else {
            return;
        };
        if data.len() < layout.byte_len {
            return;
        }
        let data = &data[..layout.byte_len];
        let full_width = x == 0 && width == texture.width();
        if rune_gpu::direct::try_direct_texture_rect().is_some()
            || (full_width && rune_gpu::direct::try_direct_texture().is_some())
        {
            let has_pending = self.busy() && self.lock().has_pending_texture(texture);
            if !has_pending {
                let wrote = if let Some(direct) = rune_gpu::direct::try_direct_texture_rect() {
                    direct(texture, x, y, width, height, data)
                } else if full_width && let Some(direct) = rune_gpu::direct::try_direct_texture() {
                    direct(texture, y, data)
                } else {
                    false
                };
                if wrote {
                    return self.lock().stats.record_direct(layout.byte_len as u64);
                }
            }
        }
        if cfg!(target_arch = "wasm32") {
            return self.write_texture_wasm(texture, x, y, width, height, layout.row_bytes, data);
        }
        self.with_stage_lock(layout.staged_size, |s, atomics, returned, retired| {
            let (src, at) = s.stage(layout.staged_size, TEX_OFFSET_ALIGN, atomics, returned, retired, |view| {
                if layout.padded_bytes_per_row == layout.row_bytes {
                    return view.copy_from_slice(data);
                }
                let row = layout.row_bytes as usize;
                let padded = layout.padded_bytes_per_row as usize;
                for (r, line) in data.chunks_exact(row).take(layout.block_rows as usize).enumerate() {
                    let start = r * padded;
                    view.slice(start..start + line.len()).copy_from_slice(line);
                }
            });
            s.pending.push(Pending::Write {
                src,
                offset: at,
                size: layout.staged_size,
                dst: Dst::Rect {
                    texture: texture.clone(),
                    x,
                    y,
                    width,
                    height,
                    bytes_per_row: layout.padded_bytes_per_row,
                },
            });
        });
    }

    /// Stages a `width × height` rectangle at `(x, y)` from `data` whose rows are separated by
    /// `src_stride_bytes` (`>= row_bytes`), applying `transform` directly into staging memory
    /// without reading inter-row padding or allocating a full-frame scratch buffer.
    ///
    /// Writes nothing when the rectangle, alignment, `src_stride_bytes`, buffer length
    /// (`(block_rows - 1) * src_stride_bytes + row_bytes`), or `transform` format precondition
    /// (4-byte uncompressed 1×1 texels when `transform != RowTransform::Copy`) fails validation.
    pub fn write_texture_rect_strided(
        &self,
        texture: &rune_gpu::Texture,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        src_stride_bytes: usize,
        data: &[u8],
        transform: RowTransform,
    ) {
        let Some(layout) = checked_texture_write_layout(
            texture.format(),
            texture.width(),
            texture.height(),
            x,
            y,
            width,
            height,
        ) else {
            return;
        };
        let row = layout.row_bytes as usize;
        let rows = layout.block_rows as usize;
        if src_stride_bytes < row {
            return;
        }
        let Some(needed) = rows
            .checked_sub(1)
            .and_then(|n| n.checked_mul(src_stride_bytes))
            .and_then(|v| v.checked_add(row))
        else {
            return;
        };
        if data.len() < needed {
            return;
        }
        let (block_w, block_h) = texture.format().block_dimensions();
        if transform != RowTransform::Copy
            && (texture.format().block_copy_size(None) != Some(4) || (block_w, block_h) != (1, 1))
        {
            return;
        }
        if transform == RowTransform::Copy && src_stride_bytes == row {
            return self.write_texture_rect(texture, x, y, width, height, &data[..layout.byte_len]);
        }
        if let Some(direct) = rune_gpu::direct::try_direct_texture_rect() {
            let has_pending = self.busy() && self.lock().has_pending_texture(texture);
            if !has_pending {
                let written_rows = stream_transformed_strips(
                    &data[..needed],
                    src_stride_bytes,
                    row,
                    rows,
                    transform,
                    |row_off, chunk_h, strip| {
                        direct(
                            texture,
                            x,
                            y + (row_off as u32) * block_h,
                            width,
                            (chunk_h as u32) * block_h,
                            strip,
                        )
                    },
                );
                if written_rows > 0 {
                    self.lock().stats.record_direct((written_rows * row) as u64);
                }
                if written_rows == rows {
                    return;
                }
                let rem_rows = rows - written_rows;
                let rem_y = y + (written_rows as u32) * block_h;
                let rem_h = (rem_rows as u32) * block_h;
                let rem_data = &data[written_rows * src_stride_bytes..needed];
                let Some(rem_layout) = checked_texture_write_layout(
                    texture.format(),
                    texture.width(),
                    texture.height(),
                    x,
                    rem_y,
                    width,
                    rem_h,
                ) else {
                    return;
                };
                return self.stage_texture_rect_strided(
                    texture,
                    x,
                    rem_y,
                    width,
                    rem_h,
                    rem_layout,
                    src_stride_bytes,
                    rem_data,
                    transform,
                );
            }
        }
        self.stage_texture_rect_strided(
            texture,
            x,
            y,
            width,
            height,
            layout,
            src_stride_bytes,
            &data[..needed],
            transform,
        );
    }

    fn stage_texture_rect_strided(
        &self,
        texture: &rune_gpu::Texture,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        layout: TextureWriteLayout,
        src_stride_bytes: usize,
        data: &[u8],
        transform: RowTransform,
    ) {
        let row = layout.row_bytes as usize;
        let padded = layout.padded_bytes_per_row as usize;
        let rows = layout.block_rows as usize;
        if cfg!(target_arch = "wasm32") {
            if transform == RowTransform::Copy {
                let bpr = if rows == 1 {
                    layout.row_bytes
                } else {
                    let Ok(v) = u32::try_from(src_stride_bytes) else {
                        return;
                    };
                    v
                };
                let needed = (rows - 1) * src_stride_bytes + row;
                return self.write_texture_wasm(texture, x, y, width, height, bpr, &data[..needed]);
            }
            debug_assert_eq!(texture.format().block_dimensions(), (1, 1));
            debug_assert_eq!(rows, height as usize);
            stream_transformed_strips(data, src_stride_bytes, row, rows, transform, |row_off, chunk_h, strip| {
                self.write_texture_wasm(texture, x, y + row_off as u32, width, chunk_h as u32, layout.row_bytes, strip);
                true
            });
            return;
        }
        self.with_stage_lock(layout.staged_size, |s, atomics, returned, retired| {
            let (src, at) = s.stage(layout.staged_size, TEX_OFFSET_ALIGN, atomics, returned, retired, |view| {
                if transform == RowTransform::Copy {
                    if src_stride_bytes == row && padded == row {
                        return view.copy_from_slice(&data[..layout.byte_len]);
                    }
                    for r in 0..rows {
                        let src_start = r * src_stride_bytes;
                        let dst_start = r * padded;
                        view.slice(dst_start..dst_start + row).copy_from_slice(&data[src_start..src_start + row]);
                    }
                    return;
                }
                let mut buf = [0u8; TRANSFORM_CHUNK_BYTES];
                for r in 0..rows {
                    let src_start = r * src_stride_bytes;
                    let dst_start = r * padded;
                    write_row_to_view(view, dst_start, &data[src_start..src_start + row], transform, &mut buf);
                }
            });
            s.pending.push(Pending::Write {
                src,
                offset: at,
                size: layout.staged_size,
                dst: Dst::Rect {
                    texture: texture.clone(),
                    x,
                    y,
                    width,
                    height,
                    bytes_per_row: layout.padded_bytes_per_row,
                },
            });
        });
    }

    /// Copies rows `0..rows` from `src` into `dst`, preferring the registered in-place shared
    /// texture copier when available and falling back to a staged GPU-to-GPU copy when `src`
    /// supports `COPY_SRC`. Returns `false` when the copy formats or geometry are invalid
    /// (including zero dimensions, `rows` past either texture's height, or block-misaligned
    /// extents), or when neither path is supported, so callers can fall back safely without
    /// triggering validation errors.
    pub fn try_copy_texture_rows(&self, src: &rune_gpu::Texture, dst: &rune_gpu::Texture, rows: u32) -> bool {
        let width = src.width().min(dst.width());
        let height = rows;
        if !checked_copy_texture_rows_geometry(
            src.format(),
            dst.format(),
            src.width(),
            src.height(),
            dst.width(),
            dst.height(),
            0,
            0,
            width,
            height,
        ) {
            return false;
        }
        let has_copy_src = src.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
        if let Some(direct) = rune_gpu::direct::try_direct_copy_texture_rows() {
            let (has_pending, recorded_active) = if self.busy() {
                let s = self.lock();
                (s.has_pending_texture(src) || s.has_pending_texture(dst), s.recorded_active)
            } else {
                (false, false)
            };
            if has_pending
                && !has_copy_src
                && !recorded_active
                && (self.busy() || self.shared.atomics.submit_queued.load(Ordering::Acquire))
            {
                let prepared = self.with_locked(|s, atomics, returned, retired| {
                    if s.recorded_active {
                        None
                    } else {
                        s.prepare_submit(atomics, returned, retired)
                            .or_else(|| s.pending_submit_target())
                    }
                });
                if let Some((queue, seq)) = prepared {
                    self.flush_submit_queue(&queue, seq);
                }
            }
            let still_pending = self.busy() && {
                let s = self.lock();
                s.has_pending_texture(src) || s.has_pending_texture(dst)
            };
            if !still_pending && direct(src, dst, height) {
                return true;
            }
        }
        if !has_copy_src {
            return false;
        }
        if cfg!(target_arch = "wasm32") {
            let (queue, seq) = {
                let mut s = self.lock();
                let mut encoder = s.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
                    label: Some("rune staging copy_texture_rows"),
                });
                encoder.copy_texture_to_texture(
                    src.as_image_copy(),
                    dst.as_image_copy(),
                    rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
                );
                s.enqueue_submit_cmd(&self.shared.atomics, encoder.finish())
            };
            self.flush_submit_queue(&queue, seq);
            return true;
        }
        let mut s = self.lock();
        s.pending.push(Pending::CopyTexture { src: src.clone(), dst: dst.clone(), width, height });
        self.shared.atomics.busy.store(true, Ordering::Release);
        true
    }

    /// Stages a GPU-to-GPU copy of rows `0..rows` from `src` into `dst`, ordered strictly after
    /// earlier staged writes to `src` and strictly before later writes to `dst`.
    pub fn copy_texture_rows(&self, src: &rune_gpu::Texture, dst: &rune_gpu::Texture, rows: u32) {
        let _copied = self.try_copy_texture_rows(src, dst, rows);
    }
}
