use rune_core::color::{srgb_decode, srgb_encode};

use super::super::srgb::SRGB;
use super::downsample_mip_rows;

fn synthetic(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let n = (x.wrapping_mul(0x9e37_79b9) ^ y.wrapping_mul(0x85eb_ca6b)).wrapping_mul(0xc2b2_ae35) >> 24;
            let alpha = match (x / 7 + y / 5) % 5 {
                0 => 255,
                1 => 0,
                2 => (x * 255 / w) as u8,
                3 => n as u8,
                _ => 1 + (y % 3) as u8,
            };
            out.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, n as u8, alpha]);
        }
    }
    out
}

fn premultiply(src: &[u8]) -> Vec<u8> {
    let srgb = &*SRGB;
    let mut out = Vec::with_capacity(src.len());
    for p in src.as_chunks::<4>().0 {
        let a = p[3];
        if a == 255 {
            out.extend_from_slice(p);
        } else if a == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let af = a as f32 / 255.0;
            out.extend_from_slice(&[
                srgb.encode(srgb.decode[p[0] as usize] * af, a),
                srgb.encode(srgb.decode[p[1] as usize] * af, a),
                srgb.encode(srgb.decode[p[2] as usize] * af, a),
                a,
            ]);
        }
    }
    out
}

fn axis_taps(n: usize, nn: usize, i: usize) -> ([(usize, u64); 3], usize, u64) {
    if n == 1 {
        ([(0, 1), (0, 0), (0, 0)], 1, 1)
    } else if n.is_multiple_of(2) {
        ([(2 * i, 1), (2 * i + 1, 1), (0, 0)], 2, 2)
    } else {
        ([(2 * i, (nn - i) as u64), (2 * i + 1, nn as u64), (2 * i + 2, (i + 1) as u64)], 3, n as u64)
    }
}

/// Exact rational-alpha, `f64`-linear continuous-area halving reference.
fn reference_odd(w: u32, h: u32, src: &[u8], straight: bool) -> Vec<u8> {
    let (w, h) = (w as usize, h as usize);
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let px = src.as_chunks::<4>().0;
    let mut out = Vec::with_capacity(nw * nh * 4);
    for y in 0..nh {
        let (yt, yn, yd) = axis_taps(h, nh, y);
        let (y0, y1) = (y as f64 * h as f64 / nh as f64, (y + 1) as f64 * h as f64 / nh as f64);
        for &(sy, wy) in &yt[..yn] {
            let ov = ((sy + 1) as f64).min(y1) - (sy as f64).max(y0);
            assert!((ov / (y1 - y0) - wy as f64 / yd as f64).abs() < 1e-12);
        }
        for x in 0..nw {
            let (xt, xn, xd) = axis_taps(w, nw, x);
            let den = xd * yd;
            let mut sum = [0.0f64; 3];
            let mut sum_a = 0u64;
            for &(sy, wy) in &yt[..yn] {
                for &(sx, wx) in &xt[..xn] {
                    let p = px[sy * w + sx];
                    let wt = wx * wy;
                    sum_a += u64::from(p[3]) * wt;
                    let scale = if straight { (p[3] as f64 / 255.0) * wt as f64 } else { wt as f64 };
                    for c in 0..3 {
                        sum[c] += f64::from(srgb_decode(p[c] as f32 / 255.0)) * scale;
                    }
                }
            }
            let a = ((sum_a + den / 2) / den) as u8;
            let cap = a as f64 / 255.0;
            let enc = |v: f64| (srgb_encode((v / den as f64).min(cap) as f32).clamp(0.0, 1.0) * 255.0).round() as u8;
            out.extend_from_slice(&[enc(sum[0]), enc(sum[1]), enc(sum[2]), a]);
        }
    }
    out
}

#[test]
fn odd_polyphase_matches_reference_and_preserves_prefix() {
    let srgb = &*SRGB;
    let sizes = [
        (2, 1), (3, 1), (1, 2), (1, 3), (1, 7),
        (5, 5), (7, 5), (5, 8), (8, 5),
        (17, 9), (31, 32), (32, 31), (65, 33),
    ];
    for (w, h) in sizes {
        let straight_src = synthetic(w, h);
        let premul_src = premultiply(&straight_src);
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        for (straight, src) in [(true, &straight_src), (false, &premul_src)] {
            let mut got = vec![0xaa, 0xbb, 0xcc];
            downsample_mip_rows(w, h, src, straight, 0..nh, &mut got, srgb);
            assert_eq!(&got[..3], &[0xaa, 0xbb, 0xcc], "prefix corrupted for {w}x{h}");
            let body = &got[3..];
            assert_eq!(body.len(), (nw * nh * 4) as usize);
            let want = reference_odd(w, h, src, straight);
            let worst = body.iter().zip(&want).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0);
            assert!(worst <= 1, "{w}x{h} straight={straight}: worst diff {worst}");
            for p in body.as_chunks::<4>().0 {
                assert!(p[3] > 0 || p[..3] == [0, 0, 0], "{w}x{h} emitted light with zero alpha: {p:?}");
            }
        }
    }

    // 31x32 pixel (14, 0) has exact rational alpha 93/62 = 1.5, rounding half-away-from-zero to 2.
    let mut got = Vec::new();
    downsample_mip_rows(31, 32, &synthetic(31, 32), true, 0..1, &mut got, srgb);
    assert_eq!(got[14 * 4 + 3], 2);
}

#[test]
fn odd_polyphase_sliced_rows_match_whole_and_handle_empty_and_opaque() {
    let srgb = &*SRGB;
    let src = synthetic(19, 13);
    let mut whole = Vec::new();
    downsample_mip_rows(19, 13, &src, true, 0..6, &mut whole, srgb);
    let mut sliced = Vec::new();
    for y in 0..6 {
        downsample_mip_rows(19, 13, &src, true, y..y + 1, &mut sliced, srgb);
    }
    assert_eq!(sliced, whole);

    // Empty row range appends zero bytes.
    let mut prefix = vec![1, 2, 3, 4];
    downsample_mip_rows(19, 13, &src, true, 3..3, &mut prefix, srgb);
    assert_eq!(prefix, [1, 2, 3, 4]);

    // Constant opaque image stays opaque with color within 1 LSB.
    let solid = [42u8, 180, 99, 255].repeat(7 * 5);
    let mut solid_out = Vec::new();
    downsample_mip_rows(7, 5, &solid, true, 0..2, &mut solid_out, srgb);
    assert!(solid_out.as_chunks::<4>().0.iter().all(|&p| {
        p[3] == 255 && p[0].abs_diff(42) <= 1 && p[1].abs_diff(180) <= 1 && p[2].abs_diff(99) <= 1
    }));

    // Straight-alpha fully transparent pixels with arbitrary RGB emit `[0, 0, 0, 0]`.
    let clear = [255u8, 128, 64, 0].repeat(5 * 3);
    let mut clear_out = Vec::new();
    downsample_mip_rows(5, 3, &clear, true, 0..1, &mut clear_out, srgb);
    assert!(clear_out.iter().all(|&b| b == 0));
}

#[test]
fn odd_polyphase_exact_alpha_half_tie_and_zero_dimensions() {
    let srgb = &*SRGB;

    // 25x2 straight-alpha with `[255, 255, 255, 5]` at `(14, 0)` and transparent black elsewhere:
    // output `x = 7` has `wx = 5`, `wy = 1`, `denom = 25 * 2 = 50`, so exact weighted alpha is
    // `25 / 50 = 0.5` (rounds half-away-from-zero to `1`), avoiding `f32` `0.49999997 -> 0` drift
    // that would clamp linear `1 / 510` (sRGB `6`) down to `[0, 0, 0, 0]`.
    let mut img = vec![0u8; 25 * 2 * 4];
    img[14 * 4..14 * 4 + 4].copy_from_slice(&[255, 255, 255, 5]);
    let mut out = Vec::new();
    downsample_mip_rows(25, 2, &img, true, 0..1, &mut out, srgb);
    assert_eq!(&out[7 * 4..7 * 4 + 4], &[6, 6, 6, 1]);
    assert_eq!(out, reference_odd(25, 2, &img, true));

    // Zero width or height with a non-empty row range returns without panicking or mutating `out`.
    let mut prefix = vec![9, 8, 7];
    downsample_mip_rows(0, 5, &[], true, 0..2, &mut prefix, srgb);
    downsample_mip_rows(5, 0, &[], false, 0..2, &mut prefix, srgb);
    assert_eq!(prefix, [9, 8, 7]);
}
