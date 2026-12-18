//! Direct CPU-side buffer/texture write, texture layout validation, and shared texture row-copy
//! hooks for [`Staging`].

use std::sync::atomic::Ordering;

pub use rune_gpu::direct::{
    Direct, DirectCopyTextureRows, DirectTexture, DirectTextureRect, set_direct,
    set_direct_copy_texture_rows, set_direct_texture, set_direct_texture_rect,
};

use crate::{Dst, Inner, Pending, ROW_ALIGN, Staging, TEX_OFFSET_ALIGN};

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
