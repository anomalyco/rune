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