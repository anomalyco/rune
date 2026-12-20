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
fn decode_rgb_rune(bytes: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoded = rune_jpeg::decode_rgb8(bytes, rune_jpeg::DecodeLimits::default())
        .expect("rune-jpeg decode_rgb8");
    (decoded.info.width, decoded.info.height, decoded.pixels)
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
    #[cfg(feature = "runtime")]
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

    #[cfg(feature = "runtime")]
    {
        let (info, format) =
            probe_raster_with_format(&jpg, ImageLimits::new()).expect("probe encoded JPEG");
        assert_eq!(format, RasterFormat::Jpeg);
        assert_eq!(info.encoded_size, [17, 9]);
        assert_eq!(info.upright_size, Some([17, 9]));
    }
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
fn encode_jpeg_rgb8_roundtrips_solid_colors_with_rune_jpeg() {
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
        let (w, h, decoded) = decode_rgb_rune(&jpg);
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
    let (cw, ch, checker_dec) = decode_rgb_rune(&checker_jpg);
    assert_eq!((cw, ch), (16, 16));
    let checker_diff = max_channel_diff(&checker, &checker_dec);
    assert!(
        checker_diff <= 14,
        "4:4:4 checkerboard at q=95 must stay crisp: max_diff={checker_diff}"
    );

    let grad = make_gradient(32, 24);
    let grad_jpg = encode_jpeg_rgb8(32, 24, &grad, 95).expect("encode gradient");
    let (gw, gh, grad_dec) = decode_rgb_rune(&grad_jpg);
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
    let (w, h, dec) = decode_rgb_rune(&jpg_1x1);
    assert_eq!((w, h), (1, 1));
    assert!(max_channel_diff(&px, &dec) <= 3);

    // 7x13 and 17x9 gradients exercising right and bottom edge-clamped MCU padding.
    for (ew, eh) in [(7u32, 13u32), (17u32, 9u32)] {
        let rgb = make_gradient(ew, eh);
        let jpg = encode_jpeg_rgb8(ew, eh, &rgb, 95).expect("encode non-multiple-of-8 JPEG");
        let (dw, dh, dec) = decode_rgb_rune(&jpg);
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

    let (dw, dh, dec) = decode_rgb_rune(&jpg);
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

#[cfg(any(feature = "jpeg-encode", feature = "runtime"))]
#[test]
fn bit_writer_swar_matches_reference_at_every_lane_and_eof() {
    use super::encoder::BitWriter;

    struct RefBitWriter {
        out: Vec<u8>,
        buf: u64,
        bits: u32,
    }

    impl RefBitWriter {
        fn new() -> Self {
            Self { out: Vec::new(), buf: 0, bits: 0 }
        }

        fn put_bits(&mut self, value: u32, nbits: u32) {
            if nbits == 0 {
                return;
            }
            self.buf = (self.buf << nbits) | u64::from(value & ((1u32 << nbits) - 1));
            self.bits += nbits;
            while self.bits >= 8 {
                self.bits -= 8;
                let byte = ((self.buf >> self.bits) & 0xFF) as u8;
                self.out.push(byte);
                if byte == 0xFF {
                    self.out.push(0x00);
                }
            }
            self.buf &= (1u64 << self.bits) - 1;
        }

        fn finish(mut self) -> Vec<u8> {
            if self.bits > 0 {
                let pad = 8 - self.bits;
                let byte = (((self.buf << pad) | ((1u64 << pad) - 1)) & 0xFF) as u8;
                self.out.push(byte);
                if byte == 0xFF {
                    self.out.push(0x00);
                }
            }
            self.out.extend_from_slice(&[0xFF, 0xD9]);
            self.out
        }
    }

    // Exhaustive single-byte probe across every lane 0..6 with boundary filler bytes.
    for filler in [0x00u8, 0x01, 0x7E, 0x7F, 0x80, 0xFE, 0xFF] {
        for lane in 0..6usize {
            for val in 0u8..=255 {
                let mut fast = BitWriter::new(Vec::new());
                let mut slow = RefBitWriter::new();
                for i in 0..6 {
                    let b = u32::from(if i == lane { val } else { filler });
                    fast.put_bits(b, 8);
                    slow.put_bits(b, 8);
                }
                assert_eq!(
                    fast.finish(),
                    slow.finish(),
                    "filler={filler:#04x} lane={lane} val={val:#04x}"
                );
            }
        }
    }

    // Every remaining tail length 0..=47 at EOF for all-zeros and all-ones (including trailing 0xFF).
    for all_ones in [false, true] {
        let word = if all_ones { 0xFFFF_FFFFu32 } else { 0u32 };
        for total_bits in 0u32..=96 {
            let mut fast = BitWriter::new(Vec::new());
            let mut slow = RefBitWriter::new();
            let mut rem = total_bits;
            while rem > 0 {
                let chunk = rem.min(13);
                fast.put_bits(word, chunk);
                slow.put_bits(word, chunk);
                rem -= chunk;
            }
            // Also verify nbits == 0 and repeated flush_scan() are no-ops.
            fast.put_bits(0xFFFF_FFFF, 0);
            fast.flush_scan();
            fast.flush_scan();
            assert_eq!(fast.finish(), slow.finish(), "all_ones={all_ones} total_bits={total_bits}");
        }
    }

    // Exact 48-bit (40 + 8) and max 63-bit (47 + 16) flush boundaries with unmasked high bits.
    for &(prefix_bits, push_bits) in &[(40u32, 8u32), (47, 16), (32, 16), (47, 1)] {
        let mut fast = BitWriter::new(Vec::new());
        let mut slow = RefBitWriter::new();
        let mut rem = prefix_bits;
        while rem > 0 {
            let n = rem.min(16);
            fast.put_bits(0xFFFF_AAAA, n);
            slow.put_bits(0xFFFF_AAAA, n);
            rem -= n;
        }
        fast.put_bits(0xFFFF_FFFF, push_bits);
        slow.put_bits(0xFFFF_FFFF, push_bits);
        assert_eq!(fast.finish(), slow.finish(), "prefix={prefix_bits} push={push_bits}");
    }

    // Deterministic mixed-width stream biased toward 0xFF runs.
    let mut fast = BitWriter::new(Vec::new());
    let mut slow = RefBitWriter::new();
    let mut state = 0xCAFE_BABEu32;
    for _ in 0..2_000 {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let nbits = state % 17;
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        let val = if (state & 3) == 0 { 0xFFFF_FFFF } else { state };
        fast.put_bits(val, nbits);
        slow.put_bits(val, nbits);
    }
    let got = fast.finish();
    assert_eq!(got, slow.finish());
    let scan = &got[..got.len() - 2];
    let mut i = 0usize;
    while i < scan.len() {
        if scan[i] == 0xFF {
            assert_eq!(scan.get(i + 1), Some(&0x00), "unstuffed 0xFF at scan offset {i}");
            i += 2;
        } else {
            i += 1;
        }
    }
}

#[cfg(any(feature = "jpeg-encode", feature = "runtime"))]
#[test]
fn reciprocal_quant_table_matches_exact_f32_reciprocals() {
    use super::encoder::{CHROMA_QUANT, LUMA_QUANT, reciprocal_quant_table, scale_quant_table};

    for quality in 1u8..=100 {
        for base in [&LUMA_QUANT, &CHROMA_QUANT] {
            let q = scale_quant_table(base, quality);
            let inv = reciprocal_quant_table(&q);
            for i in 0..64 {
                assert!(q[i] >= 1);
                assert!(inv[i].is_finite() && inv[i] > 0.0);
                assert_eq!(inv[i], 1.0 / f32::from(q[i]));
                if quality == 100 {
                    assert_eq!(inv[i], 1.0);
                }
            }
        }
    }
}

#[cfg(all(
    feature = "jpeg-encode",
    feature = "jpeg",
    not(all(target_arch = "wasm32", target_os = "unknown"))
))]
#[test]
fn encode_jpeg_rgb8_interior_and_edge_blocks_roundtrip() {
    for &(w, h) in &[(8u32, 8u32), (16, 16), (21, 16), (16, 19), (23, 21), (25, 25)] {
        let rgb = make_gradient(w, h);
        for &(quality, tol) in &[(85u8, 24u8), (95, 12), (100, 8)] {
            let jpg = encode_jpeg_rgb8(w, h, &rgb, quality).expect("encode gradient JPEG");
            let (dw, dh, dec) = decode_rgb_rune(&jpg);
            assert_eq!((dw, dh), (w, h));
            let diff = max_channel_diff(&rgb, &dec);
            assert!(diff <= tol, "{w}x{h} q={quality}: max_diff={diff} > {tol}");
        }
    }

    // Distinct solid color per 8x8 tile (interior, right edge, bottom edge, bottom-right corner).
    let palette: [[u8; 3]; 9] = [
        [230, 30, 30],
        [30, 220, 40],
        [30, 60, 235],
        [240, 225, 30],
        [30, 225, 230],
        [225, 35, 215],
        [245, 245, 245],
        [45, 45, 45],
        [240, 130, 25],
    ];
    let (w, h) = (20u32, 20u32);
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let tile = ((y / 8) * 3 + (x / 8)) as usize;
            rgb.extend_from_slice(&palette[tile]);
        }
    }
    let jpg = encode_jpeg_rgb8(w, h, &rgb, 95).expect("encode tiled 20x20 JPEG");
    let (dw, dh, dec) = decode_rgb_rune(&jpg);
    assert_eq!((dw, dh), (w, h));
    let diff = max_channel_diff(&rgb, &dec);
    assert!(diff <= 6, "tiled 20x20 q=95 interior/edge mismatch: max_diff={diff}");
}
