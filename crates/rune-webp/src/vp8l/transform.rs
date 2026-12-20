//! VP8L spatial, color, and palette inverse transforms (RFC 9649 Section 3.3).

use alloc::vec::Vec;

use crate::error::WebpError;

const OPAQUE_BLACK: [u8; 4] = [0, 0, 0, 255];

/// One decoded VP8L transform stored in bitstream order; inverted in reverse order.
///
/// Sub-images and palettes are stored directly in packed `RGBA8` (`[r, g, b, a]`) byte order.
#[derive(Clone, Debug)]
pub(crate) enum Transform {
    Predictor {
        width: usize,
        size_bits: u32,
        block_w: usize,
        data: Vec<[u8; 4]>,
    },
    CrossColor {
        width: usize,
        size_bits: u32,
        block_w: usize,
        data: Vec<[u8; 4]>,
    },
    SubtractGreen {
        width: usize,
    },
    ColorIndexing {
        unpacked_width: usize,
        packed_width: usize,
        width_bits: u32,
        palette: Vec<[u8; 4]>,
    },
}

/// Computes `ceil(size / 2^bits)` for VP8L subsampled transform and entropy images.
#[inline]
pub(crate) const fn subsample_size(size: u32, bits: u32) -> u32 {
    let add = (1u32 << bits) - 1;
    size.wrapping_add(add) >> bits
}

/// Per-channel wrapping byte addition on packed 4-byte pixels (no cross-channel carry).
#[inline]
pub(crate) const fn add_pixels(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    let aw = u32::from_ne_bytes(a);
    let bw = u32::from_ne_bytes(b);
    let hi = (aw & 0xff00_ff00).wrapping_add(bw & 0xff00_ff00);
    let lo = (aw & 0x00ff_00ff).wrapping_add(bw & 0x00ff_00ff);
    ((hi & 0xff00_ff00) | (lo & 0x00ff_00ff)).to_ne_bytes()
}

#[inline]
const fn average2(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    let aw = u32::from_ne_bytes(a);
    let bw = u32::from_ne_bytes(b);
    ((((aw ^ bw) & 0xfefe_fefe) >> 1) + (aw & bw)).to_ne_bytes()
}

#[inline]
fn clamp_u8(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline]
fn select_predictor(left: [u8; 4], top: [u8; 4], top_left: [u8; 4]) -> [u8; 4] {
    let mut pa_minus_pb = 0i32;
    for i in 0..4 {
        let l = i32::from(left[i]);
        let t = i32::from(top[i]);
        let tl = i32::from(top_left[i]);
        // pL = |(l + t - tl) - l| = |t - tl|, pT = |(l + t - tl) - t| = |l - tl|.
        pa_minus_pb += (t - tl).abs() - (l - tl).abs();
    }
    // RFC 9649 Section 3.5.1 (Select predictor): ties (pL == pT) pick top.
    if pa_minus_pb < 0 { left } else { top }
}

#[inline]
fn clamp_add_subtract_full(left: [u8; 4], top: [u8; 4], top_left: [u8; 4]) -> [u8; 4] {
    [
        clamp_u8(i32::from(left[0]) + i32::from(top[0]) - i32::from(top_left[0])),
        clamp_u8(i32::from(left[1]) + i32::from(top[1]) - i32::from(top_left[1])),
        clamp_u8(i32::from(left[2]) + i32::from(top[2]) - i32::from(top_left[2])),
        clamp_u8(i32::from(left[3]) + i32::from(top[3]) - i32::from(top_left[3])),
    ]
}

#[inline]
fn clamp_add_subtract_half(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    let lane = |ca: u8, cb: u8| {
        let ca = i32::from(ca);
        let cb = i32::from(cb);
        // RFC 9649 Section 3.3.1: `(a - b) / 2` truncates toward zero (not arithmetic shift).
        clamp_u8(ca + (ca - cb) / 2)
    };
    [lane(a[0], b[0]), lane(a[1], b[1]), lane(a[2], b[2]), lane(a[3], b[3])]
}

#[inline]
fn color_transform_delta(t: i8, c: i8) -> u8 {
    ((i32::from(t) * i32::from(c)) >> 5) as u8
}

impl Transform {
    /// Applies the inverse transform in place on packed `RGBA8` `pixels` (of height `height`).
    pub(crate) fn apply_inverse(
        &self,
        pixels: &mut [[u8; 4]],
        height: usize,
    ) -> Result<(), WebpError> {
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
    pixels: &mut [[u8; 4]],
    width: usize,
    height: usize,
    size_bits: u32,
    block_w: usize,
    data: &[[u8; 4]],
) -> Result<(), WebpError> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    // (0, 0) predicts opaque black.
    pixels[0] = add_pixels(pixels[0], OPAQUE_BLACK);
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
            let mode = data[mode_row + (x >> sb)][1];
            let left = pixels[idx - 1];
            let top = pixels[idx - width];
            // RFC 9649 Section 3.3.1: for x == width - 1, top-right wraps to (0, y) = pixels[row].
            let top_right = pixels[idx - width + 1];
            let top_left = pixels[idx - width - 1];
            let pred = match mode {
                0 => OPAQUE_BLACK,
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
    pixels: &mut [[u8; 4]],
    width: usize,
    height: usize,
    size_bits: u32,
    block_w: usize,
    data: &[[u8; 4]],
) {
    let sb = size_bits as usize;
    for y in 0..height {
        let row = y * width;
        let tile_row = (y >> sb) * block_w;
        for x in 0..width {
            let cte = data[tile_row + (x >> sb)];
            // RFC 9649 Section 3.3.2: blue = green_to_red, green = green_to_blue, red = red_to_blue.
            let g_to_r = cte[2] as i8;
            let g_to_b = cte[1] as i8;
            let r_to_b = cte[0] as i8;

            let px = &mut pixels[row + x];
            let gs = px[1] as i8;
            let r = px[0].wrapping_add(color_transform_delta(g_to_r, gs));
            // RFC 9649 Section 3.3.2: red-to-blue uses the already-updated red value.
            let b = px[2]
                .wrapping_add(color_transform_delta(g_to_b, gs))
                .wrapping_add(color_transform_delta(r_to_b, r as i8));
            px[0] = r;
            px[2] = b;
        }
    }
}

fn inverse_subtract_green(pixels: &mut [[u8; 4]]) {
    for px in pixels.iter_mut() {
        let g = px[1];
        px[0] = px[0].wrapping_add(g);
        px[2] = px[2].wrapping_add(g);
    }
}

fn inverse_color_indexing(
    pixels: &mut [[u8; 4]],
    unpacked_width: usize,
    packed_width: usize,
    height: usize,
    width_bits: u32,
    palette: &[[u8; 4]],
) {
    if width_bits == 0 {
        for px in &mut pixels[..unpacked_width * height] {
            let idx = usize::from(px[1]);
            *px = palette.get(idx).copied().unwrap_or([0; 4]);
        }
        return;
    }
    let bpp = 8u32 >> width_bits;
    let mask = (1u8 << bpp) - 1;
    let sub_mask = (1usize << width_bits) - 1;
    let wb = width_bits as usize;
    // Reverse order guarantees `y * unpacked_width + x >= y * packed_width + (x >> wb)` never
    // overwrites an unread packed pixel.
    for y in (0..height).rev() {
        let dst_row = y * unpacked_width;
        let src_row = y * packed_width;
        for x in (0..unpacked_width).rev() {
            let packed = pixels[src_row + (x >> wb)][1];
            let shift = ((x & sub_mask) as u32) * bpp;
            let idx = usize::from((packed >> shift) & mask);
            pixels[dst_row + x] = palette.get(idx).copied().unwrap_or([0; 4]);
        }
    }
}
