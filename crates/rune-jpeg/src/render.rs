//! Shared MCU-row rolling strip pool and streaming general-ratio renderer bridging decoded blocks
//! or coefficient planes into `color::upsample_row_integer` / `color::sample_general_row` and
//! `color::convert_row`.

use alloc::vec::Vec;

use crate::color::{
    FUSED_TILE_PIXELS, FusedYCbCr, OutputFormat, ROW_TILE_PIXELS, UpsampleFilter, YCbCrH2Row,
    append_row, append_ycbcr_h2_row, convert_row, convert_ycbcr_h2_row, general_vertical_tap,
    sample_general_row, upsample_row_integer, vertical_pair_integer,
};
use crate::error::{DecodeLimits, JpegError, try_alloc_vec, try_alloc_zeroed};
use crate::idct::{idct_8x8, idct_block_scaled, idct_dc_only};
use crate::info::{ColorSpace, FrameHeader, MAX_COMPONENTS};
use crate::scale::IdctScale;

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
                try_alloc_vec(row_stride, max_bytes)?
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
                if row_stride <= scratch.tile.len() {
                    convert_row(color_space, format, planes, w, &mut scratch.tile[..row_stride]);
                    cb(&scratch.tile[..row_stride])
                } else {
                    if scratch.row.is_empty() {
                        append_row(
                            color_space,
                            format,
                            planes,
                            w,
                            &mut scratch.tile,
                            &mut scratch.row,
                        );
                    } else {
                        convert_row(color_space, format, planes, w, &mut scratch.row[..row_stride]);
                    }
                    debug_assert_eq!(scratch.row.len(), row_stride);
                    cb(&scratch.row[..row_stride])
                }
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
    fn total_bytes(frame: &FrameHeader, block_size: usize) -> Option<u64> {
        let bs = block_size as u64;
        let mut total = 0u64;
        for i in 0..frame.num_components {
            let c = frame.components[i];
            let stride = (frame.mcus_x as u64).checked_mul(u64::from(c.h_samp) * bs)?;
            let height = u64::from(c.v_samp) * bs;
            total = total.checked_add(stride.checked_mul(height)?)?;
        }
        Some(total)
    }

    fn total_stride_bytes(frame: &FrameHeader, block_size: usize) -> Option<u64> {
        let bs = block_size as u64;
        let mut total = 0u64;
        for i in 0..frame.num_components {
            let c = frame.components[i];
            let stride = (frame.mcus_x as u64).checked_mul(u64::from(c.h_samp) * bs)?;
            total = total.checked_add(stride)?;
        }
        Some(total)
    }

    fn alloc(frame: &FrameHeader, block_size: usize, max_bytes: usize) -> Result<Self, JpegError> {
        let mut planes = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
        let mut strides = [0usize; MAX_COMPONENTS];
        let mut heights = [0usize; MAX_COMPONENTS];
        for i in 0..frame.num_components {
            let c = frame.components[i];
            let stride = frame.mcus_x * usize::from(c.h_samp) * block_size;
            let height = usize::from(c.v_samp) * block_size;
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

/// Validates the rolling strip-pool byte budget for `frame`, `block_size`, and `filter` against
/// `limits`.
pub(crate) fn check_strip_pool_bytes(
    frame: &FrameHeader,
    block_size: usize,
    filter: UpsampleFilter,
    limits: DecodeLimits,
) -> Result<(), JpegError> {
    let oom = || JpegError::MemoryLimitExceeded { needed: None, max: limits.max_bytes };
    let strip_bytes = StripBuffers::total_bytes(frame, block_size).ok_or_else(oom)?;
    let need_neighbor = filter == UpsampleFilter::Triangle && frame.max_v > 1;
    let prev_bytes = if need_neighbor {
        StripBuffers::total_stride_bytes(frame, block_size).ok_or_else(oom)?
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
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_rolling_strips<F>(
    frame: &FrameHeader,
    block_size: usize,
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
    let fused = if matches!(dst, RowSink::Callback(_)) {
        None
    } else {
        fused_ycbcr_config(frame, color_space, format, filter)
    };
    check_strip_pool_bytes(frame, block_size, filter, limits)?;

    let mut cur = StripBuffers::alloc(frame, block_size, limits.max_bytes)?;
    let mut next = if need_neighbor && frame.mcus_y > 1 {
        Some(StripBuffers::alloc(frame, block_size, limits.max_bytes)?)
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
        if fused.is_none()
            && (usize::from(c.h_samp) < frame.max_h || usize::from(c.v_samp) < frame.max_v)
        {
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
            block_size,
            color_space,
            format,
            filter,
            fused,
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

enum FusedDst<'a> {
    Slice(&'a mut [u8]),
    Append(&'a mut Vec<u8>, &'a mut [u8; FUSED_TILE_PIXELS * 4]),
}

fn fused_ycbcr_config(
    frame: &FrameHeader,
    color_space: ColorSpace,
    format: OutputFormat,
    filter: UpsampleFilter,
) -> Option<(FusedYCbCr, usize, bool)> {
    if color_space != ColorSpace::YCbCr || frame.num_components != 3 {
        return None;
    }
    let rgba = match format {
        OutputFormat::Rgba8 => true,
        OutputFormat::Rgb8 => false,
        OutputFormat::Raw => return None,
    };
    let (y, cb, cr) = (frame.components[0], frame.components[1], frame.components[2]);
    if usize::from(y.h_samp) != frame.max_h
        || usize::from(y.v_samp) != frame.max_v
        || cb.h_samp != cr.h_samp
        || cb.v_samp != cr.v_samp
        || usize::from(cb.h_samp) * 2 != frame.max_h
    {
        return None;
    }
    let ry = if usize::from(cb.v_samp) == frame.max_v {
        1
    } else if usize::from(cb.v_samp) * 2 == frame.max_v {
        2
    } else {
        return None;
    };
    let mode = match (filter, ry) {
        (UpsampleFilter::Nearest, _) => FusedYCbCr::H2Nearest,
        (UpsampleFilter::Triangle, 1) => FusedYCbCr::H2V1Triangle,
        (UpsampleFilter::Triangle, _) => FusedYCbCr::H2V2Triangle,
    };
    Some((mode, ry, rgba))
}

fn emit_mcu_row_fused(
    frame: &FrameHeader,
    (mode, ry, rgba): (FusedYCbCr, usize, bool),
    my: usize,
    (y0, y1, row_stride): (usize, usize, usize),
    prev_last: Option<&[Vec<u8>; MAX_COMPONENTS]>,
    cur: &StripBuffers,
    next: Option<&StripBuffers>,
    mut dst: FusedDst<'_>,
) {
    let (w, strip_h, (comp_w, comp_h)) = (frame.width as usize, cur.heights[1], frame.comp_size(1));
    let base_cy = my * strip_h;
    for y in y0..y1 {
        let (cy, near_cy) = vertical_pair_integer(y, ry, comp_h);
        let (cb_cur, cr_cur) = (cur.row(1, cy - base_cy), cur.row(2, cy - base_cy));
        let (cb_near, cr_near) = if mode != FusedYCbCr::H2V2Triangle || near_cy == cy {
            (cb_cur, cr_cur)
        } else if near_cy < base_cy {
            (prev_last.map_or(cb_cur, |p| p[1].as_slice()), prev_last.map_or(cr_cur, |p| p[2].as_slice()))
        } else if near_cy >= base_cy + strip_h {
            (next.map_or(cb_cur, |n| n.row(1, 0)), next.map_or(cr_cur, |n| n.row(2, 0)))
        } else {
            (cur.row(1, near_cy - base_cy), cur.row(2, near_cy - base_cy))
        };
        let row = YCbCrH2Row { y: cur.row(0, y - y0), cb_cur, cb_near, cr_cur, cr_near, comp_w };
        match &mut dst {
            FusedDst::Slice(slice) => {
                let off = y * row_stride;
                convert_ycbcr_h2_row(mode, rgba, row, w, &mut slice[off..off + row_stride]);
            }
            FusedDst::Append(out, tile) => {
                debug_assert_eq!(out.len(), y * row_stride);
                append_ycbcr_h2_row(mode, rgba, row, w, tile, out);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_mcu_row(
    frame: &FrameHeader,
    block_size: usize,
    color_space: ColorSpace,
    format: OutputFormat,
    filter: UpsampleFilter,
    fused: Option<(FusedYCbCr, usize, bool)>,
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
    let mcu_h = frame.max_v * block_size;
    let y0 = my * mcu_h;
    let y1 = (y0 + mcu_h).min(h);
    let bpp = format.channels(color_space);
    let row_stride = w * bpp;
    if let Some(cfg) = fused {
        let span = (y0, y1, row_stride);
        match dst {
            RowSink::Slice(s) => emit_mcu_row_fused(frame, cfg, my, span, prev_last, cur, next, FusedDst::Slice(s)),
            RowSink::Append(out) => {
                let mut tile = [0u8; FUSED_TILE_PIXELS * 4];
                emit_mcu_row_fused(frame, cfg, my, span, prev_last, cur, next, FusedDst::Append(out, &mut tile));
            }
            RowSink::Callback(_) => unreachable!("Callback disables fused YCbCr path"),
        }
        return Ok(());
    }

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
    scale: IdctScale,
    strip: &mut StripBuffers,
) {
    let bs = scale.block_size();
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
                    let dst_slice = &mut strip.planes[i][(vy * bs) * stride + bx * bs..];
                    idct_block_scaled(block, q, dst_slice, stride, scale);
                }
            }
        }
    }
}

#[inline]
fn idct_block(block: &[i16; 64], quant: &[u16; 64], dst: &mut [u8], stride: usize) {
    if block[1..].iter().all(|&v| v == 0) {
        idct_dc_only(block[0], quant[0], dst, stride);
    } else {
        idct_8x8(block, quant, dst, stride);
    }
}

/// Rolling single block-row (8-scanline) cache plus the prior band's trailing row for one
/// component in [`render_coeffs_general`].
struct GeneralBand {
    band: Vec<u8>,
    prev_last: Vec<u8>,
    stride: usize,
    comp_w: usize,
    comp_h: usize,
    blocks_x: usize,
    padded_bx: usize,
    cur_by: Option<usize>,
    need_v_blend: bool,
    direct: bool,
}

impl GeneralBand {
    const fn empty() -> Self {
        Self {
            band: Vec::new(),
            prev_last: Vec::new(),
            stride: 0,
            comp_w: 0,
            comp_h: 0,
            blocks_x: 0,
            padded_bx: 0,
            cur_by: None,
            need_v_blend: false,
            direct: false,
        }
    }

    #[inline]
    fn row_active(&self, local_y: usize) -> &[u8] {
        let off = local_y * self.stride;
        &self.band[off..off + self.comp_w]
    }

    fn ensure_block_row(&mut self, target_by: usize, cbuf: &[i16], quant: &[u16; 64]) {
        if self.cur_by == Some(target_by) {
            return;
        }
        // `v_samp <= max_v` guarantees `y1` advances by at most 1 per scanline, so `target_by`
        // starts at 0 and steps strictly forward by 1.
        debug_assert!(self.cur_by.map_or(target_by == 0, |prev| target_by == prev + 1));
        if self.need_v_blend && self.cur_by.is_some() {
            let last_off = 7 * self.stride;
            self.prev_last.clear();
            self.prev_last.extend_from_slice(&self.band[last_off..last_off + self.comp_w]);
        }
        for bx in 0..self.blocks_x {
            let off = (target_by * self.padded_bx + bx) * 64;
            if let Ok(block) = <&[i16; 64]>::try_from(&cbuf[off..off + 64]) {
                idct_block(block, quant, &mut self.band[bx * 8..], self.stride);
            }
        }
        self.cur_by = Some(target_by);
    }
}

/// Streaming 8-row rolling-band renderer for arbitrary non-dividing sampling factors (such as
/// `3:2`), avoiding full-frame `u8` plane allocation and pre-zeroing.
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
    let mut total_bytes = 0u64;
    for i in 0..frame.num_components {
        let c = frame.components[i];
        let h_samp = usize::from(c.h_samp);
        let v_samp = usize::from(c.v_samp);
        let (comp_w, _) = frame.comp_size(i);
        let (blocks_x, blocks_y) = frame.comp_blocks(i);
        let band_bytes = (blocks_x as u64).checked_mul(64).ok_or_else(oom)?;
        let need_v_blend = filter == UpsampleFilter::Triangle && v_samp < frame.max_v;
        let direct = h_samp == frame.max_h && !need_v_blend;
        let prev_bytes = if need_v_blend && blocks_y > 1 { comp_w as u64 } else { 0 };
        let row_bytes = if direct { 0 } else { w as u64 };
        total_bytes = total_bytes
            .checked_add(band_bytes)
            .and_then(|v| v.checked_add(prev_bytes))
            .and_then(|v| v.checked_add(row_bytes))
            .ok_or_else(oom)?;
    }
    limits.check_bytes(total_bytes)?;

    let mut bands = [const { GeneralBand::empty() }; MAX_COMPONENTS];
    let mut rows = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for i in 0..frame.num_components {
        let c = frame.components[i];
        let h_samp = usize::from(c.h_samp);
        let v_samp = usize::from(c.v_samp);
        let (comp_w, comp_h) = frame.comp_size(i);
        let (blocks_x, blocks_y) = frame.comp_blocks(i);
        let (padded_bx, _) = frame.padded_blocks(i);
        let stride = blocks_x * 8;
        let need_v_blend = filter == UpsampleFilter::Triangle && v_samp < frame.max_v;
        let direct = h_samp == frame.max_h && !need_v_blend;
        let band = try_alloc_zeroed(stride * 8, limits.max_bytes)?;
        let prev_last = if need_v_blend && blocks_y > 1 {
            try_alloc_vec(comp_w, limits.max_bytes)?
        } else {
            Vec::new()
        };
        bands[i] = GeneralBand {
            band,
            prev_last,
            stride,
            comp_w,
            comp_h,
            blocks_x,
            padded_bx,
            cur_by: None,
            need_v_blend,
            direct,
        };
        if !direct {
            rows[i] = try_alloc_zeroed(w, limits.max_bytes)?;
        }
    }

    let bpp = format.channels(color_space);
    let row_stride = w * bpp;
    let mut row_scratch = RowScratch::new(&dst, row_stride, limits.max_bytes)?;
    for y in 0..h {
        let mut direct_row = [None; MAX_COMPONENTS];
        for i in 0..frame.num_components {
            let c = frame.components[i];
            let h_samp = usize::from(c.h_samp);
            let v_samp = usize::from(c.v_samp);
            if bands[i].direct {
                let sy = if v_samp == frame.max_v {
                    y
                } else {
                    (y * v_samp / frame.max_v).min(bands[i].comp_h - 1)
                };
                bands[i].ensure_block_row(sy >> 3, &coeffs[i], &quants[i]);
                direct_row[i] = Some(sy & 7);
                continue;
            }
            let v_filter = if bands[i].need_v_blend { filter } else { UpsampleFilter::Nearest };
            let (y0, y1, fy) =
                general_vertical_tap(y, v_samp, frame.max_v, bands[i].comp_h, v_filter);
            bands[i].ensure_block_row(y1 >> 3, &coeffs[i], &quants[i]);
            let b = &bands[i];
            let r1 = b.row_active(y1 & 7);
            let r0 = if (y0 >> 3) == (y1 >> 3) {
                b.row_active(y0 & 7)
            } else {
                debug_assert_eq!(y0 + 1, y1);
                debug_assert_eq!(y1 & 7, 0);
                &b.prev_last[..b.comp_w]
            };
            sample_general_row(
                r0,
                r1,
                fy,
                b.comp_w,
                h_samp,
                frame.max_h,
                frame.max_v,
                w,
                filter,
                &mut rows[i],
            );
        }
        let pick = |i: usize| -> &[u8] {
            if i >= frame.num_components {
                &[]
            } else if let Some(local_y) = direct_row[i] {
                bands[i].row_active(local_y)
            } else {
                &rows[i]
            }
        };
        let slices = [pick(0), pick(1), pick(2), pick(3)];
        dst.write_row(y, row_stride, color_space, format, &slices, w, &mut row_scratch)?;
    }
    Ok(())
}
