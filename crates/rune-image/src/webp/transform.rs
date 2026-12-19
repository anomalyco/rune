#![forbid(unsafe_code)]
//! Forward VP8L transforms (Predictor, SubtractGreen, and ColorIndexing; RFC 9649 Section 3.3).

use crate::ImageError;

/// Candidate predictor modes evaluated per tile (covers flat, horizontal, vertical, diagonal,
/// bilinear average, Paeth-like Select, and linear/bilinear gradients).
const CANDIDATE_MODES: [u8; 9] = [0, 1, 2, 3, 4, 7, 11, 12, 13];

/// Small bias favoring the previous block's predictor mode on near-ties so the predictor subimage
/// stays uniform across smooth/flat regions.
const MODE_SWITCH_PENALTY: u32 = 8;

/// Computes `ceil(size / 2^bits)` for VP8L subsampled transform and packed-palette dimensions.
#[inline]
pub(super) const fn subsample_size(size: u32, bits: u32) -> u32 {
    let add = (1u32 << bits) - 1;
    size.wrapping_add(add) >> bits
}

/// Packs straight-alpha `[r, g, b, a]` bytes into VP8L `0xAARRGGBB` word order.
#[inline]
pub(super) const fn pack_rgba(px: &[u8]) -> u32 {
    ((px[3] as u32) << 24) | ((px[0] as u32) << 16) | ((px[1] as u32) << 8) | (px[2] as u32)
}

/// Converts packed RGBA8 bytes into a newly allocated `0xAARRGGBB` pixel buffer.
pub(super) fn rgba_to_argb(rgba: &[u8]) -> Result<Vec<u32>, ImageError> {
    let count = rgba.len() / 4;
    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(count)
        .map_err(|_| ImageError("WebP image exceeds available memory".into()))?;
    for px in rgba.chunks_exact(4) {
        pixels.push(pack_rgba(px));
    }
    Ok(pixels)
}

/// Per-channel wrapping byte subtraction on packed `0xAARRGGBB` words (exact inverse of VP8L
/// `add_pixels`, with guard bits preventing cross-channel borrow propagation).
#[inline]
pub(super) const fn sub_pixels(a: u32, b: u32) -> u32 {
    let rb = (((a & 0x00ff_00ff) | 0x0100_0100).wrapping_sub(b & 0x00ff_00ff)) & 0x00ff_00ff;
    let ag =
        ((((a >> 8) & 0x00ff_00ff) | 0x0100_0100).wrapping_sub((b >> 8) & 0x00ff_00ff))
            & 0x00ff_00ff;
    (ag << 8) | rb
}

#[inline]
const fn average2(a: u32, b: u32) -> u32 {
    (((a ^ b) & 0xfefe_fefe) >> 1) + (a & b)
}

#[inline]
fn clamp_u8(v: i32) -> u32 {
    v.clamp(0, 255) as u32
}

#[inline]
fn select_predictor(left: u32, top: u32, top_left: u32) -> u32 {
    let mut pa_minus_pb = 0i32;
    for shift in [0u32, 8, 16, 24] {
        let l = ((left >> shift) & 0xff) as i32;
        let t = ((top >> shift) & 0xff) as i32;
        let tl = ((top_left >> shift) & 0xff) as i32;
        pa_minus_pb += (t - tl).abs() - (l - tl).abs();
    }
    if pa_minus_pb < 0 { left } else { top }
}

#[inline]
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

#[inline]
fn clamp_add_subtract_half(a: u32, b: u32) -> u32 {
    let mut out = 0u32;
    for shift in [0u32, 8, 16, 24] {
        let ca = ((a >> shift) & 0xff) as i32;
        let cb = ((b >> shift) & 0xff) as i32;
        out |= clamp_u8(ca + (ca - cb) / 2) << shift;
    }
    out
}

#[inline]
fn predict(mode: u8, left: u32, top: u32, top_right: u32, top_left: u32) -> u32 {
    match mode {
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
        _ => left,
    }
}

/// Sum of signed wrapping byte magnitudes across all 4 channels (`0..=512`).
#[inline]
fn residual_sad(res: u32) -> u32 {
    let b0 = ((res & 0xff) as i8).unsigned_abs() as u32;
    let b1 = (((res >> 8) & 0xff) as i8).unsigned_abs() as u32;
    let b2 = (((res >> 16) & 0xff) as i8).unsigned_abs() as u32;
    let b3 = (((res >> 24) & 0xff) as i8).unsigned_abs() as u32;
    b0 + b1 + b2 + b3
}

/// Predictor transform metadata produced by [`apply_predictor_in_place`].
pub(super) struct PredictorTransform {
    pub(super) size_bits: u32,
    pub(super) block_w: u32,
    /// Packed `0x0000_MM00` mode words (mode in green channel, R=B=A=0 for 0-bpp subimage channels).
    pub(super) modes: Vec<u32>,
}

/// Selects per-tile predictor modes and transforms `pixels` into predictor residuals in place.
///
/// Uses reverse scanline order so every neighbor (`left`, `top`, `top_left`, and `top_right`
/// including the `x == width - 1` wrap to `(0, y)`) is still untouched when read — zero extra
/// full-frame buffer allocation.
pub(super) fn apply_predictor_in_place(
    width: u32,
    height: u32,
    pixels: &mut [u32],
) -> Result<PredictorTransform, ImageError> {
    let w = width as usize;
    let h = height as usize;
    let size_bits: u32 = if width.max(height) <= 1024 { 4 } else { 5 };
    let block_w = subsample_size(width, size_bits);
    let block_h = subsample_size(height, size_bits);
    let bw = block_w as usize;
    let bh = block_h as usize;
    let block_size = 1usize << size_bits;

    let mut modes = Vec::new();
    modes
        .try_reserve_exact(bw * bh)
        .map_err(|_| ImageError("WebP image exceeds available memory".into()))?;
    modes.resize(bw * bh, 0u32);

    let mut prev_mode = 1u8;
    for by in 0..bh {
        let y0 = (by * block_size).max(1);
        let y1 = ((by + 1) * block_size).min(h);
        for bx in 0..bw {
            let x0 = (bx * block_size).max(1);
            let x1 = ((bx + 1) * block_size).min(w);

            if x0 >= x1 || y0 >= y1 {
                modes[by * bw + bx] = u32::from(prev_mode) << 8;
                continue;
            }

            let mut scores = [0u32; CANDIDATE_MODES.len()];
            for y in y0..y1 {
                let row = y * w;
                for x in x0..x1 {
                    let idx = row + x;
                    let cur = pixels[idx];
                    let left = pixels[idx - 1];
                    let top = pixels[idx - w];
                    let top_right = pixels[idx - w + 1];
                    let top_left = pixels[idx - w - 1];
                    for (mi, &mode) in CANDIDATE_MODES.iter().enumerate() {
                        let pred = predict(mode, left, top, top_right, top_left);
                        scores[mi] += residual_sad(sub_pixels(cur, pred));
                    }
                }
            }

            let mut best_mode = prev_mode;
            let mut best_score = u32::MAX;
            for (mi, &mode) in CANDIDATE_MODES.iter().enumerate() {
                let penalty = if mode == prev_mode { 0 } else { MODE_SWITCH_PENALTY };
                let score = scores[mi].saturating_add(penalty);
                if score < best_score {
                    best_score = score;
                    best_mode = mode;
                }
            }
            modes[by * bw + bx] = u32::from(best_mode) << 8;
            prev_mode = best_mode;
        }
    }

    // Apply forward predictor in reverse scanline order (in-place, zero extra pixel buffer).
    let sb = size_bits as usize;
    for y in (1..h).rev() {
        let row = y * w;
        let mode_row = (y >> sb) * bw;
        for x in (1..w).rev() {
            let idx = row + x;
            let mode = ((modes[mode_row + (x >> sb)] >> 8) & 0xff) as u8;
            let left = pixels[idx - 1];
            let top = pixels[idx - w];
            // RFC 9649 Section 3.3.1: for x == w - 1, top-right wraps to (0, y) = pixels[row].
            let top_right = pixels[idx - w + 1];
            let top_left = pixels[idx - w - 1];
            let pred = predict(mode, left, top, top_right, top_left);
            pixels[idx] = sub_pixels(pixels[idx], pred);
        }
        // Left column always predicts top pixel.
        pixels[row] = sub_pixels(pixels[row], pixels[row - w]);
    }
    // Top row predicts left pixel.
    for x in (1..w).rev() {
        pixels[x] = sub_pixels(pixels[x], pixels[x - 1]);
    }
    // (0, 0) predicts opaque black (0xff00_0000).
    pixels[0] = sub_pixels(pixels[0], 0xff00_0000);

    Ok(PredictorTransform { size_bits, block_w, modes })
}

/// Computes `sum(c * log2(total / c))` over a 256-bin channel histogram (lower = more compressible).
fn histogram_entropy_bits(hist: &[u32; 256], total: f64) -> f64 {
    let log_total = total.log2();
    let mut bits = 0.0f64;
    for &c in hist {
        if c > 0 {
            let cf = f64::from(c);
            bits += cf * (log_total - cf.log2());
        }
    }
    bits
}

/// Applies VP8L `SubtractGreen` (`r -= g`, `b -= g`) in place if it lowers combined R+B channel
/// entropy. Returns `true` when applied.
pub(super) fn maybe_apply_subtract_green(pixels: &mut [u32]) -> bool {
    if pixels.is_empty() {
        return false;
    }
    let mut r_hist = [0u32; 256];
    let mut b_hist = [0u32; 256];
    let mut rg_hist = [0u32; 256];
    let mut bg_hist = [0u32; 256];

    for &px in pixels.iter() {
        let r = ((px >> 16) & 0xff) as u8;
        let g = ((px >> 8) & 0xff) as u8;
        let b = (px & 0xff) as u8;
        r_hist[usize::from(r)] += 1;
        b_hist[usize::from(b)] += 1;
        rg_hist[usize::from(r.wrapping_sub(g))] += 1;
        bg_hist[usize::from(b.wrapping_sub(g))] += 1;
    }

    let total = pixels.len() as f64;
    let before = histogram_entropy_bits(&r_hist, total) + histogram_entropy_bits(&b_hist, total);
    let after = histogram_entropy_bits(&rg_hist, total) + histogram_entropy_bits(&bg_hist, total);
    if after + 16.0 >= before {
        return false;
    }

    for px in pixels.iter_mut() {
        let argb = *px;
        let g = (argb >> 8) as u8;
        let r = ((argb >> 16) as u8).wrapping_sub(g);
        let b = (argb as u8).wrapping_sub(g);
        *px = (argb & 0xff00_ff00) | (u32::from(r) << 16) | u32::from(b);
    }
    true
}

/// Color-indexed (`ColorIndexing`) transform payload when an image has `2..=256` unique RGBA colors.
pub(super) struct PaletteTransform {
    /// Delta-encoded palette subimage (`table_size × 1`).
    pub(super) delta_palette: Vec<u32>,
    /// Packed image width after 1/2/4/8-bit pixel bundling.
    pub(super) packed_width: u32,
    /// Packed `0x0000_GG00` index words (`packed_width * height`).
    pub(super) packed_pixels: Vec<u32>,
}

/// Scans `rgba` for `<= 256` unique RGBA colors using a fixed 512-slot stack hash table.
///
/// Returns `Ok(None)` immediately on the 257th unique color without heap allocation.
pub(super) fn try_extract_palette(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<Option<PaletteTransform>, ImageError> {
    const TABLE_MASK: usize = 511;
    let mut keys = [0u32; 512];
    let mut slots = [0u16; 512]; // 0 = empty, 1..=256 = palette index + 1
    let mut palette = [0u32; 256];
    let mut count = 0usize;

    for px in rgba.chunks_exact(4) {
        let argb = pack_rgba(px);
        let mut h = ((argb.wrapping_mul(0x1e35_a7bd)) >> 23) as usize & TABLE_MASK;
        loop {
            let entry = slots[h];
            if entry == 0 {
                if count == 256 {
                    return Ok(None);
                }
                palette[count] = argb;
                count += 1;
                keys[h] = argb;
                slots[h] = count as u16;
                break;
            }
            if keys[h] == argb {
                break;
            }
            h = (h + 1) & TABLE_MASK;
        }
    }

    if count <= 1 {
        return Ok(None);
    }

    // Sort palette for compact delta coding and rebuild lookup table with sorted indices.
    palette[..count].sort_unstable();
    slots.fill(0);
    for (idx, &argb) in palette[..count].iter().enumerate() {
        let mut h = ((argb.wrapping_mul(0x1e35_a7bd)) >> 23) as usize & TABLE_MASK;
        while slots[h] != 0 {
            h = (h + 1) & TABLE_MASK;
        }
        keys[h] = argb;
        slots[h] = (idx + 1) as u16;
    }

    let mut delta_palette = Vec::with_capacity(count);
    delta_palette.push(palette[0]);
    for i in 1..count {
        delta_palette.push(sub_pixels(palette[i], palette[i - 1]));
    }

    let width_bits: u32 = if count <= 2 {
        3
    } else if count <= 4 {
        2
    } else if count <= 16 {
        1
    } else {
        0
    };
    let packed_width = subsample_size(width, width_bits);
    let pw = packed_width as usize;
    let w = width as usize;
    let h = height as usize;

    let mut packed_pixels = Vec::new();
    packed_pixels
        .try_reserve_exact(pw * h)
        .map_err(|_| ImageError("WebP image exceeds available memory".into()))?;
    packed_pixels.resize(pw * h, 0u32);

    let bpp = 8u32 >> width_bits;
    let sub_mask = (1usize << width_bits) - 1;
    let wb = width_bits as usize;

    for y in 0..h {
        let src_row = &rgba[y * w * 4..(y + 1) * w * 4];
        let dst_row = &mut packed_pixels[y * pw..(y + 1) * pw];
        for (x, px) in src_row.chunks_exact(4).enumerate() {
            let argb = pack_rgba(px);
            let mut slot = ((argb.wrapping_mul(0x1e35_a7bd)) >> 23) as usize & TABLE_MASK;
            let idx = loop {
                if keys[slot] == argb {
                    break u32::from(slots[slot] - 1);
                }
                slot = (slot + 1) & TABLE_MASK;
            };
            if width_bits == 0 {
                dst_row[x] = idx << 8;
            } else {
                let shift = 8 + ((x & sub_mask) as u32) * bpp;
                dst_row[x >> wb] |= idx << shift;
            }
        }
    }

    Ok(Some(PaletteTransform { delta_palette, packed_width, packed_pixels }))
}
