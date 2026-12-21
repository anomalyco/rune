//! Linear-light halving of one mip level into the next, a slice of rows at a time.

use super::byte;
use super::srgb::Srgb;

pub(super) fn downsample_mip_rows(w: u32, h: u32, src: &[u8], straight: bool, range: std::ops::Range<u32>, out: &mut Vec<u8>, srgb: &Srgb) {
    if w.is_multiple_of(2) && h.is_multiple_of(2) {
        if straight { downsample_rows_2x2_straight_u16(w, src, range, out, srgb); }
        else { downsample_rows_2x2_premul_u16(w, src, range, out, srgb); }
    } else if straight {
        downsample_rows_odd(w, h, src, range, out, srgb, |p| {
            let a = p[3] as f32 / 255.0;
            [srgb.decode[p[0] as usize] * a, srgb.decode[p[1] as usize] * a, srgb.decode[p[2] as usize] * a, a]
        });
    } else {
        downsample_rows_odd(w, h, src, range, out, srgb, |p| {
            [srgb.decode[p[0] as usize], srgb.decode[p[1] as usize], srgb.decode[p[2] as usize], p[3] as f32 / 255.0]
        });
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

/// Rows `rows` of odd-sized `w`×`h` RGBA8 `src` halved by area, appended to `out`, summing `linear`
/// (premultiplied linear RGBA) of each source pixel so the last odd row/column is included.
fn downsample_rows_odd(
    w: u32,
    h: u32,
    src: &[u8],
    rows: std::ops::Range<u32>,
    out: &mut Vec<u8>,
    srgb: &Srgb,
    linear: impl Fn(&[u8; 4]) -> [f32; 4],
) {
    let src = src.as_chunks::<4>().0;
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    for y in rows { for x in 0..nw {
        let (x0, x1) = (x as f32 * w as f32 / nw as f32, (x + 1) as f32 * w as f32 / nw as f32);
        let (y0, y1) = (y as f32 * h as f32 / nh as f32, (y + 1) as f32 * h as f32 / nh as f32);
        let mut sum = [0.0; 4];
        for sy in y0.floor() as u32..(y1.ceil() as u32).min(h) {
            for sx in x0.floor() as u32..(x1.ceil() as u32).min(w) {
                let weight = ((sx + 1) as f32).min(x1) - (sx as f32).max(x0);
                let weight = weight * (((sy + 1) as f32).min(y1) - (sy as f32).max(y0));
                let p = linear(&src[(sy * w + sx) as usize]);
                for c in 0..4 { sum[c] += p[c] * weight; }
            }
        }
        let area = (x1 - x0) * (y1 - y0);
        let [r, g, b, a] = sum.map(|v| v / area);
        let a = byte(a);
        out.extend_from_slice(&[srgb.encode(r, a), srgb.encode(g, a), srgb.encode(b, a), a]);
    }}
}
