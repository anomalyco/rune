use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use super::{MAX_EXIF_IFD_ENTRIES, MAX_ORIENTATION_SCAN_ITEMS};
use crate::{ImageLimits, RasterFormat, RasterInfo, probe_raster, probe_raster_with_format};

fn png_header(w: u32, h: u32) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(b"IHDR");
    out.extend_from_slice(&w.to_be_bytes());
    out.extend_from_slice(&h.to_be_bytes());
    out.extend_from_slice(&[8, 6, 0, 0, 0]);
    out
}

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out.extend_from_slice(&[0, 0, 0, 0]); // CRC is not verified by bounded header probing
}

fn png_with_chunks(w: u32, h: u32, extra: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    for (kind, body) in extra {
        push_png_chunk(&mut out, kind, body);
    }
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn tiff_exif_orientation(orient: u16, little_endian: bool) -> Vec<u8> {
    let mut tiff = Vec::new();
    if little_endian {
        tiff.extend_from_slice(b"II*\0");
        tiff.extend_from_slice(&8u32.to_le_bytes());
        tiff.extend_from_slice(&1u16.to_le_bytes());
        tiff.extend_from_slice(&0x0112u16.to_le_bytes());
        tiff.extend_from_slice(&3u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&orient.to_le_bytes());
        tiff.extend_from_slice(&0u16.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
    } else {
        tiff.extend_from_slice(b"MM\0*");
        tiff.extend_from_slice(&8u32.to_be_bytes());
        tiff.extend_from_slice(&1u16.to_be_bytes());
        tiff.extend_from_slice(&0x0112u16.to_be_bytes());
        tiff.extend_from_slice(&3u16.to_be_bytes());
        tiff.extend_from_slice(&1u32.to_be_bytes());
        tiff.extend_from_slice(&orient.to_be_bytes());
        tiff.extend_from_slice(&0u16.to_be_bytes());
        tiff.extend_from_slice(&0u32.to_be_bytes());
    }
    tiff
}

fn push_jpeg_segment(out: &mut Vec<u8>, marker: u8, payload: &[u8]) {
    let len = (payload.len() + 2) as u16;
    out.extend_from_slice(&[0xff, marker]);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(payload);
}

fn jpeg_sof(marker: u8, w: u16, h: u16) -> Vec<u8> {
    let mut sof = vec![8u8];
    sof.extend_from_slice(&h.to_be_bytes());
    sof.extend_from_slice(&w.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]);
    let mut out = vec![0xff, 0xd8];
    push_jpeg_segment(&mut out, marker, &sof);
    // Corrupt entropy stream after SOS; probing must never decode pixel data.
    out.extend_from_slice(&[0xff, 0xda, 0x00, 0x04, 0x00, 0x00, 0xde, 0xad, 0xbe, 0xef]);
    out
}

fn jpeg_with_exif(w: u16, h: u16, orient: u16, little_endian: bool) -> Vec<u8> {
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff_exif_orientation(orient, little_endian));
    let mut out = vec![0xff, 0xd8];
    push_jpeg_segment(&mut out, 0xe1, &app1);
    let mut sof = vec![8u8];
    sof.extend_from_slice(&h.to_be_bytes());
    sof.extend_from_slice(&w.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]);
    push_jpeg_segment(&mut out, 0xc0, &sof);
    out.extend_from_slice(&[0xff, 0xd9]);
    out
}

fn riff_webp(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for (fourcc, payload) in chunks {
        body.extend_from_slice(*fourcc);
        body.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        body.extend_from_slice(payload);
        if payload.len() & 1 != 0 {
            body.push(0);
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn webp_vp8_payload(w: u16, h: u16) -> Vec<u8> {
    let mut p = vec![0x10, 0x00, 0x00, 0x9d, 0x01, 0x2a];
    p.extend_from_slice(&(w & 0x3fff).to_le_bytes());
    p.extend_from_slice(&(h & 0x3fff).to_le_bytes());
    p
}

fn webp_vp8l_payload(w: u32, h: u32) -> Vec<u8> {
    let bits = ((w - 1) & 0x3fff) | (((h - 1) & 0x3fff) << 14);
    let mut p = vec![0x2f];
    p.extend_from_slice(&bits.to_le_bytes());
    p
}

fn webp_vp8x_payload(flags: u8, w: u32, h: u32) -> Vec<u8> {
    let wm1 = w - 1;
    let hm1 = h - 1;
    vec![
        flags,
        0,
        0,
        0,
        (wm1 & 0xff) as u8,
        ((wm1 >> 8) & 0xff) as u8,
        ((wm1 >> 16) & 0xff) as u8,
        (hm1 & 0xff) as u8,
        ((hm1 >> 8) & 0xff) as u8,
        ((hm1 >> 16) & 0xff) as u8,
    ]
}

fn gif_header(version: &[u8; 6], w: u16, h: u16) -> Vec<u8> {
    let mut out = version.to_vec();
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out
}

fn bmp_info_dib(w: i32, h: i32) -> Vec<u8> {
    let mut dib = vec![0u8; 40];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&w.to_le_bytes());
    dib[8..12].copy_from_slice(&h.to_le_bytes());
    dib
}

fn bmp_info(w: i32, h: i32) -> Vec<u8> {
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&[0u8; 12]);
    out.extend_from_slice(&bmp_info_dib(w, h));
    out
}

fn bmp_core(w: u16, h: u16) -> Vec<u8> {
    let mut out = b"BM".to_vec();
    out.extend_from_slice(&[0u8; 12]);
    out.extend_from_slice(&12u32.to_le_bytes());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(&[1, 0, 24, 0]);
    out
}

fn ico_with_payloads(payloads: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&(payloads.len() as u16).to_le_bytes());
    let mut offset = 6 + payloads.len() * 16;
    for p in payloads {
        out.extend_from_slice(&[0, 0, 0, 0, 1, 0, 32, 0]);
        out.extend_from_slice(&(p.len() as u32).to_le_bytes());
        out.extend_from_slice(&(offset as u32).to_le_bytes());
        offset += p.len();
    }
    for p in payloads {
        out.extend_from_slice(p);
    }
    out
}

fn bmff_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    out
}

fn full_box(kind: &[u8; 4], version: u8, payload: &[u8]) -> Vec<u8> {
    let mut body = vec![version, 0, 0, 0];
    body.extend_from_slice(payload);
    bmff_box(kind, &body)
}

fn av1_reduced_seq_hdr(w: u32, h: u32) -> Vec<u8> {
    let mut bits = Vec::new();
    let mut push = |val: u32, n: u8| {
        for i in (0..n).rev() {
            bits.push(((val >> i) & 1) as u8);
        }
    };
    push(0, 3); // seq_profile = 0
    push(1, 1); // still_picture = 1
    push(1, 1); // reduced_still_picture_header = 1
    push(0, 5); // seq_level_idx[0]
    let w_bits = (32 - (w - 1).leading_zeros()).clamp(1, 16) as u8;
    let h_bits = (32 - (h - 1).leading_zeros()).clamp(1, 16) as u8;
    push(u32::from(w_bits - 1), 4);
    push(u32::from(h_bits - 1), 4);
    push(w - 1, w_bits);
    push(h - 1, h_bits);
    push(0, 6); // superblock..restoration
    push(0, 1); // high_bitdepth = 0
    push(0, 1); // mono_chrome = 0
    push(0, 1); // color_description_present_flag = 0
    push(0, 1); // color_range = 0
    push(0, 2); // chroma_sample_position = 0
    push(0, 1); // separate_uv_delta_q = 0
    push(0, 1); // film_grain_params_present = 0
    push(1, 1); // trailing bit
    let mut payload = vec![0u8; bits.len().div_ceil(8)];
    for (i, &bit) in bits.iter().enumerate() {
        payload[i / 8] |= bit << (7 - (i % 8));
    }
    let mut obu = vec![(1u8 << 3) | 0x02, payload.len() as u8];
    obu.extend_from_slice(&payload);
    obu
}

fn minimal_avif_still(w: u32, h: u32) -> Vec<u8> {
    let av1 = av1_reduced_seq_hdr(w, h);
    let mut ftyp_body = b"avif".to_vec();
    ftyp_body.extend_from_slice(b"\0\0\0\0mif1avif");
    let ftyp = bmff_box(b"ftyp", &ftyp_body);
    let pitm = full_box(b"pitm", 0, &1u16.to_be_bytes());
    let mut ispe_body = Vec::with_capacity(8);
    ispe_body.extend_from_slice(&w.to_be_bytes());
    ispe_body.extend_from_slice(&h.to_be_bytes());
    let ipco = bmff_box(b"ipco", &full_box(b"ispe", 0, &ispe_body));
    let mut ipma_body = Vec::new();
    ipma_body.extend_from_slice(&1u32.to_be_bytes());
    ipma_body.extend_from_slice(&1u16.to_be_bytes());
    ipma_body.extend_from_slice(&[1, 1]);
    let ipma = full_box(b"ipma", 0, &ipma_body);
    let iprp = bmff_box(b"iprp", &[ipco, ipma].concat());
    let build_iloc = |offset: u32| {
        let mut d = vec![0x44, 0x00];
        d.extend_from_slice(&1u16.to_be_bytes()); // item_count
        d.extend_from_slice(&1u16.to_be_bytes()); // item_id
        d.extend_from_slice(&0u16.to_be_bytes()); // data_reference_index
        d.extend_from_slice(&1u16.to_be_bytes()); // extent_count
        d.extend_from_slice(&offset.to_be_bytes());
        d.extend_from_slice(&(av1.len() as u32).to_be_bytes());
        full_box(b"iloc", 0, &d)
    };
    let placeholder_meta = full_box(b"meta", 0, &[pitm.clone(), iprp.clone(), build_iloc(0)].concat());
    let mdat_offset = (ftyp.len() + placeholder_meta.len() + 8) as u32;
    let meta = full_box(b"meta", 0, &[pitm, iprp, build_iloc(mdat_offset)].concat());
    let mdat = bmff_box(b"mdat", &av1);
    [ftyp, meta, mdat].concat()
}

fn jxl_codestream(w: u32, h: u32) -> Vec<u8> {
    let mut bits = Vec::new();
    let mut push = |val: u32, n: usize| {
        for i in 0..n {
            bits.push(((val >> i) & 1) as u8);
        }
    };
    push(0, 1); // small = false
    push(1, 2); // ysize selector: 13 bits
    push(h - 1, 13);
    push(0, 3); // ratio = 0 (explicit xsize)
    push(1, 2); // xsize selector: 13 bits
    push(w - 1, 13);
    let mut out = vec![0xff, 0x0a];
    out.resize(2 + bits.len().div_ceil(8), 0);
    for (i, &bit) in bits.iter().enumerate() {
        out[2 + i / 8] |= bit << (i % 8);
    }
    out
}

#[test]
fn png_probe_reads_encoded_and_upright_dimensions_with_pre_and_post_idat_exif() {
    let minimal = png_header(320, 180);
    assert_eq!(
        probe_raster(&minimal, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [320, 180], upright_size: Some([320, 180]) }),
    );

    // Pre-IDAT little-endian eXIf across all 8 orientations, with corrupt IDAT bytes (never decoded).
    for orient in 1u16..=8 {
        let exif = tiff_exif_orientation(orient, true);
        let png = png_with_chunks(400, 200, &[(b"eXIf", &exif), (b"IDAT", &[0xde, 0xad, 0xbe, 0xef])]);
        let expected_upright = if orient >= 5 { [200, 400] } else { [400, 200] };
        assert_eq!(
            probe_raster(&png, ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [400, 200], upright_size: Some(expected_upright) }),
            "PNG pre-IDAT orientation {orient}",
        );
    }

    // Post-IDAT big-endian eXIf with quarter-turn orientations (6 and 8) swaps upright_size.
    for orient in [6u16, 8u16] {
        let exif = tiff_exif_orientation(orient, false);
        let png = png_with_chunks(400, 200, &[(b"IDAT", &[0x01, 0x02, 0x03]), (b"eXIf", &exif)]);
        assert_eq!(
            probe_raster(&png, ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [400, 200], upright_size: Some([200, 400]) }),
        );
    }

    // Malformed eXIf falls back to unchanged orientation (matching decoder's NoTransforms fallback).
    let bad_exif = png_with_chunks(400, 200, &[(b"eXIf", b"not-tiff")]);
    assert_eq!(
        probe_raster(&bad_exif, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [400, 200], upright_size: Some([400, 200]) }),
    );
}

#[test]
fn jpeg_probe_reads_dimensions_and_exif_orientation_without_decoding_entropy() {
    for marker in [0xc0u8, 0xc2] {
        let jpg = jpeg_sof(marker, 640, 480);
        assert_eq!(
            probe_raster(&jpg, ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [640, 480], upright_size: Some([640, 480]) }),
        );
    }

    // Both Intel (II) and Motorola (MM) EXIF byte orders across orientations 1..=8.
    for little_endian in [true, false] {
        for orient in 1u16..=8 {
            let jpg = jpeg_with_exif(640, 480, orient, little_endian);
            let expected_upright = if orient >= 5 { [480, 640] } else { [640, 480] };
            assert_eq!(
                probe_raster(&jpg, ImageLimits::new()),
                Ok(RasterInfo { encoded_size: [640, 480], upright_size: Some(expected_upright) }),
                "JPEG orient={orient} le={little_endian}",
            );
        }
    }

    // Non-EXIF APP1 (XMP) before EXIF APP1 is skipped; post-SOF EXIF APP1 before SOS is still read.
    let mut jpg = vec![0xff, 0xd8];
    push_jpeg_segment(&mut jpg, 0xe1, b"http://ns.adobe.com/xap/1.0/\0<x:xmpmeta/>");
    let mut sof = vec![8u8];
    sof.extend_from_slice(&300u16.to_be_bytes());
    sof.extend_from_slice(&500u16.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]);
    push_jpeg_segment(&mut jpg, 0xc0, &sof);
    let mut exif_app1 = b"Exif\0\0".to_vec();
    exif_app1.extend_from_slice(&tiff_exif_orientation(8, false));
    push_jpeg_segment(&mut jpg, 0xe1, &exif_app1);
    jpg.extend_from_slice(&[0xff, 0xda, 0x00, 0x04, 0x00, 0x00, 0xff, 0x00]);
    assert_eq!(
        probe_raster(&jpg, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [500, 300], upright_size: Some([300, 500]) }),
    );
}

#[test]
fn webp_probe_supports_vp8_vp8l_and_vp8x_with_optional_exif() {
    let vp8 = riff_webp(&[(b"VP8 ", &webp_vp8_payload(300, 200))]);
    assert_eq!(
        probe_raster(&vp8, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [300, 200], upright_size: Some([300, 200]) }),
    );

    let vp8l = riff_webp(&[(b"VP8L", &webp_vp8l_payload(300, 200))]);
    assert_eq!(
        probe_raster(&vp8l, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [300, 200], upright_size: Some([300, 200]) }),
    );

    // VP8X still without EXIF.
    let vp8x_plain = riff_webp(&[
        (b"VP8X", &webp_vp8x_payload(0x00, 300, 200)),
        (b"VP8L", &webp_vp8l_payload(300, 200)),
    ]);
    assert_eq!(
        probe_raster(&vp8x_plain, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [300, 200], upright_size: Some([300, 200]) }),
    );

    // VP8X still with EXIF Rotate90 (raw TIFF) and Rotate270 (Exif\0\0 prefix).
    let raw_exif = tiff_exif_orientation(6, true);
    let vp8x_rot = riff_webp(&[
        (b"VP8X", &webp_vp8x_payload(0x08, 300, 200)),
        (b"VP8L", &webp_vp8l_payload(300, 200)),
        (b"EXIF", &raw_exif),
    ]);
    assert_eq!(
        probe_raster(&vp8x_rot, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [300, 200], upright_size: Some([200, 300]) }),
    );

    let mut prefixed_exif = b"Exif\0\0".to_vec();
    prefixed_exif.extend_from_slice(&tiff_exif_orientation(8, false));
    let vp8x_prefixed = riff_webp(&[
        (b"VP8X", &webp_vp8x_payload(0x08, 300, 200)),
        (b"EXIF", &prefixed_exif),
    ]);
    assert_eq!(
        probe_raster(&vp8x_prefixed, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [300, 200], upright_size: Some([200, 300]) }),
    );

    // VP8X declares EXIF flag, but trailing EXIF chunk is absent (prefix-only buffer) -> upright_size None.
    let vp8x_missing_exif = riff_webp(&[(b"VP8X", &webp_vp8x_payload(0x08, 300, 200))]);
    assert_eq!(
        probe_raster(&vp8x_missing_exif, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [300, 200], upright_size: None }),
    );

    // VP8X animated without EXIF vs animated with EXIF flag.
    let vp8x_anim = riff_webp(&[(b"VP8X", &webp_vp8x_payload(0x02, 300, 200))]);
    assert_eq!(
        probe_raster(&vp8x_anim, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [300, 200], upright_size: Some([300, 200]) }),
    );
    let vp8x_anim_exif = riff_webp(&[(b"VP8X", &webp_vp8x_payload(0x0a, 300, 200))]);
    assert_eq!(
        probe_raster(&vp8x_anim_exif, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [300, 200], upright_size: None }),
    );
}

#[test]
fn gif_bmp_ico_avif_and_jxl_probe_metadata() {
    for ver in [b"GIF87a", b"GIF89a"] {
        assert_eq!(
            probe_raster(&gif_header(ver, 120, 80), ImageLimits::new()),
            Ok(RasterInfo { encoded_size: [120, 80], upright_size: Some([120, 80]) }),
        );
    }

    assert_eq!(
        probe_raster(&bmp_info(120, 80), ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [120, 80], upright_size: Some([120, 80]) }),
    );
    assert_eq!(
        probe_raster(&bmp_info(120, -80), ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [120, 80], upright_size: Some([120, 80]) }),
    );
    assert_eq!(
        probe_raster(&bmp_core(120, 80), ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [120, 80], upright_size: Some([120, 80]) }),
    );

    let ico = ico_with_payloads(&[&bmp_info_dib(16, 32), &png_header(64, 32)]);
    assert_eq!(
        probe_raster(&ico, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [64, 32], upright_size: Some([64, 32]) }),
    );

    // AVIF stills report upright_size from primary-item irot/imir; JPEG XL omits upright_size.
    let avif = minimal_avif_still(320, 180);
    assert_eq!(
        probe_raster(&avif, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [320, 180], upright_size: Some([320, 180]) }),
    );
    let jxl = jxl_codestream(320, 180);
    assert_eq!(
        probe_raster(&jxl, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [320, 180], upright_size: None }),
    );
}

#[test]
fn limits_enforce_side_pixels_alloc_and_source_overrides_on_encoded_dimensions() {
    let exact = ImageLimits::new()
        .with_max_side(64)
        .with_max_pixels(64 * 32)
        .with_max_alloc(64 * 32 * 4);
    let tight_side = ImageLimits::new().with_max_side(63);
    let tight_pixels = ImageLimits::new().with_max_pixels(64 * 32 - 1);
    let tight_alloc = ImageLimits::new().with_max_alloc(64 * 32 * 4 - 1);

    let cases: &[(&str, Vec<u8>)] = &[
        ("PNG", png_header(64, 32)),
        ("JPEG rotated", jpeg_with_exif(64, 32, 6, true)),
        ("WebP", riff_webp(&[(b"VP8L", &webp_vp8l_payload(64, 32))])),
        ("GIF", gif_header(b"GIF89a", 64, 32)),
        ("BMP", bmp_info(64, 32)),
    ];
    for (name, bytes) in cases {
        assert!(probe_raster(bytes, exact).is_ok(), "{name} should pass exact budget");
        assert!(probe_raster(bytes, tight_side).is_err(), "{name} should fail max_side");
        assert!(probe_raster(bytes, tight_pixels).is_err(), "{name} should fail max_pixels");
        assert!(probe_raster(bytes, tight_alloc).is_err(), "{name} should fail max_alloc");
    }

    // Zero budgets reject even 1x1.
    let tiny = png_header(1, 1);
    assert!(probe_raster(&tiny, ImageLimits::new().with_max_side(0)).is_err());
    assert!(probe_raster(&tiny, ImageLimits::new().with_max_pixels(0)).is_err());
    assert!(probe_raster(&tiny, ImageLimits::new().with_max_alloc(3)).is_err());

    // Opt-in source limits allow probing >8192 panoramas and >256 MiB streaming rasters.
    let pano = png_header(12_000, 2_000);
    assert!(probe_raster(&pano, ImageLimits::new()).is_err());
    let pano_limits = ImageLimits::new().with_max_side(512).with_max_source_side(16_384);
    assert_eq!(
        probe_raster(&pano, pano_limits),
        Ok(RasterInfo { encoded_size: [12_000, 2_000], upright_size: Some([12_000, 2_000]) }),
    );

    let huge = jpeg_with_exif(9_000, 8_000, 6, true);
    assert!(probe_raster(&huge, ImageLimits::new().with_max_source_side(16_384)).is_err());
    let streaming_limits = ImageLimits::new()
        .with_max_source_side(16_384)
        .with_max_source_pixels(80_000_000);
    assert_eq!(
        probe_raster(&huge, streaming_limits),
        Ok(RasterInfo { encoded_size: [9_000, 8_000], upright_size: Some([8_000, 9_000]) }),
    );
    assert!(probe_raster(&png_header(10_000, 9_000), streaming_limits).is_err());

    // Tightened max_alloc stays enforced unless raised via with_max_source_alloc.
    let sq = bmp_info(64, 64);
    let tight = ImageLimits::new().with_max_alloc(4096);
    assert!(probe_raster(&sq, tight).is_err());
    assert_eq!(
        probe_raster(&sq, tight.with_max_source_alloc(64 * 64 * 4)),
        Ok(RasterInfo { encoded_size: [64, 64], upright_size: Some([64, 64]) }),
    );
    assert!(probe_raster(&bmp_info(64, 65), tight.with_max_source_alloc(64 * 64 * 4)).is_err());
}

#[test]
fn malformed_truncated_zero_sized_and_unsupported_headers_error() {
    let lim = ImageLimits::new();
    let bad_inputs: &[(&str, &[u8])] = &[
        ("empty", b""),
        ("random", b"hello world"),
        ("svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#),
        ("svgz", b"\x1f\x8b\x08\x00\x00\x00\x00\x00"),
        ("truncated png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00"),
        ("truncated jpeg", &[0xff, 0xd8, 0xff, 0xd9]),
        ("jpeg sos before sof", &[0xff, 0xd8, 0xff, 0xda, 0x00, 0x02]),
        ("truncated webp", b"RIFF\x04\x00\x00\x00WEBP"),
        ("truncated gif", b"GIF89a\x01\x00"),
        ("truncated bmp", b"BM\x00\x00\x00\x00"),
        ("empty ico", &[0, 0, 1, 0, 0, 0]),
    ];
    for (name, bytes) in bad_inputs {
        assert!(probe_raster(bytes, lim).is_err(), "{name} must error");
    }

    assert!(probe_raster(&png_header(0, 10), lim).is_err());
    assert!(probe_raster(&png_header(10, 0), lim).is_err());
    assert!(probe_raster(&jpeg_sof(0xc0, 0, 10), lim).is_err());
    assert!(probe_raster(&gif_header(b"GIF89a", 10, 0), lim).is_err());
    assert!(probe_raster(&bmp_info(0, 10), lim).is_err());
    assert!(probe_raster(&bmp_info(-10, 10), lim).is_err());
    assert!(probe_raster(&bmp_info(10, 0), lim).is_err());
}

#[test]
fn bounded_scans_return_unknown_upright_size_on_hostile_metadata() {
    // Excessive PNG chunks before IEND hit the scan ceiling and omit upright_size.
    let mut many_png = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&100u32.to_be_bytes());
    ihdr.extend_from_slice(&50u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    push_png_chunk(&mut many_png, b"IHDR", &ihdr);
    for _ in 0..MAX_ORIENTATION_SCAN_ITEMS {
        push_png_chunk(&mut many_png, b"tEXt", &[]);
    }
    push_png_chunk(&mut many_png, b"IEND", &[]);
    assert_eq!(
        probe_raster(&many_png, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [100, 50], upright_size: None }),
    );

    // Excessive IFD0 entries in EXIF hit MAX_EXIF_IFD_ENTRIES and omit upright_size.
    let excess_count = (MAX_EXIF_IFD_ENTRIES + 1) as u16;
    let mut tiff = b"II*\0".to_vec();
    tiff.extend_from_slice(&8u32.to_le_bytes());
    tiff.extend_from_slice(&excess_count.to_le_bytes());
    for _ in 0..excess_count {
        tiff.extend_from_slice(&0x010fu16.to_le_bytes()); // Make (not Orientation)
        tiff.extend_from_slice(&2u16.to_le_bytes());
        tiff.extend_from_slice(&1u32.to_le_bytes());
        tiff.extend_from_slice(&0u32.to_le_bytes());
    }
    let mut app1 = b"Exif\0\0".to_vec();
    app1.extend_from_slice(&tiff);
    let mut jpg = vec![0xff, 0xd8];
    push_jpeg_segment(&mut jpg, 0xe1, &app1);
    let mut sof = vec![8u8];
    sof.extend_from_slice(&50u16.to_be_bytes());
    sof.extend_from_slice(&100u16.to_be_bytes());
    sof.extend_from_slice(&[1, 1, 0x11, 0]);
    push_jpeg_segment(&mut jpg, 0xc0, &sof);
    jpg.extend_from_slice(&[0xff, 0xd9]);
    assert_eq!(
        probe_raster(&jpg, ImageLimits::new()),
        Ok(RasterInfo { encoded_size: [100, 50], upright_size: None }),
    );

    // RasterInfo implements Copy, Clone, Debug, PartialEq, Eq, Hash.
    let info = RasterInfo { encoded_size: [100, 50], upright_size: Some([50, 100]) };
    let copy = info;
    assert_eq!(info, copy);
    assert!(!format!("{info:?}").is_empty());
    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    info.hash(&mut h1);
    copy.hash(&mut h2);
    assert_eq!(h1.finish(), h2.finish());
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[test]
fn probe_matches_decoded_upright_size_and_never_mutates_image_cache() {
    use std::io::Cursor;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::ImageCache;

    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    fn inject_png_exif(png: &[u8], orient: u16) -> Vec<u8> {
        let tiff = tiff_exif_orientation(orient, false);
        let mut crc_in = b"eXIf".to_vec();
        crc_in.extend_from_slice(&tiff);
        let crc = crc32_ieee(&crc_in);
        let mut out = Vec::with_capacity(png.len() + 12 + tiff.len());
        out.extend_from_slice(&png[..33]);
        out.extend_from_slice(&(tiff.len() as u32).to_be_bytes());
        out.extend_from_slice(b"eXIf");
        out.extend_from_slice(&tiff);
        out.extend_from_slice(&crc.to_be_bytes());
        out.extend_from_slice(&png[33..]);
        out
    }

    fn inject_jpeg_exif(jpeg: &[u8], orient: u16) -> Vec<u8> {
        let mut payload = b"Exif\0\0".to_vec();
        payload.extend_from_slice(&tiff_exif_orientation(orient, true));
        let mut out = Vec::with_capacity(jpeg.len() + payload.len() + 4);
        out.extend_from_slice(&jpeg[..2]);
        push_jpeg_segment(&mut out, 0xe1, &payload);
        out.extend_from_slice(&jpeg[2..]);
        out
    }

    let rgba = image::RgbaImage::from_pixel(24, 12, image::Rgba([20, 80, 140, 255]));
    let rgb = image::RgbImage::from_pixel(24, 12, image::Rgb([20, 80, 140]));

    let mut samples: Vec<(&str, Vec<u8>, [u32; 2], [u32; 2], RasterFormat)> = Vec::new();
    for (name, fmt, raster_fmt) in [
        ("PNG", image::ImageFormat::Png, RasterFormat::Png),
        ("GIF", image::ImageFormat::Gif, RasterFormat::Gif),
        ("WebP", image::ImageFormat::WebP, RasterFormat::Webp),
        ("BMP", image::ImageFormat::Bmp, RasterFormat::Bmp),
        ("ICO", image::ImageFormat::Ico, RasterFormat::Ico),
    ] {
        let mut buf = Cursor::new(Vec::new());
        rgba.write_to(&mut buf, fmt).unwrap();
        let bytes = buf.into_inner();
        if name == "PNG" {
            samples.push(("PNG rot90", inject_png_exif(&bytes, 6), [24, 12], [12, 24], RasterFormat::Png));
            samples.push(("PNG rot270", inject_png_exif(&bytes, 8), [24, 12], [12, 24], RasterFormat::Png));
        }
        samples.push((name, bytes, [24, 12], [24, 12], raster_fmt));
    }
    let mut jpg = Cursor::new(Vec::new());
    rgb.write_to(&mut jpg, image::ImageFormat::Jpeg).unwrap();
    let jpg = jpg.into_inner();
    samples.push(("JPEG", jpg.clone(), [24, 12], [24, 12], RasterFormat::Jpeg));
    samples.push(("JPEG rot180", inject_jpeg_exif(&jpg, 3), [24, 12], [24, 12], RasterFormat::Jpeg));
    samples.push(("JPEG rot90", inject_jpeg_exif(&jpg, 6), [24, 12], [12, 24], RasterFormat::Jpeg));
    samples.push(("JPEG rot270", inject_jpeg_exif(&jpg, 8), [24, 12], [12, 24], RasterFormat::Jpeg));

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_for_cache = wakes.clone();
    let cache = ImageCache::new(Arc::new(move || {
        wakes_for_cache.fetch_add(1, Ordering::SeqCst);
    }));

    // Probing every image must neither insert cache entries nor trigger decoder wakes.
    for (name, bytes, encoded, upright, expected_fmt) in &samples {
        let (info, format) = probe_raster_with_format(bytes, ImageLimits::new()).expect(name);
        assert_eq!(info.encoded_size, *encoded, "{name} encoded_size");
        assert_eq!(info.upright_size, Some(*upright), "{name} upright_size");
        assert_eq!(format, *expected_fmt, "{name} format");
        assert_eq!(probe_raster(bytes, ImageLimits::new()), Ok(info), "{name} probe_raster parity");
    }
    assert_eq!(cache.entries.lock().unwrap().len(), 0, "probe_raster must not mutate ImageCache");
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "probe_raster must not trigger decoder activity");

    // Verify Rune's real decoder produces the exact upright_size reported by probe_raster.
    for (name, bytes, _, upright, _) in samples {
        let decoded_size = cache.load(bytes).wait().expect(name);
        assert_eq!(decoded_size, upright, "{name} decoded size must match probe_raster upright_size");
    }
}

#[test]
fn web_resize_target_preserves_format_limit_and_jpeg_exif_compat() {
    let lim = ImageLimits::new();

    // WebP (animated without EXIF and still), ICO, and BMP core headers fall back to browser sizing.
    let vp8x_anim = riff_webp(&[(b"VP8X", &webp_vp8x_payload(0x02, 2000, 1000))]);
    let vp8l = riff_webp(&[(b"VP8L", &webp_vp8l_payload(2000, 1000))]);
    let ico = ico_with_payloads(&[&png_header(2000, 1000)]);
    assert_eq!(crate::scaled::web_resize_target(&vp8x_anim, 500, lim), Ok(None));
    assert_eq!(crate::scaled::web_resize_target(&vp8l, 500, lim), Ok(None));
    assert_eq!(crate::scaled::web_resize_target(&ico, 500, lim), Ok(None));
    assert_eq!(crate::scaled::web_resize_target(&bmp_core(2000, 1000), 500, lim), Ok(None));

    // PNG, BMP BITMAPINFOHEADER+, and GIF compute resize targets even when source exceeds output max_side.
    let tight = lim.with_max_side(512);
    let big_png = png_header(2000, 1000);
    assert_eq!(crate::scaled::web_resize_target(&big_png, 500, tight), Ok(Some((500, 250))));
    assert!(crate::scaled::web_resize_target(&big_png, 600, tight).is_err());
    assert_eq!(crate::scaled::web_resize_target(&bmp_info(2000, 1000), 500, tight), Ok(Some((500, 250))));
    assert_eq!(
        crate::scaled::web_resize_target(&gif_header(b"GIF89a", 2000, 1000), 500, tight),
        Ok(Some((500, 250))),
    );

    // Multiple JPEG APP1 EXIF segments follow last-valid-segment precedence.
    let make_multi_exif_jpeg = |first_orient: u16, second_orient: u16| {
        let mut out = vec![0xff, 0xd8];
        for orient in [first_orient, second_orient] {
            let mut app1 = b"Exif\0\0".to_vec();
            app1.extend_from_slice(&tiff_exif_orientation(orient, true));
            push_jpeg_segment(&mut out, 0xe1, &app1);
        }
        let mut sof = vec![8u8];
        sof.extend_from_slice(&1000u16.to_be_bytes());
        sof.extend_from_slice(&2000u16.to_be_bytes());
        sof.extend_from_slice(&[1, 1, 0x11, 0]);
        push_jpeg_segment(&mut out, 0xc0, &sof);
        out.extend_from_slice(&[0xff, 0xd9]);
        out
    };
    assert_eq!(
        crate::scaled::web_resize_target(&make_multi_exif_jpeg(6, 1), 500, lim),
        Ok(Some((500, 250))),
    );
    assert_eq!(
        crate::scaled::web_resize_target(&make_multi_exif_jpeg(1, 6), 500, lim),
        Ok(Some((250, 500))),
    );
}

fn cur_with_payloads(payloads: &[&[u8]]) -> Vec<u8> {
    let mut out = ico_with_payloads(payloads);
    out[2..4].copy_from_slice(&2u16.to_le_bytes());
    out
}

fn minimal_avis(w: u16, h: u16) -> Vec<u8> {
    let ftyp = bmff_box(b"ftyp", b"avis\0\0\0\0avisavifmsf1");
    let mut ispe_body = Vec::with_capacity(8);
    ispe_body.extend_from_slice(&u32::from(w).to_be_bytes());
    ispe_body.extend_from_slice(&u32::from(h).to_be_bytes());
    let ipco = bmff_box(b"ipco", &full_box(b"ispe", 0, &ispe_body));
    let meta = full_box(b"meta", 0, &bmff_box(b"iprp", &ipco));

    let mut mvhd_body = vec![0u8; 96];
    mvhd_body[8..12].copy_from_slice(&1000u32.to_be_bytes());
    mvhd_body[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mvhd = full_box(b"mvhd", 0, &mvhd_body);

    let mut tkhd_body = vec![0u8; 80];
    tkhd_body[72..76].copy_from_slice(&(u32::from(w) << 16).to_be_bytes());
    tkhd_body[76..80].copy_from_slice(&(u32::from(h) << 16).to_be_bytes());
    let tkhd = full_box(b"tkhd", 0, &tkhd_body);

    let mut mdhd_body = vec![0u8; 20];
    mdhd_body[8..12].copy_from_slice(&1000u32.to_be_bytes());
    mdhd_body[12..16].copy_from_slice(&1000u32.to_be_bytes());
    let mdhd = full_box(b"mdhd", 0, &mdhd_body);

    let mut av01_body = vec![0u8; 78];
    av01_body[24..26].copy_from_slice(&w.to_be_bytes());
    av01_body[26..28].copy_from_slice(&h.to_be_bytes());
    let mut stsd_body = 1u32.to_be_bytes().to_vec();
    stsd_body.extend_from_slice(&bmff_box(b"av01", &av01_body));
    let stsd = full_box(b"stsd", 0, &stsd_body);

    let stsz = full_box(b"stsz", 0, [16u32.to_be_bytes(), 2u32.to_be_bytes()].as_flattened());
    let stts = full_box(b"stts", 0, [1u32.to_be_bytes(), 2u32.to_be_bytes(), 500u32.to_be_bytes()].as_flattened());
    let stbl = bmff_box(b"stbl", &[stsd, stsz, stts].concat());
    let mdia = bmff_box(b"mdia", &[mdhd, bmff_box(b"minf", &stbl)].concat());
    let trak = bmff_box(b"trak", &[tkhd, mdia].concat());
    let moov = bmff_box(b"moov", &[mvhd, trak].concat());
    [ftyp, meta, moov].concat()
}

fn minimal_exr_header(w: u32, h: u32) -> Vec<u8> {
    let push_attr = |out: &mut Vec<u8>, name: &str, kind: &str, val: &[u8]| {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(kind.as_bytes());
        out.push(0);
        out.extend_from_slice(&(val.len() as i32).to_le_bytes());
        out.extend_from_slice(val);
    };
    let mut chlist = Vec::new();
    for ch in ["A", "B", "G", "R"] {
        chlist.extend_from_slice(ch.as_bytes());
        chlist.push(0);
        chlist.extend_from_slice(&1i32.to_le_bytes());
        chlist.extend_from_slice(&[0u8; 4]);
        chlist.extend_from_slice(&1i32.to_le_bytes());
        chlist.extend_from_slice(&1i32.to_le_bytes());
    }
    chlist.push(0);
    let mut box2i = [0u8; 16];
    box2i[8..12].copy_from_slice(&((w as i32) - 1).to_le_bytes());
    box2i[12..16].copy_from_slice(&((h as i32) - 1).to_le_bytes());
    let mut out = crate::exr::EXR_MAGIC.to_vec();
    out.extend_from_slice(&2u32.to_le_bytes());
    push_attr(&mut out, "channels", "chlist", &chlist);
    push_attr(&mut out, "compression", "compression", &[0u8]);
    push_attr(&mut out, "dataWindow", "box2i", &box2i);
    push_attr(&mut out, "displayWindow", "box2i", &box2i);
    push_attr(&mut out, "lineOrder", "lineOrder", &[0u8]);
    push_attr(&mut out, "pixelAspectRatio", "float", &1.0f32.to_le_bytes());
    push_attr(&mut out, "screenWindowCenter", "v2f", &[0u8; 8]);
    push_attr(&mut out, "screenWindowWidth", "float", &1.0f32.to_le_bytes());
    out.push(0);
    out
}

fn minimal_ktx2_header(w: u32, h: u32) -> Vec<u8> {
    let mut hdr = vec![0u8; 80];
    hdr[0..12].copy_from_slice(&crate::ktx2::KTX2_IDENTIFIER);
    hdr[12..16].copy_from_slice(&146u32.to_le_bytes()); // BC7 sRGB
    hdr[16..20].copy_from_slice(&1u32.to_le_bytes()); // typeSize
    hdr[20..24].copy_from_slice(&w.to_le_bytes());
    hdr[24..28].copy_from_slice(&h.to_le_bytes());
    hdr[36..40].copy_from_slice(&1u32.to_le_bytes()); // faceCount
    hdr[40..44].copy_from_slice(&1u32.to_le_bytes()); // levelCount
    hdr
}

#[test]
fn probe_raster_with_format_reports_every_supported_container_family_and_upright_size() {
    let lim = ImageLimits::new();
    let exif_rot90 = tiff_exif_orientation(6, true);
    let apng_rot90 = png_with_chunks(
        400,
        200,
        &[
            (b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]),
            (b"eXIf", &exif_rot90),
            (b"IDAT", &[0xde, 0xad, 0xbe, 0xef]),
        ],
    );
    let anim_webp_anmf = [
        0, 0, 0, 0, 0, 0, // frame x/y
        0x2b, 0x01, 0x00, // width - 1 = 299 -> 300
        0xc7, 0x00, 0x00, // height - 1 = 199 -> 200
        10, 0, 0, 0,      // duration + flags
    ];
    let anim_webp = riff_webp(&[
        (b"VP8X", &webp_vp8x_payload(0x02, 300, 200)),
        (b"ANMF", &anim_webp_anmf),
    ]);
    let webp_rot90 = riff_webp(&[
        (b"VP8X", &webp_vp8x_payload(0x08, 300, 200)),
        (b"VP8L", &webp_vp8l_payload(300, 200)),
        (b"EXIF", &exif_rot90),
    ]);
    let mut jxl_box = crate::jxl::JXL_CONTAINER_SIG.to_vec();
    jxl_box.extend_from_slice(&bmff_box(b"ftyp", b"jxl \0\0\0\0jxl "));
    jxl_box.extend_from_slice(&bmff_box(b"jxlc", &jxl_codestream(320, 180)));

    let cases: &[(&str, Vec<u8>, RasterInfo, RasterFormat)] = &[
        ("PNG", png_header(320, 180), RasterInfo { encoded_size: [320, 180], upright_size: Some([320, 180]) }, RasterFormat::Png),
        ("APNG rotated", apng_rot90, RasterInfo { encoded_size: [400, 200], upright_size: Some([200, 400]) }, RasterFormat::Png),
        ("JPEG", jpeg_sof(0xc0, 640, 480), RasterInfo { encoded_size: [640, 480], upright_size: Some([640, 480]) }, RasterFormat::Jpeg),
        ("JPEG EXIF rot90", jpeg_with_exif(640, 480, 6, true), RasterInfo { encoded_size: [640, 480], upright_size: Some([480, 640]) }, RasterFormat::Jpeg),
        ("GIF87a", gif_header(b"GIF87a", 120, 80), RasterInfo { encoded_size: [120, 80], upright_size: Some([120, 80]) }, RasterFormat::Gif),
        ("GIF89a", gif_header(b"GIF89a", 120, 80), RasterInfo { encoded_size: [120, 80], upright_size: Some([120, 80]) }, RasterFormat::Gif),
        ("WebP VP8", riff_webp(&[(b"VP8 ", &webp_vp8_payload(300, 200))]), RasterInfo { encoded_size: [300, 200], upright_size: Some([300, 200]) }, RasterFormat::Webp),
        ("WebP VP8L", riff_webp(&[(b"VP8L", &webp_vp8l_payload(300, 200))]), RasterInfo { encoded_size: [300, 200], upright_size: Some([300, 200]) }, RasterFormat::Webp),
        ("WebP EXIF rot90", webp_rot90, RasterInfo { encoded_size: [300, 200], upright_size: Some([200, 300]) }, RasterFormat::Webp),
        ("WebP animated", anim_webp, RasterInfo { encoded_size: [300, 200], upright_size: Some([300, 200]) }, RasterFormat::Webp),
        ("BMP info", bmp_info(120, -80), RasterInfo { encoded_size: [120, 80], upright_size: Some([120, 80]) }, RasterFormat::Bmp),
        ("BMP core", bmp_core(120, 80), RasterInfo { encoded_size: [120, 80], upright_size: Some([120, 80]) }, RasterFormat::Bmp),
        ("ICO", ico_with_payloads(&[&bmp_info_dib(16, 32), &png_header(64, 32)]), RasterInfo { encoded_size: [64, 32], upright_size: Some([64, 32]) }, RasterFormat::Ico),
        ("CUR", cur_with_payloads(&[&png_header(32, 32)]), RasterInfo { encoded_size: [32, 32], upright_size: Some([32, 32]) }, RasterFormat::Ico),
        ("AVIF still", minimal_avif_still(320, 180), RasterInfo { encoded_size: [320, 180], upright_size: Some([320, 180]) }, RasterFormat::Avif),
        ("AVIF sequence", minimal_avis(320, 180), RasterInfo { encoded_size: [320, 180], upright_size: None }, RasterFormat::Avif),
        ("JXL codestream", jxl_codestream(320, 180), RasterInfo { encoded_size: [320, 180], upright_size: None }, RasterFormat::Jxl),
        ("JXL container", jxl_box, RasterInfo { encoded_size: [320, 180], upright_size: None }, RasterFormat::Jxl),
        ("OpenEXR", minimal_exr_header(320, 180), RasterInfo { encoded_size: [320, 180], upright_size: Some([320, 180]) }, RasterFormat::Exr),
        ("KTX2", minimal_ktx2_header(64, 32), RasterInfo { encoded_size: [64, 32], upright_size: None }, RasterFormat::Ktx2),
    ];

    for (name, bytes, expected_info, expected_fmt) in cases {
        assert_eq!(probe_raster_with_format(bytes, lim), Ok((*expected_info, *expected_fmt)), "{name}");
        assert_eq!(probe_raster(bytes, lim), Ok(*expected_info), "{name} probe_raster parity");
    }

    // RasterFormat implements Copy, Clone, Debug, PartialEq, Eq, Hash with distinct variants.
    let all = [
        RasterFormat::Png,
        RasterFormat::Jpeg,
        RasterFormat::Gif,
        RasterFormat::Webp,
        RasterFormat::Bmp,
        RasterFormat::Ico,
        RasterFormat::Avif,
        RasterFormat::Jxl,
        RasterFormat::Exr,
        RasterFormat::Ktx2,
    ];
    for (i, &fmt) in all.iter().enumerate() {
        let copy = fmt;
        assert_eq!(fmt, copy);
        assert!(!format!("{fmt:?}").is_empty());
        let (mut h1, mut h2) = (DefaultHasher::new(), DefaultHasher::new());
        fmt.hash(&mut h1);
        copy.hash(&mut h2);
        assert_eq!(h1.finish(), h2.finish());
        for (j, &other) in all.iter().enumerate() {
            assert_eq!(i == j, fmt == other);
        }
    }
}

#[test]
fn probe_raster_with_format_matches_probe_raster_errors_exactly() {
    let lim = ImageLimits::new();
    let tight_side = ImageLimits::new().with_max_side(31);
    let tight_pixels = ImageLimits::new().with_max_pixels(64 * 32 - 1);
    let tight_alloc = ImageLimits::new().with_max_alloc(64 * 32 * 4 - 1);

    let cases: &[(&str, Vec<u8>, ImageLimits)] = &[
        ("empty", Vec::new(), lim),
        ("random", b"not an image".to_vec(), lim),
        ("svg", br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>"#.to_vec(), lim),
        ("svgz", b"\x1f\x8b\x08\x00\x00\x00\x00\x00".to_vec(), lim),
        ("truncated png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\x00\x00".to_vec(), lim),
        ("truncated jpeg", vec![0xff, 0xd8, 0xff, 0xd9], lim),
        ("truncated webp", b"RIFF\x04\x00\x00\x00WEBP".to_vec(), lim),
        ("truncated gif", b"GIF89a\x01\x00".to_vec(), lim),
        ("truncated bmp", b"BM\x00\x00\x00\x00".to_vec(), lim),
        ("empty ico", vec![0, 0, 1, 0, 0, 0], lim),
        ("truncated exr", crate::exr::EXR_MAGIC.to_vec(), lim),
        ("truncated ktx2", crate::ktx2::KTX2_IDENTIFIER.to_vec(), lim),
        ("zero png", png_header(0, 10), lim),
        ("zero jpeg", jpeg_sof(0xc0, 10, 0), lim),
        ("oversized side png", png_header(64, 32), tight_side),
        ("oversized pixels jpeg", jpeg_with_exif(64, 32, 6, true), tight_pixels),
        ("oversized alloc webp", riff_webp(&[(b"VP8L", &webp_vp8l_payload(64, 32))]), tight_alloc),
        ("oversized side exr", minimal_exr_header(64, 32), tight_side),
        ("oversized side ktx2", minimal_ktx2_header(64, 32), tight_side),
    ];

    for (name, bytes, limits) in cases {
        let base_err = probe_raster(bytes, *limits).expect_err(name);
        let fmt_err = probe_raster_with_format(bytes, *limits).expect_err(name);
        assert_eq!(fmt_err, base_err, "{name} error mismatch");
    }
}
