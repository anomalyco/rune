#![forbid(unsafe_code)]
//! Unit tests for baseline JFIF/JPEG (`SOF0`, 4:4:4) RGB8 encoding.

use super::encode_jpeg_rgb8;
#[cfg(feature = "jpeg-encode")]
use super::{MAX_JPEG_INPUT_BYTES, validate_jpeg_rgb8_args};

#[cfg(all(
    feature = "jpeg-encode",
    feature = "jpeg",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
fn decode_rgb_zune(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;

    let opts = DecoderOptions::default()
        .set_strict_mode(true)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    decoder.decode_headers().expect("zune-jpeg decode_headers");
    let (w, h) = decoder.dimensions().expect("zune-jpeg dimensions");
    let out_size = decoder.output_buffer_size().expect("zune-jpeg output_buffer_size");
    let mut rgb = vec![0u8; out_size];
    decoder.decode_into(&mut rgb).expect("zune-jpeg decode_into");
    (w as u32, h as u32, rgb)
}

#[cfg(all(
    feature = "jpeg-encode",
    feature = "jpeg",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b.iter()).map(|(&x, &y)| x.abs_diff(y)).max().unwrap_or(0)
}

#[cfg(feature = "jpeg-encode")]
fn make_checkerboard(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let hi = ((x / 2) + (y / 2)) % 2 == 0;
            if hi {
                rgb.extend_from_slice(&[245, 25, 35]);
            } else {
                rgb.extend_from_slice(&[15, 235, 245]);
            }
        }
    }
    rgb
}

#[cfg(feature = "jpeg-encode")]
fn make_gradient(w: u32, h: u32) -> Vec<u8> {
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    let denom_x = (w.saturating_sub(1)).max(1);
    let denom_y = (h.saturating_sub(1)).max(1);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 255) / denom_x) as u8;
            let g = ((y * 255) / denom_y) as u8;
            let b = 255u8.saturating_sub((((x + y) * 255) / (denom_x + denom_y)) as u8);
            rgb.extend_from_slice(&[r, g, b]);
        }
    }
    rgb
}

#[cfg(feature = "jpeg-encode")]
#[test]
fn encode_jpeg_rgb8_writes_valid_jfif_soi_sof0_444_and_eoi_markers() {
    use crate::{ImageLimits, RasterFormat, probe_raster_with_format};

    let rgb = make_gradient(17, 9);
    let jpg = encode_jpeg_rgb8(17, 9, &rgb, 85).expect("encode 17x9 JPEG");

    // SOI + APP0 JFIF 1.01 header.
    assert!(jpg.len() >= 22);
    assert_eq!(&jpg[0..2], &[0xFF, 0xD8], "expected SOI marker");
    assert_eq!(&jpg[2..6], &[0xFF, 0xE0, 0x00, 0x10], "expected APP0 length 16");
    assert_eq!(&jpg[6..11], b"JFIF\0", "expected JFIF identifier");
    assert_eq!(&jpg[11..13], &[0x01, 0x01], "expected JFIF version 1.01");
    assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9], "expected EOI marker");

    // Locate SOF0 segment and assert 8-bit precision, exact dimensions, and 4:4:4 (0x11) sampling.
    let mut pos = 2usize;
    let mut saw_sof0 = false;
    while pos + 4 <= jpg.len() {
        assert_eq!(jpg[pos], 0xFF, "expected marker prefix at byte {pos}");
        let marker = jpg[pos + 1];
        if marker == 0xDA {
            break; // SOS starts entropy-coded scan
        }
        let seg_len = u16::from_be_bytes([jpg[pos + 2], jpg[pos + 3]]) as usize;
        assert!(seg_len >= 2 && pos + 2 + seg_len <= jpg.len());
        if marker == 0xC0 {
            let body = &jpg[pos + 4..pos + 2 + seg_len];
            assert_eq!(body[0], 8, "expected 8-bit baseline precision");
            assert_eq!(u16::from_be_bytes([body[1], body[2]]), 9);
            assert_eq!(u16::from_be_bytes([body[3], body[4]]), 17);
            assert_eq!(body[5], 3, "expected 3 YCbCr components");
            assert_eq!(&body[6..15], &[1, 0x11, 0, 2, 0x11, 1, 3, 0x11, 1]);
            saw_sof0 = true;
        }
        pos += 2 + seg_len;
    }
    assert!(saw_sof0, "expected SOF0 baseline frame header");

    let (info, format) =
        probe_raster_with_format(&jpg, ImageLimits::new()).expect("probe encoded JPEG");
    assert_eq!(format, RasterFormat::Jpeg);
    assert_eq!(info.encoded_size, [17, 9]);
    assert_eq!(info.upright_size, Some([17, 9]));
}

#[cfg(feature = "jpeg-encode")]
#[test]
fn encode_jpeg_rgb8_quality_scales_output_size_monotonically() {
    let rgb = make_checkerboard(32, 32);
    let q10 = encode_jpeg_rgb8(32, 32, &rgb, 10).expect("encode q=10");
    let q50 = encode_jpeg_rgb8(32, 32, &rgb, 50).expect("encode q=50");
    let q95 = encode_jpeg_rgb8(32, 32, &rgb, 95).expect("encode q=95");
    assert!(
        q10.len() < q50.len() && q50.len() < q95.len(),
        "expected monotonic JPEG size growth with quality: q10={}, q50={}, q95={}",
        q10.len(),
        q50.len(),
        q95.len()
    );
}

#[cfg(all(
    feature = "jpeg-encode",
    feature = "jpeg",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
#[test]
fn encode_jpeg_rgb8_roundtrips_solid_colors_with_zune_jpeg() {
    for color in [
        [0u8, 0, 0],
        [255, 255, 255],
        [210, 45, 90],
        [20, 190, 75],
        [35, 110, 240],
    ] {
        let mut rgb = Vec::with_capacity(16 * 16 * 3);
        for _ in 0..(16 * 16) {
            rgb.extend_from_slice(&color);
        }
        let jpg = encode_jpeg_rgb8(16, 16, &rgb, 95).expect("encode solid JPEG");
        let (w, h, decoded) = decode_rgb_zune(&jpg);
        assert_eq!((w, h), (16, 16));
        let diff = max_channel_diff(&rgb, &decoded);
        assert!(
            diff <= 4,
            "solid color {color:?} round-trip exceeded tolerance: max_diff={diff}"
        );
    }
}

#[cfg(all(
    feature = "jpeg-encode",
    feature = "jpeg",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
#[test]
fn encode_jpeg_rgb8_roundtrips_sharp_checkerboard_and_gradient_crisp_444() {
    let checker = make_checkerboard(16, 16);
    let checker_jpg = encode_jpeg_rgb8(16, 16, &checker, 95).expect("encode checkerboard");
    let (cw, ch, checker_dec) = decode_rgb_zune(&checker_jpg);
    assert_eq!((cw, ch), (16, 16));
    let checker_diff = max_channel_diff(&checker, &checker_dec);
    assert!(
        checker_diff <= 14,
        "4:4:4 checkerboard at q=95 must stay crisp: max_diff={checker_diff}"
    );

    let grad = make_gradient(32, 24);
    let grad_jpg = encode_jpeg_rgb8(32, 24, &grad, 95).expect("encode gradient");
    let (gw, gh, grad_dec) = decode_rgb_zune(&grad_jpg);
    assert_eq!((gw, gh), (32, 24));
    let grad_diff = max_channel_diff(&grad, &grad_dec);
    assert!(
        grad_diff <= 8,
        "4:4:4 gradient at q=95 exceeded tolerance: max_diff={grad_diff}"
    );
}

#[cfg(all(
    feature = "jpeg-encode",
    feature = "jpeg",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
#[test]
fn encode_jpeg_rgb8_roundtrips_non_multiple_of_8_dimensions() {
    // 1x1 single pixel.
    let px = [32u8, 180, 240];
    let jpg_1x1 = encode_jpeg_rgb8(1, 1, &px, 95).expect("encode 1x1 JPEG");
    let (w, h, dec) = decode_rgb_zune(&jpg_1x1);
    assert_eq!((w, h), (1, 1));
    assert!(max_channel_diff(&px, &dec) <= 3);

    // 7x13 and 17x9 gradients exercising right and bottom edge-clamped MCU padding.
    for (ew, eh) in [(7u32, 13u32), (17u32, 9u32)] {
        let rgb = make_gradient(ew, eh);
        let jpg = encode_jpeg_rgb8(ew, eh, &rgb, 95).expect("encode non-multiple-of-8 JPEG");
        let (dw, dh, dec) = decode_rgb_zune(&jpg);
        assert_eq!((dw, dh), (ew, eh));
        let diff = max_channel_diff(&rgb, &dec);
        assert!(
            diff <= 8,
            "{ew}x{eh} edge-padded JPEG exceeded tolerance: max_diff={diff}"
        );
    }
}

#[cfg(all(
    feature = "jpeg-encode",
    feature = "jpeg",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
#[test]
fn encode_jpeg_rgb8_handles_byte_stuffing_and_extreme_dc_swings() {
    // Deterministic high-entropy + extreme black/white swings at q=100 to exercise
    // 0xFF -> 0xFF 0x00 byte stuffing, max DC differential category 11, and dense AC codes.
    let (w, h) = (32u32, 32u32);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    let mut state: u32 = 0x1234_5678;
    for y in 0..h {
        for x in 0..w {
            if y < 8 {
                let v = if (x / 8) % 2 == 0 { 0u8 } else { 255u8 };
                rgb.extend_from_slice(&[v, v, v]);
            } else {
                for _ in 0..3 {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    rgb.push((state >> 24) as u8);
                }
            }
        }
    }

    let jpg = encode_jpeg_rgb8(w, h, &rgb, 100).expect("encode high-entropy q=100 JPEG");
    let mut pos = 2usize;
    let scan_start = loop {
        assert_eq!(jpg[pos], 0xFF, "expected marker prefix at byte {pos}");
        let marker = jpg[pos + 1];
        let seg_len = u16::from_be_bytes([jpg[pos + 2], jpg[pos + 3]]) as usize;
        pos += 2 + seg_len;
        if marker == 0xDA {
            break pos;
        }
    };
    let scan = &jpg[scan_start..jpg.len() - 2];
    assert!(
        scan.windows(2).any(|pair| pair == [0xFF, 0x00]),
        "expected entropy scan to exercise 0xFF 0x00 byte stuffing"
    );

    let (dw, dh, dec) = decode_rgb_zune(&jpg);
    assert_eq!((dw, dh), (w, h));
    let diff = max_channel_diff(&rgb, &dec);
    assert!(diff <= 6, "q=100 high-entropy round-trip exceeded tolerance: max_diff={diff}");
}

#[cfg(feature = "jpeg-encode")]
#[test]
fn encode_jpeg_rgb8_rejects_invalid_arguments_and_budget_boundaries() {
    // Zero dimensions.
    assert!(encode_jpeg_rgb8(0, 0, &[], 85).is_err());
    assert!(encode_jpeg_rgb8(0, 4, &[], 85).is_err());
    assert!(encode_jpeg_rgb8(4, 0, &[], 85).is_err());

    // Side limit (> 65,535).
    assert_eq!(validate_jpeg_rgb8_args(65_535, 1, 65_535 * 3, 85), Ok(()));
    assert_eq!(validate_jpeg_rgb8_args(1, 65_535, 65_535 * 3, 85), Ok(()));
    let side_w = encode_jpeg_rgb8(65_536, 1, &[], 85).expect_err("65,536 width must fail");
    assert!(side_w.0.contains("65535"), "unexpected error: {side_w}");
    let side_h = encode_jpeg_rgb8(1, 65_536, &[], 85).expect_err("65,536 height must fail");
    assert!(side_h.0.contains("65535"), "unexpected error: {side_h}");

    // Quality bounds (1..=100).
    let q0 = encode_jpeg_rgb8(1, 1, &[0, 0, 0], 0).expect_err("quality 0 must fail");
    assert!(q0.0.contains("1..=100"), "unexpected error: {q0}");
    let q101 = encode_jpeg_rgb8(1, 1, &[0, 0, 0], 101).expect_err("quality 101 must fail");
    assert!(q101.0.contains("1..=100"), "unexpected error: {q101}");
    assert!(encode_jpeg_rgb8(1, 1, &[0, 0, 0], 1).is_ok());
    assert!(encode_jpeg_rgb8(1, 1, &[0, 0, 0], 100).is_ok());

    // Mismatched or overflowed RGB length.
    assert!(encode_jpeg_rgb8(2, 2, &[0u8; 11], 85).is_err());
    assert!(encode_jpeg_rgb8(2, 2, &[0u8; 13], 85).is_err());
    assert!(encode_jpeg_rgb8(u32::MAX, u32::MAX, &[], 85).is_err());
    assert!(encode_jpeg_rgb8(65_535, 65_535, &[], 85).is_err());

    // Exact 64 MiB (MAX_ALLOC / 4) input budget boundary.
    assert_eq!(MAX_JPEG_INPUT_BYTES, 64 * 1024 * 1024);
    assert_eq!(validate_jpeg_rgb8_args(4096, 5461, 4096 * 5461 * 3, 85), Ok(()));
    let budget_err = validate_jpeg_rgb8_args(4096, 5462, 4096 * 5462 * 3, 85)
        .expect_err("4096x5462 RGB8 exceeds 64 MiB budget");
    assert!(budget_err.0.contains("64 MiB"), "unexpected error: {budget_err}");
}

#[cfg(not(feature = "jpeg-encode"))]
#[test]
fn encode_jpeg_rgb8_returns_feature_error_when_disabled() {
    let err = encode_jpeg_rgb8(1, 1, &[0, 0, 0], 85)
        .expect_err("encode_jpeg_rgb8 must fail when `jpeg-encode` feature is disabled");
    assert!(
        err.0.contains("`jpeg-encode`"),
        "expected error naming `jpeg-encode` feature, got: {err}"
    );
}
