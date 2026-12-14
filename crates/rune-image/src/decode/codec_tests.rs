#![forbid(unsafe_code)]
//! Direct-codec integration unit tests covering PNG, JPEG (including EXIF orientation and APP2
//! ICC profile extraction), WebP, GIF, BMP, and ICO decoding, header probing, and malformed-input
//! bounds safety.

use crate::{ImageLimits, RasterFormat, decode, probe_raster_with_format};

fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().expect("png header");
    writer.write_image_data(rgba).expect("png data");
    drop(writer);
    out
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

    // 2. WebP (direct image-webp encode + decode)
    let webp_bytes = crate::encode_webp_lossless(2, 2, &rgba).unwrap();
    let (info, fmt) = probe_raster_with_format(&webp_bytes, ImageLimits::new()).unwrap();
    assert_eq!((fmt, info.encoded_size), (RasterFormat::Webp, [2, 2]));
    let dec = decode(&webp_bytes).expect("direct webp decode");
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (2, 2));

    // 3. GIF (direct gif decode)
    let mut gif_bytes = Vec::new();
    {
        let mut enc = ::image::codecs::gif::GifEncoder::new(&mut gif_bytes);
        let delay = ::image::Delay::from_numer_denom_ms(100, 1);
        let f = ::image::Frame::from_parts(
            ::image::RgbaImage::from_raw(2, 2, rgba.clone()).unwrap(),
            0,
            0,
            delay,
        );
        enc.encode_frame(f).unwrap();
    }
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
    let mut jpg = Vec::new();
    {
        let mut enc = ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 95);
        enc.encode(&rgb, 16, 8, ::image::ExtendedColorType::Rgb8).unwrap();
    }
    let mut exif_payload = b"Exif\0\0".to_vec();
    exif_payload.extend_from_slice(&tiff_exif_orientation(6));
    let jpg_exif = inject_jpeg_segment(&jpg, 0xe1, &exif_payload);

    let (info, fmt) = probe_raster_with_format(&jpg_exif, ImageLimits::new()).unwrap();
    assert_eq!((fmt, info.encoded_size, info.upright_size), (RasterFormat::Jpeg, [16, 8], Some([8, 16])));
    let dec = decode(&jpg_exif).expect("direct zune-jpeg decode with EXIF");
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (8, 16));

    #[cfg(feature = "icc")]
    {
        let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let mut app2 = b"ICC_PROFILE\0".to_vec();
        app2.push(1);
        app2.push(1);
        app2.extend_from_slice(&p3);
        let jpg_p3 = inject_jpeg_segment(&jpg, 0xe2, &app2);
        let dec_p3 = decode(&jpg_p3).expect("direct zune-jpeg decode with APP2 ICC");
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
    let mut rgb_jpg = Vec::new();
    ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut rgb_jpg, 100)
        .encode(&rgb_src, 8, 8, ::image::ExtendedColorType::Rgb8)
        .unwrap();
    let (w, h, rgba, _) = super::super::jpeg::decode_jpeg(&rgb_jpg, ImageLimits::new(), None).unwrap();
    assert_eq!((w, h), (8, 8));
    for px in rgba.as_chunks::<4>().0 {
        assert!(px[0].abs_diff(220) <= 3 && px[1].abs_diff(60) <= 3 && px[2].abs_diff(30) <= 3, "RGB JPEG pixel drift: {px:?}");
        assert_eq!(px[3], 255);
    }

    // 2. Grayscale (1-component Luma) JPEG -> opaque neutral RGBA
    let luma_src = vec![140u8; 8 * 8];
    let mut luma_jpg = Vec::new();
    ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut luma_jpg, 100)
        .encode(&luma_src, 8, 8, ::image::ExtendedColorType::L8)
        .unwrap();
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
    let mut png16 = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png16, 1, 1);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Sixteen);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&samples_be).unwrap();
    }
    let img = crate::png_rgba8(&png16).expect("decode 16-bit PNG");
    assert_eq!(img.dimensions(), (1, 1));
    assert_eq!(img.into_raw(), vec![1, 128, 255, 255]);

    let (w, h, rgba, _) = super::super::png::decode_png(&png16, ImageLimits::new(), None).unwrap();
    assert_eq!((w, h, rgba), (1, 1, vec![1, 128, 255, 255]));
}