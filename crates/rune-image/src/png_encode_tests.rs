#![forbid(unsafe_code)]
//! Unit tests for lossless straight-alpha RGBA8 PNG encoding.

use super::encode_png_rgba8;
#[cfg(feature = "png")]
use super::validate_png_rgba8_dims;

#[cfg(feature = "png")]
fn assert_png_framing(encoded: &[u8], w: u32, h: u32) {
    assert!(
        encoded.len() >= 8 && &encoded[..8] == b"\x89PNG\r\n\x1a\n",
        "expected PNG signature for {w}x{h}"
    );

    let mut pos = 8usize;
    let mut chunk_idx = 0usize;
    let mut saw_srgb_before_idat = false;
    let mut saw_idat = false;
    let mut saw_iend = false;

    while pos + 12 <= encoded.len() {
        let len = u32::from_be_bytes([
            encoded[pos],
            encoded[pos + 1],
            encoded[pos + 2],
            encoded[pos + 3],
        ]) as usize;
        let kind = &encoded[pos + 4..pos + 8];
        let data_start = pos + 8;
        let data_end = data_start + len;
        let next = data_end + 4;
        assert!(next <= encoded.len(), "truncated PNG chunk {kind:?} at byte {pos}");
        let data = &encoded[data_start..data_end];

        if chunk_idx == 0 {
            assert_eq!(kind, b"IHDR", "first PNG chunk must be IHDR");
            assert_eq!(len, 13, "IHDR payload must be 13 bytes");
            assert_eq!(u32::from_be_bytes([data[0], data[1], data[2], data[3]]), w);
            assert_eq!(u32::from_be_bytes([data[4], data[5], data[6], data[7]]), h);
            assert_eq!(data[8], 8, "expected 8-bit PNG depth");
            assert_eq!(data[9], 6, "expected RGBA PNG colour type (6)");
            assert_eq!(&data[10..13], &[0, 0, 0], "expected standard PNG header flags");
        } else if kind == b"sRGB" {
            assert!(!saw_idat, "sRGB chunk must precede IDAT");
            assert_eq!(data, &[0], "expected Perceptual (0) sRGB rendering intent");
            saw_srgb_before_idat = true;
        } else if kind == b"IDAT" {
            saw_idat = true;
        } else if kind == b"IEND" {
            assert_eq!(len, 0, "IEND chunk must have zero length");
            assert_eq!(next, encoded.len(), "IEND must terminate the PNG stream");
            saw_iend = true;
        }

        pos = next;
        chunk_idx += 1;
    }

    assert_eq!(pos, encoded.len(), "expected exact PNG chunk walk to EOF");
    assert!(saw_srgb_before_idat, "expected sRGB chunk before IDAT for {w}x{h}");
    assert!(saw_idat, "expected IDAT chunk for {w}x{h}");
    assert!(saw_iend, "expected IEND chunk for {w}x{h}");
}

#[cfg(feature = "png")]
fn assert_roundtrip(w: u32, h: u32, rgba: &[u8]) {
    use crate::{ImageLimits, RasterFormat, png_rgba8, probe_raster_with_format};

    let encoded = encode_png_rgba8(w, h, rgba).expect("encode PNG RGBA8");
    assert_png_framing(&encoded, w, h);

    let (info, format) =
        probe_raster_with_format(&encoded, ImageLimits::new()).expect("probe encoded PNG");
    assert_eq!(format, RasterFormat::Png);
    assert_eq!(info.encoded_size, [w, h]);
    assert_eq!(info.upright_size, Some([w, h]));

    let decoder = png::Decoder::new(std::io::Cursor::new(encoded.as_slice()));
    let mut reader = decoder.read_info().expect("png::Decoder::read_info");
    assert_eq!(reader.info().width, w);
    assert_eq!(reader.info().height, h);
    assert_eq!(reader.info().color_type, png::ColorType::Rgba);
    assert_eq!(reader.info().bit_depth, png::BitDepth::Eight);
    assert_eq!(reader.info().srgb, Some(png::SrgbRenderingIntent::Perceptual));
    let mut raw = vec![0u8; reader.output_buffer_size().expect("png output_buffer_size")];
    let frame = reader.next_frame(&mut raw).expect("png::Reader::next_frame");
    assert_eq!(
        &raw[..frame.buffer_size()],
        rgba,
        "png::Decoder must round-trip straight-alpha RGBA bit-exactly ({w}x{h})"
    );

    let decoded = png_rgba8(&encoded).expect("png_rgba8 decode");
    assert_eq!(decoded.dimensions(), (w, h));
    assert_eq!(
        decoded.into_raw(),
        rgba,
        "png_rgba8 must round-trip straight-alpha RGBA bit-exactly ({w}x{h})"
    );

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let (cw, ch, contain) =
            crate::raster_rgba_contain(&encoded, w.saturating_add(4), h.saturating_add(4), ImageLimits::new())
                .expect("raster_rgba_contain PNG");
        assert_eq!((cw, ch), (w, h));
        assert_eq!(
            contain, rgba,
            "raster_rgba_contain must preserve straight-alpha RGBA bit-exactly ({w}x{h})"
        );

        let side = w.min(h);
        let x0 = ((w - side) / 2) as usize;
        let y0 = ((h - side) / 2) as usize;
        let mut expected_cover = Vec::with_capacity((side * side * 4) as usize);
        for y in 0..side as usize {
            let start = (y0 + y) * (w as usize) * 4 + x0 * 4;
            expected_cover.extend_from_slice(&rgba[start..start + (side as usize) * 4]);
        }
        let cover = crate::raster_rgba_cover(&encoded, side, ImageLimits::new())
            .expect("raster_rgba_cover PNG");
        assert_eq!(
            cover, expected_cover,
            "raster_rgba_cover must match straight-alpha crop bit-exactly ({w}x{h})"
        );

        let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
        let loaded = cache.load(encoded);
        assert_eq!(loaded.wait(), Ok([w, h]));
        assert_eq!(loaded.gamut(), crate::ColorGamut::Srgb);
        let direct = cache.rgba(w, h, rgba.to_vec());
        assert_eq!(direct.wait(), Ok([w, h]));
        let got = loaded.to_rgba().expect("Image::to_rgba");
        assert_eq!(got.0, w);
        assert_eq!(got.1, h);
        assert_eq!(
            Some(got),
            direct.to_rgba(),
            "ImageCache::load must match raw RGBA readback ({w}x{h})"
        );
    }
}

#[cfg(feature = "png")]
fn make_rgba_pattern(w: u32, h: u32) -> Vec<u8> {
    let alphas = [255u8, 1, 128, 254, 0, 0];
    let count = (w * h) as usize;
    let mut rgba = Vec::with_capacity(count * 4);
    for i in 0..count {
        let a = alphas[i % alphas.len()];
        let px = if a == 0 && i % alphas.len() == 4 {
            [0u8, 0, 0, 0]
        } else {
            [
                ((i as u8).wrapping_mul(37)).wrapping_add(11),
                ((i as u8).wrapping_mul(73)).wrapping_add(53),
                ((i as u8).wrapping_mul(113)).wrapping_add(97),
                a,
            ]
        };
        rgba.extend_from_slice(&px);
    }
    rgba
}

#[cfg(feature = "png")]
#[test]
fn encode_png_rgba8_roundtrips_straight_alpha_sizes_and_alphas() {
    // 1x1: opaque, translucent (1, 128, 254), transparent zero RGB, transparent non-zero RGB.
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

    // 3x2, 4x4, and 17x9 covering alpha in {0, 1, 128, 254, 255} and non-zero RGB at alpha == 0.
    for (w, h) in [(3u32, 2u32), (4, 4), (17, 9)] {
        let rgba = make_rgba_pattern(w, h);
        assert_roundtrip(w, h, &rgba);
    }
}

#[cfg(feature = "png")]
#[test]
fn encode_png_rgba8_rejects_invalid_dimensions_lengths_and_budget_boundaries() {
    // Zero dimensions.
    assert!(encode_png_rgba8(0, 0, &[]).is_err());
    assert!(encode_png_rgba8(0, 4, &[]).is_err());
    assert!(encode_png_rgba8(4, 0, &[]).is_err());

    // Length mismatches (len - 1, len + 1) and overflowed u32 dimensions.
    assert!(encode_png_rgba8(2, 2, &[0u8; 15]).is_err());
    assert!(encode_png_rgba8(2, 2, &[0u8; 17]).is_err());
    assert!(encode_png_rgba8(u32::MAX, u32::MAX, &[]).is_err());

    // PNG IHDR 31-bit side limit (i32::MAX as u32 + 1).
    let over_ihdr = i32::MAX as u32 + 1;
    let ihdr_w = encode_png_rgba8(over_ihdr, 1, &[])
        .expect_err("width > i32::MAX must fail PNG IHDR limit");
    assert!(ihdr_w.0.contains("2147483647"), "unexpected error: {ihdr_w}");
    let ihdr_h = encode_png_rgba8(1, over_ihdr, &[])
        .expect_err("height > i32::MAX must fail PNG IHDR limit");
    assert!(ihdr_h.0.contains("2147483647"), "unexpected error: {ihdr_h}");

    // Exact MAX_ALLOC (256 MiB = 8192 * 8192 * 4) budget boundary.
    assert_eq!(crate::MAX_ALLOC, 256 * 1024 * 1024);
    assert_eq!(validate_png_rgba8_dims(8192, 8192, 8192 * 8192 * 4), Ok(()));
    let over_sq = validate_png_rgba8_dims(8192, 8193, 8192 * 8193 * 4)
        .expect_err("8192x8193 RGBA8 must exceed 256 MiB MAX_ALLOC budget");
    assert!(over_sq.0.contains("256 MiB"), "unexpected error: {over_sq}");

    assert_eq!(validate_png_rgba8_dims(65_536, 1024, 65_536 * 1024 * 4), Ok(()));
    let over_wide = validate_png_rgba8_dims(65_536, 1025, 65_536 * 1025 * 4)
        .expect_err("65536x1025 RGBA8 must exceed 256 MiB MAX_ALLOC budget");
    assert!(over_wide.0.contains("256 MiB"), "unexpected error: {over_wide}");
}

#[cfg(not(feature = "png"))]
#[test]
fn encode_png_rgba8_returns_feature_error_when_png_disabled() {
    let err = encode_png_rgba8(1, 1, &[0, 0, 0, 255])
        .expect_err("encode_png_rgba8 must fail when `png` feature is disabled");
    assert!(
        err.0.contains("`png`"),
        "expected error naming `png` feature, got: {err}"
    );
}
