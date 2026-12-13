#![forbid(unsafe_code)]
//! Unit tests for lossless WebP (`VP8L`) encoding.

use super::encode_webp_lossless;
#[cfg(feature = "webp")]
use super::{MAX_WEBP_LOSSLESS_INPUT_BYTES, validate_webp_lossless_dims};

#[cfg(feature = "webp")]
fn assert_roundtrip(w: u32, h: u32, rgba: &[u8]) {
    use ::image::ImageDecoder;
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

    let decoder = ::image::codecs::webp::WebPDecoder::new(std::io::Cursor::new(encoded.as_slice()))
        .expect("WebPDecoder::new");
    assert_eq!(decoder.dimensions(), (w, h));
    assert_eq!(decoder.color_type(), ::image::ColorType::Rgba8);
    let mut decoded = vec![0u8; rgba.len()];
    decoder.read_image(&mut decoded).expect("WebPDecoder::read_image");
    assert_eq!(decoded, rgba, "WebPDecoder must round-trip straight-alpha RGBA bit-exactly ({w}x{h})");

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
