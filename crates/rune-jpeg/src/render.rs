//! Shared MCU-row rolling strip pool and full-plane fallback renderer bridging decoded blocks or
//! coefficient planes into `color::upsample_row_integer` / `color::sample_general_row` and
//! `color::convert_row`.

use alloc::vec::Vec;

use crate::color::{
    OutputFormat, ROW_TILE_PIXELS, UpsampleFilter, append_row, convert_row, sample_general_row,
    upsample_row_integer, vertical_pair_integer,
};
use crate::error::{DecodeLimits, JpegError, try_alloc_vec, try_alloc_zeroed};
use crate::idct::{idct_8x8, idct_dc_only};
use crate::info::{ColorSpace, FrameHeader, MAX_COMPONENTS};

/// Sequential row-by-row output sink (`y = 0, 1, ..., height - 1`).
pub(crate) enum RowSink<'a> {
    /// Pre-reserved `Vec<u8>` filled sequentially without pre-zeroing.
    Append(&'a mut Vec<u8>),
    /// Caller-supplied tightly packed pixel buffer of exact length `height * row_stride`.
    Slice(&'a mut [u8]),
    /// Caller-supplied streaming callback receiving `row_stride` bytes per scanline.
    Callback(&'a mut dyn FnMut(&[u8]) -> Result<(), JpegError>),
}

struct RowScratch {
    tile: [u8; ROW_TILE_PIXELS * 4],
    row: Vec<u8>,
}

impl RowScratch {
    fn new(dst: &RowSink<'_>, row_stride: usize, max_bytes: usize) -> Result<Self, JpegError> {
        let row = match dst {
            RowSink::Callback(_) if row_stride > ROW_TILE_PIXELS * 4 => {
                try_alloc_zeroed(row_stride, max_bytes)?
            }
            RowSink::Append(_) | RowSink::Slice(_) | RowSink::Callback(_) => Vec::new(),
        };
        Ok(Self { tile: [0u8; ROW_TILE_PIXELS * 4], row })
    }
}

impl RowSink<'_> {
    #[inline]
    fn write_row(
        &mut self,
        y: usize,
        row_stride: usize,
        color_space: ColorSpace,
        format: OutputFormat,
        planes: &[&[u8]; 4],
        w: usize,
        scratch: &mut RowScratch,
    ) -> Result<(), JpegError> {
        match self {
            Self::Append(out) => {
                debug_assert_eq!(out.len(), y * row_stride);
                append_row(color_space, format, planes, w, &mut scratch.tile, out);
                Ok(())
            }
            Self::Slice(dst) => {
                let dst_off = y * row_stride;
                convert_row(color_space, format, planes, w, &mut dst[dst_off..dst_off + row_stride]);
                Ok(())
            }
            Self::Callback(cb) => {
                let buf = if row_stride <= scratch.tile.len() {
                    &mut scratch.tile[..row_stride]
                } else {
                    &mut scratch.row[..row_stride]
                };
                convert_row(color_space, format, planes, w, buf);
                cb(buf)
            }
        }
    }
}

/// One MCU row of decoded planar `u8` samples for all active components.
pub(crate) struct StripBuffers {
    pub(crate) planes: [Vec<u8>; MAX_COMPONENTS],
    pub(crate) strides: [usize; MAX_COMPONENTS],
    pub(crate) heights: [usize; MAX_COMPONENTS],
}

impl StripBuffers {
    fn total_bytes(frame: &FrameHeader) -> Option<u64> {
        let mut total = 0u64;
        for i in 0..frame.num_components {
            let c = frame.components[i];
            let stride = (frame.mcus_x as u64).checked_mul(u64::from(c.h_samp) * 8)?;
            let height = u64::from(c.v_samp) * 8;
            total = total.checked_add(stride.checked_mul(height)?)?;
        }
        Some(total)
    }

    fn total_stride_bytes(frame: &FrameHeader) -> Option<u64> {
        let mut total = 0u64;
        for i in 0..frame.num_components {
            let c = frame.components[i];
            let stride = (frame.mcus_x as u64).checked_mul(u64::from(c.h_samp) * 8)?;
            total = total.checked_add(stride)?;
        }
        Some(total)
    }

    fn alloc(frame: &FrameHeader, max_bytes: usize) -> Result<Self, JpegError> {
        let mut planes = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        let mut strides = [0usize; MAX_COMPONENTS];
        let mut heights = [0usize; MAX_COMPONENTS];
        for i in 0..frame.num_components {
            let c = frame.components[i];
            let stride = frame.mcus_x * usize::from(c.h_samp) * 8;
            let height = usize::from(c.v_samp) * 8;
            planes[i] = try_alloc_zeroed(stride * height, max_bytes)?;
            strides[i] = stride;
            heights[i] = height;
        }
        Ok(Self { planes, strides, heights })
    }

    #[inline]
    fn row(&self, comp: usize, r: usize) -> &[u8] {
        let s = self.strides[comp];
        &self.planes[comp][r * s..(r + 1) * s]
    }
}

/// Validates the rolling strip-pool byte budget for `frame` and `filter` against `limits`.
pub(crate) fn check_strip_pool_bytes(
    frame: &FrameHeader,
    filter: UpsampleFilter,
    limits: DecodeLimits,
) -> Result<(), JpegError> {
    let oom = || JpegError::MemoryLimitExceeded { needed: None, max: limits.max_bytes };
    let strip_bytes = StripBuffers::total_bytes(frame).ok_or_else(oom)?;
    let need_neighbor = filter == UpsampleFilter::Triangle && frame.max_v > 1;
    let prev_bytes = if need_neighbor {
        StripBuffers::total_stride_bytes(frame).ok_or_else(oom)?
    } else {
        0
    };
    let mut scratch_count = 0u64;
    for i in 0..frame.num_components {
        let c = frame.components[i];
        if usize::from(c.h_samp) < frame.max_h || usize::from(c.v_samp) < frame.max_v {
            scratch_count += 1;
        }
    }
    let scratch_bytes = u64::from(frame.width).checked_mul(scratch_count).ok_or_else(oom)?;
    let strips_needed = if need_neighbor && frame.mcus_y > 1 { 2u64 } else { 1u64 };
    let pool_bytes = strip_bytes
        .checked_mul(strips_needed)
        .and_then(|v| v.checked_add(prev_bytes))
        .and_then(|v| v.checked_add(scratch_bytes))
        .ok_or_else(oom)?;
    limits.check_bytes(pool_bytes)?;
    Ok(())
}

/// Drives MCU-row rendering through a 1-strip or rolling 2-strip pool (preserving the previous
/// strip's final row and peeking at the next strip's first row so triangle upsampling has zero
/// seams across MCU-row boundaries).
pub(crate) fn run_rolling_strips<F>(
    frame: &FrameHeader,
    color_space: ColorSpace,
    format: OutputFormat,
    filter: UpsampleFilter,
    limits: DecodeLimits,
    mut dst: RowSink<'_>,
    mut fill_row: F,
) -> Result<(), JpegError>
where
    F: FnMut(usize, &mut StripBuffers) -> Result<(), JpegError>,
{
    let w = frame.width as usize;
    let need_neighbor = filter == UpsampleFilter::Triangle && frame.max_v > 1;
    check_strip_pool_bytes(frame, filter, limits)?;

    let mut cur = StripBuffers::alloc(frame, limits.max_bytes)?;
    let mut next = if need_neighbor && frame.mcus_y > 1 {
        Some(StripBuffers::alloc(frame, limits.max_bytes)?)
    } else {
        None
    };
    let mut prev_last = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut scratch = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for i in 0..frame.num_components {
        if need_neighbor && frame.mcus_y > 1 {
            prev_last[i] = try_alloc_vec(cur.strides[i], limits.max_bytes)?;
        }
        let c = frame.components[i];
        if usize::from(c.h_samp) < frame.max_h || usize::from(c.v_samp) < frame.max_v {
            scratch[i] = try_alloc_zeroed(w, limits.max_bytes)?;
        }
    }

    let row_stride = w * format.channels(color_space);
    let mut row_scratch = RowScratch::new(&dst, row_stride, limits.max_bytes)?;
    fill_row(0, &mut cur)?;
    for my in 0..frame.mcus_y {
        let has_next = my + 1 < frame.mcus_y;
        if has_next {
            if let Some(ref mut nxt) = next {
                fill_row(my + 1, nxt)?;
            }
        }
        emit_mcu_row(
            frame,
            color_space,
            format,
            filter,
            my,
            if my > 0 && need_neighbor { Some(&prev_last) } else { None },
            &cur,
            if has_next { next.as_ref() } else { None },
            &mut scratch,
            &mut row_scratch,
            &mut dst,
        )?;
        if has_next {
            if let Some(ref mut nxt) = next {
                for i in 0..frame.num_components {
                    let last_r = cur.heights[i] - 1;
                    prev_last[i].clear();
                    prev_last[i].extend_from_slice(cur.row(i, last_r));
                }
                core::mem::swap(&mut cur, nxt);
            } else {
                fill_row(my + 1, &mut cur)?;
            }
        }
    }
    Ok(())
}

fn emit_mcu_row(
    frame: &FrameHeader,
    color_space: ColorSpace,
    format: OutputFormat,
    filter: UpsampleFilter,
    my: usize,
    prev_last: Option<&[Vec<u8>; MAX_COMPONENTS]>,
    cur: &StripBuffers,
    next: Option<&StripBuffers>,
    scratch: &mut [Vec<u8>; MAX_COMPONENTS],
    row_scratch: &mut RowScratch,
    dst: &mut RowSink<'_>,
) -> Result<(), JpegError> {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let mcu_h = frame.max_v * 8;
    let y0 = my * mcu_h;
    let y1 = (y0 + mcu_h).min(h);
    let bpp = format.channels(color_space);
    let row_stride = w * bpp;

    for y in y0..y1 {
        let mut use_scratch = [false; MAX_COMPONENTS];
        let mut direct_row = [0usize; MAX_COMPONENTS];

        for i in 0..frame.num_components {
            let c = frame.components[i];
            let rx = frame.max_h / usize::from(c.h_samp);
            let ry = frame.max_v / usize::from(c.v_samp);
            let strip_h = cur.heights[i];
            let (comp_w, comp_h) = frame.comp_size(i);
            let (cy, near_cy) = vertical_pair_integer(y, ry, comp_h);
            let base_cy = my * strip_h;
            let local_cy = cy - base_cy;

            if rx == 1 && (ry == 1 || filter == UpsampleFilter::Nearest) {
                direct_row[i] = local_cy;
                continue;
            }
            let cur_row = cur.row(i, local_cy);
            let near_row = if near_cy < base_cy {
                prev_last.map_or(cur_row, |p| p[i].as_slice())
            } else if near_cy >= base_cy + strip_h {
                next.map_or(cur_row, |n| n.row(i, 0))
            } else {
                cur.row(i, near_cy - base_cy)
            };
            upsample_row_integer(cur_row, near_row, comp_w, w, rx, ry, y, filter, &mut scratch[i]);
            use_scratch[i] = true;
        }

        let pick = |i: usize| -> &[u8] {
            if i >= frame.num_components {
                &[]
            } else if use_scratch[i] {
                &scratch[i]
            } else {
                cur.row(i, direct_row[i])
            }
        };
        let planes = [pick(0), pick(1), pick(2), pick(3)];
        dst.write_row(y, row_stride, color_space, format, &planes, w, row_scratch)?;
    }
    Ok(())
}

/// Inverse-transforms one MCU row from buffered progressive/multi-scan coefficient planes into
/// `strip`.
pub(crate) fn idct_mcu_row_from_coeffs(
    frame: &FrameHeader,
    coeffs: &[Vec<i16>; MAX_COMPONENTS],
    quants: &[[u16; 64]; MAX_COMPONENTS],
    my: usize,
    strip: &mut StripBuffers,
) {
    for i in 0..frame.num_components {
        let c = frame.components[i];
        let h = usize::from(c.h_samp);
        let v = usize::from(c.v_samp);
        let (pbx, _) = frame.padded_blocks(i);
        let stride = strip.strides[i];
        let q = &quants[i];
        let cbuf = &coeffs[i];
        for vy in 0..v {
            let by = my * v + vy;
            for bx in 0..(frame.mcus_x * h) {
                let off = (by * pbx + bx) * 64;
                if let Ok(block) = <&[i16; 64]>::try_from(&cbuf[off..off + 64]) {
                    let dst_slice = &mut strip.planes[i][(vy * 8) * stride + bx * 8..];
                    if block[1..].iter().all(|&v| v == 0) {
                        idct_dc_only(block[0], q[0], dst_slice, stride);
                    } else {
                        idct_8x8(block, q, dst_slice, stride);
                    }
                }
            }
        }
    }
}

/// Full-plane fallback for arbitrary non-dividing sampling factors (such as `3:2`).
pub(crate) fn render_coeffs_general(
    frame: &FrameHeader,
    coeffs: &[Vec<i16>; MAX_COMPONENTS],
    quants: &[[u16; 64]; MAX_COMPONENTS],
    color_space: ColorSpace,
    format: OutputFormat,
    filter: UpsampleFilter,
    limits: DecodeLimits,
    mut dst: RowSink<'_>,
) -> Result<(), JpegError> {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let oom = || JpegError::MemoryLimitExceeded { needed: None, max: limits.max_bytes };
    let mut total_bytes = (w as u64).checked_mul(frame.num_components as u64).ok_or_else(oom)?;
    let mut strides = [0usize; MAX_COMPONENTS];
    let mut heights = [0usize; MAX_COMPONENTS];
    for i in 0..frame.num_components {
        let (pbx, pby) = frame.padded_blocks(i);
        let nb = (pbx as u64)
            .checked_mul(8)
            .and_then(|s| (pby as u64).checked_mul(8).and_then(|ph| s.checked_mul(ph)))
            .ok_or_else(oom)?;
        total_bytes = total_bytes.checked_add(nb).ok_or_else(oom)?;
        strides[i] = pbx * 8;
        heights[i] = pby * 8;
    }
    limits.check_bytes(total_bytes)?;

    let mut planes = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    let mut rows = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for i in 0..frame.num_components {
        let (pbx, pby) = frame.padded_blocks(i);
        let stride = strides[i];
        let mut plane = try_alloc_zeroed(stride * heights[i], limits.max_bytes)?;
        let q = &quants[i];
        let cbuf = &coeffs[i];
        for by in 0..pby {
            for bx in 0..pbx {
                let off = (by * pbx + bx) * 64;
                if let Ok(block) = <&[i16; 64]>::try_from(&cbuf[off..off + 64]) {
                    idct_8x8(block, q, &mut plane[(by * 8) * stride + bx * 8..], stride);
                }
            }
        }
        planes[i] = plane;
        rows[i] = try_alloc_zeroed(w, limits.max_bytes)?;
    }

    let bpp = format.channels(color_space);
    let row_stride = w * bpp;
    let mut row_scratch = RowScratch::new(&dst, row_stride, limits.max_bytes)?;
    for y in 0..h {
        for i in 0..frame.num_components {
            let c = frame.components[i];
            let (cw, ch) = frame.comp_size(i);
            sample_general_row(
                &planes[i],
                strides[i],
                cw,
                ch,
                usize::from(c.h_samp),
                usize::from(c.v_samp),
                frame.max_h,
                frame.max_v,
                w,
                y,
                filter,
                &mut rows[i],
            );
        }
        let slices: [&[u8]; 4] = [&rows[0], &rows[1], &rows[2], &rows[3]];
        dst.write_row(y, row_stride, color_space, format, &slices, w, &mut row_scratch)?;
    }
    Ok(())
}
