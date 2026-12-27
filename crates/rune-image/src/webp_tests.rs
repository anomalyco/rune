#![forbid(unsafe_code)]
//! Unit tests for lossless WebP (`VP8L`) encoding.

use super::encode_webp_lossless;
#[cfg(feature = "webp")]
use super::{MAX_WEBP_LOSSLESS_INPUT_BYTES, validate_webp_lossless_dims};

#[cfg(feature = "webp")]
fn assert_roundtrip(w: u32, h: u32, rgba: &[u8]) {
    use crate::{ImageLimits, RasterFormat, probe_raster_with_format};

    let encoded = encode_webp_lossless(w, h, rgba).expect("encode lossless WebP");
    assert!(
        encoded.len() >= 12 && &encoded[..4] == b"RIFF" && &encoded[8..12] == b"WEBP",
        "expected RIFF/WEBP header for {w}x{h}"
    );

    let (info, format) =
        probe_raster_with_format(&encoded, ImageLimits::new()).expect("probe lossless WebP");
    assert_eq!(format, RasterFormat::Webp);
    assert_eq!(info.encoded_size, [w, h]);
    assert_eq!(info.upright_size, Some([w, h]));

    let decoded = rune_webp::decode_rgba8(&encoded, rune_webp::DecodeLimits::default())
        .expect("rune_webp::decode_rgba8");
    assert_eq!(decoded.info.dimensions(), (w, h));
    assert!(decoded.info.has_alpha);
    assert_eq!(
        decoded.pixels, rgba,
        "rune_webp must round-trip straight-alpha RGBA bit-exactly ({w}x{h})"
    );

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let side = w.min(h);
        let x0 = ((w - side) / 2) as usize;
        let y0 = ((h - side) / 2) as usize;
        let mut expected_cover = Vec::with_capacity((side * side * 4) as usize);
        for y in 0..side as usize {
            let start = (y0 + y) * (w as usize) * 4 + x0 * 4;
            expected_cover.extend_from_slice(&rgba[start..start + (side as usize) * 4]);
        }
        let cover = crate::raster_rgba_cover(&encoded, side, ImageLimits::new())
            .expect("raster_rgba_cover lossless WebP");
        assert_eq!(
            cover, expected_cover,
            "raster_rgba_cover must match straight-alpha crop bit-exactly ({w}x{h})"
        );

        let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
        let loaded = cache.load(encoded);
        assert_eq!(loaded.wait(), Ok([w, h]));
        let direct = cache.rgba(w, h, rgba.to_vec());
        assert_eq!(direct.wait(), Ok([w, h]));
        let got = loaded.to_rgba().expect("Image::to_rgba");
        assert_eq!(got.0, w);
        assert_eq!(got.1, h);
        assert_eq!(Some(got), direct.to_rgba(), "ImageCache::load must match raw RGBA readback ({w}x{h})");
    }
}

#[cfg(feature = "webp")]
#[test]
fn encode_webp_lossless_roundtrips_straight_alpha_sizes_and_alphas() {
    // 1x1: opaque, translucent, transparent with zero RGB, transparent with non-zero RGB.
    for pixel in [
        [255u8, 128, 32, 255],
        [200, 100, 50, 1],
        [40, 180, 220, 128],
        [15, 240, 90, 254],
        [0, 0, 0, 0],
        [211, 77, 13, 0],
    ] {
        assert_roundtrip(1, 1, &pixel);
    }

    // 3x2 covering opaque, translucent (1, 128, 254), and transparent (zero & non-zero RGB).
    let rgba_3x2: Vec<u8> = [
        [255u8, 0, 0, 255],
        [12, 200, 80, 1],
        [90, 140, 250, 128],
        [240, 20, 180, 254],
        [0, 0, 0, 0],
        [173, 42, 209, 0],
    ]
    .into_iter()
    .flatten()
    .collect();
    assert_roundtrip(3, 2, &rgba_3x2);

    // 4x4 grid with varied RGB and all alpha regimes.
    let alphas = [255u8, 1, 128, 254, 0, 0, 255, 128, 1, 254, 0, 255, 128, 1, 254, 0];
    let mut rgba_4x4 = Vec::with_capacity(4 * 4 * 4);
    for (i, &a) in alphas.iter().enumerate() {
        let px = if a == 0 && i == 4 {
            [0u8, 0, 0, 0]
        } else {
            [
                ((i as u8).wrapping_mul(37)).wrapping_add(11),
                ((i as u8).wrapping_mul(73)).wrapping_add(53),
                ((i as u8).wrapping_mul(113)).wrapping_add(97),
                a,
            ]
        };
        rgba_4x4.extend_from_slice(&px);
    }
    assert_roundtrip(4, 4, &rgba_4x4);
}

#[cfg(feature = "webp")]
#[test]
fn encode_webp_lossless_rejects_invalid_dimensions_and_buffers_without_panicking() {
    assert!(encode_webp_lossless(0, 0, &[]).is_err());
    assert!(encode_webp_lossless(0, 4, &[]).is_err());
    assert!(encode_webp_lossless(4, 0, &[]).is_err());
    assert!(encode_webp_lossless(2, 2, &[0u8; 15]).is_err());
    assert!(encode_webp_lossless(2, 2, &[0u8; 17]).is_err());
    assert!(encode_webp_lossless(u32::MAX, u32::MAX, &[]).is_err());

    let too_wide = vec![0u8; 16_385 * 4];
    assert!(encode_webp_lossless(16_385, 1, &too_wide).is_err());
    assert!(encode_webp_lossless(1, 16_385, &too_wide).is_err());
}

#[cfg(feature = "webp")]
#[test]
fn validate_webp_lossless_dims_checks_exact_side_and_budget_boundaries() {
    // Exact 16,384 px-per-side limit: accept 16,384, reject 16,385.
    assert_eq!(validate_webp_lossless_dims(16_384, 1, 16_384 * 4), Ok(()));
    assert_eq!(validate_webp_lossless_dims(1, 16_384, 16_384 * 4), Ok(()));
    let side_err_w = validate_webp_lossless_dims(16_385, 1, 16_385 * 4)
        .expect_err("16,385 width must exceed side limit");
    assert!(side_err_w.0.contains("16384"), "unexpected error: {side_err_w}");
    let side_err_h = validate_webp_lossless_dims(1, 16_385, 16_385 * 4)
        .expect_err("16,385 height must exceed side limit");
    assert!(side_err_h.0.contains("16384"), "unexpected error: {side_err_h}");

    // Exact 64 MiB (MAX_ALLOC / 4) input budget: accept 4096x4096 and 16384x1024, reject above.
    assert_eq!(MAX_WEBP_LOSSLESS_INPUT_BYTES, 64 * 1024 * 1024);
    assert_eq!(validate_webp_lossless_dims(4096, 4096, 4096 * 4096 * 4), Ok(()));
    assert_eq!(validate_webp_lossless_dims(16_384, 1024, 16_384 * 1024 * 4), Ok(()));

    let budget_err_sq = validate_webp_lossless_dims(4096, 4097, 4096 * 4097 * 4)
        .expect_err("4096x4097 must exceed 64 MiB input budget");
    assert!(budget_err_sq.0.contains("64 MiB"), "unexpected error: {budget_err_sq}");
    let budget_err_wide = validate_webp_lossless_dims(16_384, 1025, 16_384 * 1025 * 4)
        .expect_err("16384x1025 must exceed 64 MiB input budget");
    assert!(budget_err_wide.0.contains("64 MiB"), "unexpected error: {budget_err_wide}");
}

#[cfg(not(feature = "webp"))]
#[test]
fn encode_webp_lossless_returns_feature_error_when_webp_disabled() {
    let err = encode_webp_lossless(1, 1, &[0, 0, 0, 255])
        .expect_err("encode_webp_lossless must fail when `webp` feature is disabled");
    assert!(
        err.0.contains("`webp`"),
        "expected error naming `webp` feature, got: {err}"
    );
}

#[cfg(feature = "webp")]
fn assert_webp_exact(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let encoded = encode_webp_lossless(w, h, rgba).expect("encode lossless WebP");
    let decoded = rune_webp::decode_rgba8(&encoded, rune_webp::DecodeLimits::default())
        .expect("rune_webp::decode_rgba8");
    assert_eq!(decoded.info.dimensions(), (w, h));
    assert!(decoded.info.has_alpha);
    assert_eq!(
        decoded.pixels, rgba,
        "lossless WebP must preserve straight-alpha RGBA bit-exactly ({w}x{h})"
    );
    encoded
}

#[cfg(feature = "webp")]
#[test]
fn encode_webp_lossless_compresses_gradient_and_roundtrips_exact() {
    let (w, h) = (384u32, 384u32);
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            rgba.push((x * 255 / w) as u8);
            rgba.push((y * 255 / h) as u8);
            rgba.push(((x + y) * 255 / (w + h)) as u8);
            rgba.push((x * y * 255 / (w * h)) as u8);
        }
    }
    let encoded = assert_webp_exact(w, h, &rgba);
    // Uncompressed baseline was 590,002 bytes; predictor + LZ77 + Huffman compresses well under 64 KiB.
    assert!(
        encoded.len() < 64 * 1024,
        "expected 384x384 gradient to compress well below 64 KiB, got {} bytes",
        encoded.len()
    );
}

#[cfg(feature = "webp")]
#[test]
fn encode_webp_lossless_keeps_flat_fill_compact_fast_path() {
    let (w, h) = (384u32, 384u32);
    let zeros = vec![0u8; (w * h * 4) as usize];
    let encoded_zero = assert_webp_exact(w, h, &zeros);
    assert_eq!(
        encoded_zero.len(),
        28,
        "all-zero 384x384 flat fill must stay on the 28-byte fast path"
    );

    let flat_hidden_rgb: Vec<u8> = [123u8, 45, 67, 0].repeat((w * h) as usize);
    let encoded_hidden = assert_webp_exact(w, h, &flat_hidden_rgb);
    assert!(
        encoded_hidden.len() <= 36,
        "single-color fill with non-zero RGB under alpha=0 must stay compact, got {} bytes",
        encoded_hidden.len()
    );
}

#[cfg(feature = "webp")]
#[test]
fn encode_webp_lossless_compresses_illustrations_and_preserves_zero_alpha_rgb() {
    // 1. Opaque 12-color illustration (ColorIndexing palette + pixel bundling + LZ77).
    let (pw, ph) = (384u32, 224u32);
    let palette: [[u8; 4]; 12] = [
        [245, 247, 250, 255],
        [30, 41, 59, 255],
        [59, 130, 246, 255],
        [16, 185, 129, 255],
        [245, 158, 11, 255],
        [239, 68, 68, 255],
        [139, 92, 246, 255],
        [236, 72, 153, 255],
        [148, 163, 184, 255],
        [226, 232, 240, 255],
        [15, 23, 42, 255],
        [255, 255, 255, 255],
    ];
    let mut pal_rgba = Vec::with_capacity((pw * ph * 4) as usize);
    for y in 0..ph {
        for x in 0..pw {
            let idx = if y < 28 {
                1
            } else if x < 72 {
                10
            } else if y > 170 && x > 90 && x < pw - 20 {
                (((x - 90) / 48) as usize % 6) + 2
            } else if y % 32 == 0 {
                9
            } else {
                0
            };
            pal_rgba.extend_from_slice(&palette[idx]);
        }
    }
    let encoded_pal = assert_webp_exact(pw, ph, &pal_rgba);
    assert!(
        encoded_pal.len() < 4 * 1024,
        "expected opaque palette illustration to compress under 4 KiB, got {} bytes",
        encoded_pal.len()
    );

    // 2. Anti-aliased translucent scene (> 256 colors) with non-zero RGB under alpha == 0.
    let (aw, ah) = (384u32, 384u32);
    let mut alpha_rgba = Vec::with_capacity((aw * ah * 4) as usize);
    let cx = aw as f32 * 0.5;
    let cy = ah as f32 * 0.5;
    let r = aw.min(ah) as f32 * 0.34;
    for y in 0..ah {
        for x in 0..aw {
            let dx = x as f32 + 0.5 - cx;
            let dy = y as f32 + 0.5 - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist <= r + 1.5 {
                let cov = ((r + 1.5 - dist) / 2.0).clamp(0.0, 1.0);
                let shade = ((0.65 - (dx * 0.4 + dy * 0.6) / (r * 2.0)).clamp(0.2, 1.0) * 255.0)
                    as u8;
                alpha_rgba.extend_from_slice(&[
                    shade,
                    (u16::from(shade) * 3 / 4) as u8,
                    210u8.saturating_sub(shade / 3),
                    (cov * 255.0).round() as u8,
                ]);
            } else {
                let hidden_r = if (x + y) % 17 == 0 { 123 } else { 0 };
                alpha_rgba.extend_from_slice(&[hidden_r, 0, 0, 0]);
            }
        }
    }
    let encoded_alpha = assert_webp_exact(aw, ah, &alpha_rgba);
    assert!(
        encoded_alpha.len() < 32 * 1024,
        "expected anti-aliased alpha illustration to compress under 32 KiB, got {} bytes",
        encoded_alpha.len()
    );
}

#[cfg(feature = "webp")]
#[test]
fn encode_webp_lossless_noise_does_not_bloat_above_uncompressed() {
    let (w, h) = (128u32, 128u32);
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut noise = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        noise.extend_from_slice(&(state as u32).to_le_bytes());
    }
    let encoded = assert_webp_exact(w, h, &noise);
    let raw_bytes = (w as usize) * (h as usize) * 4;
    assert!(
        encoded.len() <= raw_bytes + 206,
        "noise must fall back to literal stream without bloat (got {} > {})",
        encoded.len(),
        raw_bytes + 206
    );
}

#[cfg(feature = "webp")]
#[test]
fn encode_webp_lossless_handles_edge_dimensions_and_palette_boundaries() {
    // 1D strips > 256 colors (exercises Predictor boundary rules with width == 1 and height == 1).
    let mut strip = Vec::with_capacity(500 * 4);
    for i in 0..500u32 {
        strip.extend_from_slice(&[
            (i & 0xff) as u8,
            ((i * 3) & 0xff) as u8,
            ((i * 7) & 0xff) as u8,
            if i % 5 == 0 { 0 } else { (i & 0xff) as u8 },
        ]);
    }
    assert_webp_exact(1, 500, &strip);
    assert_webp_exact(500, 1, &strip);

    // Palette bundling boundaries: 2, 3, 4, 5, 16, 17, 256, and 257 (first non-palette count).
    for num_colors in [2usize, 3, 4, 5, 16, 17, 256, 257] {
        let (w, h) = (17u32, 19u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for i in 0..(w * h) as usize {
            let c = i % num_colors;
            rgba.extend_from_slice(&[
                ((c * 37) & 0xff) as u8,
                (((c * 73) + (c >> 8)) & 0xff) as u8,
                ((c * 113) & 0xff) as u8,
                if c % 4 == 0 { 0 } else { ((c * 19 + 1) & 0xff) as u8 },
            ]);
        }
        assert_webp_exact(w, h, &rgba);
    }

    // Widths crossing the 2D distance-map threshold (`width < 16` vs `width >= 16`).
    for w in 1..=17u32 {
        let h = 18u32;
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[
                    ((x * 13 + y * 7) & 0xff) as u8,
                    ((x * 5 + y * 11) & 0xff) as u8,
                    ((x * 3 + y * 17) & 0xff) as u8,
                    if (x + y) % 6 == 0 { 0 } else { 200 },
                ]);
            }
        }
        assert_webp_exact(w, h, &rgba);
    }

    // Wide image > 1024 px exercising 32x32 predictor blocks (`size_bits == 5`).
    let (w, h) = (1030u32, 36u32);
    let mut wide = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            wide.extend_from_slice(&[
                (x * 255 / w) as u8,
                (y * 255 / h) as u8,
                (((x ^ y) * 3) & 0xff) as u8,
                if x < 64 { 0 } else { 255 },
            ]);
        }
    }
    assert_webp_exact(w, h, &wide);
}

#[cfg(feature = "webp")]
#[test]
fn package_merge_limits_fibonacci_lengths_and_preserves_kraft_sum() {
    // Fibonacci frequencies push unconstrained Huffman depth to 23 (> VP8L's 15-bit ceiling).
    let mut active = Vec::new();
    let (mut a, mut b) = (1u64, 1u64);
    for sym in 0..24u16 {
        active.push((a, sym));
        let next = a + b;
        a = b;
        b = next;
    }
    let lengths = super::huffman::package_merge(&mut active, 32, 15).expect("package_merge");
    let mut kraft = 0u32;
    for sym in 0..24 {
        let l = lengths[sym];
        assert!((1..=15).contains(&l), "symbol {sym} length {l} outside 1..=15");
        kraft += 1u32 << (15 - usize::from(l));
    }
    assert_eq!(kraft, 1u32 << 15);
    assert!(lengths[24..].iter().all(|&l| l == 0));
}

#[cfg(feature = "webp")]
#[test]
fn sub_pixels_and_copy_value_are_exact_inverses() {
    let vals = [0u8, 1, 127, 128, 254, 255];
    for &a0 in &vals {
        for &a1 in &vals {
            for &b0 in &vals {
                for &b1 in &vals {
                    let a = (u32::from(a0) << 24)
                        | (u32::from(a1) << 16)
                        | (u32::from(b0) << 8)
                        | u32::from(b1);
                    let b = (u32::from(b1) << 24)
                        | (u32::from(b0) << 16)
                        | (u32::from(a1) << 8)
                        | u32::from(a0);
                    let diff = super::transform::sub_pixels(a, b);
                    let ag = (diff & 0xff00_ff00).wrapping_add(b & 0xff00_ff00) & 0xff00_ff00;
                    let rb = (diff & 0x00ff_00ff).wrapping_add(b & 0x00ff_00ff) & 0x00ff_00ff;
                    assert_eq!(ag | rb, a);
                }
            }
        }
    }

    for val in (1..=4096u32).chain([8192, 65_535, 65_536, 524_288]) {
        let (pc, eb, ev) = super::lz77::encode_copy_value(val);
        let decoded = if pc < 4 {
            assert_eq!(eb, 0);
            pc + 1
        } else {
            let dec_eb = (pc - 2) >> 1;
            assert_eq!(dec_eb, eb);
            let offset = (2 + (pc & 1)) << dec_eb;
            offset + ev + 1
        };
        assert_eq!(decoded, val, "copy value round-trip failed for {val}");
    }
}
