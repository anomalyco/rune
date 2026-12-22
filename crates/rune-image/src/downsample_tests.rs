//! Unit tests for public [`crate::downsample_rgba`], covering large raw-pixel sources crossing
//! `8192` px/side, linear-premultiplied sRGB accuracy, 1:1 exact bit-identity, and upfront input
//! validation without external codec dependencies.

use crate::mips::{emit_rgba_row, srgb_encode_u16, validate_downsample_rgba};
use crate::{MAX_PIXELS, MAX_SIDE, downsample_rgba};

fn fill_solid(width: u32, height: u32, px: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity(width as usize * height as usize * 4);
    for _ in 0..(width as usize * height as usize) {
        out.extend_from_slice(&px);
    }
    out
}

#[test]
fn downsample_rgba_handles_wide_and_tall_sources_crossing_max_side() {
    // Exact 8192 × 1 boundary: left half red, right half blue -> 1024 × 1.
    let mut exact = Vec::with_capacity(8192 * 4);
    for x in 0..8192u32 {
        exact.extend_from_slice(if x < 4096 { &[255, 0, 0, 255] } else { &[0, 0, 255, 255] });
    }
    let out_exact = downsample_rgba(8192, 1, &exact, 1024, 1).expect("8192x1 -> 1024x1");
    assert_eq!(out_exact.len(), 1024 * 4);
    for (x, px) in out_exact.chunks_exact(4).enumerate() {
        let want = if x < 512 { [255, 0, 0, 255] } else { [0, 0, 255, 255] };
        assert_eq!(px, &want, "mismatch at x={x}");
    }

    // Odd 8193 × 1 past MAX_SIDE: 1/3 white, 2/3 black -> linear 1/3 ≈ sRGB 156.
    let mut over = Vec::with_capacity(8193 * 4);
    for x in 0..8193u32 {
        let v = if x % 3 == 1 { 255 } else { 0 };
        over.extend_from_slice(&[v, v, v, 255]);
    }
    let out_over = downsample_rgba(8193, 1, &over, 1, 1).expect("8193x1 -> 1x1");
    assert_eq!(out_over.len(), 4);
    assert!((155..=157).contains(&out_over[0]), "expected linear 1/3 (~156), got {:?}", out_over);
    assert_eq!(out_over[0], out_over[1]);
    assert_eq!(out_over[1], out_over[2]);
    assert_eq!(out_over[3], 255);

    // Wide panoramic 11520 × 16 -> 1280 × 2 with four distinct opaque quadrants.
    let (w, h) = (11520u32, 16u32);
    let mut wide = Vec::with_capacity(w as usize * h as usize * 4);
    for y in 0..h {
        for x in 0..w {
            let px = match (x < w / 2, y < h / 2) {
                (true, true) => [255, 0, 0, 255],
                (false, true) => [0, 255, 0, 255],
                (true, false) => [0, 0, 255, 255],
                (false, false) => [255, 255, 0, 255],
            };
            wide.extend_from_slice(&px);
        }
    }
    let out_wide = downsample_rgba(w, h, &wide, 1280, 2).expect("11520x16 -> 1280x2");
    assert_eq!(out_wide.len(), 1280 * 2 * 4);
    for y in 0..2usize {
        for x in 0..1280usize {
            let idx = (y * 1280 + x) * 4;
            let want = match (x < 640, y == 0) {
                (true, true) => [255, 0, 0, 255],
                (false, true) => [0, 255, 0, 255],
                (true, false) => [0, 0, 255, 255],
                (false, false) => [255, 255, 0, 255],
            };
            assert_eq!(&out_wide[idx..idx + 4], &want, "wide mismatch at ({x}, {y})");
        }
    }

    // Tall 16 × 9000 -> 2 × 1000 with top/bottom split.
    let (tw, th) = (16u32, 9000u32);
    let mut tall = Vec::with_capacity(tw as usize * th as usize * 4);
    for y in 0..th {
        let px = if y < th / 2 { [20, 120, 240, 255] } else { [240, 160, 40, 255] };
        for _ in 0..tw {
            tall.extend_from_slice(&px);
        }
    }
    let out_tall = downsample_rgba(tw, th, &tall, 2, 1000).expect("16x9000 -> 2x1000");
    assert_eq!(out_tall.len(), 2 * 1000 * 4);
    assert_eq!(&out_tall[0..4], &[20, 120, 240, 255]);
    let mid_top = 499 * 2 * 4;
    let mid_bot = 500 * 2 * 4;
    assert_eq!(&out_tall[mid_top..mid_top + 4], &[20, 120, 240, 255]);
    assert_eq!(&out_tall[mid_bot..mid_bot + 4], &[240, 160, 40, 255]);
    assert_eq!(&out_tall[out_tall.len() - 4..], &[240, 160, 40, 255]);
}

#[test]
fn downsample_rgba_linear_premultiplied_accuracy_and_zero_alpha_rgb() {
    // Opaque dyadic 4 × 4 -> 2 × 2 black/white checkerboard -> linear 0.5 = sRGB 188 (not 128).
    let mut checker = Vec::with_capacity(4 * 4 * 4);
    for y in 0..4u32 {
        for x in 0..4u32 {
            let v = if (x + y) % 2 == 0 { 255 } else { 0 };
            checker.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let out_dyadic = downsample_rgba(4, 4, &checker, 2, 2).expect("dyadic opaque 4x4 -> 2x2");
    assert_eq!(out_dyadic.len(), 2 * 2 * 4);
    for px in out_dyadic.chunks_exact(4) {
        assert_eq!(px, &[188, 188, 188, 255]);
    }

    // General non-dyadic opaque 6 × 6 -> 2 × 2: each 3 × 3 block has 3 white and 6 black -> 1/3.
    let mut non_dyadic = Vec::with_capacity(6 * 6 * 4);
    for _y in 0..6u32 {
        for x in 0..6u32 {
            let v = if x % 3 == 0 { 255 } else { 0 };
            non_dyadic.extend_from_slice(&[v, v, v, 255]);
        }
    }
    let out_gen = downsample_rgba(6, 6, &non_dyadic, 2, 2).expect("general opaque 6x6 -> 2x2");
    assert_eq!(out_gen.len(), 2 * 2 * 4);
    for px in out_gen.chunks_exact(4) {
        assert!((155..=157).contains(&px[0]), "expected linear 1/3 (~156), got {:?}", px);
        assert_eq!(px[0], px[1]);
        assert_eq!(px[1], px[2]);
        assert_eq!(px[3], 255);
    }

    // Translucent premultiplied: opaque red + transparent green must NOT bleed green.
    let premul = [255, 0, 0, 255, 0, 255, 0, 0];
    let out_premul = downsample_rgba(2, 1, &premul, 1, 1).expect("translucent 2x1 -> 1x1");
    assert_eq!(out_premul[0], 255);
    assert_eq!(out_premul[1], 0);
    assert_eq!(out_premul[2], 0);
    assert!((127..=128).contains(&out_premul[3]), "expected ~128 alpha, got {:?}", out_premul);

    // Fully transparent source with non-zero RGB must emit zeroed RGB [0, 0, 0, 0].
    let dirty_transparent = fill_solid(2, 2, [255, 128, 64, 0]);
    let out_zero = downsample_rgba(2, 2, &dirty_transparent, 1, 1).expect("zero-alpha 2x2 -> 1x1");
    assert_eq!(out_zero.as_slice(), &[0, 0, 0, 0]);
}

#[test]
fn downsample_rgba_identity_preserves_exact_bytes() {
    // Includes dirty zero-alpha RGB, low-alpha, mid-gray, and opaque bytes to prove no
    // linear/premultiply round-trip occurs when (dst_width, dst_height) == (width, height).
    let src: [u8; 16] = [
        123, 45, 67, 0,
        255, 127, 1, 1,
        17, 128, 254, 128,
        200, 100, 50, 255,
    ];
    let out = downsample_rgba(2, 2, &src, 2, 2).expect("1:1 identity copy");
    assert_eq!(out.as_slice(), &src);
}

#[test]
fn downsample_rgba_rejects_invalid_inputs_without_panicking() {
    let valid_4x4 = fill_solid(4, 4, [10, 20, 30, 255]);

    // Zero dimensions.
    assert!(downsample_rgba(0, 0, &[], 0, 0).is_err());
    assert!(downsample_rgba(0, 4, &[], 0, 4).is_err());
    assert!(downsample_rgba(4, 0, &[], 4, 0).is_err());
    assert!(downsample_rgba(4, 4, &valid_4x4, 0, 4).is_err());
    assert!(downsample_rgba(4, 4, &valid_4x4, 4, 0).is_err());

    // Upscaling (either or both axes).
    assert!(downsample_rgba(4, 4, &valid_4x4, 5, 4).is_err());
    assert!(downsample_rgba(4, 4, &valid_4x4, 4, 5).is_err());
    assert!(downsample_rgba(4, 4, &valid_4x4, 8, 8).is_err());
    assert!(downsample_rgba(1, 1, &[1, 2, 3, 255], 2, 1).is_err());

    // Destination exceeding MAX_SIDE (8192), even with exact valid source length and 1:1 dims.
    let over_side = MAX_SIDE + 1;
    let strip = vec![255u8; over_side as usize * 4];
    assert!(downsample_rgba(over_side, 1, &strip, over_side, 1).is_err());
    assert!(downsample_rgba(1, over_side, &strip, 1, over_side).is_err());

    // Mismatched byte lengths.
    assert!(downsample_rgba(4, 4, &valid_4x4[..valid_4x4.len() - 1], 2, 2).is_err());
    let mut too_long = valid_4x4.clone();
    too_long.push(0);
    assert!(downsample_rgba(4, 4, &too_long, 2, 2).is_err());
    assert!(downsample_rgba(1, 1, &[], 1, 1).is_err());

    // Overflowing dimensions.
    assert!(downsample_rgba(u32::MAX, u32::MAX, &[], 1, 1).is_err());
    assert!(downsample_rgba(u32::MAX, 2, &[], 1, 1).is_err());
    assert!(downsample_rgba(1 << 16, 1 << 16, &[], 1, 1).is_err());
}

#[test]
fn downsample_rgba_extreme_ratio_alternating_pixels_preserves_linear_midpoint() {
    // 65,536 × 1 -> 1 × 1 crosses the 16,384× exact-f64 fallback threshold on all targets
    // (including wasm32): alternating black/white must average to linear 0.5 = sRGB 188 (±1).
    let wide_bw = [0u8, 0, 0, 255, 255, 255, 255, 255].repeat(32_768);
    let out_op = downsample_rgba(65_536, 1, &wide_bw, 1, 1).expect("65536x1 -> 1x1 opaque");
    assert_eq!(out_op.len(), 4);
    assert!((187..=189).contains(&out_op[0]), "expected sRGB ~188, got {:?}", out_op);
    assert_eq!(out_op[0], out_op[1]);
    assert_eq!(out_op[1], out_op[2]);
    assert_eq!(out_op[3], 255);

    // Translucent extreme ratio: alternating opaque red and transparent green must not bleed green.
    let wide_tr = [255u8, 0, 0, 255, 0, 255, 0, 0].repeat(32_768);
    let out_tr = downsample_rgba(65_536, 1, &wide_tr, 1, 1).expect("65536x1 -> 1x1 translucent");
    assert_eq!(out_tr[0], 255);
    assert_eq!(out_tr[1], 0);
    assert_eq!(out_tr[2], 0);
    assert!((127..=128).contains(&out_tr[3]), "expected ~128 alpha, got {:?}", out_tr);

    // 33,554,432 × 1 -> 1 × 1 (2× the 24-bit fixed-point weight sum) where 24-bit quantization
    // would otherwise emit alternating [1, 0] taps and collapse alternating black/white to 0 or 255.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let huge_bw = [0u8, 0, 0, 255, 255, 255, 255, 255].repeat(16_777_216);
        let out_huge = downsample_rgba(33_554_432, 1, &huge_bw, 1, 1)
            .expect("33554432x1 -> 1x1 extreme ratio");
        assert_eq!(out_huge.len(), 4);
        assert!((187..=189).contains(&out_huge[0]), "expected sRGB ~188, got {:?}", out_huge);
        assert_eq!(out_huge[0], out_huge[1]);
        assert_eq!(out_huge[1], out_huge[2]);
        assert_eq!(out_huge[3], 255);
    }
}

#[test]
fn validate_downsample_rgba_enforces_filter_table_budget_after_length_check() {
    // Exact budget boundary: src + 2 * dst == MAX_PIXELS succeeds without allocating pixels.
    let ok_side = (MAX_PIXELS - 2) as u32;
    let ok_bytes = ok_side as usize * 4;
    assert!(validate_downsample_rgba(ok_side, 1, ok_bytes, 1, 1).is_ok());
    assert!(validate_downsample_rgba(1, ok_side, ok_bytes, 1, 1).is_ok());

    // One pixel past budget with a matching byte length genuinely hits the filter-table budget error.
    let over_side = (MAX_PIXELS - 1) as u32;
    let over_bytes = over_side as usize * 4;
    let err_w = validate_downsample_rgba(over_side, 1, over_bytes, 1, 1)
        .expect_err("horizontal filter-table budget must reject src + 2*dst > MAX_PIXELS");
    assert!(err_w.0.contains("filter table budget"), "unexpected error: {}", err_w);

    let err_h = validate_downsample_rgba(1, over_side, over_bytes, 1, 1)
        .expect_err("vertical filter-table budget must reject src + 2*dst > MAX_PIXELS");
    assert!(err_h.0.contains("filter table budget"), "unexpected error: {}", err_h);
}

#[test]
fn emit_rgba_row_full_alpha_matches_u128_reference_and_boundaries() {
    const FULL_VA: u64 = 255u64 << 48;
    const FULL_BIAS: u64 = 255u64 << 30;
    const FULL_MAX_RGB: u64 = (65535u64 * 255) << 31;
    const STEP: u64 = 255u64 << 31;
    let ref_emit = |v: [u64; 4]| -> [u8; 4] {
        let va = v[3];
        let a = ((va + (1u64 << 47)) >> 48).min(255) as u8;
        if a == 0 || va == 0 {
            return [0, 0, 0, 0];
        }
        let va128 = u128::from(va);
        let half = va128 >> 1;
        let ch = |c: u64| {
            srgb_encode_u16((((u128::from(c) << 17) + half) / va128).min(65535) as u16, 255)
        };
        [ch(v[0]), ch(v[1]), ch(v[2]), a]
    };
    let edges = [
        0,
        1,
        FULL_BIAS - 1,
        FULL_BIAS,
        FULL_BIAS + 1,
        STEP - 1,
        STEP,
        STEP + 1,
        FULL_MAX_RGB - FULL_BIAS - 1,
        FULL_MAX_RGB - FULL_BIAS,
        FULL_MAX_RGB - 1,
        FULL_MAX_RGB,
        FULL_MAX_RGB + 1,
        FULL_VA,
        u64::MAX - FULL_BIAS,
        u64::MAX,
    ];
    let mut vert = Vec::new();
    for &c in &edges {
        vert.push([c, c.saturating_sub(1), c.saturating_add(1), FULL_VA]);
    }
    // Alpha values just below FULL_VA that still round to 255 must keep exact u128 division.
    let near_full = (254u64 << 48) + (1u64 << 47);
    let near_rgb = [10_110 * STEP, 14_014 * STEP, 19_822 * STEP];
    vert.push([near_rgb[0], near_rgb[1], near_rgb[2], near_full]);
    vert.push([FULL_MAX_RGB, near_rgb[1], FULL_BIAS, FULL_VA - 1]);
    vert.push([FULL_MAX_RGB, FULL_MAX_RGB, FULL_MAX_RGB, 0]);
    vert.push([FULL_MAX_RGB, FULL_MAX_RGB, FULL_MAX_RGB, (1u64 << 47) - 1]);

    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u64 = || {
        state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };
    for i in 0..4_096u32 {
        let r = if i % 16 == 0 { next_u64() } else { next_u64() % (FULL_MAX_RGB + 1) };
        let g = next_u64() % (FULL_MAX_RGB + 1);
        let b = next_u64() % (FULL_MAX_RGB + 1);
        vert.push([r, g, b, FULL_VA]);
    }

    let mut got = Vec::new();
    emit_rgba_row(&vert, &mut got);
    let mut want = Vec::with_capacity(vert.len() * 4);
    for &v in &vert {
        want.extend_from_slice(&ref_emit(v));
    }
    assert_eq!(got, want);

    let mut at_full = Vec::new();
    let mut at_near = Vec::new();
    emit_rgba_row(&[[near_rgb[0], near_rgb[1], near_rgb[2], FULL_VA]], &mut at_full);
    emit_rgba_row(&[[near_rgb[0], near_rgb[1], near_rgb[2], near_full]], &mut at_near);
    assert_eq!(at_near[3], 255);
    assert_eq!(at_near.as_slice(), &ref_emit([near_rgb[0], near_rgb[1], near_rgb[2], near_full]));
    assert_ne!(at_near, at_full);
}

#[test]
fn downsample_rgba_translucent_corner_and_opaque_scan_lengths() {
    // 18x18 -> 6x6 (non-dyadic 3x3 blocks): one translucent corner forces emit_rgba_row across
    // all 36 output blocks while the 35 opaque blocks hit the va == FULL_VA fast path.
    let (w, h, nw, nh) = (18u32, 18u32, 6u32, 6u32);
    let mut opaque_src = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            opaque_src.extend_from_slice(&[
                ((x * 17 + y * 9) % 256) as u8,
                ((x * 5 + y * 23 + 40) % 256) as u8,
                ((x * 13 + y * 11 + 80) % 256) as u8,
                255,
            ]);
        }
    }
    let mut corner_src = opaque_src.clone();
    corner_src[3] = 128;
    let got = downsample_rgba(w, h, &corner_src, nw, nh).expect("corner downsample");
    let ref_op = downsample_rgba(w, h, &opaque_src, nw, nh).expect("opaque downsample");
    assert!(got[3] < 255, "translucent corner must stay translucent: {:?}", &got[..4]);
    for idx in 1..(nw * nh) as usize {
        let g = &got[idx * 4..idx * 4 + 4];
        let r = &ref_op[idx * 4..idx * 4 + 4];
        assert_eq!(g[3], 255, "opaque block {idx} must stay opaque");
        for c in 0..3 {
            assert!(g[c].abs_diff(r[c]) <= 1, "block {idx} ch {c}: got {} ref {}", g[c], r[c]);
        }
    }

    // Exercise 4-wide quad + tail opaque pre-scan for lengths 2..=15 plus a 1-pixel tail past the
    // 64-row chunk boundary in scan_opaque_alive.
    for len in 2..=15u32 {
        let solid = fill_solid(len, 1, [255, 0, 0, 255]);
        assert_eq!(downsample_rgba(len, 1, &solid, 1, 1).expect("solid").as_slice(), &[255, 0, 0, 255]);
        for pos in 0..len as usize {
            let mut row = solid.clone();
            row[pos * 4..pos * 4 + 4].copy_from_slice(&[0, 255, 0, 0]);
            let out = downsample_rgba(len, 1, &row, 1, 1).expect("one transparent pixel");
            assert!(out[3] < 255, "len={len} pos={pos} missed alpha: {out:?}");
            assert_eq!(out[1], 0, "len={len} pos={pos} bled green: {out:?}");
        }
    }
    let mut tall = fill_solid(1, 65, [255, 0, 0, 255]);
    tall[64 * 4..65 * 4].copy_from_slice(&[0, 255, 0, 0]);
    let out_tall = downsample_rgba(1, 65, &tall, 1, 1).expect("65-row chunk tail");
    assert!(out_tall[3] < 255 && out_tall[1] == 0, "missed chunk tail alpha: {out_tall:?}");
}
