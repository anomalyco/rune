use super::header_proven_opaque;

fn push_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&[0, 0, 0, 0]);
}

fn make_png(color_type: u8, extra_chunks: &[(&[u8; 4], &[u8])], include_idat: bool) -> Vec<u8> {
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = [0u8; 13];
    ihdr[3] = 1; // width = 1
    ihdr[7] = 1; // height = 1
    ihdr[8] = 8; // bit depth = 8
    ihdr[9] = color_type;
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    for &(kind, data) in extra_chunks {
        push_png_chunk(&mut out, kind, data);
    }
    if include_idat {
        push_png_chunk(&mut out, b"IDAT", &[0x00]);
    }
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn make_webp(chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let mut body = b"WEBP".to_vec();
    for &(tag, data) in chunks {
        body.extend_from_slice(tag);
        body.extend_from_slice(&(data.len() as u32).to_le_bytes());
        body.extend_from_slice(data);
        if (data.len() & 1) == 1 {
            body.push(0);
        }
    }
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn vp8_keyframe_payload() -> [u8; 10] {
    [0x00, 0x00, 0x00, 0x9D, 0x01, 0x2A, 0x10, 0x00, 0x10, 0x00]
}

fn vp8l_payload(alpha_is_used: bool, version: u8) -> [u8; 5] {
    let mut bits: u32 = 0; // 1x1
    if alpha_is_used {
        bits |= 1 << 28;
    }
    bits |= u32::from(version & 0x07) << 29;
    let le = bits.to_le_bytes();
    [0x2F, le[0], le[1], le[2], le[3]]
}

fn make_bmp(dib_size: u32, bpp: u16, compression: u32, total_len: usize) -> Vec<u8> {
    let mut out = vec![0u8; total_len];
    if total_len >= 2 {
        out[0] = b'B';
        out[1] = b'M';
    }
    if total_len >= 18 {
        out[14..18].copy_from_slice(&dib_size.to_le_bytes());
    }
    if total_len >= 30 {
        out[28..30].copy_from_slice(&bpp.to_le_bytes());
    }
    if total_len >= 34 {
        out[30..34].copy_from_slice(&compression.to_le_bytes());
    }
    out
}

#[test]
fn jpeg_is_proven_opaque() {
    assert!(header_proven_opaque(&[0xFF, 0xD8]));
    assert!(header_proven_opaque(&[0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10]));
    assert!(!header_proven_opaque(&[0xFF]));
    assert!(!header_proven_opaque(&[]));
}

#[test]
fn png_opacity_rules() {
    for ct in [0u8, 2, 3] {
        assert!(header_proven_opaque(&make_png(ct, &[], true)), "color_type {ct} opaque");
        assert!(
            header_proven_opaque(&make_png(ct, &[(b"gAMA", &[0; 4]), (b"PLTE", &[0; 3])], true)),
            "color_type {ct} with ancillary chunks"
        );
        assert!(
            !header_proven_opaque(&make_png(ct, &[(b"tRNS", &[0])], true)),
            "color_type {ct} with tRNS must be false"
        );
        assert!(
            !header_proven_opaque(&make_png(ct, &[], false)),
            "color_type {ct} without IDAT must be false"
        );
    }
    for ct in [1u8, 4, 5, 6, 7, 255] {
        assert!(!header_proven_opaque(&make_png(ct, &[], true)), "color_type {ct} must be false");
    }

    // Truncated before IDAT CRC finishes.
    let mut truncated = make_png(2, &[], true);
    truncated.truncate(8 + 25 + 10); // IHDR (25B) + partial IDAT header/crc
    assert!(!header_proven_opaque(&truncated));

    // Wrong first chunk or wrong IHDR length or duplicate IHDR.
    let mut bad_first = b"\x89PNG\r\n\x1a\n".to_vec();
    push_png_chunk(&mut bad_first, b"IDAT", &[0]);
    assert!(!header_proven_opaque(&bad_first));

    let mut bad_ihdr_len = b"\x89PNG\r\n\x1a\n".to_vec();
    push_png_chunk(&mut bad_ihdr_len, b"IHDR", &[0; 12]);
    push_png_chunk(&mut bad_ihdr_len, b"IDAT", &[0]);
    assert!(!header_proven_opaque(&bad_ihdr_len));

    assert!(!header_proven_opaque(&make_png(2, &[(b"IHDR", &[0; 13])], true)));

    // Chunk limit boundary: IHDR (1) + 4094 tEXt + IDAT (1) = 4096 chunks -> true.
    let at_limit: Vec<(&[u8; 4], &[u8])> = vec![(b"tEXt", &[]); 4094];
    assert!(header_proven_opaque(&make_png(2, &at_limit, true)));
    // 4095 tEXt pushes IDAT to chunk #4097 -> false.
    let over_limit: Vec<(&[u8; 4], &[u8])> = vec![(b"tEXt", &[]); 4095];
    assert!(!header_proven_opaque(&make_png(2, &over_limit, true)));

    // Oversized PNG chunk length (> 0x7FFF_FFFF) must reject cleanly without overflow.
    let mut huge_len = b"\x89PNG\r\n\x1a\n".to_vec();
    huge_len.extend_from_slice(&0x8000_0000u32.to_be_bytes());
    huge_len.extend_from_slice(b"IHDR");
    huge_len.extend_from_slice(&[0; 32]);
    assert!(!header_proven_opaque(&huge_len));
}

#[test]
fn webp_opacity_rules() {
    let vp8 = vp8_keyframe_payload();
    assert!(header_proven_opaque(&make_webp(&[(b"VP8 ", &vp8)])));

    // Odd-length VP8 payload (padded to even in RIFF).
    let mut vp8_odd = vp8.to_vec();
    vp8_odd.push(0x42);
    assert!(header_proven_opaque(&make_webp(&[(b"VP8 ", &vp8_odd)])));

    // Invalid VP8 start code / interframe bit.
    let mut bad_vp8 = vp8;
    bad_vp8[0] = 1;
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8 ", &bad_vp8)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8 ", &[0; 9])])));

    // VP8L bit-28 `alpha_is_used` is advisory, so ALL VP8L files must return false.
    let vp8l_no_alpha_flag = vp8l_payload(false, 0);
    let vp8l_alpha = vp8l_payload(true, 0);
    let vp8l_bad_ver = vp8l_payload(false, 1);
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8L", &vp8l_no_alpha_flag)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8L", &vp8l_alpha)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8L", &vp8l_bad_ver)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8L", &[0x00, 0, 0, 0, 0])])));

    // VP8X opaque (ICCP/EXIF/XMP bits allowed; 0x12 alpha|anim bits disallowed; must contain VP8 ).
    let mut vp8x_ok = [0u8; 10];
    vp8x_ok[0] = 0x20 | 0x08 | 0x04;
    assert!(header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"VP8 ", &vp8)])));
    assert!(header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"EXIF", &[1, 2, 3]), (b"VP8 ", &vp8)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"EXIF", &[1, 2, 3]), (b"VP8L", &vp8l_no_alpha_flag)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"VP8 ", &vp8), (b"VP8L", &vp8l_no_alpha_flag)])));

    // VP8X with alpha or animation flag.
    let mut vp8x_alpha = [0u8; 10];
    vp8x_alpha[0] = 0x10;
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_alpha), (b"VP8 ", &vp8)])));
    let mut vp8x_anim = [0u8; 10];
    vp8x_anim[0] = 0x02;
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_anim), (b"VP8 ", &vp8)])));

    // VP8X without flag but containing ALPH, ANIM, ANMF, or VP8L.
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"ALPH", &[0]), (b"VP8 ", &vp8)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"ANIM", &[0; 6]), (b"VP8 ", &vp8)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"ANMF", &[0; 16])])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"VP8L", &vp8l_alpha)])));
    // VP8X with no VP8 image chunk or wrong payload size.
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok)])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &vp8x_ok), (b"EXIF", &[1, 2, 3])])));
    assert!(!header_proven_opaque(&make_webp(&[(b"VP8X", &[0u8; 9]), (b"VP8 ", &vp8)])));

    // Unclean RIFF (trailing byte or truncated).
    let mut trailing = make_webp(&[(b"VP8 ", &vp8)]);
    trailing.push(0);
    assert!(!header_proven_opaque(&trailing));
    let mut truncated = make_webp(&[(b"VP8 ", &vp8)]);
    truncated.pop();
    assert!(!header_proven_opaque(&truncated));
}

#[test]
fn bmp_and_other_formats_opacity_rules() {
    for bpp in [1u16, 4, 8, 24] {
        assert!(header_proven_opaque(&make_bmp(40, bpp, 0, 54)), "BI_RGB {bpp}bpp");
        assert!(header_proven_opaque(&make_bmp(124, bpp, 0, 138)), "V5 BI_RGB {bpp}bpp");
    }
    // 16bpp, 32bpp, compressed, too short, BITMAPCOREHEADER (12), or truncated DIB.
    assert!(!header_proven_opaque(&make_bmp(40, 16, 0, 54)));
    assert!(!header_proven_opaque(&make_bmp(40, 32, 0, 54)));
    assert!(!header_proven_opaque(&make_bmp(40, 24, 3, 54))); // BI_BITFIELDS
    assert!(!header_proven_opaque(&make_bmp(40, 8, 1, 54))); // BI_RLE8
    assert!(!header_proven_opaque(&make_bmp(12, 24, 0, 54)));
    assert!(!header_proven_opaque(&make_bmp(40, 24, 0, 53)));
    assert!(!header_proven_opaque(&make_bmp(108, 24, 0, 100)));

    // GIF, AVIF, SVG, ICO, random bytes are conservatively false.
    assert!(!header_proven_opaque(b"GIF89a\x01\x00\x01\x00"));
    assert!(!header_proven_opaque(b"\x00\x00\x00\x1cftypavif"));
    assert!(!header_proven_opaque(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"));
    assert!(!header_proven_opaque(&[0x00, 0x00, 0x01, 0x00, 0x01, 0x00]));
    assert!(!header_proven_opaque(b"not an image"));
}
