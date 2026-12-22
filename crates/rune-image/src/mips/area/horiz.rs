//! Horizontal 24-bit fixed-point linear-light area-resampling kernels.

use super::super::srgb::SRGB;
#[cfg(feature = "png")]
use super::WEIGHT_SUM;
use super::{AxisWeights, SourcePixel, WEIGHT_BITS, WEIGHT_HALF};

#[inline(always)]
const fn finish_opaque_rgb(r: u64, g: u64, b: u64) -> [u32; 3] {
    [
        ((r + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
        ((g + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
        ((b + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
    ]
}

#[cfg(feature = "png")]
#[inline(always)]
fn add_weighted(r: &mut u64, g: &mut u64, b: &mut u64, c: [u16; 3], wx: u32) {
    let w = u64::from(wx);
    *r += u64::from(c[0]) * w;
    *g += u64::from(c[1]) * w;
    *b += u64::from(c[2]) * w;
}

/// Horizontal fixed-point linear-light filter for one opaque pixel row (`[u8; 3]` or `[u8; 4]`).
#[inline]
pub(super) fn horiz_opaque_pixel<P: SourcePixel>(
    row: &[P],
    x_weights: &AxisWeights,
    horiz: &mut [[u32; 3]],
) {
    let dec = &SRGB.decode_u16;
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (p, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            let [pr, pg, pb] = p.rgb();
            let w = u64::from(wx);
            r += u64::from(dec[pr as usize]) * w;
            g += u64::from(dec[pg as usize]) * w;
            b += u64::from(dec[pb as usize]) * w;
        }
        *acc = finish_opaque_rgb(r, g, b);
    }
}

/// Horizontal fixed-point linear-light filter for one already-linear `u16` RGB row (from strip
/// dyadic `2×` pre-halving), avoiding intermediate sRGB encode/decode round-trips.
#[inline]
pub(super) fn horiz_opaque_linear_u16(
    row: &[[u16; 3]],
    x_weights: &AxisWeights,
    horiz: &mut [[u32; 3]],
) {
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (p, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            let w = u64::from(wx);
            r += u64::from(p[0]) * w;
            g += u64::from(p[1]) * w;
            b += u64::from(p[2]) * w;
        }
        *acc = finish_opaque_rgb(r, g, b);
    }
}

/// Horizontal fixed-point linear-light filter for one opaque sRGB RGB8 row.
#[allow(dead_code)]
#[inline]
pub(crate) fn horiz_opaque_rgb(row: &[[u8; 3]], x_weights: &AxisWeights, horiz: &mut [[u32; 3]]) {
    horiz_opaque_pixel(row, x_weights, horiz);
}

/// Horizontal fixed-point linear-light filter for one opaque sRGB RGBA8 row (alpha ignored).
#[allow(dead_code)]
#[inline]
pub(crate) fn horiz_opaque_rgba(row: &[[u8; 4]], x_weights: &AxisWeights, horiz: &mut [[u32; 3]]) {
    horiz_opaque_pixel(row, x_weights, horiz);
}

/// Horizontal fixed-point linear-premultiplied filter for one straight-alpha sRGB RGBA8 row.
///
/// Stores `sum(decode_u16 * alpha * wx) >> 17` in `horiz[..3]` (`<= 2.14e9`, fitting `u32` with 7
/// fractional bits above `decode_u16 * alpha`) and `sum(alpha * wx)` in `horiz[3]` (`<= 4.28e9`).
#[allow(dead_code)]
#[inline]
pub(crate) fn horiz_rgba(row: &[[u8; 4]], x_weights: &AxisWeights, horiz: &mut [[u32; 4]]) {
    horiz_rgba_pixel::<[u8; 4], false>(row, x_weights, horiz);
}

/// Horizontal fixed-point linear-premultiplied filter for one opaque sRGB RGB8 row written into an
/// RGBA accumulator (`alpha = 255`), avoiding a temporary per-row RGBA expansion buffer.
#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
#[allow(dead_code)]
#[inline]
pub(super) fn horiz_rgb_into_rgba(row: &[[u8; 3]], x_weights: &AxisWeights, horiz: &mut [[u32; 4]]) {
    horiz_rgba_pixel::<[u8; 3], false>(row, x_weights, horiz);
}

#[inline]
pub(super) fn horiz_rgba_pixel<P: SourcePixel, const PREMUL: bool>(
    row: &[P],
    x_weights: &AxisWeights,
    horiz: &mut [[u32; 4]],
) {
    let dec = &SRGB.decode_u16;
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let mut a = 0u64;
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (p, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            let pa = u64::from(p.alpha_u8());
            if pa == 0 {
                continue;
            }
            let [pr, pg, pb] = p.rgb();
            let aw = pa * u64::from(wx);
            let rw = if PREMUL { 255u64 * u64::from(wx) } else { aw };
            r += u64::from(dec[pr as usize]) * rw;
            g += u64::from(dec[pg as usize]) * rw;
            b += u64::from(dec[pb as usize]) * rw;
            a += aw;
        }
        *acc = [
            ((r + (1u64 << 16)) >> 17) as u32,
            ((g + (1u64 << 16)) >> 17) as u32,
            ((b + (1u64 << 16)) >> 17) as u32,
            a as u32,
        ];
    }
}

/// Pre-linearizes an sRGB palette (`1..=256` entries) through `SRGB.decode_u16` once per image.
#[cfg(feature = "png")]
#[inline]
pub(super) fn linearize_palette(palette: &[[u8; 3]]) -> [[u16; 3]; 256] {
    let dec = &SRGB.decode_u16;
    let mut lin = [[0u16; 3]; 256];
    for (dst, &[r, g, b]) in lin.iter_mut().zip(palette) {
        *dst = [dec[r as usize], dec[g as usize], dec[b as usize]];
    }
    lin
}

/// Horizontal fixed-point linear-light filter for one validated opaque packed indexed row
/// (`bit_depth` in `{1, 2, 4, 8}`, MSB-first), matching `horiz_opaque_rgb` bit-for-bit.
#[cfg(feature = "png")]
#[inline]
pub(super) fn horiz_opaque_indexed(
    row: &[u8],
    bit_depth: u8,
    lin_pal: &[[u16; 3]; 256],
    x_weights: &AxisWeights,
    horiz: &mut [[u32; 3]],
) {
    match bit_depth {
        1 => horiz_opaque_indexed_1(row, lin_pal, x_weights, horiz),
        2 => horiz_opaque_indexed_2(row, lin_pal, x_weights, horiz),
        4 => horiz_opaque_indexed_4(row, lin_pal, x_weights, horiz),
        8 => horiz_opaque_indexed_8(row, lin_pal, x_weights, horiz),
        _ => unreachable!("indexed PNG bit depth must be 1, 2, 4, or 8"),
    }
}

#[cfg(feature = "png")]
fn horiz_opaque_indexed_1(
    row: &[u8],
    lin_pal: &[[u16; 3]; 256],
    x_weights: &AxisWeights,
    horiz: &mut [[u32; 3]],
) {
    let (c0, c1) = (lin_pal[0], lin_pal[1]);
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let ws = x_weights.weights(span);
        let len = ws.len();
        let (mut x, mut i, mut w1) = (span.start as usize, 0usize, 0u32);
        if (x & 7) != 0 {
            let byte = row[x >> 3];
            while i < len && (x & 7) != 0 {
                if ((byte >> (7 - (x & 7))) & 1) != 0 {
                    w1 += ws[i];
                }
                x += 1;
                i += 1;
            }
        }
        let bytes = (len - i) >> 3;
        if bytes > 0 {
            let b0 = x >> 3;
            for (&byte, wp) in
                row[b0..b0 + bytes].iter().zip(ws[i..i + bytes * 8].chunks_exact(8))
            {
                if byte == 0 {
                    continue;
                }
                if byte == 0xff {
                    w1 += wp[0] + wp[1] + wp[2] + wp[3] + wp[4] + wp[5] + wp[6] + wp[7];
                    continue;
                }
                for k in 0..8 {
                    if ((byte >> (7 - k)) & 1) != 0 {
                        w1 += wp[k];
                    }
                }
            }
            x += bytes * 8;
            i += bytes * 8;
        }
        if i < len {
            let byte = row[x >> 3];
            while i < len {
                if ((byte >> (7 - (x & 7))) & 1) != 0 {
                    w1 += ws[i];
                }
                x += 1;
                i += 1;
            }
        }
        debug_assert!(w1 <= WEIGHT_SUM);
        let w0 = u64::from(WEIGHT_SUM - w1);
        let w1 = u64::from(w1);
        *acc = finish_opaque_rgb(
            u64::from(c0[0]) * w0 + u64::from(c1[0]) * w1,
            u64::from(c0[1]) * w0 + u64::from(c1[1]) * w1,
            u64::from(c0[2]) * w0 + u64::from(c1[2]) * w1,
        );
    }
}

#[cfg(feature = "png")]
fn horiz_opaque_indexed_2(
    row: &[u8],
    lin_pal: &[[u16; 3]; 256],
    x_weights: &AxisWeights,
    horiz: &mut [[u32; 3]],
) {
    let pal = lin_pal.first_chunk::<4>().expect("palette holds 256 entries");
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let ws = x_weights.weights(span);
        let len = ws.len();
        let (mut x, mut i) = (span.start as usize, 0usize);
        let (mut r, mut g, mut b) = (0u64, 0u64, 0u64);
        if (x & 3) != 0 {
            let byte = row[x >> 2];
            while i < len && (x & 3) != 0 {
                let idx = ((byte >> (6 - 2 * (x & 3))) & 3) as usize;
                add_weighted(&mut r, &mut g, &mut b, pal[idx], ws[i]);
                x += 1;
                i += 1;
            }
        }
        let quads = (len - i) >> 2;
        if quads > 0 {
            let b0 = x >> 2;
            for (&byte, wp) in
                row[b0..b0 + quads].iter().zip(ws[i..i + quads * 4].chunks_exact(4))
            {
                add_weighted(&mut r, &mut g, &mut b, pal[(byte >> 6) as usize], wp[0]);
                add_weighted(&mut r, &mut g, &mut b, pal[((byte >> 4) & 3) as usize], wp[1]);
                add_weighted(&mut r, &mut g, &mut b, pal[((byte >> 2) & 3) as usize], wp[2]);
                add_weighted(&mut r, &mut g, &mut b, pal[(byte & 3) as usize], wp[3]);
            }
            x += quads * 4;
            i += quads * 4;
        }
        if i < len {
            let byte = row[x >> 2];
            while i < len {
                let idx = ((byte >> (6 - 2 * (x & 3))) & 3) as usize;
                add_weighted(&mut r, &mut g, &mut b, pal[idx], ws[i]);
                x += 1;
                i += 1;
            }
        }
        *acc = finish_opaque_rgb(r, g, b);
    }
}

#[cfg(feature = "png")]
fn horiz_opaque_indexed_4(
    row: &[u8],
    lin_pal: &[[u16; 3]; 256],
    x_weights: &AxisWeights,
    horiz: &mut [[u32; 3]],
) {
    let pal = lin_pal.first_chunk::<16>().expect("palette holds 256 entries");
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let ws = x_weights.weights(span);
        let len = ws.len();
        let (mut x, mut i) = (span.start as usize, 0usize);
        let (mut r, mut g, mut b) = (0u64, 0u64, 0u64);
        if i < len && (x & 1) != 0 {
            add_weighted(&mut r, &mut g, &mut b, pal[(row[x >> 1] & 15) as usize], ws[i]);
            x += 1;
            i += 1;
        }
        let pairs = (len - i) >> 1;
        if pairs > 0 {
            let b0 = x >> 1;
            for (&byte, wp) in
                row[b0..b0 + pairs].iter().zip(ws[i..i + pairs * 2].chunks_exact(2))
            {
                add_weighted(&mut r, &mut g, &mut b, pal[(byte >> 4) as usize], wp[0]);
                add_weighted(&mut r, &mut g, &mut b, pal[(byte & 15) as usize], wp[1]);
            }
            x += pairs * 2;
            i += pairs * 2;
        }
        if i < len {
            add_weighted(&mut r, &mut g, &mut b, pal[(row[x >> 1] >> 4) as usize], ws[i]);
        }
        *acc = finish_opaque_rgb(r, g, b);
    }
}

#[cfg(feature = "png")]
fn horiz_opaque_indexed_8(
    row: &[u8],
    lin_pal: &[[u16; 3]; 256],
    x_weights: &AxisWeights,
    horiz: &mut [[u32; 3]],
) {
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let (mut r, mut g, mut b) = (0u64, 0u64, 0u64);
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (&idx, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            add_weighted(&mut r, &mut g, &mut b, lin_pal[idx as usize], wx);
        }
        *acc = finish_opaque_rgb(r, g, b);
    }
}
