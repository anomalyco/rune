//! VP8L spatial, color, and palette inverse transforms (RFC 9649 Section 3.3).

use alloc::vec::Vec;

use crate::error::WebpError;

/// One decoded VP8L transform stored in bitstream order; inverted in reverse order.
#[derive(Clone, Debug)]
pub(crate) enum Transform {
    Predictor {
        width: usize,
        size_bits: u32,
        block_w: usize,
        data: Vec<u32>,
    },
    CrossColor {
        width: usize,
        size_bits: u32,
        block_w: usize,
        data: Vec<u32>,
    },
    SubtractGreen {
        width: usize,
    },
    ColorIndexing {
        unpacked_width: usize,
        packed_width: usize,
        width_bits: u32,
        palette: Vec<u32>,
    },
}

/// Computes `ceil(size / 2^bits)` for VP8L subsampled transform and entropy images.
#[inline]
pub(crate) const fn subsample_size(size: u32, bits: u32) -> u32 {
    let add = (1u32 << bits) - 1;
    size.wrapping_add(add) >> bits
}

/// Per-channel wrapping byte addition on packed `0xAARRGGBB` words (no cross-channel carry).
#[inline]
pub(crate) const fn add_pixels(a: u32, b: u32) -> u32 {
    let alpha_and_green = (a & 0xff00_ff00).wrapping_add(b & 0xff00_ff00);
    let red_and_blue = (a & 0x00ff_00ff).wrapping_add(b & 0x00ff_00ff);
    (alpha_and_green & 0xff00_ff00) | (red_and_blue & 0x00ff_00ff)
}

#[inline]
const fn average2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefe_fefe) >> 1) + (a & b)
}

#[inline]
fn clamp_u8(v: i32) -> u32 {
    v.clamp(0, 255) as u32
}

fn select_predictor(left: u32, top: u32, top_left: u32) -> u32 {
    let mut pa_minus_pb = 0i32;
    for shift in [0u32, 8, 16, 24] {
        let l = ((left >> shift) & 0xff) as i32;
        let t = ((top >> shift) & 0xff) as i32;
        let tl = ((top_left >> shift) & 0xff) as i32;
        // pL = |(l + t - tl) - l| = |t - tl|, pT = |(l + t - tl) - t| = |l - tl|.
        pa_minus_pb += (t - tl).abs() - (l - tl).abs();
    }
    // RFC 9649 Section 3.5.1 (Select predictor): ties (pL == pT) pick top.
    if pa_minus_pb < 0 { left } else { top }
}

fn clamp_add_subtract_full(left: u32, top: u32, top_left: u32) -> u32 {
    let mut out = 0u32;
    for shift in [0u32, 8, 16, 24] {
        let l = ((left >> shift) & 0xff) as i32;
        let t = ((top >> shift) & 0xff) as i32;
        let tl = ((top_left >> shift) & 0xff) as i32;
        out |= clamp_u8(l + t - tl) << shift;
    }
    out
}

fn clamp_add_subtract_half(a: u32, b: u32) -> u32 {
    let mut out = 0u32;
    for shift in [0u32, 8, 16, 24] {
        let ca = ((a >> shift) & 0xff) as i32;
        let cb = ((b >> shift) & 0xff) as i32;
        // RFC 9649 Section 3.3.1: `(a - b) / 2` truncates toward zero (not arithmetic shift).
        out |= clamp_u8(ca + (ca - cb) / 2) << shift;
    }
    out
}

#[inline]
fn color_transform_delta(t: i8, c: i8) -> u8 {
    ((i32::from(t) * i32::from(c)) >> 5) as u8
}

impl Transform {
    /// Applies the inverse transform in place on `pixels` (of height `height`).
    pub(crate) fn apply_inverse(&self, pixels: &mut [u32], height: usize) -> Result<(), WebpError> {
        match self {
            Self::Predictor { width, size_bits, block_w, data } => {
                inverse_predictor(pixels, *width, height, *size_bits, *block_w, data)
            }
            Self::CrossColor { width, size_bits, block_w, data } => {
                inverse_cross_color(pixels, *width, height, *size_bits, *block_w, data);
                Ok(())
            }
            Self::SubtractGreen { width } => {
                inverse_subtract_green(&mut pixels[..(*width) * height]);
                Ok(())
            }
            Self::ColorIndexing { unpacked_width, packed_width, width_bits, palette } => {
                inverse_color_indexing(
                    pixels,
                    *unpacked_width,
                    *packed_width,
                    height,
                    *width_bits,
                    palette,
                );
                Ok(())
            }
        }
    }
}

fn inverse_predictor(
    pixels: &mut [u32],
    width: usize,
    height: usize,
    size_bits: u32,
    block_w: usize,
    data: &[u32],
) -> Result<(), WebpError> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    // (0, 0) predicts opaque black.
    pixels[0] = add_pixels(pixels[0], 0xff00_0000);
    // Top row always predicts left pixel.
    for x in 1..width {
        pixels[x] = add_pixels(pixels[x], pixels[x - 1]);
    }
    let sb = size_bits as usize;
    for y in 1..height {
        let row = y * width;
        // Left column always predicts top pixel.
        pixels[row] = add_pixels(pixels[row], pixels[row - width]);
        let mode_row = (y >> sb) * block_w;
        for x in 1..width {
            let idx = row + x;
            let mode = (data[mode_row + (x >> sb)] >> 8) & 0xff;
            let left = pixels[idx - 1];
            let top = pixels[idx - width];
            // RFC 9649 Section 3.3.1: for x == width - 1, top-right wraps to (0, y) = pixels[row].
            let top_right = pixels[idx - width + 1];
            let top_left = pixels[idx - width - 1];
            let pred = match mode {
                0 => 0xff00_0000,
                1 => left,
                2 => top,
                3 => top_right,
                4 => top_left,
                5 => average2(average2(left, top_right), top),
                6 => average2(left, top_left),
                7 => average2(left, top),
                8 => average2(top_left, top),
                9 => average2(top, top_right),
                10 => average2(average2(left, top_left), average2(top, top_right)),
                11 => select_predictor(left, top, top_left),
                12 => clamp_add_subtract_full(left, top, top_left),
                13 => clamp_add_subtract_half(average2(left, top), top_left),
                _ => return Err(WebpError::InvalidBitstream),
            };
            pixels[idx] = add_pixels(pixels[idx], pred);
        }
    }
    Ok(())
}

fn inverse_cross_color(
    pixels: &mut [u32],
    width: usize,
    height: usize,
    size_bits: u32,
    block_w: usize,
    data: &[u32],
) {
    let sb = size_bits as usize;
    for y in 0..height {
        let row = y * width;
        let tile_row = (y >> sb) * block_w;
        for x in 0..width {
            let cte = data[tile_row + (x >> sb)];
            let g_to_r = (cte & 0xff) as i8;
            let g_to_b = ((cte >> 8) & 0xff) as i8;
            let r_to_b = ((cte >> 16) & 0xff) as i8;

            let argb = pixels[row + x];
            let a = argb & 0xff00_0000;
            let mut r = ((argb >> 16) & 0xff) as u8;
            let g = ((argb >> 8) & 0xff) as u8;
            let mut b = (argb & 0xff) as u8;

            let gs = g as i8;
            r = r.wrapping_add(color_transform_delta(g_to_r, gs));
            b = b.wrapping_add(color_transform_delta(g_to_b, gs));
            // RFC 9649 Section 3.3.2: red-to-blue uses the already-updated red value.
            b = b.wrapping_add(color_transform_delta(r_to_b, r as i8));
            pixels[row + x] = a | (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
        }
    }
}

fn inverse_subtract_green(pixels: &mut [u32]) {
    for px in pixels.iter_mut() {
        let argb = *px;
        let g = (argb >> 8) as u8;
        let r = ((argb >> 16) as u8).wrapping_add(g);
        let b = (argb as u8).wrapping_add(g);
        *px = (argb & 0xff00_ff00) | (u32::from(r) << 16) | u32::from(b);
    }
}

fn inverse_color_indexing(
    pixels: &mut [u32],
    unpacked_width: usize,
    packed_width: usize,
    height: usize,
    width_bits: u32,
    palette: &[u32],
) {
    if width_bits == 0 {
        for px in &mut pixels[..unpacked_width * height] {
            let idx = ((*px >> 8) & 0xff) as usize;
            *px = palette.get(idx).copied().unwrap_or(0);
        }
        return;
    }
    let bpp = 8u32 >> width_bits;
    let mask = (1u32 << bpp) - 1;
    let sub_mask = (1usize << width_bits) - 1;
    let wb = width_bits as usize;
    // Reverse order guarantees `y * unpacked_width + x >= y * packed_width + (x >> wb)` never
    // overwrites an unread packed word.
    for y in (0..height).rev() {
        let dst_row = y * unpacked_width;
        let src_row = y * packed_width;
        for x in (0..unpacked_width).rev() {
            let packed = pixels[src_row + (x >> wb)];
            let shift = 8 + ((x & sub_mask) as u32) * bpp;
            let idx = ((packed >> shift) & mask) as usize;
            pixels[dst_row + x] = palette.get(idx).copied().unwrap_or(0);
        }
    }
}