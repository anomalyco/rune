//! VP8L spatial, color, and palette inverse transforms (RFC 9649 Section 3.3).

use alloc::vec::Vec;

use crate::error::WebpError;

const OPAQUE_BLACK: [u8; 4] = [0, 0, 0, 255];
const OPAQUE_BLACK2: [[u8; 4]; 2] = [OPAQUE_BLACK; 2];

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
const fn pack_pixels2_ne(p: [[u8; 4]; 2]) -> u64 {
    let [a, b] = p;
    u64::from_ne_bytes([a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]])
}

#[inline]
const fn unpack_pixels2_ne(w: u64) -> [[u8; 4]; 2] {
    let b = w.to_ne_bytes();
    [[b[0], b[1], b[2], b[3]], [b[4], b[5], b[6], b[7]]]
}

/// Per-channel wrapping byte addition on two packed 4-byte pixels (no cross-channel carry).
#[inline]
const fn add_pixels2(a: [[u8; 4]; 2], b: [[u8; 4]; 2]) -> [[u8; 4]; 2] {
    let aw = pack_pixels2_ne(a);
    let bw = pack_pixels2_ne(b);
    let hi = (aw & 0xff00_ff00_ff00_ff00).wrapping_add(bw & 0xff00_ff00_ff00_ff00);
    let lo = (aw & 0x00ff_00ff_00ff_00ff).wrapping_add(bw & 0x00ff_00ff_00ff_00ff);
    unpack_pixels2_ne((hi & 0xff00_ff00_ff00_ff00) | (lo & 0x00ff_00ff_00ff_00ff))
}

#[inline]
const fn average2(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    let aw = u32::from_ne_bytes(a);
    let bw = u32::from_ne_bytes(b);
    ((((aw ^ bw) & 0xfefe_fefe) >> 1) + (aw & bw)).to_ne_bytes()
}

/// Per-channel floor average `floor((a + b) / 2)` on two packed 4-byte pixels.
#[inline]
const fn average2_2(a: [[u8; 4]; 2], b: [[u8; 4]; 2]) -> [[u8; 4]; 2] {
    let aw = pack_pixels2_ne(a);
    let bw = pack_pixels2_ne(b);
    unpack_pixels2_ne((((aw ^ bw) & 0xfefe_fefe_fefe_fefe) >> 1) + (aw & bw))
}

#[inline]
const fn add_green_to_rb2(p0: [u8; 4], p1: [u8; 4]) -> [[u8; 4]; 2] {
    let w = u64::from_le_bytes([p0[0], p0[1], p0[2], p0[3], p1[0], p1[1], p1[2], p1[3]]);
    let g = (w >> 8) & 0x0000_00ff_0000_00ff;
    let add = g | (g << 16);
    let rb = (w & 0x00ff_00ff_00ff_00ff).wrapping_add(add) & 0x00ff_00ff_00ff_00ff;
    let b = ((w & 0xff00_ff00_ff00_ff00) | rb).to_le_bytes();
    [[b[0], b[1], b[2], b[3]], [b[4], b[5], b[6], b[7]]]
}

#[inline]
fn add_slice_pixels(dst: &mut [[u8; 4]], src: &[[u8; 4]]) {
    let (dst_chunks, dst_rem) = dst.as_chunks_mut::<2>();
    let (src_chunks, src_rem) = src.as_chunks::<2>();
    for (d, &s) in dst_chunks.iter_mut().zip(src_chunks) {
        *d = add_pixels2(*d, s);
    }
    if let ([d], [s]) = (dst_rem, src_rem) {
        *d = add_pixels(*d, *s);
    }
}

#[inline]
fn add_avg_slice_pixels(dst: &mut [[u8; 4]], a: &[[u8; 4]], b: &[[u8; 4]]) {
    let (dst_chunks, dst_rem) = dst.as_chunks_mut::<2>();
    let (a_chunks, a_rem) = a.as_chunks::<2>();
    let (b_chunks, b_rem) = b.as_chunks::<2>();
    for ((d, &ac), &bc) in dst_chunks.iter_mut().zip(a_chunks).zip(b_chunks) {
        *d = add_pixels2(*d, average2_2(ac, bc));
    }
    if let ([d], [ar], [br]) = (dst_rem, a_rem, b_rem) {
        *d = add_pixels(*d, average2(*ar, *br));
    }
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

#[inline]
fn cross_color_px_no_rb(px: &mut [u8; 4], g_to_r: i8, g_to_b: i8) {
    let gs = px[1] as i8;
    px[0] = px[0].wrapping_add(color_transform_delta(g_to_r, gs));
    px[2] = px[2].wrapping_add(color_transform_delta(g_to_b, gs));
}

#[inline]
fn cross_color_px(px: &mut [u8; 4], g_to_r: i8, g_to_b: i8, r_to_b: i8) {
    let gs = px[1] as i8;
    let r = px[0].wrapping_add(color_transform_delta(g_to_r, gs));
    // RFC 9649 Section 3.3.2: red-to-blue uses the already-updated red value.
    px[0] = r;
    px[2] = px[2]
        .wrapping_add(color_transform_delta(g_to_b, gs))
        .wrapping_add(color_transform_delta(r_to_b, r as i8));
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

#[inline]
fn tile_end(bx: usize, size_bits: u32, width: usize) -> usize {
    if size_bits >= usize::BITS || bx >= (width >> size_bits) {
        return width;
    }
    (bx + 1) << size_bits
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
    let last = width - 1;
    for y in 1..height {
        let row = y * width;
        let (prev_rows, cur_and_rest) = pixels.split_at_mut(row);
        let top_row = &prev_rows[row - width..row];
        let cur_row = &mut cur_and_rest[..width];
        // Left column always predicts top pixel.
        // RFC 9649 Section 3.3.1: for x == width - 1, top-right wraps to (0, y) = cur_row[0].
        let wrap_tr = add_pixels(cur_row[0], top_row[0]);
        cur_row[0] = wrap_tr;
        if width == 1 {
            continue;
        }
        let mode_row = (y >> size_bits) * block_w;
        let mut x0 = 1usize;
        while x0 < width {
            let bx = x0 >> size_bits;
            let x1 = tile_end(bx, size_bits, width);
            match data[mode_row + bx][1] {
                0 => {
                    let (chunks, rem) = cur_row[x0..x1].as_chunks_mut::<2>();
                    for chunk in chunks {
                        *chunk = add_pixels2(*chunk, OPAQUE_BLACK2);
                    }
                    if let [px] = rem {
                        *px = add_pixels(*px, OPAQUE_BLACK);
                    }
                }
                1 => {
                    let mut left = cur_row[x0 - 1];
                    for px in &mut cur_row[x0..x1] {
                        left = add_pixels(*px, left);
                        *px = left;
                    }
                }
                2 => add_slice_pixels(&mut cur_row[x0..x1], &top_row[x0..x1]),
                3 => {
                    let body_end = x1.min(last);
                    add_slice_pixels(&mut cur_row[x0..body_end], &top_row[x0 + 1..body_end + 1]);
                    if x1 == width {
                        cur_row[last] = add_pixels(cur_row[last], wrap_tr);
                    }
                }
                4 => add_slice_pixels(&mut cur_row[x0..x1], &top_row[x0 - 1..x1 - 1]),
                5 => {
                    let body_end = x1.min(last);
                    let mut left = cur_row[x0 - 1];
                    for ((px, &top), &top_right) in cur_row[x0..body_end]
                        .iter_mut()
                        .zip(&top_row[x0..body_end])
                        .zip(&top_row[x0 + 1..body_end + 1])
                    {
                        left = add_pixels(*px, average2(average2(left, top_right), top));
                        *px = left;
                    }
                    if x1 == width {
                        cur_row[last] = add_pixels(
                            cur_row[last],
                            average2(average2(left, wrap_tr), top_row[last]),
                        );
                    }
                }
                6 => {
                    let mut left = cur_row[x0 - 1];
                    for (px, &top_left) in cur_row[x0..x1].iter_mut().zip(&top_row[x0 - 1..x1 - 1])
                    {
                        left = add_pixels(*px, average2(left, top_left));
                        *px = left;
                    }
                }
                7 => {
                    let mut left = cur_row[x0 - 1];
                    for (px, &top) in cur_row[x0..x1].iter_mut().zip(&top_row[x0..x1]) {
                        left = add_pixels(*px, average2(left, top));
                        *px = left;
                    }
                }
                8 => add_avg_slice_pixels(
                    &mut cur_row[x0..x1],
                    &top_row[x0 - 1..x1 - 1],
                    &top_row[x0..x1],
                ),
                9 => {
                    let body_end = x1.min(last);
                    add_avg_slice_pixels(
                        &mut cur_row[x0..body_end],
                        &top_row[x0..body_end],
                        &top_row[x0 + 1..body_end + 1],
                    );
                    if x1 == width {
                        cur_row[last] = add_pixels(cur_row[last], average2(top_row[last], wrap_tr));
                    }
                }
                10 => {
                    let body_end = x1.min(last);
                    let mut left = cur_row[x0 - 1];
                    let mut top_left = top_row[x0 - 1];
                    for ((px, &top), &top_right) in cur_row[x0..body_end]
                        .iter_mut()
                        .zip(&top_row[x0..body_end])
                        .zip(&top_row[x0 + 1..body_end + 1])
                    {
                        left = add_pixels(
                            *px,
                            average2(average2(left, top_left), average2(top, top_right)),
                        );
                        *px = left;
                        top_left = top;
                    }
                    if x1 == width {
                        let pred = average2(
                            average2(left, top_left),
                            average2(top_row[last], wrap_tr),
                        );
                        cur_row[last] = add_pixels(cur_row[last], pred);
                    }
                }
                11 => {
                    let mut left = cur_row[x0 - 1];
                    let mut top_left = top_row[x0 - 1];
                    for (px, &top) in cur_row[x0..x1].iter_mut().zip(&top_row[x0..x1]) {
                        left = add_pixels(*px, select_predictor(left, top, top_left));
                        *px = left;
                        top_left = top;
                    }
                }
                12 => {
                    let mut left = cur_row[x0 - 1];
                    let mut top_left = top_row[x0 - 1];
                    for (px, &top) in cur_row[x0..x1].iter_mut().zip(&top_row[x0..x1]) {
                        left = add_pixels(*px, clamp_add_subtract_full(left, top, top_left));
                        *px = left;
                        top_left = top;
                    }
                }
                13 => {
                    let mut left = cur_row[x0 - 1];
                    let mut top_left = top_row[x0 - 1];
                    for (px, &top) in cur_row[x0..x1].iter_mut().zip(&top_row[x0..x1]) {
                        left = add_pixels(
                            *px,
                            clamp_add_subtract_half(average2(left, top), top_left),
                        );
                        *px = left;
                        top_left = top;
                    }
                }
                _ => return Err(WebpError::InvalidBitstream),
            }
            x0 = x1;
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
    if width == 0 || height == 0 {
        return;
    }
    for (y, row_slice) in pixels[..width * height].chunks_exact_mut(width).enumerate() {
        let tile_row = (y >> size_bits) * block_w;
        let mut x0 = 0usize;
        while x0 < width {
            let bx = x0 >> size_bits;
            let x1 = tile_end(bx, size_bits, width);
            let cte = data[tile_row + bx];
            // RFC 9649 Section 3.3.2: blue = green_to_red, green = green_to_blue,
            // red = red_to_blue (`cte[3]` alpha is unused); zero RGB leaves the tile unchanged.
            if (cte[0] | cte[1] | cte[2]) == 0 {
                x0 = x1;
                continue;
            }
            let g_to_r = cte[2] as i8;
            let g_to_b = cte[1] as i8;
            let r_to_b = cte[0] as i8;
            let (chunks, rem) = row_slice[x0..x1].as_chunks_mut::<4>();
            if r_to_b == 0 {
                for chunk in chunks {
                    cross_color_px_no_rb(&mut chunk[0], g_to_r, g_to_b);
                    cross_color_px_no_rb(&mut chunk[1], g_to_r, g_to_b);
                    cross_color_px_no_rb(&mut chunk[2], g_to_r, g_to_b);
                    cross_color_px_no_rb(&mut chunk[3], g_to_r, g_to_b);
                }
                for px in rem {
                    cross_color_px_no_rb(px, g_to_r, g_to_b);
                }
            } else {
                for chunk in chunks {
                    cross_color_px(&mut chunk[0], g_to_r, g_to_b, r_to_b);
                    cross_color_px(&mut chunk[1], g_to_r, g_to_b, r_to_b);
                    cross_color_px(&mut chunk[2], g_to_r, g_to_b, r_to_b);
                    cross_color_px(&mut chunk[3], g_to_r, g_to_b, r_to_b);
                }
                for px in rem {
                    cross_color_px(px, g_to_r, g_to_b, r_to_b);
                }
            }
            x0 = x1;
        }
    }
}

fn inverse_subtract_green(pixels: &mut [[u8; 4]]) {
    let (chunks, rem) = pixels.as_chunks_mut::<4>();
    for chunk in chunks {
        let [p0, p1] = add_green_to_rb2(chunk[0], chunk[1]);
        let [p2, p3] = add_green_to_rb2(chunk[2], chunk[3]);
        *chunk = [p0, p1, p2, p3];
    }
    for px in rem {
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
    if unpacked_width == 0 || height == 0 {
        return;
    }
    let mut lut = [[0u8; 4]; 256];
    let pal_len = palette.len().min(256);
    lut[..pal_len].copy_from_slice(&palette[..pal_len]);

    match width_bits {
        0 => {
            let (chunks, rem) = pixels[..unpacked_width * height].as_chunks_mut::<4>();
            for chunk in chunks {
                let p0 = lut[usize::from(chunk[0][1])];
                let p1 = lut[usize::from(chunk[1][1])];
                let p2 = lut[usize::from(chunk[2][1])];
                let p3 = lut[usize::from(chunk[3][1])];
                *chunk = [p0, p1, p2, p3];
            }
            for px in rem {
                *px = lut[usize::from(px[1])];
            }
        }
        1 => {
            let full = unpacked_width >> 1;
            let has_tail = (unpacked_width & 1) != 0;
            // Reverse row/byte order reads each packed byte before overwriting its unpacked span
            // since `y * unpacked_width + (bx << wb) >= y * packed_width + bx`.
            for y in (0..height).rev() {
                let dst_row = y * unpacked_width;
                let src_row = y * packed_width;
                if has_tail {
                    let b = pixels[src_row + full][1];
                    pixels[dst_row + (full << 1)] = lut[usize::from(b & 0x0f)];
                }
                for bx in (0..full).rev() {
                    let b = pixels[src_row + bx][1];
                    let base = dst_row + (bx << 1);
                    pixels[base..base + 2]
                        .copy_from_slice(&[lut[usize::from(b & 0x0f)], lut[usize::from(b >> 4)]]);
                }
            }
        }
        2 => {
            let full = unpacked_width >> 2;
            let rem = unpacked_width & 3;
            for y in (0..height).rev() {
                let dst_row = y * unpacked_width;
                let src_row = y * packed_width;
                if rem != 0 {
                    let b = pixels[src_row + full][1];
                    let base = dst_row + (full << 2);
                    for (sub, px) in pixels[base..base + rem].iter_mut().enumerate() {
                        *px = lut[usize::from((b >> ((sub as u32) * 2)) & 0x03)];
                    }
                }
                for bx in (0..full).rev() {
                    let b = pixels[src_row + bx][1];
                    let base = dst_row + (bx << 2);
                    pixels[base..base + 4].copy_from_slice(&[
                        lut[usize::from(b & 0x03)],
                        lut[usize::from((b >> 2) & 0x03)],
                        lut[usize::from((b >> 4) & 0x03)],
                        lut[usize::from(b >> 6)],
                    ]);
                }
            }
        }
        3 => {
            let full = unpacked_width >> 3;
            let rem = unpacked_width & 7;
            for y in (0..height).rev() {
                let dst_row = y * unpacked_width;
                let src_row = y * packed_width;
                if rem != 0 {
                    let b = pixels[src_row + full][1];
                    let base = dst_row + (full << 3);
                    for (sub, px) in pixels[base..base + rem].iter_mut().enumerate() {
                        *px = lut[usize::from((b >> (sub as u32)) & 0x01)];
                    }
                }
                for bx in (0..full).rev() {
                    let b = pixels[src_row + bx][1];
                    let base = dst_row + (bx << 3);
                    pixels[base..base + 8].copy_from_slice(&[
                        lut[usize::from(b & 0x01)],
                        lut[usize::from((b >> 1) & 0x01)],
                        lut[usize::from((b >> 2) & 0x01)],
                        lut[usize::from((b >> 3) & 0x01)],
                        lut[usize::from((b >> 4) & 0x01)],
                        lut[usize::from((b >> 5) & 0x01)],
                        lut[usize::from((b >> 6) & 0x01)],
                        lut[usize::from(b >> 7)],
                    ]);
                }
            }
        }
        _ => {
            let bpp = 8u32 >> width_bits;
            let mask = (1u8 << bpp) - 1;
            let sub_mask = (1usize << width_bits) - 1;
            let wb = width_bits as usize;
            for y in (0..height).rev() {
                let dst_row = y * unpacked_width;
                let src_row = y * packed_width;
                for x in (0..unpacked_width).rev() {
                    let packed = pixels[src_row + (x >> wb)][1];
                    let shift = ((x & sub_mask) as u32) * bpp;
                    pixels[dst_row + x] = lut[usize::from((packed >> shift) & mask)];
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "transform_tests.rs"]
mod transform_tests;
#[cfg(test)]
#[path = "transform_fast_tests.rs"]
mod transform_fast_tests;
