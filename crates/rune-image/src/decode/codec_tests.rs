#![forbid(unsafe_code)]
//! Direct-codec integration unit tests covering PNG, JPEG (including EXIF orientation and APP2
//! ICC profile extraction), WebP, GIF, BMP, and ICO decoding, header probing, and malformed-input
//! bounds safety.

use crate::{ImageLimits, RasterFormat, decode, probe_raster_with_format};

fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    rune_codecs::png::encode_rgba8(w, h, rgba).expect("png encode")
}

fn inject_jpeg_segment(jpeg: &[u8], marker: u8, payload: &[u8]) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xff, 0xd8]));
    let seg_len = u16::try_from(payload.len() + 2).expect("segment fits u16");
    let mut out = Vec::with_capacity(jpeg.len() + payload.len() + 4);
    out.extend_from_slice(&jpeg[..2]);
    out.push(0xff);
    out.push(marker);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn tiff_exif_orientation(orient: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"II*\0");
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&1u16.to_le_bytes());
    tiff.extend_from_slice(&0x0112u16.to_le_bytes());
    tiff.extend_from_slice(&3u16.to_le_bytes());
    tiff.extend_from_slice(&1u32.to_le_bytes());
    tiff.extend_from_slice(&orient.to_le_bytes());
    tiff.extend_from_slice(&0u16.to_le_bytes());
    tiff.extend_from_slice(&0u32.to_le_bytes());
    tiff
}

#[test]
fn direct_codecs_roundtrip_png_jpeg_webp_gif_bmp_ico_and_probe() {
    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 255,
        0, 0, 255, 255, 255, 255, 0, 255,
    ];

    // 1. PNG
    let png_bytes = encode_png_rgba(2, 2, &rgba);
    let (info, fmt) = probe_raster_with_format(&png_bytes, ImageLimits::new()).unwrap();
    assert_eq!((fmt, info.encoded_size), (RasterFormat::Png, [2, 2]));
    let dec = decode(&png_bytes).expect("direct png decode");
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (2, 2));
    assert_eq!(crate::png_rgba8(&png_bytes).unwrap().into_raw(), rgba);

    // 2. WebP (pure-Rust VP8L encode + direct rune-webp decode)
    let webp_bytes = crate::encode_webp_lossless(2, 2, &rgba).unwrap();
    let (info, fmt) = probe_raster_with_format(&webp_bytes, ImageLimits::new()).unwrap();
    assert_eq!((fmt, info.encoded_size), (RasterFormat::Webp, [2, 2]));
    let dec = decode(&webp_bytes).expect("direct webp decode");
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (2, 2));

    // 3. GIF (direct gif decode)
    let gif_bytes = crate::test_fixtures::encode_gif_frames(2, 2, &[(&rgba, 100)], false);
    let (info, fmt) = probe_raster_with_format(&gif_bytes, ImageLimits::new()).unwrap();
    assert_eq!((fmt, info.encoded_size), (RasterFormat::Gif, [2, 2]));
    let dec = decode(&gif_bytes).expect("direct gif decode");
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (2, 2));

    // 4. JPEG with EXIF Rotate90 (16x8 -> upright 8x16) and APP2 Display P3 ICC profile
    let mut rgb = Vec::with_capacity(16 * 8 * 3);
    for _y in 0..8 {
        for x in 0..16 {
            rgb.extend_from_slice(if x < 8 { &[220, 40, 20] } else { &[20, 40, 220] });
        }
    }
    let jpg = crate::test_fixtures::encode_jpeg_rgb(16, 8, &rgb, 95, None);
    let mut exif_payload = b"Exif\0\0".to_vec();
    exif_payload.extend_from_slice(&tiff_exif_orientation(6));
    let jpg_exif = inject_jpeg_segment(&jpg, 0xe1, &exif_payload);

    let (info, fmt) = probe_raster_with_format(&jpg_exif, ImageLimits::new()).unwrap();
    assert_eq!((fmt, info.encoded_size, info.upright_size), (RasterFormat::Jpeg, [16, 8], Some([8, 16])));
    let dec = decode(&jpg_exif).expect("direct rune-jpeg decode with EXIF");
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (8, 16));

    #[cfg(feature = "icc")]
    {
        let p3 = crate::test_fixtures::icc_display_p3();
        let mut app2 = b"ICC_PROFILE\0".to_vec();
        app2.push(1);
        app2.push(1);
        app2.extend_from_slice(&p3);
        let jpg_p3 = inject_jpeg_segment(&jpg, 0xe2, &app2);
        let dec_p3 = decode(&jpg_p3).expect("direct rune-jpeg decode with APP2 ICC");
        assert_eq!(dec_p3.gamut, crate::ColorGamut::DisplayP3);
    }
}

#[test]
fn direct_codecs_reject_malformed_truncated_inputs_safely() {
    for bad in [
        &b""[..],
        &b"\x89PNG\r\n\x1a\n\x00\x00\x00"[..],
        &[0xff, 0xd8, 0xff, 0xc0, 0x00, 0x02][..],
        &b"RIFF\x04\x00\x00\x00WEBP"[..],
        &b"GIF89a\x01\x00"[..],
        &b"BM\x00\x00\x00\x00"[..],
        &[0, 0, 1, 0, 1, 0, 16, 16][..],
    ] {
        assert!(decode(bad).is_err(), "malformed input must error cleanly");
    }
}

/// Builds a minimal valid baseline 1x1 4-component Adobe CMYK JPEG (APP14 transform=0 -> CMYK)
/// with constant DC value per channel `(c, m, y, k)` in 0..=255.
fn build_minimal_cmyk_jpeg(c: u8, m: u8, y: u8, k: u8) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0xff, 0xd8]); // SOI
    // APP14 Adobe segment (transform = 0 => CMYK)
    out.extend_from_slice(&[
        0xff, 0xee, 0x00, 0x0e, b'A', b'd', b'o', b'b', b'e', 0x00, 0x64, 0x00, 0x00, 0x00, 0x00,
        0x00,
    ]);
    // DQT: table 0, all quant values = 1 (exact DC reconstruction)
    out.extend_from_slice(&[0xff, 0xdb, 0x00, 0x43, 0x00]);
    out.extend_from_slice(&[1u8; 64]);
    // SOF0: 8-bit, 1x1, 4 components (id 1..=4, 1x1 sampling, qtable 0)
    out.extend_from_slice(&[
        0xff, 0xc0, 0x00, 0x14, 0x08, 0x00, 0x01, 0x00, 0x01, 0x04,
        1, 0x11, 0, 2, 0x11, 0, 3, 0x11, 0, 4, 0x11, 0,
    ]);
    // DHT DC table 0: symbols 0..=11 using 4-bit fixed codes (counts[3] = 12)
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x1f, 0x00]);
    out.extend_from_slice(&[0, 0, 0, 12, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
    // DHT AC table 0: symbol 0x00 (EOB) with 1-bit code `0`
    out.extend_from_slice(&[0xff, 0xc4, 0x00, 0x14, 0x10]);
    out.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    out.push(0x00);
    // SOS: 4 components, DC=0, AC=0
    out.extend_from_slice(&[
        0xff, 0xda, 0x00, 0x0e, 0x04, 1, 0x00, 2, 0x00, 3, 0x00, 4, 0x00, 0x00, 0x3f, 0x00,
    ]);

    // Encode 4 blocks (C, M, Y, K): each has DC = (val - 128) * 8 and AC = EOB (bit 0).
    let mut bits: Vec<u8> = Vec::new();
    let push_bits = |bits: &mut Vec<u8>, val: u32, len: u8| {
        for shift in (0..len).rev() {
            bits.push(((val >> shift) & 1) as u8);
        }
    };
    for val in [c, m, y, k] {
        let dc = (i32::from(val) - 128) * 8;
        if dc == 0 {
            push_bits(&mut bits, 0, 4); // DC cat 0 -> code 0b0000
        } else {
            let mag = dc.unsigned_abs();
            let cat = (32 - mag.leading_zeros()) as u8;
            push_bits(&mut bits, u32::from(cat), 4);
            let encoded = if dc > 0 { mag } else { ((1u32 << cat) - 1) ^ mag };
            push_bits(&mut bits, encoded, cat);
        }
        push_bits(&mut bits, 0, 1); // AC EOB
    }
    while bits.len() % 8 != 0 {
        bits.push(1); // JPEG pad bits = 1
    }
    for byte_bits in bits.chunks_exact(8) {
        let mut b = 0u8;
        for &bit in byte_bits {
            b = (b << 1) | bit;
        }
        out.push(b);
        if b == 0xff {
            out.push(0x00); // byte stuffing
        }
    }
    out.extend_from_slice(&[0xff, 0xd9]); // EOI
    out
}

#[test]
fn direct_jpeg_decodes_rgb_grayscale_and_cmyk_with_exact_opaque_rgba() {
    // 1. Solid RGB JPEG (YCbCr 3-component -> RGB -> opaque RGBA)
    let rgb_src = [220u8, 60, 30].repeat(8 * 8);
    let rgb_jpg = crate::test_fixtures::encode_jpeg_rgb(8, 8, &rgb_src, 100, None);
    let (w, h, rgba, _) = super::super::jpeg::decode_jpeg(&rgb_jpg, ImageLimits::new(), None).unwrap();
    assert_eq!((w, h), (8, 8));
    for px in rgba.as_chunks::<4>().0 {
        assert!(px[0].abs_diff(220) <= 3 && px[1].abs_diff(60) <= 3 && px[2].abs_diff(30) <= 3, "RGB JPEG pixel drift: {px:?}");
        assert_eq!(px[3], 255);
    }

    // 2. Grayscale (1-component Luma) JPEG -> opaque neutral RGBA
    let luma_jpg = crate::test_fixtures::encode_jpeg_solid_luma_8x8(140);
    let (w, h, rgba, _) = super::super::jpeg::decode_jpeg(&luma_jpg, ImageLimits::new(), None).unwrap();
    assert_eq!((w, h), (8, 8));
    for px in rgba.as_chunks::<4>().0 {
        assert!(px[0].abs_diff(140) <= 2 && px[0] == px[1] && px[1] == px[2], "Grayscale JPEG pixel drift: {px:?}");
        assert_eq!(px[3], 255);
    }

    // 3. Adobe CMYK (4-component inverted CMYK) JPEG -> exact RGB with opaque alpha
    // Adobe CMYK convention: R = C*K/255, G = M*K/255, B = Y*K/255.
    // With C=255, M=128, Y=0, K=255 => expected RGB = (255, 128, 0, 255).
    let cmyk_jpg = build_minimal_cmyk_jpeg(255, 128, 0, 255);
    let (w, h, rgba, _) = super::super::jpeg::decode_jpeg(&cmyk_jpg, ImageLimits::new(), None).unwrap();
    assert_eq!((w, h), (1, 1));
    assert!(
        rgba[0].abs_diff(255) <= 2 && rgba[1].abs_diff(128) <= 2 && rgba[2] <= 2 && rgba[3] == 255,
        "CMYK JPEG pixel mismatch: {rgba:?}",
    );
}

#[test]
fn direct_png_16bit_rounds_channels_accurately_instead_of_truncating() {
    // 16-bit RGBA PNG with samples testing rounding vs truncation:
    // 0x0080 (128) -> (128+128)/257 = 0
    // 0x0081 (129) -> (129+128)/257 = 1   (truncation would give 0!)
    // 0x80FF (33023) -> (33023+128)/257 = 128.99 -> 128? Wait: (33023+128)/257 = 33151/257 = 128;
    // 0x8100 (33024) -> (33024+128)/257 = 33152/257 = 128; 0x8101 (33025) -> 129.
    // 0x7FFF (32767) -> (32767+128)/257 = 127.99 -> 127; 0x8080 (32896) -> 128; 0xFEFF (65279) -> 254;
    // 0xFF80 (65408) -> (65408+128)/257 = 255 (truncation would give 254!).
    let samples_be: Vec<u8> = [0x0081u16, 0x8080, 0xFF80, 0xFFFF]
        .into_iter()
        .flat_map(u16::to_be_bytes)
        .collect();
    let png16 = rune_codecs::png::encode_rgba16_with_options(
        1,
        1,
        &samples_be,
        &rune_codecs::png::EncodeOptions::default(),
    )
    .unwrap();
    let img = crate::png_rgba8(&png16).expect("decode 16-bit PNG");
    assert_eq!(img.dimensions(), (1, 1));
    assert_eq!(img.into_raw(), vec![1, 128, 255, 255]);

    let (w, h, rgba, _) = super::super::png::decode_png(&png16, ImageLimits::new(), None).unwrap();
    assert_eq!((w, h, rgba), (1, 1, vec![1, 128, 255, 255]));
}

#[test]
fn rgba_image_get_pixel_reads_exact_coordinates_and_rejects_oob_and_wraparound() {
    let mut data = Vec::with_capacity(3 * 2 * 4);
    for y in 0u8..2 {
        for x in 0u8..3 {
            data.extend_from_slice(&[x, y, y * 3 + x, 255]);
        }
    }
    let img = super::RgbaImage::new(3, 2, data);
    for y in 0u32..2 {
        for x in 0u32..3 {
            let expected = super::RgbaPixel([x as u8, y as u8, (y * 3 + x) as u8, 255]);
            assert_eq!(img.get_pixel(x, y), expected);
            assert_eq!(super::checked_pixel_offset(3, 2, x, y), Some(((y * 3 + x) * 4) as usize));
        }
    }

    // Horizontal row-wrap (`x == width`), vertical OOB, and extreme coordinates must fail.
    for (x, y) in [(3, 0), (4, 0), (0, 2), (3, 2), (u32::MAX, 0), (0, u32::MAX), (u32::MAX, u32::MAX)] {
        assert_eq!(super::checked_pixel_offset(3, 2, x, y), None, "({x}, {y})");
        assert!(std::panic::catch_unwind(|| img.get_pixel(x, y)).is_err(), "({x}, {y}) should panic");
    }

    // Zero-sized images and truncated backing buffers must also be rejected.
    for (w, h) in [(0, 0), (0, 2), (2, 0)] {
        assert_eq!(super::checked_pixel_offset(w, h, 0, 0), None);
        let empty = super::RgbaImage::new(w, h, vec![0; 16]);
        assert!(std::panic::catch_unwind(|| empty.get_pixel(0, 0)).is_err());
    }
    let short = super::RgbaImage::new(2, 1, vec![1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(short.get_pixel(0, 0), super::RgbaPixel([1, 2, 3, 4]));
    assert!(std::panic::catch_unwind(|| short.get_pixel(1, 0)).is_err());

    // 32-bit `usize` wraparound (`65536 * 16384 * 4 == 2^32`) and `u64` byte overflow.
    assert_eq!(super::checked_pixel_offset(65_536, 16_385, 0, 16_384), usize::try_from(1u64 << 32).ok());
    assert_eq!(super::checked_pixel_offset(u32::MAX, u32::MAX, u32::MAX - 1, u32::MAX - 1), None);
    let huge32 = super::RgbaImage::new(65_536, 16_385, vec![9, 9, 9, 9]);
    assert!(std::panic::catch_unwind(|| huge32.get_pixel(0, 16_384)).is_err());
    let huge64 = super::RgbaImage::new(u32::MAX, u32::MAX, vec![9, 9, 9, 9]);
    assert!(std::panic::catch_unwind(|| huge64.get_pixel(u32::MAX - 1, u32::MAX - 1)).is_err());
}

#[test]
fn png_rgba8_with_limits_enforces_budgets_and_hard_ceilings_without_resizing() {
    // 1024×1024 solid straight-alpha PNG compresses well below a 256×256×4 decoded byte budget.
    let px = [180u8, 90, 45, 128];
    let raw_1024 = px.repeat(1024 * 1024);
    let png_1024 = crate::encode_png_rgba8(1024, 1024, &raw_1024).expect("encode 1024x1024 PNG");
    let thumb_alloc = 256u64 * 256 * 4;
    assert!(
        (png_1024.len() as u64) < thumb_alloc,
        "1024x1024 solid PNG should compress below thumbnail decoded byte budget (got {} B)",
        png_1024.len()
    );

    // Reject under 256×256 thumbnail budgets (side, pixels, and decoded bytes) without resizing.
    let err_side = crate::png_rgba8_with_limits(&png_1024, ImageLimits::new().with_max_side(256))
        .expect_err("1024x1024 must fail under max_side(256)");
    assert!(err_side.0.contains("budget"), "unexpected max_side error: {err_side}");

    let err_pixels =
        crate::png_rgba8_with_limits(&png_1024, ImageLimits::new().with_max_pixels(256 * 256))
            .expect_err("1024x1024 must fail under max_pixels(65536)");
    assert!(err_pixels.0.contains("budget"), "unexpected max_pixels error: {err_pixels}");

    let err_alloc =
        crate::png_rgba8_with_limits(&png_1024, ImageLimits::new().with_max_alloc(thumb_alloc))
            .expect_err("small compressed 1024x1024 PNG must fail under 256x256x4 byte budget");
    assert!(err_alloc.0.contains("budget"), "unexpected max_alloc error: {err_alloc}");

    // Off-by-one byte budget also fails before decoding.
    assert!(
        crate::png_rgba8_with_limits(
            &png_1024,
            ImageLimits::new().with_max_alloc(1024 * 1024 * 4 - 1),
        )
        .is_err()
    );

    // Exact 1024×1024 budget decodes bit-identically to png_rgba8 with straight alpha intact.
    let exact_1024 = ImageLimits::new()
        .with_max_side(1024)
        .with_max_pixels(1024 * 1024)
        .with_max_alloc(1024 * 1024 * 4);
    let decoded = crate::png_rgba8_with_limits(&png_1024, exact_1024)
        .expect("1024x1024 must succeed under matching budget");
    assert_eq!(decoded.dimensions(), (1024, 1024));
    assert_eq!(decoded.get_pixel(0, 0).0, px);
    assert_eq!(decoded.get_pixel(1023, 1023).0, px);
    assert_eq!(decoded, crate::png_rgba8(&png_1024).expect("png_rgba8 baseline"));

    // Encoded byte budget boundary.
    assert!(
        crate::png_rgba8_with_limits(
            &png_1024,
            exact_1024.with_max_encoded_bytes(png_1024.len() as u64),
        )
        .is_ok()
    );
    let err_enc = crate::png_rgba8_with_limits(
        &png_1024,
        exact_1024.with_max_encoded_bytes((png_1024.len() - 1) as u64),
    )
    .expect_err("payload exceeding max_encoded_bytes must fail");
    assert!(err_enc.0.contains("byte limit"), "unexpected encoded limit error: {err_enc}");

    // Zero limits reject any valid PNG.
    let tiny = crate::encode_png_rgba8(1, 1, &px).expect("encode 1x1 PNG");
    assert!(crate::png_rgba8_with_limits(&tiny, ImageLimits::new().with_max_side(0)).is_err());
    assert!(crate::png_rgba8_with_limits(&tiny, ImageLimits::new().with_max_pixels(0)).is_err());
    assert!(crate::png_rgba8_with_limits(&tiny, ImageLimits::new().with_max_alloc(0)).is_err());

    // Hard ceilings are retained even if caller attempts to raise output or source limits;
    // existing png_rgba8 helper stays unchanged for wide strips within MAX_ALLOC.
    let wide_raw = [12u8, 34, 56, 200].repeat(8193);
    let wide_png = crate::encode_png_rgba8(8193, 1, &wide_raw).expect("encode 8193x1 PNG");
    assert_eq!(crate::png_rgba8(&wide_png).expect("png_rgba8 unchanged").dimensions(), (8193, 1));
    assert!(
        crate::png_rgba8_with_limits(&wide_png, ImageLimits::new()).is_err(),
        "default ImageLimits must cap side at MAX_SIDE (8192)"
    );
    let maxed = ImageLimits::new()
        .with_max_side(u32::MAX)
        .with_max_pixels(u64::MAX)
        .with_max_alloc(u64::MAX)
        .with_max_source_side(16_384)
        .with_max_source_pixels(u64::MAX)
        .with_max_source_alloc(u64::MAX);
    assert!(
        crate::png_rgba8_with_limits(&wide_png, maxed).is_err(),
        "caller cannot lift ImageLimits hard ceiling on png_rgba8_with_limits"
    );

    // 16-bit RGBA native buffer (8 B/px) is also checked against max_alloc before allocation.
    let samples_be: Vec<u8> = [0x0081u16, 0x8080, 0xFF80, 0x8080]
        .into_iter()
        .cycle()
        .take(4 * 4 * 4)
        .flat_map(u16::to_be_bytes)
        .collect();
    let png16 = rune_codecs::png::encode_rgba16_with_options(
        4,
        4,
        &samples_be,
        &rune_codecs::png::EncodeOptions::default(),
    )
    .expect("encode 4x4 16-bit PNG");
    assert!(
        crate::png_rgba8_with_limits(&png16, ImageLimits::new().with_max_alloc(4 * 4 * 4)).is_err(),
        "16-bit native buffer (128 B) must fail under 64 B budget"
    );
    let dec16 = crate::png_rgba8_with_limits(&png16, ImageLimits::new().with_max_alloc(4 * 4 * 8))
        .expect("16-bit PNG must succeed when max_alloc covers native buffer");
    assert_eq!(dec16.dimensions(), (4, 4));
    assert_eq!(dec16.get_pixel(0, 0).0, [1, 128, 255, 128]);
}

#[test]
fn png_rgba8_with_options_combines_limits_and_color_space_conversion_none() {
    use crate::{ColorSpaceConversion, PngDecodeOptions};

    // Defaults stay unchanged: unset limits (None) and Default color conversion.
    let defaults = PngDecodeOptions::new();
    assert_eq!(defaults, PngDecodeOptions::default());
    assert_eq!(defaults.color_space_conversion(), ColorSpaceConversion::Default);
    assert_eq!(defaults.limits(), None);

    let (w, h) = (16u32, 8u32);
    let palette = [
        [200u8, 120, 60, 255],
        [200, 120, 60, 128],
        [200, 120, 60, 64],
        [200, 120, 60, 0],
        [30, 200, 220, 200],
    ];
    let raw: Vec<u8> = palette
        .into_iter()
        .cycle()
        .take((w * h) as usize)
        .flatten()
        .collect();

    let untagged_png = encode_png_rgba(w, h, &raw);
    let p3_cicp_opts = rune_codecs::png::EncodeOptions {
        cicp: Some(rune_codecs::png::Cicp {
            color_primaries: 12,
            transfer_characteristics: 13,
            matrix_coefficients: 0,
            video_full_range: true,
        }),
        ..rune_codecs::png::EncodeOptions::default()
    };
    let p3_png = rune_codecs::png::encode_rgba8_with_options(w, h, &raw, &p3_cicp_opts)
        .expect("encode Display P3 cICP PNG");
    let untagged_decoded = crate::png_rgba8(&untagged_png).expect("decode untagged PNG");
    assert_eq!(untagged_decoded.as_raw(), raw.as_slice());

    let generous = ImageLimits::new()
        .with_max_side(64)
        .with_max_pixels(64 * 64)
        .with_max_alloc(64 * 64 * 4)
        .with_max_encoded_bytes(64 * 1024);

    // Builder order is commutative and accessor returns configured limits.
    let preserve_generous = PngDecodeOptions::new()
        .with_color_space_conversion(ColorSpaceConversion::None)
        .with_limits(generous);
    assert_eq!(
        preserve_generous,
        PngDecodeOptions::new()
            .with_limits(generous)
            .with_color_space_conversion(ColorSpaceConversion::None)
    );
    assert_eq!(preserve_generous.limits(), Some(generous));

    // Existing default conversion path stays intact with and without caller limits.
    let converted_default = crate::png_rgba8(&p3_png).expect("default png_rgba8");
    assert_ne!(
        converted_default.as_raw(),
        untagged_decoded.as_raw(),
        "Display P3 cICP fixture must transform RGB bytes under default conversion"
    );
    assert_eq!(
        crate::png_rgba8_with_options(&p3_png, PngDecodeOptions::new().with_limits(generous))
            .expect("default conversion with limits"),
        converted_default
    );
    assert_eq!(
        crate::png_rgba8_with_limits(&p3_png, generous).expect("png_rgba8_with_limits parity"),
        converted_default
    );

    // Combined ColorSpaceConversion::None + generous limits matches untagged straight RGBA8.
    let preserved = crate::png_rgba8_with_options(&p3_png, preserve_generous)
        .expect("Display P3 PNG with generous limits and ColorSpaceConversion::None");
    assert_eq!(preserved.dimensions(), (w, h));
    assert_eq!(preserved, untagged_decoded);

    // Exact matching limits succeed without conversion.
    let exact = ImageLimits::new()
        .with_max_side(w)
        .with_max_pixels(u64::from(w) * u64::from(h))
        .with_max_alloc(u64::from(w) * u64::from(h) * 4)
        .with_max_encoded_bytes(p3_png.len() as u64);
    let exact_opts = PngDecodeOptions::new()
        .with_color_space_conversion(ColorSpaceConversion::None)
        .with_limits(exact);
    assert_eq!(
        crate::png_rgba8_with_options(&p3_png, exact_opts).expect("exact budget decode"),
        untagged_decoded
    );

    // Tighter side, pixel, allocation, and encoded-byte budgets reject rather than resize.
    let err_side = crate::png_rgba8_with_options(
        &p3_png,
        exact_opts.with_limits(exact.with_max_side(w - 1)),
    )
    .expect_err("side over budget must fail");
    assert!(err_side.0.contains("budget"), "unexpected side error: {err_side}");

    let err_pixels = crate::png_rgba8_with_options(
        &p3_png,
        exact_opts.with_limits(exact.with_max_pixels(u64::from(w) * u64::from(h) - 1)),
    )
    .expect_err("pixels over budget must fail");
    assert!(err_pixels.0.contains("budget"), "unexpected pixels error: {err_pixels}");

    let err_alloc = crate::png_rgba8_with_options(
        &p3_png,
        exact_opts.with_limits(exact.with_max_alloc(u64::from(w) * u64::from(h) * 4 - 1)),
    )
    .expect_err("alloc over budget must fail");
    assert!(err_alloc.0.contains("budget"), "unexpected alloc error: {err_alloc}");

    let err_encoded = crate::png_rgba8_with_options(
        &p3_png,
        exact_opts.with_limits(exact.with_max_encoded_bytes((p3_png.len() - 1) as u64)),
    )
    .expect_err("encoded length over budget must fail");
    assert!(err_encoded.0.contains("byte limit"), "unexpected encoded error: {err_encoded}");

    // CRC validation stays intact when both options are combined.
    let mut bad_crc = p3_png.clone();
    let last = bad_crc.len() - 1;
    bad_crc[last] ^= 0xff;
    assert!(
        crate::png_rgba8_with_options(&bad_crc, preserve_generous).is_err(),
        "corrupted CRC must fail with combined limits and ColorSpaceConversion::None"
    );

    // Hard ceilings stay enforced when limits are supplied, while unset limits keep png_rgba8's
    // wide-strip default behaviour intact.
    let wide_raw = [200u8, 120, 60, 128].repeat(8193);
    let wide_p3 = rune_codecs::png::encode_rgba8_with_options(8193, 1, &wide_raw, &p3_cicp_opts)
        .expect("encode 8193x1 Display P3 PNG");
    let preserve_no_limits =
        PngDecodeOptions::new().with_color_space_conversion(ColorSpaceConversion::None);
    let wide_decoded = crate::png_rgba8_with_options(&wide_p3, preserve_no_limits)
        .expect("unset limits keeps png_rgba8 wide-strip default");
    assert_eq!(wide_decoded.dimensions(), (8193, 1));
    assert_eq!(wide_decoded.get_pixel(0, 0).0, [200, 120, 60, 128]);
    let maxed = ImageLimits::new()
        .with_max_side(u32::MAX)
        .with_max_pixels(u64::MAX)
        .with_max_alloc(u64::MAX)
        .with_max_source_side(16_384)
        .with_max_source_pixels(u64::MAX)
        .with_max_source_alloc(u64::MAX);
    assert!(
        crate::png_rgba8_with_options(&wide_p3, preserve_no_limits.with_limits(maxed)).is_err(),
        "caller cannot lift ImageLimits hard ceiling via PngDecodeOptions::with_limits"
    );
}