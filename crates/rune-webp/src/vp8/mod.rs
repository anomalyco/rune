//! RFC 6386 VP8 intra-frame (keyframe) lossy decoder with BT.601 YUV420 output.

mod bool_dec;
mod loop_filter;
mod pred;
mod transform;
mod tree;

use alloc::vec::Vec;

use crate::error::{DecodeLimits, WebpError, try_alloc_filled, try_alloc_vec};
use crate::vp8::bool_dec::BoolDecoder;
use crate::vp8::loop_filter::{LoopFilterHeader, apply_loop_filter, pack_mb_lf};
use crate::vp8::pred::{predict_4x4, predict_square};
use crate::vp8::transform::{
    QuantFactors, YuvPlanes, idct4x4_add, idct4x4_add_dc, inverse_wht4x4, yuv420_to_rgb,
    yuv420_to_rgb_vec, yuv420_to_rgb_with_alpha,
};
use crate::vp8::tree::{
    B_DC_PRED, B_PRED, BMODE_TREE, COEFF_UPDATE_PROBS, DEFAULT_COEFF_PROBS, KF_BMODE_PROBS,
    KF_UV_MODE_PROBS, KF_YMODE_PROBS, KF_YMODE_TREE, MB_SEGMENT_TREE, UV_MODE_TREE, decode_coeffs,
    ymode_to_bmode,
};

const VP8_START_CODE: [u8; 3] = [0x9d, 0x01, 0x2a];
const MAX_PARTITIONS: usize = 8;

/// Parsed 10-byte uncompressed `VP8 ` keyframe header.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Vp8Header {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) first_part_size: usize,
}

/// Parses and validates a 10-byte `VP8 ` uncompressed keyframe header against `limits`.
pub(crate) fn parse_header(data: &[u8], limits: DecodeLimits) -> Result<Vp8Header, WebpError> {
    if data.len() < 10 {
        return Err(WebpError::UnexpectedEof);
    }
    let tag = u32::from_le_bytes([data[0], data[1], data[2], 0]);
    if (tag & 1) != 0 {
        return Err(WebpError::UnsupportedFormat);
    }
    let version = (tag >> 1) & 7;
    if version > 3 {
        return Err(WebpError::UnsupportedFormat);
    }
    // RFC 6386 Section 9.1 / libwebp: WebP VP8 keyframes must be visible display frames.
    if ((tag >> 4) & 1) == 0 {
        return Err(WebpError::UnsupportedFormat);
    }
    let first_part_size = (tag >> 5) as usize;
    if data[3..6] != VP8_START_CODE {
        return Err(WebpError::InvalidHeader);
    }
    let width = u32::from(u16::from_le_bytes([data[6], data[7]]) & 0x3fff);
    let height = u32::from(u16::from_le_bytes([data[8], data[9]]) & 0x3fff);
    let _ = limits.check_dimensions(width, height)?;
    let part_end = 10usize.checked_add(first_part_size).ok_or(WebpError::UnexpectedEof)?;
    if first_part_size == 0 || part_end > data.len() {
        return Err(WebpError::UnexpectedEof);
    }
    Ok(Vp8Header { width, height, first_part_size })
}

#[derive(Clone, Copy, Debug)]
struct SegmentHeader {
    enabled: bool,
    update_map: bool,
    abs_mode: bool,
    quant: [i8; 4],
    lf: [i8; 4],
    tree_probs: [u8; 3],
}

impl Default for SegmentHeader {
    fn default() -> Self {
        Self {
            enabled: false,
            update_map: false,
            // Matches libwebp (`absolute_delta_ = 1`) and image-webp (`delta_values = false`).
            abs_mode: true,
            quant: [0; 4],
            lf: [0; 4],
            tree_probs: [255; 3],
        }
    }
}

pub(crate) struct DecodedPlanes {
    pub(crate) width: usize,
    pub(crate) height: usize,
    y_plane: Vec<u8>,
    u_plane: Vec<u8>,
    v_plane: Vec<u8>,
    y_stride: usize,
    uv_stride: usize,
}

impl DecodedPlanes {
    /// Writes RGB channels into packed `RGBA8` `dst`, preserving existing `dst[i * 4 + 3]` alpha.
    pub(crate) fn write_rgba8_keep_alpha(&self, dst: &mut [u8]) {
        yuv420_to_rgb_with_alpha::<4, true>(
            self.width,
            self.height,
            YuvPlanes {
                y: &self.y_plane,
                u: &self.u_plane,
                v: &self.v_plane,
                y_stride: self.y_stride,
                uv_stride: self.uv_stride,
            },
            dst,
        );
    }

    /// Appends opaque `RGBA8` pixels into a pre-reserved `dst` without pre-zeroing.
    pub(crate) fn write_rgba8_vec(&self, dst: &mut Vec<u8>) {
        yuv420_to_rgb_vec::<4>(
            self.width,
            self.height,
            &self.y_plane,
            &self.u_plane,
            &self.v_plane,
            self.y_stride,
            self.uv_stride,
            dst,
        );
    }
}

/// Decodes a `VP8 ` keyframe into packed opaque `RGBA8` (`alpha = 255`).
pub(crate) fn decode_rgba8(
    data: &[u8],
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let planes = decode_planes(data, limits)?;
    yuv420_to_rgb::<4>(planes.width, planes.height, &planes.y_plane, &planes.u_plane, &planes.v_plane, planes.y_stride, planes.uv_stride, dst);
    Ok(())
}

/// Decodes a `VP8 ` keyframe into a newly allocated packed opaque `RGBA8` buffer (`alpha = 255`),
/// deferring the output allocation until the frame planes decode.
pub(crate) fn decode_rgba8_alloc(
    data: &[u8],
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    let hdr = parse_header(data, limits)?;
    let len = limits.check_image_bytes(hdr.width, hdr.height, 4)?;
    let planes = decode_planes(data, limits)?;
    let mut dst = try_alloc_vec(len, limits.max_bytes)?;
    planes.write_rgba8_vec(&mut dst);
    Ok(dst)
}

/// Decodes a `VP8 ` keyframe into packed `RGB8`.
pub(crate) fn decode_rgb8(
    data: &[u8],
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<(), WebpError> {
    let planes = decode_planes(data, limits)?;
    yuv420_to_rgb::<3>(planes.width, planes.height, &planes.y_plane, &planes.u_plane, &planes.v_plane, planes.y_stride, planes.uv_stride, dst);
    Ok(())
}

/// Decodes a `VP8 ` keyframe into a newly allocated packed `RGB8` buffer, deferring the output
/// allocation until the frame planes decode.
pub(crate) fn decode_rgb8_alloc(
    data: &[u8],
    limits: DecodeLimits,
) -> Result<Vec<u8>, WebpError> {
    let hdr = parse_header(data, limits)?;
    let len = limits.check_image_bytes(hdr.width, hdr.height, 3)?;
    let planes = decode_planes(data, limits)?;
    let mut dst = try_alloc_vec(len, limits.max_bytes)?;
    yuv420_to_rgb_vec::<3>(planes.width, planes.height, &planes.y_plane, &planes.u_plane, &planes.v_plane, planes.y_stride, planes.uv_stride, &mut dst);
    Ok(dst)
}

fn read_opt_delta_q(bd: &mut BoolDecoder<'_>) -> Result<i32, WebpError> {
    if bd.read_flag()? { bd.read_signed(4) } else { Ok(0) }
}

pub(crate) fn decode_planes(data: &[u8], limits: DecodeLimits) -> Result<DecodedPlanes, WebpError> {
    let hdr = parse_header(data, limits)?;
    let part0_end = 10 + hdr.first_part_size;
    let mut bd0 = BoolDecoder::new(&data[10..part0_end])?;

    let color_space = bd0.read_flag()?;
    let _clamp_type = bd0.read_flag()?;
    if color_space {
        return Err(WebpError::UnsupportedFormat);
    }

    let seg = parse_segmentation(&mut bd0)?;
    let lf = parse_loop_filter(&mut bd0)?;

    let log2_parts = bd0.read_literal(2)? as usize;
    let num_parts = 1usize << log2_parts;
    let mut parts: [&[u8]; MAX_PARTITIONS] = [&[]; MAX_PARTITIONS];
    let mut cursor = part0_end
        .checked_add((num_parts - 1) * 3)
        .ok_or(WebpError::UnexpectedEof)?;
    if cursor > data.len() {
        return Err(WebpError::UnexpectedEof);
    }
    for (i, slot) in parts.iter_mut().enumerate().take(num_parts) {
        if i + 1 == num_parts {
            *slot = &data[cursor..];
        } else {
            let sz_off = part0_end + i * 3;
            let sz = (data[sz_off] as usize)
                | ((data[sz_off + 1] as usize) << 8)
                | ((data[sz_off + 2] as usize) << 16);
            let next = cursor.checked_add(sz).ok_or(WebpError::UnexpectedEof)?;
            if next > data.len() {
                return Err(WebpError::UnexpectedEof);
            }
            *slot = &data[cursor..next];
            cursor = next;
        }
    }

    let y_ac_qi = bd0.read_literal(7)? as i32;
    let y_dc_delta = read_opt_delta_q(&mut bd0)?;
    let y2_dc_delta = read_opt_delta_q(&mut bd0)?;
    let y2_ac_delta = read_opt_delta_q(&mut bd0)?;
    let uv_dc_delta = read_opt_delta_q(&mut bd0)?;
    let uv_ac_delta = read_opt_delta_q(&mut bd0)?;

    let mut quants = [QuantFactors::default(); 4];
    for (s, qf) in quants.iter_mut().enumerate() {
        let base_q = if seg.enabled {
            if seg.abs_mode { i32::from(seg.quant[s]) } else { y_ac_qi + i32::from(seg.quant[s]) }
        } else {
            y_ac_qi
        };
        *qf = QuantFactors::from_indices(
            base_q,
            y_dc_delta,
            y2_dc_delta,
            y2_ac_delta,
            uv_dc_delta,
            uv_ac_delta,
        );
    }

    let _refresh_entropy = bd0.read_flag()?;

    let mut probs = DEFAULT_COEFF_PROBS;
    for plane in 0..4 {
        for band in 0..8 {
            for ctx in 0..3 {
                for node in 0..11 {
                    if bd0.read_bit(COEFF_UPDATE_PROBS[plane][band][ctx][node])? {
                        probs[plane][band][ctx][node] = bd0.read_literal(8)? as u8;
                    }
                }
            }
        }
    }

    let mb_no_skip_coeff = bd0.read_flag()?;
    let prob_skip_false = if mb_no_skip_coeff { bd0.read_literal(8)? as u8 } else { 0 };

    let w = hdr.width as usize;
    let h = hdr.height as usize;
    let mb_w = w.div_ceil(16);
    let mb_h = h.div_ceil(16);

    let mut part_decoders: [Option<BoolDecoder<'_>>; MAX_PARTITIONS] = [None; MAX_PARTITIONS];
    for i in 0..num_parts.min(mb_h) {
        if parts[i].is_empty() {
            if !mb_no_skip_coeff {
                return Err(WebpError::UnexpectedEof);
            }
            continue;
        }
        part_decoders[i] = Some(BoolDecoder::new(parts[i])?);
    }

    // Padded planes: row 0 = 127 (top border), col 0 = 129 (left border), Y has +4 right-ext cols.
    let y_stride = mb_w.checked_mul(16).and_then(|v| v.checked_add(5)).ok_or(WebpError::InvalidDimensions)?;
    let y_rows = mb_h.checked_mul(16).and_then(|v| v.checked_add(1)).ok_or(WebpError::InvalidDimensions)?;
    let uv_stride = mb_w.checked_mul(8).and_then(|v| v.checked_add(1)).ok_or(WebpError::InvalidDimensions)?;
    let uv_rows = mb_h.checked_mul(8).and_then(|v| v.checked_add(1)).ok_or(WebpError::InvalidDimensions)?;
    let y_len = y_stride.checked_mul(y_rows).ok_or(WebpError::InvalidDimensions)?;
    let uv_len = uv_stride.checked_mul(uv_rows).ok_or(WebpError::InvalidDimensions)?;
    let mb_count = mb_w.checked_mul(mb_h).ok_or(WebpError::InvalidDimensions)?;
    let total_plane_bytes = (y_len as u64)
        .checked_add((uv_len as u64) * 2)
        .and_then(|v| v.checked_add(mb_count as u64))
        .and_then(|v| v.checked_add((mb_w as u64).checked_mul(13)?))
        .ok_or(WebpError::MemoryLimitExceeded { needed: None, max: limits.max_bytes })?;
    let _ = limits.check_bytes(total_plane_bytes)?;

    let mut y_plane = try_alloc_filled(y_len, 0u8, limits.max_bytes)?;
    let mut u_plane = try_alloc_filled(uv_len, 0u8, limits.max_bytes)?;
    let mut v_plane = try_alloc_filled(uv_len, 0u8, limits.max_bytes)?;
    init_borders(&mut y_plane, y_stride, y_rows);
    init_borders(&mut u_plane, uv_stride, uv_rows);
    init_borders(&mut v_plane, uv_stride, uv_rows);

    let mut mb_lf = try_alloc_filled(mb_count, 0u8, limits.max_bytes)?;
    let mut above_bmodes = try_alloc_filled(mb_w * 4, B_DC_PRED, limits.max_bytes)?;
    let mut above_y_nz = try_alloc_filled(mb_w * 4, 0u8, limits.max_bytes)?;
    let mut above_u_nz = try_alloc_filled(mb_w * 2, 0u8, limits.max_bytes)?;
    let mut above_v_nz = try_alloc_filled(mb_w * 2, 0u8, limits.max_bytes)?;
    let mut above_y2_nz = try_alloc_filled(mb_w, 0u8, limits.max_bytes)?;

    let part_mask = num_parts - 1;
    let mut any_lf = false;

    for mb_y in 0..mb_h {
        let top_border_row = mb_y * 16;
        if mb_y > 0 {
            // Replicate rightmost pixel of the row above for last MB's B_LD / B_VL above-right.
            let right_edge = y_plane[top_border_row * y_stride + mb_w * 16];
            let ext_start = top_border_row * y_stride + mb_w * 16 + 1;
            y_plane[ext_start..ext_start + 4].fill(right_edge);
        }

        let mut left_bmodes = [B_DC_PRED; 4];
        let mut left_y_nz = [0u8; 4];
        let mut left_u_nz = [0u8; 2];
        let mut left_v_nz = [0u8; 2];
        let mut left_y2_nz = 0u8;

        for mb_x in 0..mb_w {
            let seg_id = if seg.enabled && seg.update_map {
                bd0.read_tree(&MB_SEGMENT_TREE, &seg.tree_probs)? as usize
            } else {
                0
            };
            let skip_coeff = if mb_no_skip_coeff { bd0.read_bit(prob_skip_false)? } else { false };
            let y_mode = bd0.read_tree(&KF_YMODE_TREE, &KF_YMODE_PROBS)?;
            let mut b_modes = [B_DC_PRED; 16];
            if y_mode == B_PRED {
                for sy in 0..4 {
                    for sx in 0..4 {
                        let above_m = above_bmodes[mb_x * 4 + sx] as usize;
                        let left_m = left_bmodes[sy] as usize;
                        let bm = bd0.read_tree(&BMODE_TREE, &KF_BMODE_PROBS[above_m][left_m])?;
                        b_modes[sy * 4 + sx] = bm;
                        above_bmodes[mb_x * 4 + sx] = bm;
                        left_bmodes[sy] = bm;
                    }
                }
            } else {
                let mapped = ymode_to_bmode(y_mode);
                above_bmodes[mb_x * 4..mb_x * 4 + 4].fill(mapped);
                left_bmodes.fill(mapped);
            }
            let uv_mode = bd0.read_tree(&UV_MODE_TREE, &KF_UV_MODE_PROBS)?;

            let q = quants[seg_id];
            let has_nz = if skip_coeff {
                above_y_nz[mb_x * 4..mb_x * 4 + 4].fill(0);
                left_y_nz.fill(0);
                above_u_nz[mb_x * 2..mb_x * 2 + 2].fill(0);
                left_u_nz.fill(0);
                above_v_nz[mb_x * 2..mb_x * 2 + 2].fill(0);
                left_v_nz.fill(0);
                if y_mode != B_PRED {
                    above_y2_nz[mb_x] = 0;
                    left_y2_nz = 0;
                }
                predict_only_mb(
                    &mut y_plane, y_stride, &mut u_plane, &mut v_plane, uv_stride,
                    mb_x, mb_y, y_mode, &b_modes, uv_mode,
                );
                false
            } else {
                let td = part_decoders[mb_y & part_mask]
                    .as_mut()
                    .ok_or(WebpError::UnexpectedEof)?;
                decode_and_reconstruct_mb(
                    td, &probs, &q, y_mode, &b_modes, uv_mode, mb_x, mb_y,
                    &mut above_y_nz[mb_x * 4..mb_x * 4 + 4], &mut left_y_nz,
                    &mut above_u_nz[mb_x * 2..mb_x * 2 + 2], &mut left_u_nz,
                    &mut above_v_nz[mb_x * 2..mb_x * 2 + 2], &mut left_v_nz,
                    &mut above_y2_nz[mb_x], &mut left_y2_nz,
                    &mut y_plane, y_stride, &mut u_plane, &mut v_plane, uv_stride,
                )?
            };

            let lvl = compute_mb_lf_level(&lf, &seg, seg_id, y_mode);
            if lvl > 0 {
                any_lf = true;
            }
            mb_lf[mb_y * mb_w + mb_x] = pack_mb_lf(lvl, has_nz || y_mode == B_PRED);
        }
    }

    if any_lf {
        apply_loop_filter(
            &lf, &mb_lf, mb_w, mb_h,
            &mut y_plane, y_stride, &mut u_plane, &mut v_plane, uv_stride,
        );
    }

    Ok(DecodedPlanes { width: w, height: h, y_plane, u_plane, v_plane, y_stride, uv_stride })
}

fn init_borders(plane: &mut [u8], stride: usize, rows: usize) {
    plane[..stride].fill(127);
    for r in 1..rows {
        plane[r * stride] = 129;
    }
}

fn parse_segmentation(bd: &mut BoolDecoder<'_>) -> Result<SegmentHeader, WebpError> {
    let mut seg = SegmentHeader::default();
    seg.enabled = bd.read_flag()?;
    if !seg.enabled {
        return Ok(seg);
    }
    seg.update_map = bd.read_flag()?;
    let update_data = bd.read_flag()?;
    if update_data {
        // RFC 6386 Section 19 / libwebp: 1 = absolute mode, 0 = delta mode.
        seg.abs_mode = bd.read_flag()?;
        for slot in &mut seg.quant {
            if bd.read_flag()? {
                *slot = bd.read_signed(7)? as i8;
            }
        }
        for slot in &mut seg.lf {
            if bd.read_flag()? {
                *slot = bd.read_signed(6)? as i8;
            }
        }
    }
    if seg.update_map {
        for slot in &mut seg.tree_probs {
            *slot = if bd.read_flag()? { bd.read_literal(8)? as u8 } else { 255 };
        }
    }
    Ok(seg)
}

fn parse_loop_filter(bd: &mut BoolDecoder<'_>) -> Result<LoopFilterHeader, WebpError> {
    let mut lf = LoopFilterHeader {
        simple: bd.read_flag()?,
        level: bd.read_literal(6)? as u8,
        sharpness: bd.read_literal(3)? as u8,
        delta_enabled: bd.read_flag()?,
        ref_deltas: [0; 4],
        mode_deltas: [0; 4],
    };
    if lf.delta_enabled && bd.read_flag()? {
        for slot in &mut lf.ref_deltas {
            if bd.read_flag()? {
                *slot = bd.read_signed(6)? as i8;
            }
        }
        for slot in &mut lf.mode_deltas {
            if bd.read_flag()? {
                *slot = bd.read_signed(6)? as i8;
            }
        }
    }
    Ok(lf)
}

#[inline]
fn compute_mb_lf_level(lf: &LoopFilterHeader, seg: &SegmentHeader, seg_id: usize, y_mode: u8) -> u8 {
    // RFC 6386 Section 20.6 (`dixie.c`) / image-webp: frame-level 0 disables loop filtering.
    if lf.level == 0 {
        return 0;
    }
    let mut lvl = i32::from(lf.level);
    if seg.enabled {
        lvl = if seg.abs_mode { i32::from(seg.lf[seg_id]) } else { lvl + i32::from(seg.lf[seg_id]) };
    }
    // Two-stage clamp matches RFC 6386 Section 20.6 (`dixie_loopfilter.c`) and image-webp.
    lvl = lvl.clamp(0, 63);
    if lf.delta_enabled {
        lvl += i32::from(lf.ref_deltas[0]);
        if y_mode == B_PRED {
            lvl += i32::from(lf.mode_deltas[0]);
        }
        lvl = lvl.clamp(0, 63);
    }
    lvl as u8
}

#[inline]
fn subblock_above_right(
    y_plane: &[u8],
    y_stride: usize,
    mb_x: usize,
    mb_y: usize,
    sx: usize,
    sb_off: usize,
) -> [u8; 4] {
    let base = if sx == 3 {
        mb_y * 16 * y_stride + (mb_x + 1) * 16 + 1
    } else {
        sb_off - y_stride + 4
    };
    [y_plane[base], y_plane[base + 1], y_plane[base + 2], y_plane[base + 3]]
}

fn predict_only_mb(
    y_plane: &mut [u8],
    y_stride: usize,
    u_plane: &mut [u8],
    v_plane: &mut [u8],
    uv_stride: usize,
    mb_x: usize,
    mb_y: usize,
    y_mode: u8,
    b_modes: &[u8; 16],
    uv_mode: u8,
) {
    let y_off = (mb_y * 16 + 1) * y_stride + (mb_x * 16 + 1);
    let has_above = mb_y > 0;
    let has_left = mb_x > 0;
    if y_mode == B_PRED {
        for sy in 0..4 {
            for sx in 0..4 {
                let sb_off = y_off + sy * 4 * y_stride + sx * 4;
                let ar = subblock_above_right(y_plane, y_stride, mb_x, mb_y, sx, sb_off);
                predict_4x4(y_plane, sb_off, y_stride, b_modes[sy * 4 + sx], ar);
            }
        }
    } else {
        predict_square::<16>(y_plane, y_off, y_stride, y_mode, has_above, has_left);
    }
    let uv_off = (mb_y * 8 + 1) * uv_stride + (mb_x * 8 + 1);
    predict_square::<8>(u_plane, uv_off, uv_stride, uv_mode, has_above, has_left);
    predict_square::<8>(v_plane, uv_off, uv_stride, uv_mode, has_above, has_left);
}

fn decode_and_reconstruct_mb(
    td: &mut BoolDecoder<'_>,
    probs: &[[[[u8; 11]; 3]; 8]; 4],
    q: &QuantFactors,
    y_mode: u8,
    b_modes: &[u8; 16],
    uv_mode: u8,
    mb_x: usize,
    mb_y: usize,
    above_y_nz: &mut [u8],
    left_y_nz: &mut [u8; 4],
    above_u_nz: &mut [u8],
    left_u_nz: &mut [u8; 2],
    above_v_nz: &mut [u8],
    left_v_nz: &mut [u8; 2],
    above_y2_nz: &mut u8,
    left_y2_nz: &mut u8,
    y_plane: &mut [u8],
    y_stride: usize,
    u_plane: &mut [u8],
    v_plane: &mut [u8],
    uv_stride: usize,
) -> Result<bool, WebpError> {
    let mut any_nz = false;
    let y_off = (mb_y * 16 + 1) * y_stride + (mb_x * 16 + 1);
    let has_above = mb_y > 0;
    let has_left = mb_x > 0;

    if y_mode == B_PRED {
        for sy in 0..4 {
            for sx in 0..4 {
                let mut coeffs = [0i16; 16];
                let init_ctx = usize::from(above_y_nz[sx] + left_y_nz[sy]);
                let (nz, has_ac) =
                    decode_coeffs(td, &probs[3], 0, init_ctx, q.y_dc, q.y_ac, &mut coeffs)?;
                above_y_nz[sx] = u8::from(nz);
                left_y_nz[sy] = u8::from(nz);
                any_nz |= nz;
                let sb_off = y_off + sy * 4 * y_stride + sx * 4;
                let ar = subblock_above_right(y_plane, y_stride, mb_x, mb_y, sx, sb_off);
                predict_4x4(y_plane, sb_off, y_stride, b_modes[sy * 4 + sx], ar);
                if has_ac {
                    idct4x4_add(&coeffs, y_plane, sb_off, y_stride);
                } else if nz {
                    idct4x4_add_dc(coeffs[0], y_plane, sb_off, y_stride);
                }
            }
        }
    } else {
        let mut y2_in = [0i16; 16];
        let y2_ctx = usize::from(*above_y2_nz + *left_y2_nz);
        let (y2_nz, _) = decode_coeffs(td, &probs[1], 0, y2_ctx, q.y2_dc, q.y2_ac, &mut y2_in)?;
        *above_y2_nz = u8::from(y2_nz);
        *left_y2_nz = u8::from(y2_nz);
        any_nz |= y2_nz;
        let y2_dc = if y2_nz { inverse_wht4x4(&y2_in) } else { [0i16; 16] };

        predict_square::<16>(y_plane, y_off, y_stride, y_mode, has_above, has_left);
        for sy in 0..4 {
            for sx in 0..4 {
                let mut coeffs = [0i16; 16];
                coeffs[0] = y2_dc[sy * 4 + sx];
                let init_ctx = usize::from(above_y_nz[sx] + left_y_nz[sy]);
                let (nz, has_ac) =
                    decode_coeffs(td, &probs[0], 1, init_ctx, q.y_dc, q.y_ac, &mut coeffs)?;
                above_y_nz[sx] = u8::from(nz);
                left_y_nz[sy] = u8::from(nz);
                any_nz |= nz;
                let sb_off = y_off + sy * 4 * y_stride + sx * 4;
                if has_ac {
                    idct4x4_add(&coeffs, y_plane, sb_off, y_stride);
                } else if coeffs[0] != 0 {
                    idct4x4_add_dc(coeffs[0], y_plane, sb_off, y_stride);
                }
            }
        }
    }

    let uv_off = (mb_y * 8 + 1) * uv_stride + (mb_x * 8 + 1);
    predict_square::<8>(u_plane, uv_off, uv_stride, uv_mode, has_above, has_left);
    any_nz |= decode_chroma_plane(td, &probs[2], q, above_u_nz, left_u_nz, u_plane, uv_off, uv_stride)?;
    predict_square::<8>(v_plane, uv_off, uv_stride, uv_mode, has_above, has_left);
    any_nz |= decode_chroma_plane(td, &probs[2], q, above_v_nz, left_v_nz, v_plane, uv_off, uv_stride)?;

    Ok(any_nz)
}

fn decode_chroma_plane(
    td: &mut BoolDecoder<'_>,
    plane_probs: &[[[u8; 11]; 3]; 8],
    q: &QuantFactors,
    above_nz: &mut [u8],
    left_nz: &mut [u8; 2],
    plane: &mut [u8],
    offset: usize,
    stride: usize,
) -> Result<bool, WebpError> {
    let mut any_nz = false;
    for sy in 0..2 {
        for sx in 0..2 {
            let mut coeffs = [0i16; 16];
            let init_ctx = usize::from(above_nz[sx] + left_nz[sy]);
            let (nz, has_ac) =
                decode_coeffs(td, plane_probs, 0, init_ctx, q.uv_dc, q.uv_ac, &mut coeffs)?;
            above_nz[sx] = u8::from(nz);
            left_nz[sy] = u8::from(nz);
            any_nz |= nz;
            let sb_off = offset + sy * 4 * stride + sx * 4;
            if has_ac {
                idct4x4_add(&coeffs, plane, sb_off, stride);
            } else if nz {
                idct4x4_add_dc(coeffs[0], plane, sb_off, stride);
            }
        }
    }
    Ok(any_nz)
}

#[cfg(test)]
#[path = "mod_tests.rs"]
mod tests;
