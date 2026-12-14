use image::ImageEncoder;

use super::contain_dimensions;
use crate::{ImageLimits, raster_rgba_contain};

fn pixel_at(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn encode_png_rgba(w: u32, h: u32, rgba: &[u8], icc: Option<Vec<u8>>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = image::codecs::png::PngEncoder::new(&mut out);
    if let Some(profile) = icc {
        enc.set_icc_profile(profile).unwrap();
    }
    enc.write_image(rgba, w, h, image::ExtendedColorType::Rgba8).unwrap();
    out
}

fn encode_fast_rgb_png(w: u32, h: u32, row_fn: impl Fn(u32) -> Vec<u8>) -> Vec<u8> {
    use std::io::Write;
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.set_filter(png::Filter::NoFilter);
    let mut writer = enc.write_header().unwrap();
    let mut stream = writer.stream_writer().unwrap();
    for y in 0..h {
        stream.write_all(&row_fn(y)).unwrap();
    }
    stream.finish().unwrap();
    drop(writer);
    out
}

fn encode_rgb_jpeg(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 95);
    enc.encode(rgb, w, h, image::ExtendedColorType::Rgb8).unwrap();
    out
}

fn crc32_ieee(kind: &[u8; 4], body: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in kind.iter().chain(body.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32_ieee(kind, body).to_be_bytes());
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

fn inject_jpeg_exif_orientation(jpeg: &[u8], orient: u16) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xff, 0xd8]));
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend_from_slice(&tiff_exif_orientation(orient));
    let seg_len = (payload.len() + 2) as u16;
    let mut out = Vec::with_capacity(jpeg.len() + payload.len() + 4);
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&[0xff, 0xe1]);
    out.extend_from_slice(&seg_len.to_be_bytes());
    out.extend_from_slice(&payload);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn inject_png_chunk_after_ihdr(png_bytes: &[u8], kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    let ihdr_len = u32::from_be_bytes(png_bytes[8..12].try_into().unwrap()) as usize;
    let split = 8 + 12 + ihdr_len;
    let mut out = Vec::with_capacity(png_bytes.len() + 12 + body.len());
    out.extend_from_slice(&png_bytes[..split]);
    push_png_chunk(&mut out, kind, body);
    out.extend_from_slice(&png_bytes[split..]);
    out
}

fn inject_png_chunk_before_iend(png_bytes: &[u8], kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    assert!(png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    let split = png_bytes.len() - 12;
    assert_eq!(&png_bytes[split + 4..split + 8], b"IEND");
    let mut out = Vec::with_capacity(png_bytes.len() + 12 + body.len());
    out.extend_from_slice(&png_bytes[..split]);
    push_png_chunk(&mut out, kind, body);
    out.extend_from_slice(&png_bytes[split..]);
    out
}

fn push_riff_chunk(out: &mut Vec<u8>, fourcc: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(fourcc);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    if payload.len() % 2 == 1 {
        out.push(0);
    }
}

fn encode_webp_vp8l_chunk(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut still = Vec::new();
    let enc = image::codecs::webp::WebPEncoder::new_lossless(&mut still);
    enc.write_image(rgba, w, h, image::ExtendedColorType::Rgba8).unwrap();
    assert_eq!(&still[12..16], b"VP8L");
    still[12..].to_vec()
}

fn build_webp_with_exif(w: u32, h: u32, rgba: &[u8], orient: u16) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    let mut vp8x = [0u8; 10];
    vp8x[0] = (1 << 4) | (1 << 3); // alpha + EXIF
    let wm1 = (w - 1).to_le_bytes();
    let hm1 = (h - 1).to_le_bytes();
    vp8x[4..7].copy_from_slice(&wm1[..3]);
    vp8x[7..10].copy_from_slice(&hm1[..3]);
    push_riff_chunk(&mut body, b"VP8X", &vp8x);
    body.extend_from_slice(&encode_webp_vp8l_chunk(w, h, rgba));
    push_riff_chunk(&mut body, b"EXIF", &tiff_exif_orientation(orient));
    let mut riff = b"RIFF".to_vec();
    riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
    riff.extend_from_slice(&body);
    riff
}

fn build_still_webp_with_icc(w: u32, h: u32, rgba: &[u8], icc: &[u8]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    let mut vp8x = [0u8; 10];
    vp8x[0] = (1 << 5) | (1 << 4); // ICCP + alpha
    let wm1 = (w - 1).to_le_bytes();
    let hm1 = (h - 1).to_le_bytes();
    vp8x[4..7].copy_from_slice(&wm1[..3]);
    vp8x[7..10].copy_from_slice(&hm1[..3]);
    push_riff_chunk(&mut body, b"VP8X", &vp8x);
    push_riff_chunk(&mut body, b"ICCP", icc);
    body.extend_from_slice(&encode_webp_vp8l_chunk(w, h, rgba));
    let mut riff = b"RIFF".to_vec();
    riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
    riff.extend_from_slice(&body);
    riff
}

fn build_animated_webp(
    w: u32,
    h: u32,
    frame0: &[u8],
    frame1: &[u8],
    icc: Option<&[u8]>,
    exif_orient: Option<u16>,
) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    let mut vp8x = [0u8; 10];
    vp8x[0] = (1 << 4)
        | (1 << 1)
        | if icc.is_some() { 1 << 5 } else { 0 }
        | if exif_orient.is_some() { 1 << 3 } else { 0 };
    let wm1 = (w - 1).to_le_bytes();
    let hm1 = (h - 1).to_le_bytes();
    vp8x[4..7].copy_from_slice(&wm1[..3]);
    vp8x[7..10].copy_from_slice(&hm1[..3]);
    push_riff_chunk(&mut body, b"VP8X", &vp8x);
    if let Some(profile) = icc {
        push_riff_chunk(&mut body, b"ICCP", profile);
    }
    push_riff_chunk(&mut body, b"ANIM", &[255, 0, 255, 255, 0, 0]);
    for frame in [frame0, frame1] {
        let mut anmf = Vec::new();
        anmf.extend_from_slice(&[0; 6]);
        anmf.extend_from_slice(&wm1[..3]);
        anmf.extend_from_slice(&hm1[..3]);
        anmf.extend_from_slice(&100u32.to_le_bytes()[..3]);
        anmf.push(0x02);
        anmf.extend_from_slice(&encode_webp_vp8l_chunk(w, h, frame));
        push_riff_chunk(&mut body, b"ANMF", &anmf);
    }
    if let Some(orient) = exif_orient {
        push_riff_chunk(&mut body, b"EXIF", &tiff_exif_orientation(orient));
    }
    let mut riff = b"RIFF".to_vec();
    riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
    riff.extend_from_slice(&body);
    riff
}

fn encode_two_frame_gif(w: u32, h: u32, f0: &[u8], f1: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut enc = image::codecs::gif::GifEncoder::new(&mut out);
    enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
    let delay = image::Delay::from_numer_denom_ms(100, 1);
    for frame in [f0, f1] {
        let img = image::RgbaImage::from_raw(w, h, frame.to_vec()).unwrap();
        enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay)).unwrap();
    }
    drop(enc);
    out
}

fn encode_two_frame_apng(w: u32, h: u32, f0: &[u8], f1: &[u8]) -> Vec<u8> {
    let png0 = encode_png_rgba(w, h, f0, None);
    let png1 = encode_png_rgba(w, h, f1, None);
    let extract = |data: &[u8]| -> Vec<([u8; 4], Vec<u8>)> {
        let mut chunks = Vec::new();
        let mut pos = 8;
        while pos + 12 <= data.len() {
            let len = u32::from_be_bytes(data[pos..pos + 4].try_into().unwrap()) as usize;
            let kind: [u8; 4] = data[pos + 4..pos + 8].try_into().unwrap();
            chunks.push((kind, data[pos + 8..pos + 8 + len].to_vec()));
            pos += 12 + len;
        }
        chunks
    };
    let fctl = |seq: u32| {
        let mut b = Vec::with_capacity(26);
        b.extend_from_slice(&seq.to_be_bytes());
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&0u32.to_be_bytes());
        b.extend_from_slice(&1u16.to_be_bytes());
        b.extend_from_slice(&10u16.to_be_bytes());
        b.push(0);
        b.push(0);
        b
    };
    let c0 = extract(&png0);
    let c1 = extract(&png1);
    let mut apng = b"\x89PNG\r\n\x1a\n".to_vec();
    push_png_chunk(&mut apng, b"IHDR", &c0.iter().find(|(k, _)| k == b"IHDR").unwrap().1);
    let mut actl = Vec::with_capacity(8);
    actl.extend_from_slice(&2u32.to_be_bytes());
    actl.extend_from_slice(&0u32.to_be_bytes());
    push_png_chunk(&mut apng, b"acTL", &actl);
    push_png_chunk(&mut apng, b"fcTL", &fctl(0));
    for (k, body) in &c0 {
        if k == b"IDAT" {
            push_png_chunk(&mut apng, b"IDAT", body);
        }
    }
    push_png_chunk(&mut apng, b"fcTL", &fctl(1));
    let mut seq = 2u32;
    for (k, body) in &c1 {
        if k == b"IDAT" {
            let mut fdat = Vec::with_capacity(4 + body.len());
            fdat.extend_from_slice(&seq.to_be_bytes());
            fdat.extend_from_slice(body);
            push_png_chunk(&mut apng, b"fdAT", &fdat);
            seq += 1;
        }
    }
    push_png_chunk(&mut apng, b"IEND", &[]);
    apng
}

fn build_icns(entries: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let body_len: usize = entries.iter().map(|(_, png)| 8 + png.len()).sum();
    let total_size = (8 + body_len) as u32;
    let mut icns = Vec::with_capacity(total_size as usize);
    icns.extend_from_slice(b"icns");
    icns.extend_from_slice(&total_size.to_be_bytes());
    for &(kind, png) in entries {
        let chunk_size = (8 + png.len()) as u32;
        icns.extend_from_slice(kind);
        icns.extend_from_slice(&chunk_size.to_be_bytes());
        icns.extend_from_slice(png);
    }
    icns
}

// 1. Landscape / portrait / square / extreme aspect & no-upscale (u32::MAX)
#[test]
fn landscape_portrait_square_extreme_aspect_and_no_upscale() {
    assert_eq!(contain_dimensions(100, 50, 200, 200), (100, 50));
    assert_eq!(contain_dimensions(100, 50, u32::MAX, u32::MAX), (100, 50));
    assert_eq!(contain_dimensions(u32::MAX, 2, u32::MAX - 1, u32::MAX), (u32::MAX - 1, 2));
    assert_eq!(contain_dimensions(100, 50, 40, 40), (40, 20));
    assert_eq!(contain_dimensions(50, 100, 40, 40), (20, 40));
    assert_eq!(contain_dimensions(100, 50, 80, 20), (40, 20));
    assert_eq!(contain_dimensions(9000, 1, 100, 100), (100, 1));
    assert_eq!(contain_dimensions(1, 9000, 100, 100), (1, 100));

    // 12x4 landscape: left 4 cols red, center 4 cols green, right 4 cols blue (uncropped).
    let mut land = Vec::with_capacity(12 * 4 * 4);
    for _y in 0..4 {
        for x in 0..12 {
            let p = if x < 4 {
                [255, 0, 0, 255]
            } else if x < 8 {
                [0, 200, 0, 255]
            } else {
                [0, 0, 255, 255]
            };
            land.extend_from_slice(&p);
        }
    }
    let land_png = encode_png_rgba(12, 4, &land, None);

    // No-upscale into exact box, larger box, and u32::MAX.
    for (mw, mh) in [(12, 4), (24, 24), (u32::MAX, u32::MAX)] {
        let (w, h, rgba) = raster_rgba_contain(&land_png, mw, mh, ImageLimits::new()).unwrap();
        assert_eq!((w, h), (12, 4));
        assert_eq!(rgba, land);
    }

    // Width-constrained (6x10 -> 6x2) and height-constrained (10x2 -> 6x2) both keep all 3 bands.
    for (mw, mh) in [(6, 10), (10, 2)] {
        let (w, h, rgba) = raster_rgba_contain(&land_png, mw, mh, ImageLimits::new()).unwrap();
        assert_eq!((w, h), (6, 2));
        assert_eq!(pixel_at(&rgba, w, 0, 0), [255, 0, 0, 255]);
        assert_eq!(pixel_at(&rgba, w, 2, 0), [0, 200, 0, 255]);
        assert_eq!(pixel_at(&rgba, w, 5, 1), [0, 0, 255, 255]);
    }

    // 4x12 portrait: top 4 rows red, center 4 rows teal, bottom 4 rows blue.
    let mut port = Vec::with_capacity(4 * 12 * 4);
    for y in 0..12 {
        let p = if y < 4 {
            [255, 0, 0, 255]
        } else if y < 8 {
            [10, 180, 220, 255]
        } else {
            [0, 0, 255, 255]
        };
        for _x in 0..4 {
            port.extend_from_slice(&p);
        }
    }
    let port_png = encode_png_rgba(4, 12, &port, None);
    let (pw, ph, prgba) = raster_rgba_contain(&port_png, 10, 6, ImageLimits::new()).unwrap();
    assert_eq!((pw, ph), (2, 6));
    assert_eq!(pixel_at(&prgba, pw, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&prgba, pw, 1, 3), [10, 180, 220, 255]);
    assert_eq!(pixel_at(&prgba, pw, 0, 5), [0, 0, 255, 255]);

    let (pw2, ph2, prgba2) = raster_rgba_contain(&port_png, 20, 20, ImageLimits::new()).unwrap();
    assert_eq!((pw2, ph2), (4, 12));
    assert_eq!(prgba2, port);

    // 8x8 square into asymmetric boxes.
    let sq_png = encode_png_rgba(8, 8, &[30, 160, 90, 255].repeat(64), None);
    let (sw, sh, _) = raster_rgba_contain(&sq_png, 4, 8, ImageLimits::new()).unwrap();
    assert_eq!((sw, sh), (4, 4));
    let (sw2, sh2, _) = raster_rgba_contain(&sq_png, 8, 4, ImageLimits::new()).unwrap();
    assert_eq!((sw2, sh2), (4, 4));

    // Extreme aspect ratio (100x1 -> 10x1, 1x100 -> 1x10) never rounds to 0.
    let strip_h = encode_png_rgba(100, 1, &[200, 50, 20, 255].repeat(100), None);
    let (ew, eh, ergba) = raster_rgba_contain(&strip_h, 10, 10, ImageLimits::new()).unwrap();
    assert_eq!((ew, eh), (10, 1));
    assert!(ergba.chunks_exact(4).all(|p| p == [200, 50, 20, 255]));

    let strip_v = encode_png_rgba(1, 100, &[20, 50, 200, 255].repeat(100), None);
    let (vw, vh, vrgba) = raster_rgba_contain(&strip_v, 10, 10, ImageLimits::new()).unwrap();
    assert_eq!((vw, vh), (1, 10));
    assert!(vrgba.chunks_exact(4).all(|p| p == [20, 50, 200, 255]));

    // 1x1 never upscales; pixel preserved bit-for-bit.
    let one_px = encode_png_rgba(1, 1, &[42, 137, 211, 255], None);
    let (ow, oh, orgba) = raster_rgba_contain(&one_px, 16, 16, ImageLimits::new()).unwrap();
    assert_eq!((ow, oh), (1, 1));
    assert_eq!(orgba, vec![42, 137, 211, 255]);
}

// 2. EXIF orientation-before-asymmetric-box-fit across PNG (pre/post-IDAT), WebP, APNG, and JPEG
#[test]
fn exif_orientation_applied_before_asymmetric_box_fit_across_png_webp_apng_and_jpeg() {
    // 12x4 sensor: x < 4 black, x in 4..8 top half red / bottom half blue, x >= 8 white.
    // Under Rotate90 (EXIF 6), upright is 4x12:
    //   y in 0..4  -> black
    //   y in 4..8  -> left half (x < 2) blue, right half (x >= 2) red
    //   y in 8..12 -> white
    // Fitting upright 4x12 inside asymmetric box 12x6 yields 2x6 (whereas fitting sensor 12x4
    // inside 12x6 first would wrongly stay 12x4 and rotate to 4x12).
    let mut sensor_rgba = Vec::with_capacity(12 * 4 * 4);
    for y in 0..4 {
        for x in 0..12 {
            let p = if x < 4 {
                [0, 0, 0, 255]
            } else if x >= 8 {
                [255, 255, 255, 255]
            } else if y < 2 {
                [240, 20, 20, 255]
            } else {
                [20, 40, 240, 255]
            };
            sensor_rgba.extend_from_slice(&p);
        }
    }
    let f1: Vec<u8> = [0u8, 220, 0, 255].repeat(12 * 4);

    let assert_rotated_2x6 = |label: &str, (w, h, rgba): (u32, u32, Vec<u8>)| {
        assert_eq!((w, h), (2, 6), "{label}: expected 2x6 upright fitted output");
        assert_eq!(pixel_at(&rgba, w, 0, 0), [0, 0, 0, 255], "{label}: top should be black");
        assert_eq!(pixel_at(&rgba, w, 0, 2), [20, 40, 240, 255], "{label}: mid-left should be blue");
        assert_eq!(pixel_at(&rgba, w, 1, 2), [240, 20, 20, 255], "{label}: mid-right should be red");
        assert_eq!(pixel_at(&rgba, w, 1, 5), [255, 255, 255, 255], "{label}: bottom should be white");
    };

    let base_png = encode_png_rgba(12, 4, &sensor_rgba, None);
    let pre_idat_png = inject_png_chunk_after_ihdr(&base_png, b"eXIf", &tiff_exif_orientation(6));
    assert_rotated_2x6(
        "pre-IDAT PNG",
        raster_rgba_contain(&pre_idat_png, 12, 6, ImageLimits::new()).unwrap(),
    );

    let post_idat_png = inject_png_chunk_before_iend(&base_png, b"eXIf", &tiff_exif_orientation(6));
    assert_rotated_2x6(
        "post-IDAT PNG",
        raster_rgba_contain(&post_idat_png, 12, 6, ImageLimits::new()).unwrap(),
    );

    let webp_exif = build_webp_with_exif(12, 4, &sensor_rgba, 6);
    assert_rotated_2x6(
        "still WebP",
        raster_rgba_contain(&webp_exif, 12, 6, ImageLimits::new()).unwrap(),
    );

    let anim_webp_exif = build_animated_webp(12, 4, &sensor_rgba, &f1, None, Some(6));
    assert_rotated_2x6(
        "animated WebP",
        raster_rgba_contain(&anim_webp_exif, 12, 6, ImageLimits::new()).unwrap(),
    );

    let apng_exif = inject_png_chunk_before_iend(
        &encode_two_frame_apng(12, 4, &sensor_rgba, &f1),
        b"eXIf",
        &tiff_exif_orientation(6),
    );
    assert_rotated_2x6(
        "animated APNG",
        raster_rgba_contain(&apng_exif, 12, 6, ImageLimits::new()).unwrap(),
    );

    // Baseline JPEG (96x32 sensor, EXIF 6 -> upright 32x96): 1:1, 1/2, and 1/8 scale boxes.
    let mut jpg_rgb = Vec::with_capacity(96 * 32 * 3);
    for y in 0..32 {
        for x in 0..96 {
            let p = if x < 32 {
                [0, 0, 0]
            } else if x >= 64 {
                [255, 255, 255]
            } else if y < 16 {
                [240, 20, 20]
            } else {
                [20, 40, 240]
            };
            jpg_rgb.extend_from_slice(&p);
        }
    }
    let jpg_exif = inject_jpeg_exif_orientation(&encode_rgb_jpeg(96, 32, &jpg_rgb), 6);
    for (mw, mh, exp_w, exp_h) in [
        (64u32, 128u32, 32u32, 96u32), // 1:1 no-upscale
        (96, 48, 16, 48),              // 1/2 height-constrained in asymmetric box
        (96, 12, 4, 12),               // 1/8 height-constrained in asymmetric box
    ] {
        let (w, h, rgba) = raster_rgba_contain(&jpg_exif, mw, mh, ImageLimits::new()).unwrap();
        assert_eq!((w, h), (exp_w, exp_h), "JPEG box {mw}x{mh}");
        let top = pixel_at(&rgba, w, w / 2, h / 6);
        let mid_l = pixel_at(&rgba, w, w / 4, h / 2);
        let mid_r = pixel_at(&rgba, w, (w * 3) / 4, h / 2);
        let bot = pixel_at(&rgba, w, w / 2, (h * 5) / 6);
        assert!(top[0] < 40 && top[1] < 40 && top[2] < 40, "expected black top, got {top:?}");
        assert!(mid_l[2] > 200 && mid_l[0] < 60, "expected blue mid-left, got {mid_l:?}");
        assert!(mid_r[0] > 200 && mid_r[2] < 60, "expected red mid-right, got {mid_r:?}");
        assert!(bot[0] > 215 && bot[1] > 215 && bot[2] > 215, "expected white bot, got {bot:?}");
    }
}

// 3. AVIF quarter-turn orientation & preflight output budget check
#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn avif_quarter_turn_orientation_applied_before_contain_fit() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../www/public/img/hello-320.avif");
    let orig = std::fs::read(&path).unwrap();
    let (w, h, base_pixels) = crate::avif::rgba(&orig).unwrap();
    assert_ne!(w, h);

    // Inject irot(1) (90 deg CCW = Rotate270) and fit inside an asymmetric box so orientation
    // before fit produces different dimensions than unrotated fit.
    let rot_avif =
        crate::avif::orientation_tests::inject_transforms_into_hello_avif(&orig, &[(b"irot", 1)]);
    let (max_w, max_h) = (80u32, 48u32);
    let (ow, oh, _) = raster_rgba_contain(&orig, max_w, max_h, ImageLimits::new()).unwrap();
    let (gw, gh, got) = raster_rgba_contain(&rot_avif, max_w, max_h, ImageLimits::new()).unwrap();
    assert_ne!((gw, gh), (ow, oh));

    let (rw, rh, rotated) = crate::scaled::apply_orientation_rgba(
        w,
        h,
        base_pixels,
        crate::decode::orient::Orientation::Rotate270,
    )
    .unwrap();
    let (exp_w, exp_h) = contain_dimensions(rw, rh, max_w, max_h);
    let (_, _, expected) = crate::mips::downsample_rgba_to(rw, rh, rotated, exp_w, exp_h).unwrap();
    assert_eq!((gw, gh), (exp_w, exp_h));
    assert_eq!(got, expected);

    // Preflight output budget rejects when source fits max_source_side but fitted output exceeds max_side.
    let tight = ImageLimits::new().with_max_side(16).with_max_source_side(1024);
    assert!(raster_rgba_contain(&rot_avif, 80, 48, tight).is_err());
}

// 4. Animated GIF / APNG / WebP composited frame 0 only
#[test]
fn animated_gif_apng_and_webp_decode_frame_zero_only() {
    // 16x8 animations: frame 0 has green sides & red center; frame 1 is solid blue.
    let mut f0 = Vec::with_capacity(16 * 8 * 4);
    for _y in 0..8 {
        for x in 0..16 {
            let p = if (4..12).contains(&x) {
                [240, 20, 20, 255]
            } else {
                [20, 220, 20, 255]
            };
            f0.extend_from_slice(&p);
        }
    }
    let f1: Vec<u8> = [20u8, 20, 240, 255].repeat(16 * 8);

    let gif = encode_two_frame_gif(16, 8, &f0, &f1);
    let (gw, gh, gif_out) = raster_rgba_contain(&gif, 8, 8, ImageLimits::new()).unwrap();
    assert_eq!((gw, gh), (8, 4));
    assert_eq!(pixel_at(&gif_out, gw, 0, 0), [20, 220, 20, 255]);
    assert_eq!(pixel_at(&gif_out, gw, 4, 2), [240, 20, 20, 255]);
    assert_eq!(pixel_at(&gif_out, gw, 7, 3), [20, 220, 20, 255]);

    let apng = encode_two_frame_apng(16, 8, &f0, &f1);
    let (aw, ah, apng_out) = raster_rgba_contain(&apng, 8, 8, ImageLimits::new()).unwrap();
    assert_eq!((aw, ah), (8, 4));
    assert_eq!(pixel_at(&apng_out, aw, 0, 0), [20, 220, 20, 255]);
    assert_eq!(pixel_at(&apng_out, aw, 4, 2), [240, 20, 20, 255]);
    assert_eq!(pixel_at(&apng_out, aw, 7, 3), [20, 220, 20, 255]);

    // Animated WebP with transparent corner pixel in frame 0 (composites on transparency, not
    // the magenta ANIM background, and ignores blue frame 1).
    let mut f0_alpha = f0.clone();
    f0_alpha[0..4].copy_from_slice(&[0, 0, 0, 0]);
    let webp = build_animated_webp(16, 8, &f0_alpha, &f1, None, None);
    let (ww, wh, webp_out) = raster_rgba_contain(&webp, 16, 16, ImageLimits::new()).unwrap();
    assert_eq!((ww, wh), (16, 8));
    assert_eq!(pixel_at(&webp_out, ww, 0, 0), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&webp_out, ww, 1, 0), [20, 220, 20, 255]);
    assert_eq!(pixel_at(&webp_out, ww, 8, 4), [240, 20, 20, 255]);
}

// 5. Wide-gamut Display P3 (ICC + cICP + still & animated WebP), BT.2020 cICP, Adobe RGB ICC
#[test]
fn wide_gamut_display_p3_bt2020_and_adobe_rgb_convert_to_clamped_srgb() {
    let p3_icc = moxcms::ColorProfile::new_display_p3().encode().unwrap();
    let adobe_icc = moxcms::ColorProfile::new_adobe_rgb().encode().unwrap();
    let raw: Vec<u8> = [
        [200u8, 120, 60, 255],
        [0, 200, 0, 255],
        [128, 128, 128, 255],
        [250, 250, 250, 255],
    ]
    .into_iter()
    .flatten()
    .collect();
    let expected_p3_srgb = vec![
        213, 115, 42, 255,
        0, 204, 0, 255,
        128, 128, 128, 255,
        250, 250, 250, 255,
    ];

    // Display P3 ICC PNG -> clamped sRGB (4x1 non-square 1:1).
    let p3_png = encode_png_rgba(4, 1, &raw, Some(p3_icc.clone()));
    assert_eq!(
        raster_rgba_contain(&p3_png, 8, 8, ImageLimits::new()).unwrap(),
        (4, 1, expected_p3_srgb.clone())
    );

    // Display P3 cICP PNG ([12, 13, 0, 1]) -> clamped sRGB (1:1 and downsampled).
    let cicp_png = inject_png_chunk_after_ihdr(
        &encode_png_rgba(4, 1, &raw, None),
        b"cICP",
        &[12, 13, 0, 1],
    );
    assert_eq!(
        raster_rgba_contain(&cicp_png, 8, 8, ImageLimits::new()).unwrap(),
        (4, 1, expected_p3_srgb.clone())
    );

    let p3_solid_png = inject_png_chunk_after_ihdr(
        &encode_png_rgba(4, 2, &[200u8, 120, 60, 255].repeat(8), None),
        b"cICP",
        &[12, 13, 0, 1],
    );
    let (dw, dh, down_p3) = raster_rgba_contain(&p3_solid_png, 2, 2, ImageLimits::new()).unwrap();
    assert_eq!((dw, dh), (2, 1));
    assert!(down_p3.chunks_exact(4).all(|p| p == [213, 115, 42, 255]));

    // Still Display P3 WebP -> clamped sRGB.
    let p3_still_webp = build_still_webp_with_icc(4, 1, &raw, &p3_icc);
    assert_eq!(
        raster_rgba_contain(&p3_still_webp, 8, 8, ImageLimits::new()).unwrap(),
        (4, 1, expected_p3_srgb.clone())
    );

    // Animated Display P3 WebP -> frame 0 converts to clamped sRGB.
    let p3_anim_webp = build_animated_webp(4, 1, &raw, &[0; 16], Some(&p3_icc), None);
    assert_eq!(
        raster_rgba_contain(&p3_anim_webp, 8, 8, ImageLimits::new()).unwrap(),
        (4, 1, expected_p3_srgb.clone())
    );

    // BT.2020 cICP PNG ([9, 13, 0, 1]) -> converts via linear BT.2020 -> clamped sRGB.
    let bt2020_png = inject_png_chunk_after_ihdr(
        &encode_png_rgba(4, 1, &raw, None),
        b"cICP",
        &[9, 13, 0, 1],
    );
    let mut expected_bt2020 = raw.clone();
    crate::mips::convert_straight_bt2020_to_srgb(&mut expected_bt2020);
    assert_ne!(expected_bt2020, raw);
    assert_ne!(expected_bt2020, expected_p3_srgb);
    assert_eq!(
        raster_rgba_contain(&bt2020_png, 8, 8, ImageLimits::new()).unwrap(),
        (4, 1, expected_bt2020)
    );

    // Adobe RGB ICC PNG -> converted to sRGB.
    let adobe_png = encode_png_rgba(4, 1, &raw, Some(adobe_icc));
    let (aw, ah, adobe_out) = raster_rgba_contain(&adobe_png, 8, 8, ImageLimits::new()).unwrap();
    assert_eq!((aw, ah), (4, 1));
    assert_ne!(adobe_out, raw);
    assert_eq!(&adobe_out[0..4], &[224, 121, 53, 255]);
    let neutral = &adobe_out[8..12];
    assert_eq!(neutral[0], neutral[1]);
    assert_eq!(neutral[1], neutral[2]);
    assert_eq!(neutral[3], 255);
    assert!((128..=130).contains(&neutral[0]), "unexpected Adobe RGB neutral: {neutral:?}");
}

// 6. Straight-alpha 1:1 bit-exact preservation & linear-premul downsampling
#[test]
fn straight_alpha_bit_exact_preservation_and_linear_premul_downsampling() {
    // 1:1 non-downscaled output preserves straight alpha bit-for-bit (including low & zero alpha).
    let exact_src = vec![
        200, 100, 50, 1,
        255, 128, 64, 128,
        10, 20, 30, 0,
        255, 0, 0, 255,
    ];
    let exact_png = encode_png_rgba(4, 1, &exact_src, None);
    let (w, h, out) = raster_rgba_contain(&exact_png, 16, 16, ImageLimits::new()).unwrap();
    assert_eq!((w, h), (4, 1));
    assert_eq!(out, exact_src);

    // Downsample 4x2 -> 2x1:
    //   Left 2x2 block: opaque red + transparent black -> pure red at ~50% alpha (no dark halo).
    //   Right 2x2 block: transparent pixels with non-zero RGB -> RGB zeroed to [0, 0, 0, 0].
    let mut halo_src = Vec::with_capacity(4 * 2 * 4);
    for _y in 0..2 {
        halo_src.extend_from_slice(&[255, 0, 0, 255]);
        halo_src.extend_from_slice(&[0, 0, 0, 0]);
        halo_src.extend_from_slice(&[255, 100, 50, 0]);
        halo_src.extend_from_slice(&[12, 34, 56, 0]);
    }
    let halo_png = encode_png_rgba(4, 2, &halo_src, None);
    let (dw, dh, down) = raster_rgba_contain(&halo_png, 2, 2, ImageLimits::new()).unwrap();
    assert_eq!((dw, dh), (2, 1));
    let left = pixel_at(&down, dw, 0, 0);
    let right = pixel_at(&down, dw, 1, 0);
    assert_eq!(left[0], 255, "red must not darken near transparent neighbor: {left:?}");
    assert_eq!(left[1], 0);
    assert_eq!(left[2], 0);
    assert!((127..=128).contains(&left[3]), "expected ~50% alpha, got {left:?}");
    assert_eq!(right, [0, 0, 0, 0], "zero-alpha RGB must be zeroed after downsampling");
}

// 7. Independent source & output ImageLimits enforcement
#[test]
fn independent_source_and_output_limits_enforcement() {
    let small_png = encode_png_rgba(16, 8, &[40, 120, 200, 255].repeat(16 * 8), None);

    // Large bounding box (4096x4096 and u32::MAX) succeeds whenever resolved output fits limits.
    let tight_ok = ImageLimits::new().with_max_side(16).with_max_pixels(128);
    let (w, h, _) = raster_rgba_contain(&small_png, 4096, 4096, tight_ok).unwrap();
    assert_eq!((w, h), (16, 8));
    let (w2, h2, _) = raster_rgba_contain(&small_png, u32::MAX, u32::MAX, tight_ok).unwrap();
    assert_eq!((w2, h2), (16, 8));

    let big_png = encode_png_rgba(64, 32, &[10, 20, 30, 255].repeat(64 * 32), None);

    // Source fits raised max_source_*, but fitted output (48x24) exceeds output max_side/pixels/alloc.
    assert!(
        raster_rgba_contain(
            &big_png,
            48,
            48,
            ImageLimits::new().with_max_side(32).with_max_source_side(128),
        )
        .is_err()
    );
    assert!(
        raster_rgba_contain(
            &big_png,
            48,
            48,
            ImageLimits::new().with_max_pixels(1000).with_max_source_pixels(4096),
        )
        .is_err()
    );
    assert!(
        raster_rgba_contain(
            &big_png,
            48,
            48,
            ImageLimits::new()
                .with_max_alloc(4000)
                .with_max_source_alloc(256 * 1024),
        )
        .is_err()
    );

    // Output (16x8) fits, but source (64x32) exceeds limits when max_source_* is unset.
    assert!(raster_rgba_contain(&big_png, 16, 16, ImageLimits::new().with_max_side(32)).is_err());
    assert!(raster_rgba_contain(&big_png, 16, 16, ImageLimits::new().with_max_pixels(1024)).is_err());

    // Raising max_source_* lets the same 64x32 -> 16x8 contain decode succeed.
    let raised = ImageLimits::new()
        .with_max_side(32)
        .with_max_pixels(1024)
        .with_max_source_side(64)
        .with_max_source_pixels(2048);
    let (rw, rh, _) = raster_rgba_contain(&big_png, 16, 16, raised).unwrap();
    assert_eq!((rw, rh), (16, 8));
}

// 8. Large JPEG (1024x512), streamed PNG (512x256), 9000x64 panorama, and multi-entry ICNS
#[test]
fn large_jpeg_streamed_png_panorama_and_multi_entry_icns_contain_decodes() {
    // 1024x512 JPEG with EXIF Rotate90 -> upright 512x1024, fitted to 64x128 -> 64x128.
    let mut jpg_rgb = Vec::with_capacity(1024 * 512 * 3);
    for y in 0..512 {
        for x in 0..1024 {
            let p = if x < 256 {
                [0, 0, 0]
            } else if x >= 768 {
                [255, 255, 255]
            } else if y < 256 {
                [240, 20, 20]
            } else {
                [20, 40, 240]
            };
            jpg_rgb.extend_from_slice(&p);
        }
    }
    let big_jpg = inject_jpeg_exif_orientation(&encode_rgb_jpeg(1024, 512, &jpg_rgb), 6);
    // Direct RGB8->RGBA8 downsampling via zune-jpeg succeeds at exact 1.5 MiB RGB8 source alloc
    // (strictly below the 2 MiB full-size RGBA8 buffer) under 64 KiB output max_alloc, and
    // rejects source budgets below the 1.5 MiB RGB8 decode buffer.
    let jpg_limits = ImageLimits::new()
        .with_max_side(128)
        .with_max_source_side(1024)
        .with_max_source_pixels(1024 * 512)
        .with_max_source_alloc(1024 * 512 * 3)
        .with_max_alloc(64 * 1024);
    let (jw, jh, jpg_out) = raster_rgba_contain(&big_jpg, 64, 128, jpg_limits).unwrap();
    assert_eq!((jw, jh), (64, 128));
    assert!(
        raster_rgba_contain(
            &big_jpg,
            64,
            128,
            jpg_limits.with_max_source_alloc(512 * 1024),
        )
        .is_err()
    );
    let j_top = pixel_at(&jpg_out, jw, 32, 16);
    let j_mid_l = pixel_at(&jpg_out, jw, 16, 64);
    let j_mid_r = pixel_at(&jpg_out, jw, 48, 64);
    let j_bot = pixel_at(&jpg_out, jw, 32, 112);
    assert!(j_top[0] < 40 && j_top[1] < 40 && j_top[2] < 40, "got {j_top:?}");
    assert!(j_mid_l[2] > 200 && j_mid_l[0] < 60, "got {j_mid_l:?}");
    assert!(j_mid_r[0] > 200 && j_mid_r[2] < 60, "got {j_mid_r:?}");
    assert!(j_bot[0] > 215 && j_bot[1] > 215 && j_bot[2] > 215, "got {j_bot:?}");

    // 512x256 PNG with post-IDAT eXIf Rotate90 -> upright 256x512, streamed under tight
    // max_alloc (256 KiB < 512 KiB full RGBA and < 384 KiB full RGB) into asymmetric 64x48 -> 24x48.
    let base_png = encode_fast_rgb_png(512, 256, |y| {
        let mut row = Vec::with_capacity(512 * 3);
        for x in 0..512 {
            let p = if x < 128 {
                [0, 0, 0]
            } else if x >= 384 {
                [255, 255, 255]
            } else if y < 128 {
                [240, 20, 20]
            } else {
                [20, 40, 240]
            };
            row.extend_from_slice(&p);
        }
        row
    });
    let post_exif_png = inject_png_chunk_before_iend(&base_png, b"eXIf", &tiff_exif_orientation(6));
    let png_limits = ImageLimits::new()
        .with_max_side(64)
        .with_max_source_side(512)
        .with_max_source_pixels(512 * 256)
        .with_max_alloc(256 * 1024);
    let (pw, ph, png_out) = raster_rgba_contain(&post_exif_png, 64, 48, png_limits).unwrap();
    assert_eq!((pw, ph), (24, 48));
    assert_eq!(pixel_at(&png_out, pw, 12, 4), [0, 0, 0, 255]);
    assert_eq!(pixel_at(&png_out, pw, 6, 24), [20, 40, 240, 255]);
    assert_eq!(pixel_at(&png_out, pw, 18, 24), [240, 20, 20, 255]);
    assert_eq!(pixel_at(&png_out, pw, 12, 44), [255, 255, 255, 255]);

    // >8192 px panorama PNG (9000x64) streams cleanly into 256x2 uncropped when max_source_side is raised.
    let pano_png = encode_fast_rgb_png(9000, 64, |_y| {
        let mut row = Vec::with_capacity(9000 * 3);
        for x in 0..9000 {
            let p = if x < 3000 {
                [220, 30, 30]
            } else if x < 6000 {
                [20, 210, 80]
            } else {
                [30, 60, 230]
            };
            row.extend_from_slice(&p);
        }
        row
    });
    let pano_limits = ImageLimits::new().with_max_source_side(10_000);
    let (nw, nh, pano_out) = raster_rgba_contain(&pano_png, 256, 256, pano_limits).unwrap();
    assert_eq!((nw, nh), (256, 2));
    assert_eq!(pixel_at(&pano_out, nw, 10, 0), [220, 30, 30, 255]);
    assert_eq!(pixel_at(&pano_out, nw, 128, 1), [20, 210, 80, 255]);
    assert_eq!(pixel_at(&pano_out, nw, 245, 0), [30, 60, 230, 255]);

    // Multi-entry ICNS selects the largest PNG entry fitting limits and fits uncropped.
    let small_icon = encode_png_rgba(8, 8, &[220, 20, 20, 255].repeat(64), None);
    let large_icon = encode_png_rgba(32, 16, &[33, 144, 210, 255].repeat(32 * 16), None);
    let icns = build_icns(&[(b"icp4", &small_icon), (b"ic07", &large_icon)]);
    let (iw, ih, icns_out) = raster_rgba_contain(&icns, 16, 16, ImageLimits::new()).unwrap();
    assert_eq!((iw, ih), (16, 8));
    assert!(icns_out.chunks_exact(4).all(|p| p == [33, 144, 210, 255]));
}

// 9. Error rejections (zero dims, empty, corrupt, SVG, SVGZ, KTX2, zero-pixel limits)
#[test]
fn rejects_invalid_empty_svg_ktx2_and_zero_pixel_limits() {
    let valid_png = encode_png_rgba(8, 8, &[10, 20, 30, 255].repeat(64), None);

    assert!(raster_rgba_contain(&valid_png, 0, 16, ImageLimits::new()).is_err());
    assert!(raster_rgba_contain(&valid_png, 16, 0, ImageLimits::new()).is_err());
    assert!(raster_rgba_contain(&valid_png, 0, 0, ImageLimits::new()).is_err());
    assert!(raster_rgba_contain(&[], 16, 16, ImageLimits::new()).is_err());
    assert!(raster_rgba_contain(b"not a valid image", 16, 16, ImageLimits::new()).is_err());

    // SVG and SVGZ (gzip magic) rejected before raster decoding, pointing to svg_rgba_with_options.
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#;
    let svg_err = raster_rgba_contain(svg, 8, 8, ImageLimits::new()).unwrap_err();
    assert!(
        svg_err.0.contains("svg_rgba_with_options"),
        "expected svg_rgba_with_options hint: {svg_err}"
    );
    assert!(raster_rgba_contain(&[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00], 8, 8, ImageLimits::new()).is_err());

    // KTX2 magic rejected before raster decoding.
    let ktx2 = [0xab, b'K', b'T', b'X', b' ', b'2', b'0', 0xbb, b'\r', b'\n', 0x1a, b'\n'];
    assert!(raster_rgba_contain(&ktx2, 8, 8, ImageLimits::new()).is_err());

    // Zero-pixel / sub-pixel limits rejected up front.
    assert!(raster_rgba_contain(&valid_png, 16, 16, ImageLimits::new().with_max_side(0)).is_err());
    assert!(raster_rgba_contain(&valid_png, 16, 16, ImageLimits::new().with_max_pixels(0)).is_err());
    assert!(raster_rgba_contain(&valid_png, 16, 16, ImageLimits::new().with_max_alloc(0)).is_err());
    assert!(raster_rgba_contain(&valid_png, 16, 16, ImageLimits::new().with_max_alloc(3)).is_err());
}

// 10. Streamed wide-gamut PNG matches unstreamed pre-clip sRGB reference bit-for-bit
#[test]
fn streamed_wide_gamut_png_matches_unstreamed_reference() {
    let mut raw = Vec::with_capacity(32 * 16 * 4);
    for y in 0..16 {
        for x in 0..32 {
            let p = if (x + y) % 2 == 0 { [255, 0, 0, 255] } else { [0, 180, 180, 255] };
            raw.extend_from_slice(&p);
        }
    }
    let base = encode_png_rgba(32, 16, &raw, None);
    for (cicp, conv) in [
        ([12u8, 13, 0, 1], crate::mips::convert_straight_p3_to_srgb as fn(&mut [u8])),
        ([9u8, 13, 0, 1], crate::mips::convert_straight_bt2020_to_srgb as fn(&mut [u8])),
    ] {
        let wide_png = inject_png_chunk_after_ihdr(&base, b"cICP", &cicp);
        let (w, h, got) = raster_rgba_contain(&wide_png, 16, 8, ImageLimits::new()).unwrap();
        let mut ref_rgba = raw.clone();
        conv(&mut ref_rgba);
        let (_, _, expected) = crate::mips::downsample_rgba_to(32, 16, ref_rgba, 16, 8).unwrap();
        assert_eq!((w, h, got), (16, 8, expected));
    }
}

// 11. Late eXIf past 4,096 chunks applies orientation before fit on BOTH still PNG and APNG
#[test]
fn late_exif_beyond_4096_chunks_applies_orientation_on_still_png_and_apng() {
    let mut sensor = Vec::with_capacity(120 * 40 * 4);
    for y in 0..40 {
        for x in 0..120 {
            let p = if x < 40 {
                [0, 0, 0, 255]
            } else if x >= 80 {
                [255, 255, 255, 255]
            } else if y < 20 {
                [240, 20, 20, 255]
            } else {
                [20, 40, 240, 255]
            };
            sensor.extend_from_slice(&p);
        }
    }
    let f1: Vec<u8> = [0u8, 220, 0, 255].repeat(120 * 40);
    let append_late_chunks = |base: &[u8]| -> Vec<u8> {
        let iend_pos = base.len() - 12;
        assert_eq!(&base[iend_pos + 4..iend_pos + 8], b"IEND");
        let mut out = Vec::with_capacity(base.len() + 4_100 * 14 + 64);
        out.extend_from_slice(&base[..iend_pos]);
        for _ in 0..4_100 {
            push_png_chunk(&mut out, b"tEXt", b"k\0");
        }
        push_png_chunk(&mut out, b"eXIf", &tiff_exif_orientation(6));
        out.extend_from_slice(&base[iend_pos..]);
        out
    };

    // Upright 40x120 fitted into 30x60 -> 20x60 (never mis-sized 10x30).
    let still_late = append_late_chunks(&encode_png_rgba(120, 40, &sensor, None));
    let apng_late = append_late_chunks(&encode_two_frame_apng(120, 40, &sensor, &f1));
    for (label, bytes) in [("still PNG", &still_late), ("APNG", &apng_late)] {
        let (w, h, rgba) = raster_rgba_contain(bytes, 30, 60, ImageLimits::new()).unwrap();
        assert_eq!((w, h), (20, 60), "{label}: expected 20x60 upright fitted output");
        assert_eq!(pixel_at(&rgba, w, 10, 5), [0, 0, 0, 255], "{label}: top black");
        assert_eq!(pixel_at(&rgba, w, 5, 30), [20, 40, 240, 255], "{label}: mid-left blue");
        assert_eq!(pixel_at(&rgba, w, 15, 30), [240, 20, 20, 255], "{label}: mid-right red");
        assert_eq!(pixel_at(&rgba, w, 10, 55), [255, 255, 255, 255], "{label}: bottom white");
    }
}
