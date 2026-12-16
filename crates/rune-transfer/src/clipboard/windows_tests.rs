use super::content::ClipboardImage;
use super::html::unpack_cf_html;
use super::windows::{
    WIN_FORMAT_HTML, WIN_FORMAT_PNG, WIN_FORMAT_RTF, WinClipboardTarget, WinFormatKind,
    decode_utf16_nul, dib_allows_fallback, encode_cf_html, encode_drag_mime, mime_to_win_format,
    pack_dibv5, unpack_dib,
};

const BI_RGB: u32 = 0;
const BI_RLE8: u32 = 1;
const BI_RLE4: u32 = 2;
const BI_BITFIELDS: u32 = 3;
const BI_JPEG: u32 = 4;
const BI_PNG: u32 = 5;
const BI_ALPHABITFIELDS: u32 = 6;
const PROFILE_LINKED: u32 = 0x4C49_4E4B;
const PROFILE_EMBEDDED: u32 = 0x4D42_4544;

fn make_header(size: usize, width: i32, height: i32, bpp: u16, comp: u32) -> Vec<u8> {
    let mut h = vec![0u8; size];
    h[0..4].copy_from_slice(&(size as u32).to_le_bytes());
    h[4..8].copy_from_slice(&width.to_le_bytes());
    h[8..12].copy_from_slice(&height.to_le_bytes());
    h[12..14].copy_from_slice(&1u16.to_le_bytes());
    h[14..16].copy_from_slice(&bpp.to_le_bytes());
    h[16..20].copy_from_slice(&comp.to_le_bytes());
    h
}

fn write_u32(buf: &mut [u8], at: usize, value: u32) {
    buf[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_bgra_masks(buf: &mut [u8], at: usize, alpha: u32) {
    write_u32(buf, at, 0x00FF_0000);
    write_u32(buf, at + 4, 0x0000_FF00);
    write_u32(buf, at + 8, 0x0000_00FF);
    if buf.len() >= at + 16 {
        write_u32(buf, at + 12, alpha);
    }
}

#[test]
fn unpack_dib_round_trips_pack_dibv5_with_mixed_and_zero_alpha() {
    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 128, 12, 34, 56, 77,
        0, 0, 255, 64, 255, 255, 255, 255, 1, 2, 3, 0,
    ];
    let dib = pack_dibv5(3, 2, &rgba).expect("valid 3x2 packed CF_DIBV5");
    assert_eq!(unpack_dib(&dib), Some((3, 2, rgba.clone())));

    // Trailing slack bytes from Win32 GlobalSize allocation rounding must not shift pixel offset.
    let mut padded = dib.clone();
    padded.extend_from_slice(&[0xAA; 16]);
    assert_eq!(unpack_dib(&padded), Some((3, 2, rgba.clone())));

    // Fully transparent pixel with non-zero RGB keeps alpha = 0 when bV5AlphaMask is set.
    let transparent = vec![10, 20, 30, 0];
    let dib_t = pack_dibv5(1, 1, &transparent).expect("1x1 transparent DIBV5");
    assert_eq!(unpack_dib(&dib_t), Some((1, 1, transparent)));

    // End-to-end encode to ClipboardImage preserves dimensions and straight-alpha pixels.
    let (w, h, decoded) = unpack_dib(&dib).expect("unpack packed DIBV5");
    let img = ClipboardImage::from_rgba(w, h, &decoded).expect("encode unpacked RGBA");
    assert_eq!(img.size(), (3, 2));
    #[cfg(all(not(target_arch = "wasm32"), feature = "png"))]
    assert_eq!(rune_image::png_rgba8(img.png()).expect("decode PNG").into_raw(), rgba);
}

#[test]
fn unpack_dib_handles_top_down_and_bottom_up_rows() {
    // Row 0 = red (a=200), Row 1 = blue (a=50).
    let top_row_bgra = [0u8, 0, 255, 200, 10, 20, 30, 255];
    let bot_row_bgra = [255u8, 0, 0, 50, 40, 50, 60, 0];
    let expected = vec![
        255, 0, 0, 200, 30, 20, 10, 255,
        0, 0, 255, 50, 60, 50, 40, 0,
    ];

    let mut bottom_up = make_header(124, 2, 2, 32, BI_BITFIELDS);
    write_bgra_masks(&mut bottom_up, 40, 0xFF00_0000);
    bottom_up.extend_from_slice(&bot_row_bgra);
    bottom_up.extend_from_slice(&top_row_bgra);
    assert_eq!(unpack_dib(&bottom_up), Some((2, 2, expected.clone())));

    let mut top_down = make_header(124, 2, -2, 32, BI_BITFIELDS);
    write_bgra_masks(&mut top_down, 40, 0xFF00_0000);
    top_down.extend_from_slice(&top_row_bgra);
    top_down.extend_from_slice(&bot_row_bgra);
    assert_eq!(unpack_dib(&top_down), Some((2, 2, expected)));
}

#[test]
fn unpack_dib_distinguishes_packed_v4_v5_from_gdi_duplicate_masks() {
    let pixel_rgba = vec![0x11, 0x22, 0x33, 0x80];
    let pixel_bgra = [0x33u8, 0x22, 0x11, 0x80];

    for header_size in [108usize, 124] {
        // Packed 1x1 V4/V5 BI_BITFIELDS: no duplicate mask block.
        let mut packed = make_header(header_size, 1, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut packed, 40, 0xFF00_0000);
        packed.extend_from_slice(&pixel_bgra);
        assert_eq!(unpack_dib(&packed), Some((1, 1, pixel_rgba.clone())));

        // GDI-synthesized 1x1 V4/V5 BI_BITFIELDS: 12 duplicate RGB mask bytes after header.
        let mut gdi = make_header(header_size, 1, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut gdi, 40, 0xFF00_0000);
        let dup: [u8; 12] = gdi[40..52].try_into().unwrap();
        gdi.extend_from_slice(&dup);
        gdi.extend_from_slice(&pixel_bgra);
        assert_eq!(unpack_dib(&gdi), Some((1, 1, pixel_rgba.clone())));

        // Same GDI layout with GlobalSize allocation rounding slack.
        gdi.extend_from_slice(&[0; 8]);
        assert_eq!(unpack_dib(&gdi), Some((1, 1, pixel_rgba.clone())));
    }

    // Exact-sized packed 3x1 whose 3 pixels equal the three RGB masks literally must NOT skip 12 bytes.
    let mask_like_rgba = vec![
        255, 0, 0, 0,
        0, 255, 0, 0,
        0, 0, 255, 0,
    ];
    let dib = pack_dibv5(3, 1, &mask_like_rgba).expect("3x1 mask-like packed DIBV5");
    assert_eq!(&dib[124..136], &dib[40..52]);
    assert_eq!(unpack_dib(&dib), Some((3, 1, mask_like_rgba)));
}

#[test]
fn unpack_dib_handles_v5_embedded_and_linked_icc_profiles() {
    let profile = vec![0x55u8; 32];
    let mask_like_rgba = vec![
        255, 0, 0, 0,
        0, 255, 0, 0,
        0, 0, 255, 0,
    ];
    let mask_like_bgra = [
        0u8, 0, 255, 0,
        0, 255, 0, 0,
        255, 0, 0, 0,
    ];

    for cs_type in [PROFILE_EMBEDDED, PROFILE_LINKED] {
        // 1. Packed pixels followed by trailing profile (even when pixels look like RGB masks).
        let mut trailing_packed = make_header(124, 3, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut trailing_packed, 40, 0xFF00_0000);
        write_u32(&mut trailing_packed, 56, cs_type);
        write_u32(&mut trailing_packed, 112, 124 + 12);
        write_u32(&mut trailing_packed, 116, profile.len() as u32);
        trailing_packed.extend_from_slice(&mask_like_bgra);
        trailing_packed.extend_from_slice(&profile);
        assert_eq!(unpack_dib(&trailing_packed), Some((3, 1, mask_like_rgba.clone())));

        // Trailing Win32 GlobalSize rounding slack (< pixel_bytes) after the ICC profile must still
        // decode the packed pixels before the profile instead of rejecting.
        let mut trailing_packed_slack = trailing_packed.clone();
        trailing_packed_slack.extend_from_slice(&[0xAA; 8]);
        assert_eq!(unpack_dib(&trailing_packed_slack), Some((3, 1, mask_like_rgba.clone())));

        // 1b. Packed 4x1 whose first 12 pixel bytes equal the RGB masks + trailing profile (+ slack).
        let mut trailing_packed_4x1 = make_header(124, 4, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut trailing_packed_4x1, 40, 0xFF00_0000);
        write_u32(&mut trailing_packed_4x1, 56, cs_type);
        write_u32(&mut trailing_packed_4x1, 112, 124 + 16);
        write_u32(&mut trailing_packed_4x1, 116, profile.len() as u32);
        trailing_packed_4x1.extend_from_slice(&mask_like_bgra);
        trailing_packed_4x1.extend_from_slice(&[40, 50, 60, 210]);
        trailing_packed_4x1.extend_from_slice(&profile);
        let mut expected_4x1 = mask_like_rgba.clone();
        expected_4x1.extend_from_slice(&[60, 50, 40, 210]);
        assert_eq!(unpack_dib(&trailing_packed_4x1), Some((4, 1, expected_4x1.clone())));
        trailing_packed_4x1.extend_from_slice(&[0xBB; 16]);
        assert_eq!(unpack_dib(&trailing_packed_4x1), Some((4, 1, expected_4x1)));

        // 2. GDI 12-byte duplicate masks + pixels + trailing profile.
        let mut trailing_gdi = make_header(124, 1, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut trailing_gdi, 40, 0xFF00_0000);
        write_u32(&mut trailing_gdi, 56, cs_type);
        write_u32(&mut trailing_gdi, 112, 124 + 12 + 4);
        write_u32(&mut trailing_gdi, 116, profile.len() as u32);
        let dup: [u8; 12] = trailing_gdi[40..52].try_into().unwrap();
        trailing_gdi.extend_from_slice(&dup);
        trailing_gdi.extend_from_slice(&[9, 8, 7, 200]);
        trailing_gdi.extend_from_slice(&profile);
        assert_eq!(unpack_dib(&trailing_gdi), Some((1, 1, vec![7, 8, 9, 200])));

        // 3. Leading profile immediately after header, then packed pixels.
        let mut leading_packed = make_header(124, 1, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut leading_packed, 40, 0xFF00_0000);
        write_u32(&mut leading_packed, 56, cs_type);
        write_u32(&mut leading_packed, 112, 124);
        write_u32(&mut leading_packed, 116, profile.len() as u32);
        leading_packed.extend_from_slice(&profile);
        leading_packed.extend_from_slice(&[3, 2, 1, 99]);
        assert_eq!(unpack_dib(&leading_packed), Some((1, 1, vec![1, 2, 3, 99])));

        // 4. GDI 12-byte duplicate masks + leading profile + 1x1 pixel (4 bytes < 12).
        let mut leading_gdi = make_header(124, 1, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut leading_gdi, 40, 0xFF00_0000);
        write_u32(&mut leading_gdi, 56, cs_type);
        write_u32(&mut leading_gdi, 112, 124 + 12);
        write_u32(&mut leading_gdi, 116, profile.len() as u32);
        leading_gdi.extend_from_slice(&dup);
        leading_gdi.extend_from_slice(&profile);
        leading_gdi.extend_from_slice(&[44, 55, 66, 123]);
        assert_eq!(unpack_dib(&leading_gdi), Some((1, 1, vec![66, 55, 44, 123])));

        // 4b. GDI 12-byte duplicate masks + leading profile + 3x1 pixels (12 bytes == dup size).
        let mut leading_gdi_3x1 = make_header(124, 3, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut leading_gdi_3x1, 40, 0xFF00_0000);
        write_u32(&mut leading_gdi_3x1, 56, cs_type);
        write_u32(&mut leading_gdi_3x1, 112, 124 + 12);
        write_u32(&mut leading_gdi_3x1, 116, profile.len() as u32);
        leading_gdi_3x1.extend_from_slice(&dup);
        leading_gdi_3x1.extend_from_slice(&profile);
        leading_gdi_3x1.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
        assert_eq!(
            unpack_dib(&leading_gdi_3x1),
            Some((3, 1, vec![3, 2, 1, 4, 7, 6, 5, 8, 11, 10, 9, 12]))
        );

        // 5. Truncated GDI duplicate masks + leading profile must reject rather than decoding
        //    duplicate mask bytes as pixels.
        for (width, tail_bytes) in [(1i32, 0usize), (1, 2), (4, 8)] {
            let mut trunc_gdi = make_header(124, width, -1, 32, BI_BITFIELDS);
            write_bgra_masks(&mut trunc_gdi, 40, 0xFF00_0000);
            write_u32(&mut trunc_gdi, 56, cs_type);
            write_u32(&mut trunc_gdi, 112, 124 + 12);
            write_u32(&mut trunc_gdi, 116, profile.len() as u32);
            trunc_gdi.extend_from_slice(&dup);
            trunc_gdi.extend_from_slice(&profile);
            trunc_gdi.resize(trunc_gdi.len() + tail_bytes, 0xCC);
            assert!(
                unpack_dib(&trunc_gdi).is_none(),
                "expected rejection for truncated GDI leading-profile {width}x1 (tail {tail_bytes})"
            );
        }
    }
}

#[test]
fn unpack_dib_decodes_bi_rgb_bitfields_alphabitfields_and_stride_padding() {
    // 40-byte BI_RGB 32bpp ignores reserved high byte and emits opaque alpha = 255.
    let mut v1_rgb32 = make_header(40, 2, -1, 32, BI_RGB);
    v1_rgb32.extend_from_slice(&[10, 20, 30, 0, 40, 50, 60, 12]);
    assert_eq!(unpack_dib(&v1_rgb32), Some((2, 1, vec![30, 20, 10, 255, 60, 50, 40, 255])));

    // 124-byte BI_RGB 32bpp preserves alpha when bV5AlphaMask == 0xFF00_0000 (Chromium/Electron),
    // and forces opaque alpha when bV5AlphaMask == 0.
    let mut v5_rgb32_a = make_header(124, 1, -1, 32, BI_RGB);
    write_u32(&mut v5_rgb32_a, 52, 0xFF00_0000);
    v5_rgb32_a.extend_from_slice(&[10, 20, 30, 77]);
    assert_eq!(unpack_dib(&v5_rgb32_a), Some((1, 1, vec![30, 20, 10, 77])));

    let mut v5_rgb32_x = make_header(124, 1, -1, 32, BI_RGB);
    v5_rgb32_x.extend_from_slice(&[10, 20, 30, 0]);
    assert_eq!(unpack_dib(&v5_rgb32_x), Some((1, 1, vec![30, 20, 10, 255])));

    // 124-byte BI_BITFIELDS 32bpp with bV5AlphaMask == 0 emits opaque alpha.
    let mut v5_bgrx = make_header(124, 1, -1, 32, BI_BITFIELDS);
    write_bgra_masks(&mut v5_bgrx, 40, 0);
    v5_bgrx.extend_from_slice(&[5, 6, 7, 0]);
    assert_eq!(unpack_dib(&v5_bgrx), Some((1, 1, vec![7, 6, 5, 255])));

    // 40-byte BI_RGB 24bpp with 4-byte row padding (widths 1, 2, 3, 4; bottom-up).
    for w in 1..=4usize {
        let stride = (w * 3).div_ceil(4) * 4;
        let mut raw = make_header(40, w as i32, 2, 24, BI_RGB);
        let mut bot = vec![0xEE; stride];
        let mut top = vec![0xDD; stride];
        let mut expected = Vec::with_capacity(w * 2 * 4);
        for x in 0..w {
            let (r, g, b) = ((x * 30 + 1) as u8, (x * 40 + 2) as u8, (x * 50 + 3) as u8);
            top[x * 3..x * 3 + 3].copy_from_slice(&[b, g, r]);
            expected.extend_from_slice(&[r, g, b, 255]);
        }
        for x in 0..w {
            let (r, g, b) = ((x * 15 + 100) as u8, (x * 20 + 110) as u8, (x * 25 + 120) as u8);
            bot[x * 3..x * 3 + 3].copy_from_slice(&[b, g, r]);
            expected.extend_from_slice(&[r, g, b, 255]);
        }
        raw.extend_from_slice(&bot);
        raw.extend_from_slice(&top);
        assert_eq!(unpack_dib(&raw), Some((w as u32, 2, expected)));
    }

    // 40-byte BI_BITFIELDS 32bpp with custom RGBA mask order and optional palette (biClrUsed = 2).
    let mut v1_bf32 = make_header(40, 1, -1, 32, BI_BITFIELDS);
    write_u32(&mut v1_bf32, 32, 2);
    v1_bf32.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // R
    v1_bf32.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
    v1_bf32.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // B
    v1_bf32.extend_from_slice(&[0xCC; 8]); // 2 RGBQUAD entries
    v1_bf32.extend_from_slice(&[11, 22, 33, 0]);
    assert_eq!(unpack_dib(&v1_bf32), Some((1, 1, vec![11, 22, 33, 255])));

    // 40-byte BI_ALPHABITFIELDS 16bpp ARGB4444.
    let mut v1_abf16 = make_header(40, 1, -1, 16, BI_ALPHABITFIELDS);
    for m in [0x0F00u32, 0x00F0, 0x000F, 0xF000] {
        v1_abf16.extend_from_slice(&m.to_le_bytes());
    }
    v1_abf16.extend_from_slice(&0x8F0Au16.to_le_bytes()); // A=8, R=15, G=0, B=10
    v1_abf16.extend_from_slice(&[0, 0]); // row pad to 4 bytes
    assert_eq!(unpack_dib(&v1_abf16), Some((1, 1, vec![255, 0, 170, 136])));

    // 40-byte BI_RGB 16bpp X1R5G5B5 and BI_BITFIELDS 16bpp RGB565.
    let mut v1_rgb16 = make_header(40, 1, -1, 16, BI_RGB);
    v1_rgb16.extend_from_slice(&0x7C1Fu16.to_le_bytes()); // R=31, G=0, B=31
    v1_rgb16.extend_from_slice(&[0, 0]);
    assert_eq!(unpack_dib(&v1_rgb16), Some((1, 1, vec![255, 0, 255, 255])));

    let mut v1_565 = make_header(40, 1, -1, 16, BI_BITFIELDS);
    for m in [0xF800u32, 0x07E0, 0x001F] {
        v1_565.extend_from_slice(&m.to_le_bytes());
    }
    v1_565.extend_from_slice(&0x07E0u16.to_le_bytes()); // pure green
    v1_565.extend_from_slice(&[0, 0]);
    assert_eq!(unpack_dib(&v1_565), Some((1, 1, vec![0, 255, 0, 255])));

    // 52-byte V2 (RGB masks in header, opaque) and 56-byte V3 (RGBA masks in header).
    let mut v2 = make_header(52, 1, -1, 32, BI_BITFIELDS);
    write_bgra_masks(&mut v2, 40, 0);
    v2.extend_from_slice(&[1, 2, 3, 4]);
    assert_eq!(unpack_dib(&v2), Some((1, 1, vec![3, 2, 1, 255])));

    let mut v3 = make_header(56, 1, -1, 32, BI_BITFIELDS);
    write_bgra_masks(&mut v3, 40, 0xFF00_0000);
    v3.extend_from_slice(&[1, 2, 3, 4]);
    assert_eq!(unpack_dib(&v3), Some((1, 1, vec![3, 2, 1, 4])));

    // 124-byte V5 BI_BITFIELDS 32bpp RGB10A2.
    let mut v5_10 = make_header(124, 1, -1, 32, BI_BITFIELDS);
    write_u32(&mut v5_10, 40, 0x3FF0_0000);
    write_u32(&mut v5_10, 44, 0x000F_FC00);
    write_u32(&mut v5_10, 48, 0x0000_03FF);
    write_u32(&mut v5_10, 52, 0xC000_0000);
    let px: u32 = (2 << 30) | (1023 << 20) | (512 << 10);
    v5_10.extend_from_slice(&px.to_le_bytes());
    assert_eq!(unpack_dib(&v5_10), Some((1, 1, vec![255, 128, 0, 170])));
}

#[test]
fn unpack_dib_rejects_malformed_truncated_and_overflowing_headers() {
    // Too short / bad header size.
    assert!(unpack_dib(&[]).is_none());
    assert!(unpack_dib(&[0; 12]).is_none());
    assert!(unpack_dib(&[0; 39]).is_none());
    for bad_size in [0u32, 12, 39, 44, 100, 128, u32::MAX] {
        let mut raw = vec![0u8; 200];
        write_u32(&mut raw, 0, bad_size);
        assert!(unpack_dib(&raw).is_none());
    }
    let truncated_v5 = make_header(124, 1, 1, 32, BI_RGB)[..80].to_vec();
    assert!(unpack_dib(&truncated_v5).is_none());

    // Invalid / overflowing dimensions (including i32::MIN height and >64 MP cap).
    for (w, h) in [
        (0, 1), (-1, 1), (i32::MIN, 1),
        (1, 0), (1, i32::MIN),
        (8193, 8192), (65_536, 1025), (i32::MAX, 1), (i32::MAX, i32::MAX),
    ] {
        let mut raw = make_header(40, w, h, 32, BI_RGB);
        raw.extend_from_slice(&[0; 16]);
        assert!(unpack_dib(&raw).is_none(), "expected rejection for {w}x{h}");
    }

    // Valid 64 MP dimensions (8192x8192) with tiny truncated body must reject without allocating 256 MiB.
    let huge_truncated = make_header(124, 8192, -8192, 32, BI_RGB);
    assert!(unpack_dib(&huge_truncated).is_none());

    // Invalid planes, bit depth, or compression.
    for planes in [0u16, 2] {
        let mut raw = make_header(40, 1, -1, 32, BI_RGB);
        raw[12..14].copy_from_slice(&planes.to_le_bytes());
        raw.extend_from_slice(&[0; 4]);
        assert!(unpack_dib(&raw).is_none());
    }
    for bpp in [0u16, 1, 4, 8, 15, 48, u16::MAX] {
        let mut raw = make_header(40, 1, -1, bpp, BI_RGB);
        raw.extend_from_slice(&[0; 64]);
        assert!(unpack_dib(&raw).is_none());
    }
    for comp in [BI_RLE8, BI_RLE4, BI_JPEG, BI_PNG, 99] {
        let mut raw = make_header(40, 1, -1, 32, comp);
        raw.extend_from_slice(&[0; 64]);
        assert!(unpack_dib(&raw).is_none());
    }
    // BI_BITFIELDS / BI_ALPHABITFIELDS forbidden on 24bpp, BI_ALPHABITFIELDS forbidden on V2.
    for comp in [BI_BITFIELDS, BI_ALPHABITFIELDS] {
        let mut raw = make_header(124, 1, -1, 24, comp);
        write_bgra_masks(&mut raw, 40, 0);
        raw.extend_from_slice(&[0; 16]);
        assert!(unpack_dib(&raw).is_none());
    }
    let mut v2_abf = make_header(52, 1, -1, 32, BI_ALPHABITFIELDS);
    v2_abf.extend_from_slice(&[0; 16]);
    assert!(unpack_dib(&v2_abf).is_none());

    // Palette overflow and past-end biClrUsed.
    for clr_used in [u32::MAX, 0x4000_0000, 100] {
        let mut raw = make_header(40, 1, -1, 32, BI_RGB);
        write_u32(&mut raw, 32, clr_used);
        raw.extend_from_slice(&[0; 16]);
        assert!(unpack_dib(&raw).is_none());
    }

    // Truncated mask blocks and truncated pixel payload.
    let mut short_bf = make_header(40, 1, -1, 32, BI_BITFIELDS);
    short_bf.extend_from_slice(&[0; 8]);
    assert!(unpack_dib(&short_bf).is_none());
    let mut short_abf = make_header(40, 1, -1, 32, BI_ALPHABITFIELDS);
    short_abf.extend_from_slice(&[0; 12]);
    assert!(unpack_dib(&short_abf).is_none());
    let mut short_px = pack_dibv5(2, 2, &[0; 16]).unwrap();
    short_px.pop();
    assert!(unpack_dib(&short_px).is_none());

    // Invalid bitmasks: zero channel, overlapping channels, non-contiguous, >16-bit for 16bpp.
    for (bpp, masks) in [
        (32u16, [0, 0xFF00, 0xFF, 0]),
        (32, [0x00FF_0000, 0, 0xFF, 0]),
        (32, [0x00FF_0000, 0xFF00, 0, 0]),
        (32, [0x00FF_0000, 0x00FF_0000, 0xFF, 0]),
        (32, [0x00FF_0000, 0xFF00, 0xFF00, 0]),
        (32, [0x00FF_0000, 0xFF00, 0xFF, 0x0080_0000]),
        (32, [0x00F0_000F, 0x0000_FF00, 0x0000_00F0, 0]),
        (16, [0x0001_0000, 0x07E0, 0x001F, 0]),
    ] {
        let mut raw = make_header(124, 1, -1, bpp, BI_BITFIELDS);
        for (i, m) in masks.into_iter().enumerate() {
            write_u32(&mut raw, 40 + i * 4, m);
        }
        raw.extend_from_slice(&[0; 8]);
        assert!(unpack_dib(&raw).is_none(), "expected bad mask rejection for {masks:x?}");
    }

    // Malformed / overflowing V5 ICC profile offsets.
    for (p_start, p_size, clr_used) in [
        (80u32, 16u32, 0u32),       // inside header
        (123, 4, 0),                // 1 byte inside header
        (u32::MAX, 16, 0),          // offset + size overflow
        (124, u32::MAX, 0),         // size overflow past end
        (124, 200, 0),              // past buffer end
        (124, 8, 2),                // overlaps palette (base = 132)
        (126, 4, 0),                // splits 4-byte pixel area with no room after
    ] {
        let mut raw = make_header(124, 1, -1, 32, BI_BITFIELDS);
        write_bgra_masks(&mut raw, 40, 0xFF00_0000);
        write_u32(&mut raw, 32, clr_used);
        write_u32(&mut raw, 56, PROFILE_EMBEDDED);
        write_u32(&mut raw, 112, p_start);
        write_u32(&mut raw, 116, p_size);
        raw.extend_from_slice(&[0; 8]);
        assert!(unpack_dib(&raw).is_none(), "expected bad profile rejection for ({p_start}, {p_size})");
    }
}

#[test]
fn dib_allows_fallback_only_for_size_valid_unsupported_formats() {
    // Valid-sized legacy 8bpp / RLE4 / OS/2 BITMAPCOREHEADER may enter legacy DIB decoding.
    assert!(dib_allows_fallback(&make_header(40, 64, 64, 8, BI_RGB)));
    assert!(dib_allows_fallback(&make_header(40, 64, 64, 4, BI_RLE4)));
    let mut core = vec![0u8; 12];
    write_u32(&mut core, 0, 12);
    core[4..6].copy_from_slice(&16u16.to_le_bytes());
    core[6..8].copy_from_slice(&16u16.to_le_bytes());
    assert!(dib_allows_fallback(&core));

    // Oversized (>64 MP) and i32::MIN headers are blocked before legacy decoding.
    assert!(!dib_allows_fallback(&make_header(40, 10_000, 10_000, 8, BI_RLE8)));
    assert!(!dib_allows_fallback(&make_header(40, 1, i32::MIN, 8, BI_RGB)));

    // Already-handled uncompressed 16/24/32bpp formats never enter legacy DIB fallback on failure.
    assert!(!dib_allows_fallback(&make_header(124, 2, 2, 32, BI_BITFIELDS)));
    assert!(!dib_allows_fallback(&make_header(40, 2, 2, 24, BI_RGB)));
    assert!(!dib_allows_fallback(&[]));
}

fn parse_cf_html_offset(cf_html: &str, prefix: &str) -> usize {
    cf_html
        .lines()
        .find_map(|line| line.strip_prefix(prefix))
        .expect("CF_HTML header field")
        .parse()
        .expect("valid numeric CF_HTML byte offset")
}

#[test]
fn mime_to_win_format_strips_parameters_and_ignores_case() {
    for mime in [
        "text/html",
        "TEXT/HTML",
        "text/html; charset=utf-8",
        "text/html;charset=UTF-8",
        "TEXT/HTML; charset=\"utf-8\"",
    ] {
        assert_eq!(mime_to_win_format(mime), WinFormatKind::HtmlFormat, "{mime}");
    }

    for mime in [
        "text/rtf",
        "TEXT/RTF",
        "text/rtf; charset=utf-8",
        "application/rtf",
        "APPLICATION/RTF; charset=ascii",
    ] {
        assert_eq!(mime_to_win_format(mime), WinFormatKind::Rtf, "{mime}");
    }

    for mime in [
        "text/plain",
        "TEXT/PLAIN",
        "text/plain;charset=utf-8",
        "text/plain; charset=utf-8",
        "TEXT/PLAIN; CHARSET=\"UTF-8\"",
        "text/plain; format=flowed",
    ] {
        assert_eq!(mime_to_win_format(mime), WinFormatKind::UnicodeText, "{mime}");
    }

    // Semicolons inside quoted parameter values must not be split blindly.
    for mime in [
        r#"text/plain; note="a; charset=iso-8859-1; b""#,
        r#"text/plain; note="a;b"; charset="utf-8""#,
        r#"text/plain; note="a\"; charset=iso-8859-1"; charset=utf-8"#,
    ] {
        assert_eq!(mime_to_win_format(mime), WinFormatKind::UnicodeText, "{mime}");
    }
    assert_eq!(
        mime_to_win_format(r#"text/html; note="a;b"; charset="utf-8""#),
        WinFormatKind::HtmlFormat,
    );

    // Non-UTF-8 plain-text charsets stay registered verbatim instead of misdecoding as UTF-8,
    // even when an earlier quoted parameter contains a fake `; charset=utf-8` substring.
    for mime in [
        "text/plain; charset=iso-8859-1",
        r#"text/plain; note="a; charset=utf-8; b"; charset=iso-8859-1"#,
        r#"text/plain; note="a\"; charset=utf-8"; charset=iso-8859-1"#,
        r#"text/plain; note="a\\"; charset=iso-8859-1"#,
        r#"text/plain; charset="utf-8;extra""#,
    ] {
        assert_eq!(mime_to_win_format(mime), WinFormatKind::Registered(mime), "{mime}");
    }

    assert_eq!(mime_to_win_format("image/png"), WinFormatKind::Png);
    assert_eq!(mime_to_win_format("IMAGE/PNG"), WinFormatKind::Png);
    assert_eq!(mime_to_win_format("text/uri-list"), WinFormatKind::HDrop);
    assert_eq!(
        mime_to_win_format("application/x-rune-custom"),
        WinFormatKind::Registered("application/x-rune-custom"),
    );
}

#[test]
fn encode_drag_mime_maps_html_rtf_plain_and_preserves_custom_types() {
    let html_fragment = "<p><b>Héllo</b> 🦀</p>";
    for html_mime in ["text/html", "TEXT/HTML", "text/html; charset=utf-8"] {
        let encoded = encode_drag_mime(html_mime, html_fragment.as_bytes(), false, false, false, false)
            .expect("encoded HTML");
        assert_eq!(encoded.target, WinClipboardTarget::HtmlFormat, "{html_mime}");
        assert_eq!(encoded.target.registered_name(), Some(WIN_FORMAT_HTML));
        assert_eq!(encoded.bytes.last(), Some(&0u8), "CF_HTML payload must be NUL-terminated");
        let text = std::str::from_utf8(&encoded.bytes[..encoded.bytes.len() - 1]).expect("UTF-8 CF_HTML");
        assert!(text.starts_with("Version:0.9\r\nStartHTML:"), "{text}");
        let start_html = parse_cf_html_offset(text, "StartHTML:");
        let end_html = parse_cf_html_offset(text, "EndHTML:");
        let start_frag = parse_cf_html_offset(text, "StartFragment:");
        let end_frag = parse_cf_html_offset(text, "EndFragment:");
        assert_eq!(end_html, text.len());
        assert_eq!(&text[start_frag..end_frag], html_fragment);
        assert!(text[start_html..end_html].starts_with("<html>"));
        assert!(text[start_html..end_html].ends_with("</html>"));
        assert_eq!(unpack_cf_html(&encoded.bytes).as_deref(), Some(html_fragment));
    }

    // Already-wrapped CF_HTML must not be double-wrapped (with or without trailing NUL).
    let pre_wrapped = encode_cf_html(html_fragment.as_bytes()).expect("pre-wrapped CF_HTML");
    let without_nul = &pre_wrapped[..pre_wrapped.len() - 1];
    for already in [pre_wrapped.as_slice(), without_nul] {
        let re_encoded = encode_drag_mime("text/html", already, false, false, false, false)
            .expect("re-encoded CF_HTML");
        assert_eq!(re_encoded.bytes, pre_wrapped);
        let text = std::str::from_utf8(&re_encoded.bytes[..re_encoded.bytes.len() - 1]).expect("UTF-8");
        assert_eq!(text.matches("Version:0.9\r\nStartHTML:").count(), 1);
        assert_eq!(unpack_cf_html(&re_encoded.bytes).as_deref(), Some(html_fragment));
    }
    assert_eq!(encode_drag_mime("text/html", html_fragment.as_bytes(), false, true, false, false), None);
    assert_eq!(encode_drag_mime("text/html", &[0xFF, 0xFE], false, false, false, false), None);

    // text/rtf and application/rtf -> "Rich Text Format" with raw bytes.
    let rtf_bytes = br"{\rtf1\ansi\b Bold\b0}";
    for rtf_mime in ["text/rtf", "TEXT/RTF", "application/rtf", "text/rtf; charset=utf-8"] {
        let encoded = encode_drag_mime(rtf_mime, rtf_bytes, false, false, false, false).expect("encoded RTF");
        assert_eq!(encoded.target, WinClipboardTarget::Rtf, "{rtf_mime}");
        assert_eq!(encoded.target.registered_name(), Some(WIN_FORMAT_RTF));
        assert_eq!(encoded.bytes.as_slice(), rtf_bytes.as_slice());
    }
    assert_eq!(encode_drag_mime("text/rtf", rtf_bytes, false, false, true, false), None);
    assert_eq!(encode_drag_mime("text/rtf", b"", false, false, false, false), None);

    // text/plain -> CF_UNICODETEXT (UTF-16LE NUL-terminated) only when not already provided.
    let plain = encode_drag_mime("text/plain; charset=utf-8", "Hi café 🚀".as_bytes(), false, false, false, false)
        .expect("encoded plain text");
    assert_eq!(plain.target, WinClipboardTarget::UnicodeText);
    assert_eq!(plain.target.registered_name(), None);
    assert_eq!(decode_utf16_nul(&plain.bytes).as_deref(), Some("Hi café 🚀"));
    assert_eq!(encode_drag_mime("text/plain", b"ignored", true, false, false, false), None);

    // image/png -> "PNG" when not already provided.
    let png = encode_drag_mime("image/png", b"\x89PNG", false, false, false, false).expect("encoded PNG");
    assert_eq!(png.target, WinClipboardTarget::Png);
    assert_eq!(png.target.registered_name(), Some(WIN_FORMAT_PNG));
    assert_eq!(encode_drag_mime("image/png", b"\x89PNG", false, false, false, true), None);

    // Custom non-standard MIME types stay registered verbatim under their custom name.
    let custom = encode_drag_mime("application/x-rune-note", b"payload-1", false, false, false, false)
        .expect("custom format");
    assert_eq!(custom.target, WinClipboardTarget::Custom("application/x-rune-note"));
    assert_eq!(custom.target.registered_name(), Some("application/x-rune-note"));
    assert_eq!(custom.bytes.as_slice(), b"payload-1".as_slice());
}

#[test]
fn windows_url_formats_encode_utf16le_ascii_fallback_and_round_trip() {
    use super::offer::MIME_URI_LIST;
    use super::windows::{
        WIN_FORMAT_URL_A, WIN_FORMAT_URL_W, decode_url_a, decode_url_w, encode_drag_url,
        encode_url_a, encode_url_w, win_format_name_to_mime,
    };

    assert_eq!(win_format_name_to_mime(WIN_FORMAT_URL_W), MIME_URI_LIST);
    assert_eq!(win_format_name_to_mime(WIN_FORMAT_URL_A), MIME_URI_LIST);

    // ASCII URL produces both UniformResourceLocatorW (UTF-16LE + NUL) and UniformResourceLocator (ASCII + NUL).
    let ascii_url = "https://example.com/docs?q=1#top";
    let wide = encode_url_w(ascii_url).expect("UTF-16LE URL");
    let expected_wide: Vec<u8> = ascii_url
        .encode_utf16()
        .chain([0u16])
        .flat_map(u16::to_le_bytes)
        .collect();
    assert_eq!(wide, expected_wide);
    assert_eq!(&wide[wide.len() - 2..], &[0u8, 0u8], "UniformResourceLocatorW must be UTF-16LE NUL-terminated");
    assert_eq!(decode_url_w(&wide).as_deref(), Some(ascii_url));

    let ansi = encode_url_a(ascii_url).expect("ASCII URL");
    assert_eq!(ansi, b"https://example.com/docs?q=1#top\0");
    assert_eq!(decode_url_a(&ansi).as_deref(), Some(ascii_url));

    let ascii_drag = encode_drag_url(ascii_url);
    assert_eq!(ascii_drag.len(), 2);
    assert_eq!(ascii_drag[0].target, WinClipboardTarget::UrlW);
    assert_eq!(ascii_drag[0].target.registered_name(), Some(WIN_FORMAT_URL_W));
    assert_eq!(ascii_drag[0].bytes, expected_wide);
    assert_eq!(ascii_drag[1].target, WinClipboardTarget::UrlA);
    assert_eq!(ascii_drag[1].target.registered_name(), Some(WIN_FORMAT_URL_A));
    assert_eq!(ascii_drag[1].bytes, ansi);

    // Non-ASCII URL encodes UniformResourceLocatorW only (omitting ANSI UniformResourceLocator).
    let unicode_url = "https://example.com/café";
    let wide_u = encode_url_w(unicode_url).expect("unicode UTF-16LE URL");
    assert_eq!(decode_url_w(&wide_u).as_deref(), Some(unicode_url));
    assert_eq!(encode_url_a(unicode_url), None);
    let unicode_drag = encode_drag_url(unicode_url);
    assert_eq!(unicode_drag.len(), 1);
    assert_eq!(unicode_drag[0].target, WinClipboardTarget::UrlW);
    assert_eq!(unicode_drag[0].bytes, wide_u);

    // Unsafe, local file://, or malformed URLs are rejected on encode and decode.
    for bad in ["file:///C:/secret.txt", "javascript:alert(1)", "not a url", "https://a.com/\r\nb"] {
        assert_eq!(encode_url_w(bad), None, "{bad:?}");
        assert_eq!(encode_url_a(bad), None, "{bad:?}");
        assert!(encode_drag_url(bad).is_empty(), "{bad:?}");
        let bad_w: Vec<u8> = bad.encode_utf16().chain([0u16]).flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode_url_w(&bad_w), None, "{bad:?}");
        let mut bad_a = bad.as_bytes().to_vec();
        bad_a.push(0);
        assert_eq!(decode_url_a(&bad_a), None, "{bad:?}");
    }
}

#[test]
fn unpack_legacy_dib_decodes_indexed_rle_and_os2_core_headers() {
    use super::windows::unpack_legacy_dib;

    // 1. 8bpp BI_RGB 2x1 top-down: palette [red, blue]
    let mut dib8 = make_header(40, 2, -1, 8, BI_RGB);
    write_u32(&mut dib8, 32, 2);
    dib8.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
    dib8.extend_from_slice(&[0, 1, 0, 0]);
    assert_eq!(unpack_legacy_dib(&dib8), Some((2, 1, vec![255, 0, 0, 255, 0, 0, 255, 255])));

    // 2. 4bpp BI_RGB 2x1 bottom-up: palette [green, white]
    let mut dib4 = make_header(40, 2, 1, 4, BI_RGB);
    write_u32(&mut dib4, 32, 2);
    dib4.extend_from_slice(&[0, 255, 0, 0, 255, 255, 255, 0]);
    dib4.extend_from_slice(&[0x01, 0, 0, 0]);
    assert_eq!(unpack_legacy_dib(&dib4), Some((2, 1, vec![0, 255, 0, 255, 255, 255, 255, 255])));

    // 3. 8bpp BI_RLE8 2x2: bottom row = [idx 0, idx 0], top row = [idx 1, idx 1]
    let mut rle8 = make_header(40, 2, 2, 8, BI_RLE8);
    write_u32(&mut rle8, 32, 2);
    rle8.extend_from_slice(&[255, 0, 0, 0, 0, 0, 255, 0]); // idx 0 = blue, idx 1 = red
    rle8.extend_from_slice(&[2, 0, 0, 0, 2, 1, 0, 1]); // 2x idx0, EOL, 2x idx1, EOF
    assert_eq!(
        unpack_legacy_dib(&rle8),
        Some((
            2,
            2,
            vec![
                255, 0, 0, 255, 255, 0, 0, 255,
                0, 0, 255, 255, 0, 0, 255, 255,
            ]
        ))
    );

    // 4. 12-byte OS/2 BITMAPCOREHEADER 24bpp 1x1
    let mut core = vec![0u8; 12];
    write_u32(&mut core, 0, 12);
    core[4..6].copy_from_slice(&1u16.to_le_bytes());
    core[6..8].copy_from_slice(&1u16.to_le_bytes());
    core[8..10].copy_from_slice(&1u16.to_le_bytes());
    core[10..12].copy_from_slice(&24u16.to_le_bytes());
    core.extend_from_slice(&[10, 20, 30, 0]); // BGR + pad
    assert_eq!(unpack_legacy_dib(&core), Some((1, 1, vec![30, 20, 10, 255])));
}