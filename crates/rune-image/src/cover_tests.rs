use crate::{ImageLimits, raster_rgba_cover};

fn pixel_at(rgba: &[u8], side: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * side + x) * 4) as usize;
    [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
}

fn encode_png_rgba(w: u32, h: u32, rgba: &[u8], icc: Option<Vec<u8>>) -> Vec<u8> {
    crate::test_fixtures::encode_png_rgba(w, h, rgba, icc.as_deref())
}

fn encode_fast_rgb_png(w: u32, h: u32, row_fn: impl Fn(u32) -> Vec<u8>) -> Vec<u8> {
    let mut raw = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h {
        raw.extend_from_slice(&row_fn(y));
    }
    let opts = rune_codecs::png::EncodeOptions {
        compression: 1,
        filter: rune_codecs::png::FilterStrategy::None,
        ..rune_codecs::png::EncodeOptions::default()
    };
    rune_codecs::png::encode_rgb8_with_options(w, h, &raw, &opts).unwrap()
}

fn encode_rgb_jpeg(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    crate::test_fixtures::encode_jpeg_rgb(w, h, rgb, 95, None)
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
    let still = crate::test_fixtures::encode_webp_rgba(w, h, rgba, None);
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

fn build_animated_webp(w: u32, h: u32, frame0: &[u8], frame1: &[u8], icc: Option<&[u8]>) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    let mut vp8x = [0u8; 10];
    vp8x[0] = (1 << 4) | (1 << 1) | if icc.is_some() { 1 << 5 } else { 0 };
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
    let mut riff = b"RIFF".to_vec();
    riff.extend_from_slice(&(body.len() as u32).to_le_bytes());
    riff.extend_from_slice(&body);
    riff
}

fn encode_two_frame_gif(w: u32, h: u32, f0: &[u8], f1: &[u8]) -> Vec<u8> {
    crate::test_fixtures::encode_gif_frames(w as u16, h as u16, &[(f0, 100), (f1, 100)], true)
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

#[test]
fn landscape_portrait_square_and_upsample_cover_crops() {
    // 12x4 landscape: left 4 cols red, center 4 cols green, right 4 cols blue.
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

    // 1:1 exact center crop (4x4).
    let exact = raster_rgba_cover(&land_png, 4, ImageLimits::new()).unwrap();
    assert_eq!(exact.len(), 4 * 4 * 4);
    assert!(exact.chunks_exact(4).all(|p| p == [0, 200, 0, 255]));

    // Downsample (2x2).
    let down = raster_rgba_cover(&land_png, 2, ImageLimits::new()).unwrap();
    assert_eq!(down.len(), 2 * 2 * 4);
    assert!(down.chunks_exact(4).all(|p| p == [0, 200, 0, 255]));

    // Bilinear upsample (8x8).
    let up = raster_rgba_cover(&land_png, 8, ImageLimits::new()).unwrap();
    assert_eq!(up.len(), 8 * 8 * 4);
    assert!(up.chunks_exact(4).all(|p| p == [0, 200, 0, 255]));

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
    let port_exact = raster_rgba_cover(&port_png, 4, ImageLimits::new()).unwrap();
    assert!(port_exact.chunks_exact(4).all(|p| p == [10, 180, 220, 255]));
    let port_down = raster_rgba_cover(&port_png, 2, ImageLimits::new()).unwrap();
    assert!(port_down.chunks_exact(4).all(|p| p == [10, 180, 220, 255]));

    // 1x1 -> 16x16 upsample: opaque pixel fills every texel, alpha == 0 zeroes RGB.
    let one_opaque = encode_png_rgba(1, 1, &[42, 137, 211, 255], None);
    let up_16 = raster_rgba_cover(&one_opaque, 16, ImageLimits::new()).unwrap();
    assert_eq!(up_16.len(), 16 * 16 * 4);
    assert!(up_16.chunks_exact(4).all(|p| p == [42, 137, 211, 255]));

    let one_clear = encode_png_rgba(1, 1, &[255, 100, 50, 0], None);
    let clear_16 = raster_rgba_cover(&one_clear, 16, ImageLimits::new()).unwrap();
    assert!(clear_16.chunks_exact(4).all(|p| p == [0, 0, 0, 0]));
}

#[test]
fn exif_png_jpeg_and_webp_quarter_turn_orientation_applied_before_crop() {
    // 12x4 sensor: x in 4..8 is center square; top half (y < 2) red, bottom half (y >= 2) blue.
    // Under Rotate90 (EXIF 6), upright is 4x12 with center crop having BLUE on left and RED on right.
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

    // PNG with pre-IDAT eXIf Orientation = 6.
    let base_png = encode_png_rgba(12, 4, &sensor_rgba, None);
    let png_exif = inject_png_chunk_after_ihdr(&base_png, b"eXIf", &tiff_exif_orientation(6));
    let out_png = raster_rgba_cover(&png_exif, 4, ImageLimits::new()).unwrap();
    assert_eq!(pixel_at(&out_png, 4, 0, 0), [20, 40, 240, 255]);
    assert_eq!(pixel_at(&out_png, 4, 3, 0), [240, 20, 20, 255]);

    // Still WebP with VP8X + EXIF Orientation = 6.
    let webp_exif = build_webp_with_exif(12, 4, &sensor_rgba, 6);
    let out_webp = raster_rgba_cover(&webp_exif, 4, ImageLimits::new()).unwrap();
    assert_eq!(pixel_at(&out_webp, 4, 0, 0), [20, 40, 240, 255]);
    assert_eq!(pixel_at(&out_webp, 4, 3, 0), [240, 20, 20, 255]);

    // JPEG (96x32, MCU-aligned) with EXIF Orientation = 6, testing both direct and DCT pre-scaled.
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
    for px in [32u32, 16, 8] {
        let out_jpg = raster_rgba_cover(&jpg_exif, px, ImageLimits::new()).unwrap();
        let left = pixel_at(&out_jpg, px, px / 4, px / 2);
        let right = pixel_at(&out_jpg, px, (px * 3) / 4, px / 2);
        assert!(left[2] > 200 && left[0] < 60, "expected blue on left for px={px}, got {left:?}");
        assert!(right[0] > 200 && right[2] < 60, "expected red on right for px={px}, got {right:?}");
    }
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
#[test]
fn avif_quarter_turn_orientation_applied_before_crop() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../www/public/img/hello-320.avif");
    let orig = std::fs::read(&path).unwrap();
    let (w, h, base_pixels) = match crate::avif::rgba(&orig) {
        Ok(decoded) => decoded,
        Err(err) if crate::avif::is_codec_unavailable(&err) => return,
        Err(err) => panic!("unexpected AVIF decode error: {err}"),
    };
    assert_ne!(w, h);

    // Inject irot(1) (90° CCW = Rotate270) and verify cover crops after applying orientation.
    let rot_avif =
        crate::avif::orientation_tests::inject_transforms_into_hello_avif(&orig, &[(b"irot", 1)]);
    let orig_cover = raster_rgba_cover(&orig, 32, ImageLimits::new()).unwrap();
    let rot_cover = raster_rgba_cover(&rot_avif, 32, ImageLimits::new()).unwrap();
    assert_eq!(rot_cover.len(), 32 * 32 * 4);
    assert_ne!(rot_cover, orig_cover);

    let (rw, rh, rotated) = crate::scaled::apply_orientation_rgba(
        w,
        h,
        base_pixels,
        crate::decode::orient::Orientation::Rotate270,
    )
    .unwrap();
    let s = rw.min(rh);
    let x0 = ((rw - s) / 2) as usize;
    let y0 = ((rh - s) / 2) as usize;
    let mut expected_crop = Vec::with_capacity((s * s * 4) as usize);
    for y in 0..s as usize {
        let row = (y0 + y) * (rw as usize) * 4 + x0 * 4;
        expected_crop.extend_from_slice(&rotated[row..row + (s as usize) * 4]);
    }
    let (_, _, expected) = crate::mips::downsample_rgba_to(s, s, expected_crop, 32, 32).unwrap();
    assert_eq!(rot_cover, expected);
}

#[test]
fn animated_gif_apng_and_webp_decode_frame_zero_only() {
    // 16x8 animations: frame 0 has red center & green sides; frame 1 is solid blue.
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
    let gif_cover = raster_rgba_cover(&gif, 8, ImageLimits::new()).unwrap();
    assert!(gif_cover.chunks_exact(4).all(|p| p == [240, 20, 20, 255]));

    let apng = encode_two_frame_apng(16, 8, &f0, &f1);
    let apng_cover = raster_rgba_cover(&apng, 8, ImageLimits::new()).unwrap();
    assert!(apng_cover.chunks_exact(4).all(|p| p == [240, 20, 20, 255]));

    // Animated WebP with transparent center pixel in frame 0 (must composite on transparency,
    // not the magenta ANIM background, and ignore blue frame 1).
    let mut f0_alpha = f0.clone();
    f0_alpha[4 * 4..4 * 4 + 4].copy_from_slice(&[0, 0, 0, 0]);
    let webp = build_animated_webp(16, 8, &f0_alpha, &f1, None);
    let webp_cover = raster_rgba_cover(&webp, 8, ImageLimits::new()).unwrap();
    assert_eq!(pixel_at(&webp_cover, 8, 0, 0), [0, 0, 0, 0]);
    assert_eq!(pixel_at(&webp_cover, 8, 4, 4), [240, 20, 20, 255]);
}

#[test]
fn wide_gamut_display_p3_and_adobe_rgb_convert_to_clamped_srgb() {
    let p3_icc = crate::test_fixtures::icc_display_p3();
    let adobe_icc = crate::test_fixtures::icc_adobe_rgb();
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

    // Display P3 ICC PNG -> clamped sRGB.
    let p3_png = encode_png_rgba(2, 2, &raw, Some(p3_icc.clone()));
    assert_eq!(raster_rgba_cover(&p3_png, 2, ImageLimits::new()).unwrap(), expected_p3_srgb);

    // Display P3 cICP PNG ([12, 13, 0, 1]) -> clamped sRGB.
    let cicp_png = inject_png_chunk_after_ihdr(
        &encode_png_rgba(2, 2, &raw, None),
        b"cICP",
        &[12, 13, 0, 1],
    );
    assert_eq!(raster_rgba_cover(&cicp_png, 2, ImageLimits::new()).unwrap(), expected_p3_srgb);

    // Animated Display P3 WebP -> frame 0 converts to clamped sRGB.
    let p3_anim_webp = build_animated_webp(2, 2, &raw, &[0; 16], Some(&p3_icc));
    assert_eq!(raster_rgba_cover(&p3_anim_webp, 2, ImageLimits::new()).unwrap(), expected_p3_srgb);

    // BT.2020 cICP PNG ([9, 13, 0, 1]) -> converts via linear BT.2020 -> clamped sRGB.
    let bt2020_png = inject_png_chunk_after_ihdr(
        &encode_png_rgba(2, 2, &raw, None),
        b"cICP",
        &[9, 13, 0, 1],
    );
    let mut expected_bt2020 = raw.clone();
    crate::mips::convert_straight_bt2020_to_srgb(&mut expected_bt2020);
    assert_ne!(expected_bt2020, raw);
    assert_ne!(expected_bt2020, expected_p3_srgb);
    assert_eq!(raster_rgba_cover(&bt2020_png, 2, ImageLimits::new()).unwrap(), expected_bt2020);

    // Adobe RGB ICC PNG -> converted to sRGB (gamma 2.2 neutral 128 maps to ~129 in sRGB).
    let adobe_png = encode_png_rgba(2, 2, &raw, Some(adobe_icc));
    let adobe_out = raster_rgba_cover(&adobe_png, 2, ImageLimits::new()).unwrap();
    assert_ne!(adobe_out, raw);
    assert_eq!(&adobe_out[0..4], &[224, 121, 53, 255]);
    let neutral = &adobe_out[8..12];
    assert_eq!(neutral[0], neutral[1]);
    assert_eq!(neutral[1], neutral[2]);
    assert_eq!(neutral[3], 255);
    assert!((128..=130).contains(&neutral[0]), "unexpected Adobe RGB neutral: {neutral:?}");
}

#[test]
fn six_by_four_png_center_crop_preserves_exact_centered_columns() {
    // 6x4 PNG: col 0 black, cols 1..3 red, cols 3..5 green, col 5 white.
    // Exact center crop is cols 1..5 (4x4); downsampled to 2x2, left col must be pure red and
    // right col must be pure green with zero contamination from outer black/white cols 0 and 5.
    let mut pixels = Vec::with_capacity(6 * 4 * 4);
    for _y in 0..4 {
        for x in 0..6 {
            let p = match x {
                0 => [0, 0, 0, 255],
                1 | 2 => [255, 0, 0, 255],
                3 | 4 => [0, 255, 0, 255],
                _ => [255, 255, 255, 255],
            };
            pixels.extend_from_slice(&p);
        }
    }
    let png = encode_png_rgba(6, 4, &pixels, None);
    let out = raster_rgba_cover(&png, 2, ImageLimits::new()).unwrap();
    assert_eq!(pixel_at(&out, 2, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&out, 2, 1, 0), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&out, 2, 0, 1), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&out, 2, 1, 1), [0, 255, 0, 255]);

    // Same 3:2 geometry at 600x400 forced onto the row-streamed PNG path (full 960 KiB > 256 KiB
    // max_alloc) must also sample the exact centered columns 100..500 with zero outer bleed.
    let streamed_png = encode_fast_rgb_png(600, 400, |_y| {
        let mut row = Vec::with_capacity(600 * 3);
        for x in 0..600 {
            let p = if x < 100 {
                [0, 0, 0]
            } else if x < 300 {
                [255, 0, 0]
            } else if x < 500 {
                [0, 255, 0]
            } else {
                [255, 255, 255]
            };
            row.extend_from_slice(&p);
        }
        row
    });
    let streamed_limits = ImageLimits::new()
        .with_max_source_side(600)
        .with_max_source_pixels(600 * 400)
        .with_max_alloc(256 * 1024);
    let streamed_out = raster_rgba_cover(&streamed_png, 2, streamed_limits).unwrap();
    assert_eq!(pixel_at(&streamed_out, 2, 0, 0), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&streamed_out, 2, 1, 0), [0, 255, 0, 255]);
    assert_eq!(pixel_at(&streamed_out, 2, 0, 1), [255, 0, 0, 255]);
    assert_eq!(pixel_at(&streamed_out, 2, 1, 1), [0, 255, 0, 255]);
}

#[test]
fn ordinary_post_idat_png_and_animated_webp_and_apng_apply_exif_orientation_before_crop() {
    // 12x4 sensor: x in 4..8 is center square; top half red, bottom half blue.
    // Under Rotate90 (EXIF 6), upright center crop has BLUE on left and RED on right.
    let mut f0 = Vec::with_capacity(12 * 4 * 4);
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
            f0.extend_from_slice(&p);
        }
    }
    let f1: Vec<u8> = [0u8, 220, 0, 255].repeat(12 * 4);

    // 1. Ordinary (non-streamed) PNG with post-IDAT eXIf chunk.
    let post_idat_png = inject_png_chunk_before_iend(
        &encode_png_rgba(12, 4, &f0, None),
        b"eXIf",
        &tiff_exif_orientation(6),
    );
    let out_png = raster_rgba_cover(&post_idat_png, 4, ImageLimits::new()).unwrap();
    assert_eq!(pixel_at(&out_png, 4, 0, 0), [20, 40, 240, 255]);
    assert_eq!(pixel_at(&out_png, 4, 3, 0), [240, 20, 20, 255]);

    // 2. Animated APNG with post-IDAT eXIf chunk (frame 0 rotated, frame 1 ignored).
    let apng_exif = inject_png_chunk_before_iend(
        &encode_two_frame_apng(12, 4, &f0, &f1),
        b"eXIf",
        &tiff_exif_orientation(6),
    );
    let out_apng = raster_rgba_cover(&apng_exif, 4, ImageLimits::new()).unwrap();
    assert_eq!(pixel_at(&out_apng, 4, 0, 0), [20, 40, 240, 255]);
    assert_eq!(pixel_at(&out_apng, 4, 3, 0), [240, 20, 20, 255]);

    // 3. Animated WebP with EXIF chunk (frame 0 rotated, frame 1 ignored).
    let mut body = b"WEBP".to_vec();
    let mut vp8x = [0u8; 10];
    vp8x[0] = (1 << 4) | (1 << 3) | (1 << 1); // alpha + EXIF + anim
    let wm1 = 11u32.to_le_bytes();
    let hm1 = 3u32.to_le_bytes();
    vp8x[4..7].copy_from_slice(&wm1[..3]);
    vp8x[7..10].copy_from_slice(&hm1[..3]);
    push_riff_chunk(&mut body, b"VP8X", &vp8x);
    push_riff_chunk(&mut body, b"ANIM", &[0, 0, 0, 0, 0, 0]);
    for frame in [&f0, &f1] {
        let mut anmf = Vec::new();
        anmf.extend_from_slice(&[0; 6]);
        anmf.extend_from_slice(&wm1[..3]);
        anmf.extend_from_slice(&hm1[..3]);
        anmf.extend_from_slice(&100u32.to_le_bytes()[..3]);
        anmf.push(0x02);
        anmf.extend_from_slice(&encode_webp_vp8l_chunk(12, 4, frame));
        push_riff_chunk(&mut body, b"ANMF", &anmf);
    }
    push_riff_chunk(&mut body, b"EXIF", &tiff_exif_orientation(6));
    let mut anim_webp_exif = b"RIFF".to_vec();
    anim_webp_exif.extend_from_slice(&(body.len() as u32).to_le_bytes());
    anim_webp_exif.extend_from_slice(&body);
    let out_webp = raster_rgba_cover(&anim_webp_exif, 4, ImageLimits::new()).unwrap();
    assert_eq!(pixel_at(&out_webp, 4, 0, 0), [20, 40, 240, 255]);
    assert_eq!(pixel_at(&out_webp, 4, 3, 0), [240, 20, 20, 255]);
}

#[test]
fn straight_alpha_translucent_pixels_avoid_premultiply_quantization_and_haloing() {
    // 1:1 exact square preserves low-alpha straight RGB bit-for-bit (no Mip0 round-trip loss).
    let exact_src = vec![
        200, 100, 50, 1,
        255, 128, 64, 128,
        10, 20, 30, 0,
        255, 0, 0, 255,
    ];
    let exact_png = encode_png_rgba(2, 2, &exact_src, None);
    assert_eq!(raster_rgba_cover(&exact_png, 2, ImageLimits::new()).unwrap(), exact_src);

    // Upsample 2x2 -> 4x4 across opaque red adjacent to transparent black: no dark haloing.
    let halo_src = vec![
        255, 0, 0, 255, 0, 0, 0, 0,
        255, 0, 0, 255, 0, 0, 0, 0,
    ];
    let halo_png = encode_png_rgba(2, 2, &halo_src, None);
    let up = raster_rgba_cover(&halo_png, 4, ImageLimits::new()).unwrap();
    for x in 0..4 {
        let p = pixel_at(&up, 4, x, 1);
        if p[3] == 0 {
            assert_eq!(p, [0, 0, 0, 0]);
        } else {
            assert_eq!(p[0], 255, "red channel must not darken near transparent neighbor: {p:?}");
            assert_eq!(p[1], 0);
            assert_eq!(p[2], 0);
        }
    }

    // Downsample 2x2 -> 1x1 across opaque red + transparent black: pure red at ~50% alpha.
    let down = raster_rgba_cover(&halo_png, 1, ImageLimits::new()).unwrap();
    assert_eq!(down[0], 255);
    assert_eq!(down[1], 0);
    assert_eq!(down[2], 0);
    assert!((127..=128).contains(&down[3]), "expected ~50% alpha, got {:?}", down);
}

#[test]
fn rejects_invalid_empty_svg_ktx2_and_over_budget_inputs() {
    let valid_png = encode_png_rgba(8, 8, &[10, 20, 30, 255].repeat(64), None);

    assert!(raster_rgba_cover(&valid_png, 0, ImageLimits::new()).is_err());
    assert!(raster_rgba_cover(&[], 16, ImageLimits::new()).is_err());
    assert!(raster_rgba_cover(b"not a valid image", 16, ImageLimits::new()).is_err());

    // SVG and SVGZ (gzip magic) rejected before raster decoding.
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="red"/></svg>"#;
    assert!(raster_rgba_cover(svg, 8, ImageLimits::new()).is_err());
    assert!(raster_rgba_cover(&[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00], 8, ImageLimits::new()).is_err());

    // KTX2 magic rejected before raster decoding.
    let ktx2 = [0xab, b'K', b'T', b'X', b' ', b'2', b'0', 0xbb, b'\r', b'\n', 0x1a, b'\n'];
    assert!(raster_rgba_cover(&ktx2, 8, ImageLimits::new()).is_err());

    // Output budget checks: max_side, max_pixels, max_alloc.
    assert!(raster_rgba_cover(&valid_png, 16, ImageLimits::new().with_max_side(8)).is_err());
    assert!(raster_rgba_cover(&valid_png, 16, ImageLimits::new().with_max_pixels(100)).is_err());
    assert!(raster_rgba_cover(&valid_png, 16, ImageLimits::new().with_max_alloc(512)).is_err());

    // Source exceeds limits when max_source_* is not raised.
    let big_png = encode_png_rgba(64, 64, &[10, 20, 30, 255].repeat(64 * 64), None);
    assert!(raster_rgba_cover(&big_png, 8, ImageLimits::new().with_max_side(32)).is_err());
    assert!(raster_rgba_cover(&big_png, 8, ImageLimits::new().with_max_pixels(1024)).is_err());
}

#[test]
fn large_jpeg_dct_and_large_png_streamed_pre_scaled_cover_decodes() {
    // 1024x512 JPEG (short = 512 -> 1/8 DCT gives 128x64 >= 64) with EXIF Rotate90.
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
    // Tight output max_alloc (512 KiB) with raised max_source_alloc (2 MiB) decodes via rune-jpeg!
    let jpg_limits = ImageLimits::new()
        .with_max_side(64)
        .with_max_source_side(1024)
        .with_max_source_pixels(1024 * 512)
        .with_max_source_alloc(2 * 1024 * 1024)
        .with_max_alloc(512 * 1024);
    let jpg_cover = raster_rgba_cover(&big_jpg, 64, jpg_limits).unwrap();
    assert_eq!(jpg_cover.len(), 64 * 64 * 4);
    let jl = pixel_at(&jpg_cover, 64, 16, 32);
    let jr = pixel_at(&jpg_cover, 64, 48, 32);
    assert!(jl[2] > 200 && jl[0] < 60, "expected blue on left, got {jl:?}");
    assert!(jr[0] > 200 && jr[2] < 60, "expected red on right, got {jr:?}");

    // 512x256 PNG with post-IDAT eXIf Orientation = 6 streamed under tight max_alloc (256 KiB < 512 KiB full).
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
    let png_cover = raster_rgba_cover(&post_exif_png, 64, png_limits).unwrap();
    assert_eq!(png_cover.len(), 64 * 64 * 4);
    let pl = pixel_at(&png_cover, 64, 16, 32);
    let pr = pixel_at(&png_cover, 64, 48, 32);
    assert_eq!(pl, [20, 40, 240, 255]);
    assert_eq!(pr, [240, 20, 20, 255]);

    // >8192 px panorama PNG (9000x64) streams cleanly into a 32x32 cover when max_source_side is raised.
    let pano_png = encode_fast_rgb_png(9000, 64, |_y| {
        let mut row = Vec::with_capacity(9000 * 3);
        for x in 0..9000 {
            let p = if (4468..4532).contains(&x) { [15, 210, 90] } else { [200, 30, 30] };
            row.extend_from_slice(&p);
        }
        row
    });
    let pano_limits = ImageLimits::new().with_max_source_side(10_000);
    let pano_cover = raster_rgba_cover(&pano_png, 32, pano_limits).unwrap();
    assert_eq!(pano_cover.len(), 32 * 32 * 4);
    assert_eq!(pixel_at(&pano_cover, 32, 16, 16), [15, 210, 90, 255]);

    // ICNS container with embedded PNG decodes through the PNG cover path.
    let icon_png = encode_png_rgba(8, 8, &[33, 144, 210, 255].repeat(64), None);
    let chunk_size = (8 + icon_png.len()) as u32;
    let total_size = 8 + chunk_size;
    let mut icns = Vec::with_capacity(total_size as usize);
    icns.extend_from_slice(b"icns");
    icns.extend_from_slice(&total_size.to_be_bytes());
    icns.extend_from_slice(b"ic07");
    icns.extend_from_slice(&chunk_size.to_be_bytes());
    icns.extend_from_slice(&icon_png);
    let icns_cover = raster_rgba_cover(&icns, 4, ImageLimits::new()).unwrap();
    assert!(icns_cover.chunks_exact(4).all(|p| p == [33, 144, 210, 255]));
}

fn extract_png_idat_payload(png: &[u8]) -> Vec<u8> {
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let mut pos = 8usize;
    let mut idat = Vec::new();
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
        let kind = &png[pos + 4..pos + 8];
        if kind == b"IDAT" {
            idat.extend_from_slice(&png[pos + 8..pos + 8 + len]);
        }
        pos += 12 + len;
    }
    assert!(!idat.is_empty());
    idat
}

fn rebuild_png_with_idat_chunks(png: &[u8], chunks: &[&[u8]], include_iend: bool) -> Vec<u8> {
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let mut pos = 8usize;
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut wrote_idat = false;
    while pos + 12 <= png.len() {
        let len = u32::from_be_bytes(png[pos..pos + 4].try_into().unwrap()) as usize;
        let kind: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
        let body = &png[pos + 8..pos + 8 + len];
        pos += 12 + len;
        if &kind == b"IDAT" {
            if !wrote_idat {
                for chunk in chunks {
                    push_png_chunk(&mut out, b"IDAT", chunk);
                }
                wrote_idat = true;
            }
        } else if &kind == b"IEND" {
            if include_iend {
                push_png_chunk(&mut out, b"IEND", body);
            }
        } else {
            push_png_chunk(&mut out, &kind, body);
        }
    }
    assert!(wrote_idat);
    out
}

#[test]
fn streamed_portrait_png_rejects_corrupt_or_truncated_trailing_idat_and_missing_iend() {
    let cases = [
        (
            "400x600 tight max_alloc",
            400u32,
            600u32,
            64u32,
            ImageLimits::new()
                .with_max_side(64)
                .with_max_source_side(600)
                .with_max_source_pixels(400 * 600)
                .with_max_alloc(256 * 1024),
        ),
        ("64x2048 huge_shrink", 64u32, 2048u32, 16u32, ImageLimits::new()),
    ];

    let stored_opts = rune_codecs::png::EncodeOptions {
        compression: 0,
        filter: rune_codecs::png::FilterStrategy::None,
        ..rune_codecs::png::EncodeOptions::default()
    };

    for (label, w, h, px, limits) in cases {
        let mut raw = Vec::with_capacity(w as usize * h as usize * 3);
        for y in 0..h {
            for x in 0..w {
                let v = ((x.wrapping_mul(73) ^ y.wrapping_mul(151)) & 0xff) as u8;
                raw.extend_from_slice(&[v, v.wrapping_add(y as u8), (x ^ y) as u8]);
            }
        }
        let png = rune_codecs::png::encode_rgb8_with_options(w, h, &raw, &stored_opts).unwrap();
        let baseline = raster_rgba_cover(&png, px, limits).unwrap();
        assert_eq!(baseline.len(), (px * px * 4) as usize, "{label}: baseline");

        let idat = extract_png_idat_payload(&png);
        assert!(idat.len() >= w as usize * h as usize * 3, "{label}: stored IDAT length");

        let trunc_quarter =
            rebuild_png_with_idat_chunks(&png, &[&idat[..idat.len() * 3 / 4]], true);
        let trunc_trailer = rebuild_png_with_idat_chunks(&png, &[&idat[..idat.len() - 4]], true);

        let mut bad_quarter_payload = idat.clone();
        let quarter_idx = idat.len() - idat.len() / 8;
        bad_quarter_payload[quarter_idx] ^= 0xff;
        let bad_quarter = rebuild_png_with_idat_chunks(&png, &[&bad_quarter_payload], true);

        let mut bad_adler_payload = idat.clone();
        *bad_adler_payload.last_mut().unwrap() ^= 0xff;
        let bad_adler = rebuild_png_with_idat_chunks(&png, &[&bad_adler_payload], true);

        // Split into 16 IDAT chunks so the corrupt CRC lands strictly below the cropped square.
        let parts: Vec<&[u8]> = idat.chunks(idat.len().div_ceil(16)).collect();
        let mut bad_tail_crc = rebuild_png_with_idat_chunks(&png, &parts, true);
        assert_eq!(&bad_tail_crc[bad_tail_crc.len() - 8..bad_tail_crc.len() - 4], b"IEND");
        let crc_idx = bad_tail_crc.len() - 13;
        bad_tail_crc[crc_idx] ^= 0xff;

        let missing_iend = &png[..png.len() - 12];
        let trunc_raw = &png[..png.len() - 12 - idat.len() / 4];

        for (kind, bytes) in [
            ("truncated bottom IDAT quarter", trunc_quarter.as_slice()),
            ("truncated zlib trailer", trunc_trailer.as_slice()),
            ("corrupt bottom IDAT quarter payload", bad_quarter.as_slice()),
            ("corrupt zlib Adler-32 trailer", bad_adler.as_slice()),
            ("corrupt trailing IDAT chunk CRC", bad_tail_crc.as_slice()),
            ("missing IEND", missing_iend),
            ("truncated raw PNG", trunc_raw),
        ] {
            assert!(
                raster_rgba_cover(bytes, px, limits).is_err(),
                "{label}: expected error for {kind}"
            );
        }
    }
}

#[test]
fn streamed_wide_gamut_png_cover_matches_unstreamed_bit_exact() {
    let (w, h, px) = (600u32, 400u32, 100u32);
    let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
    let mut rgb = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h {
        for x in 0..w {
            let p = if (x + y) % 2 == 0 { [255u8, 0, 0, 255] } else { [0, 180, 180, 255] };
            rgba.extend_from_slice(&p);
            rgb.extend_from_slice(&p[..3]);
        }
    }

    let fast_opts = rune_codecs::png::EncodeOptions {
        compression: 1,
        filter: rune_codecs::png::FilterStrategy::None,
        ..rune_codecs::png::EncodeOptions::default()
    };
    let p3_icc = crate::test_fixtures::icc_display_p3();
    let p3_icc_opts =
        rune_codecs::png::EncodeOptions { iccp: Some(("ICC", &p3_icc)), ..fast_opts };

    let base_rgba = rune_codecs::png::encode_rgba8_with_options(w, h, &rgba, &fast_opts).unwrap();
    let base_rgb = rune_codecs::png::encode_rgb8_with_options(w, h, &rgb, &fast_opts).unwrap();

    // 600x400x4 = 960 KiB > 256 KiB forces `decode_png_for_cover`; default limits stay unstreamed.
    let streamed_limits = ImageLimits::new()
        .with_max_side(px)
        .with_max_source_side(w)
        .with_max_source_pixels(u64::from(w) * u64::from(h))
        .with_max_alloc(256 * 1024);
    let unstreamed_limits = ImageLimits::new();

    let untagged = raster_rgba_cover(&base_rgba, px, unstreamed_limits).unwrap();
    let mut p3_post = untagged.clone();
    crate::mips::convert_straight_p3_to_srgb(&mut p3_post);
    let mut bt2020_post = untagged.clone();
    crate::mips::convert_straight_bt2020_to_srgb(&mut bt2020_post);

    let variants = [
        ("rgba cICP Display P3", inject_png_chunk_after_ihdr(&base_rgba, b"cICP", &[12, 13, 0, 1]), &p3_post),
        ("rgba iCCP Display P3", rune_codecs::png::encode_rgba8_with_options(w, h, &rgba, &p3_icc_opts).unwrap(), &p3_post),
        ("rgba cICP BT.2020", inject_png_chunk_after_ihdr(&base_rgba, b"cICP", &[9, 13, 0, 1]), &bt2020_post),
        ("rgb cICP Display P3", inject_png_chunk_after_ihdr(&base_rgb, b"cICP", &[12, 13, 0, 1]), &p3_post),
        ("rgb iCCP Display P3", rune_codecs::png::encode_rgb8_with_options(w, h, &rgb, &p3_icc_opts).unwrap(), &p3_post),
        ("rgb cICP BT.2020", inject_png_chunk_after_ihdr(&base_rgb, b"cICP", &[9, 13, 0, 1]), &bt2020_post),
    ];

    for (label, png, post_downsample_conv) in variants {
        let streamed = raster_rgba_cover(&png, px, streamed_limits).unwrap();
        let unstreamed = raster_rgba_cover(&png, px, unstreamed_limits).unwrap();
        assert_eq!(streamed.len(), (px * px * 4) as usize, "{label}: length");
        assert_eq!(streamed, unstreamed, "{label}: streamed must match unstreamed bit-for-bit");
        assert_ne!(streamed, untagged, "{label}: expected wide-gamut conversion");
        assert_ne!(
            streamed, *post_downsample_conv,
            "{label}: gamut conversion must happen before downsampling"
        );
    }
}