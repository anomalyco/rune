//! Linear-light halving of one mip level into the next, a slice of rows at a time.

use super::srgb::Srgb;

pub(super) fn downsample_mip_rows(w: u32, h: u32, src: &[u8], straight: bool, range: std::ops::Range<u32>, out: &mut Vec<u8>, srgb: &Srgb) {
    if w.is_multiple_of(2) && h.is_multiple_of(2) {
        if straight { downsample_rows_2x2_straight_u16(w, src, range, out, srgb); }
        else { downsample_rows_2x2_premul_u16(w, src, range, out, srgb); }
    } else if straight {
        downsample_rows_odd::<true>(w, h, src, range, out, srgb);
    } else {
        downsample_rows_odd::<false>(w, h, src, range, out, srgb);
    }
}

/// Pure-integer `u16` linear-light 2×2 box halving for straight-alpha sRGB RGBA8 (`mip 0 → mip 1`),
/// premultiplying each pixel once before averaging so translucent edges keep full precision.
fn downsample_rows_2x2_straight_u16(
    w: u32,
    src: &[u8],
    rows: std::ops::Range<u32>,
    out: &mut Vec<u8>,
    srgb: &Srgb,
) {
    let src = src.as_chunks::<4>().0;
    let (w, dec) = (w as usize, &srgb.decode_u16);
    let nw = w / 2;
    let row_count = rows.end.saturating_sub(rows.start) as usize;
    let start = out.len();
    out.reserve(row_count * nw * 4);
    for y in rows.start as usize..rows.end as usize {
        let (row0, row1) = (&src[2 * y * w..(2 * y + 1) * w], &src[(2 * y + 1) * w..(2 * y + 2) * w]);
        for (&[p0, p1], &[p2, p3]) in row0.as_chunks::<2>().0.iter().zip(row1.as_chunks::<2>().0) {
            if (p0[3] & p1[3] & p2[3] & p3[3]) == 255 {
                let avg = |c: usize| ((u32::from(dec[p0[c] as usize]) + u32::from(dec[p1[c] as usize]) + u32::from(dec[p2[c] as usize]) + u32::from(dec[p3[c] as usize]) + 2) >> 2) as u16;
                out.extend_from_slice(&[srgb.encode_u16_opaque(avg(0)), srgb.encode_u16_opaque(avg(1)), srgb.encode_u16_opaque(avg(2)), 255]);
                continue;
            }
            let (a0, a1, a2, a3) = (u32::from(p0[3]), u32::from(p1[3]), u32::from(p2[3]), u32::from(p3[3]));
            let a = ((a0 + a1 + a2 + a3 + 2) >> 2) as u8;
            if a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let avg_a = |c: usize| ((u32::from(dec[p0[c] as usize]) * a0 + u32::from(dec[p1[c] as usize]) * a1 + u32::from(dec[p2[c] as usize]) * a2 + u32::from(dec[p3[c] as usize]) * a3 + 510) / 1020) as u16;
            out.extend_from_slice(&[srgb.encode_u16(avg_a(0), a), srgb.encode_u16(avg_a(1), a), srgb.encode_u16(avg_a(2), a), a]);
        }
    }
    debug_assert_eq!(out.len(), start + row_count * nw * 4);
}

/// Pure-integer `u16` linear-light 2×2 box halving for already-premultiplied sRGB RGBA8
/// (`mip k → mip k+1` for `k ≥ 1`).
fn downsample_rows_2x2_premul_u16(
    w: u32,
    src: &[u8],
    rows: std::ops::Range<u32>,
    out: &mut Vec<u8>,
    srgb: &Srgb,
) {
    let src = src.as_chunks::<4>().0;
    let w = w as usize;
    let nw = w / 2;
    let dec = &srgb.decode_u16;
    let row_count = rows.end.saturating_sub(rows.start) as usize;
    let start = out.len();
    out.reserve(row_count * nw * 4);
    for y in rows.start as usize..rows.end as usize {
        let row0 = &src[2 * y * w..(2 * y + 1) * w];
        let row1 = &src[(2 * y + 1) * w..(2 * y + 2) * w];
        for (&[p0, p1], &[p2, p3]) in row0.as_chunks::<2>().0.iter().zip(row1.as_chunks::<2>().0) {
            let sum_a = u32::from(p0[3]) + u32::from(p1[3]) + u32::from(p2[3]) + u32::from(p3[3]);
            let a = ((sum_a + 2) >> 2) as u8;
            if a == 0 {
                out.extend_from_slice(&[0, 0, 0, 0]);
                continue;
            }
            let r = ((u32::from(dec[p0[0] as usize])
                + u32::from(dec[p1[0] as usize])
                + u32::from(dec[p2[0] as usize])
                + u32::from(dec[p3[0] as usize])
                + 2) >> 2) as u16;
            let g = ((u32::from(dec[p0[1] as usize])
                + u32::from(dec[p1[1] as usize])
                + u32::from(dec[p2[1] as usize])
                + u32::from(dec[p3[1] as usize])
                + 2) >> 2) as u16;
            let b = ((u32::from(dec[p0[2] as usize])
                + u32::from(dec[p1[2] as usize])
                + u32::from(dec[p2[2] as usize])
                + u32::from(dec[p3[2] as usize])
                + 2) >> 2) as u16;
            out.extend_from_slice(&[srgb.encode_u16(r, a), srgb.encode_u16(g, a), srgb.encode_u16(b, a), a]);
        }
    }
    debug_assert_eq!(out.len(), start + row_count * nw * 4);
}

const INV_255: f32 = 1.0 / 255.0;

#[inline(always)]
const fn axis_den(n: usize) -> usize {
    if n == 1 {
        1
    } else if (n & 1) == 0 {
        2
    } else {
        n
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn accum_px<const STRAIGHT: bool>(
    sum: &mut [f32; 3],
    sum_a: &mut u64,
    p: [u8; 4],
    w_u: u64,
    dec: &[f32; 256],
) {
    let a_u8 = p[3];
    let w = w_u as f32;
    if STRAIGHT {
        if a_u8 == 0 {
            return;
        }
        *sum_a += u64::from(a_u8) * w_u;
        let weight = if a_u8 == 255 { w } else { w * (a_u8 as f32 * INV_255) };
        sum[0] += dec[p[0] as usize] * weight;
        sum[1] += dec[p[1] as usize] * weight;
        sum[2] += dec[p[2] as usize] * weight;
    } else {
        if p == [0, 0, 0, 0] {
            return;
        }
        *sum_a += u64::from(a_u8) * w_u;
        sum[0] += dec[p[0] as usize] * w;
        sum[1] += dec[p[1] as usize] * w;
        sum[2] += dec[p[2] as usize] * w;
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn sample_x<const STRAIGHT: bool, const X_TAPS: usize>(
    row: &[[u8; 4]],
    x: usize,
    nw: usize,
    dec: &[f32; 256],
) -> ([f32; 3], u64, bool) {
    match X_TAPS {
        1 => {
            let p0 = row[0];
            if p0[3] == 255 {
                return ([dec[p0[0] as usize], dec[p0[1] as usize], dec[p0[2] as usize]], 255, true);
            }
            let (mut sum, mut sum_a) = ([0.0f32; 3], 0u64);
            accum_px::<STRAIGHT>(&mut sum, &mut sum_a, p0, 1, dec);
            (sum, sum_a, false)
        }
        2 => {
            let (p0, p1) = (row[2 * x], row[2 * x + 1]);
            if (p0[3] & p1[3]) == 255 {
                return (
                    [
                        dec[p0[0] as usize] + dec[p1[0] as usize],
                        dec[p0[1] as usize] + dec[p1[1] as usize],
                        dec[p0[2] as usize] + dec[p1[2] as usize],
                    ],
                    255 * 2,
                    true,
                );
            }
            let (mut sum, mut sum_a) = ([0.0f32; 3], 0u64);
            accum_px::<STRAIGHT>(&mut sum, &mut sum_a, p0, 1, dec);
            accum_px::<STRAIGHT>(&mut sum, &mut sum_a, p1, 1, dec);
            (sum, sum_a, false)
        }
        _ => {
            let (p0, p1, p2) = (row[2 * x], row[2 * x + 1], row[2 * x + 2]);
            let (wx0_u, wx1_u, wx2_u) = ((nw - x) as u64, nw as u64, (x + 1) as u64);
            if (p0[3] & p1[3] & p2[3]) == 255 {
                let (wx0, wx1, wx2) = (wx0_u as f32, wx1_u as f32, wx2_u as f32);
                return (
                    [
                        dec[p0[0] as usize] * wx0 + dec[p1[0] as usize] * wx1 + dec[p2[0] as usize] * wx2,
                        dec[p0[1] as usize] * wx0 + dec[p1[1] as usize] * wx1 + dec[p2[1] as usize] * wx2,
                        dec[p0[2] as usize] * wx0 + dec[p1[2] as usize] * wx1 + dec[p2[2] as usize] * wx2,
                    ],
                    255 * (2 * nw as u64 + 1),
                    true,
                );
            }
            let (mut sum, mut sum_a) = ([0.0f32; 3], 0u64);
            accum_px::<STRAIGHT>(&mut sum, &mut sum_a, p0, wx0_u, dec);
            accum_px::<STRAIGHT>(&mut sum, &mut sum_a, p1, wx1_u, dec);
            accum_px::<STRAIGHT>(&mut sum, &mut sum_a, p2, wx2_u, dec);
            (sum, sum_a, false)
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn emit_odd_row<const STRAIGHT: bool, const X_TAPS: usize, const Y_TAPS: usize>(
    layers: [(&[[u8; 4]], f32, u64); Y_TAPS],
    nw: usize,
    denom: u64,
    out: &mut Vec<u8>,
    srgb: &Srgb,
) {
    let dec = &srgb.decode;
    let half_denom = denom / 2;
    for x in 0..nw {
        let mut sum = [0.0f32; 3];
        let mut sum_a = 0u64;
        let mut opaque = true;
        for &(row, wy, wy_u) in &layers {
            let (rs, row_a, row_opaque) = sample_x::<STRAIGHT, X_TAPS>(row, x, nw, dec);
            opaque &= row_opaque;
            sum[0] += rs[0] * wy;
            sum[1] += rs[1] * wy;
            sum[2] += rs[2] * wy;
            sum_a += row_a * wy_u;
        }
        if opaque {
            out.extend_from_slice(&[
                srgb.encode_opaque(sum[0]),
                srgb.encode_opaque(sum[1]),
                srgb.encode_opaque(sum[2]),
                255,
            ]);
            continue;
        }
        // Exact round-half-away-from-zero in integer space avoids `f32` tie drift at `0.5 / 255`
        // (where rounding alpha 1 -> 0 clamps sRGB toe RGB to 0).
        let a = ((sum_a + half_denom) / denom).min(255) as u8;
        if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            out.extend_from_slice(&[srgb.encode(sum[0], a), srgb.encode(sum[1], a), srgb.encode(sum[2], a), a]);
        }
    }
}

fn downsample_odd_strip<const STRAIGHT: bool, const X_TAPS: usize>(
    w: usize,
    h: usize,
    nw: usize,
    nh: usize,
    src: &[[u8; 4]],
    rows: std::ops::Range<usize>,
    denom: u64,
    inv_area: f32,
    out: &mut Vec<u8>,
    srgb: &Srgb,
) {
    if h == 1 {
        let r0 = &src[..w];
        for _ in rows {
            emit_odd_row::<STRAIGHT, X_TAPS, 1>([(r0, inv_area, 1)], nw, denom, out, srgb);
        }
    } else if h.is_multiple_of(2) {
        for y in rows {
            let r0 = &src[2 * y * w..(2 * y + 1) * w];
            let r1 = &src[(2 * y + 1) * w..(2 * y + 2) * w];
            emit_odd_row::<STRAIGHT, X_TAPS, 2>([(r0, inv_area, 1), (r1, inv_area, 1)], nw, denom, out, srgb);
        }
    } else {
        for y in rows {
            let r0 = &src[2 * y * w..(2 * y + 1) * w];
            let r1 = &src[(2 * y + 1) * w..(2 * y + 2) * w];
            let r2 = &src[(2 * y + 2) * w..(2 * y + 3) * w];
            let (wy0, wy1, wy2) = ((nh - y) as u64, nh as u64, (y + 1) as u64);
            emit_odd_row::<STRAIGHT, X_TAPS, 3>(
                [
                    (r0, wy0 as f32 * inv_area, wy0),
                    (r1, wy1 as f32 * inv_area, wy1),
                    (r2, wy2 as f32 * inv_area, wy2),
                ],
                nw,
                denom,
                out,
                srgb,
            );
        }
    }
}

/// Rows `rows` of odd-sized `w`×`h` RGBA8 `src` halved by exact separable area polyphase weights
/// (`1`-tap for side `1`, equal `2`-tap for even sides, and `[nn - i, nn, i + 1]` over `2*nn + 1`
/// for odd sides `>= 3`), hoisted per strip and row with a single reciprocal division, exact
/// integer weighted-alpha rounding (overflow-free in `u64` for all `w * h <= 2^56`), and fast
/// paths for all-opaque and zero-alpha cells.
fn downsample_rows_odd<const STRAIGHT: bool>(
    w: u32,
    h: u32,
    src: &[u8],
    rows: std::ops::Range<u32>,
    out: &mut Vec<u8>,
    srgb: &Srgb,
) {
    if w == 0 || h == 0 || rows.start >= rows.end {
        return;
    }
    let row_count = (rows.end - rows.start) as usize;
    let (w, h) = (w as usize, h as usize);
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let start = out.len();
    out.reserve(row_count * nw * 4);
    let src = src.as_chunks::<4>().0;
    let denom = (axis_den(w) as u64) * (axis_den(h) as u64);
    let inv_area = (1.0f64 / denom as f64) as f32;
    let range = rows.start as usize..rows.end as usize;
    if w == 1 {
        downsample_odd_strip::<STRAIGHT, 1>(w, h, nw, nh, src, range, denom, inv_area, out, srgb);
    } else if w.is_multiple_of(2) {
        downsample_odd_strip::<STRAIGHT, 2>(w, h, nw, nh, src, range, denom, inv_area, out, srgb);
    } else {
        downsample_odd_strip::<STRAIGHT, 3>(w, h, nw, nh, src, range, denom, inv_area, out, srgb);
    }
    debug_assert_eq!(out.len(), start + row_count * nw * 4);
}

#[cfg(test)]
#[path = "halve_tests.rs"]
mod tests;
