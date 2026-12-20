#![forbid(unsafe_code)]
//! Unit tests for pure-Rust ICO/CUR decoding (PNG-in-ICO, BMP-in-ICO with 1-bpp AND mask,
//! multi-entry selection, and malformed/bounds-safety checks).

use super::decode_ico;
use crate::{ColorGamut, ImageLimits, RasterFormat, probe_raster_with_format};

fn build_ico(entries: &[(u8, u8, u16, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&0u16.to_le_bytes()); // reserved
    out.extend_from_slice(&1u16.to_le_bytes()); // ICO type
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    let mut offset = 6u32 + (entries.len() as u32) * 16;
    for &(w, h, bpp, payload) in entries {
        out.push(w);
        out.push(h);
        out.push(0); // color_count
        out.push(0); // reserved
        out.extend_from_slice(&1u16.to_le_bytes()); // planes
        out.extend_from_slice(&bpp.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += payload.len() as u32;
    }
    for &(_, _, _, payload) in entries {
        out.extend_from_slice(payload);
    }
    out
}

#[test]
fn ico_decodes_bmp_entry_with_and_mask_and_selects_highest_quality_entry() {
    // 2x2 32-bit BMP DIB (biHeight = 4 = 2 * 2) with bottom-up BGRA pixels + 1-bpp AND mask.
    // Top row: [red opaque, green opaque], Bottom row: [blue opaque, white masked-transparent].
    let mut dib = vec![0u8; 40];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&2i32.to_le_bytes());
    dib[8..12].copy_from_slice(&4i32.to_le_bytes()); // 2 * height
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    // XOR pixels (bottom row first):
    dib.extend_from_slice(&[255, 0, 0, 255, 255, 255, 255, 255]); // bottom: blue, white
    dib.extend_from_slice(&[0, 0, 255, 255, 0, 255, 0, 255]); // top: red, green
    // AND mask (bottom row first, 4 bytes per row): mask bit 1 = transparent
    // Bottom row: x=0 -> 0 (keep), x=1 -> 1 (transparent) => 0b0100_0000 = 0x40
    dib.extend_from_slice(&[0x40, 0, 0, 0]);
    // Top row: all opaque => 0x00
    dib.extend_from_slice(&[0x00, 0, 0, 0]);

    // Include a smaller 1x1 24-bit entry alongside the 2x2 32-bit entry to verify selection.
    let mut small_dib = vec![0u8; 40];
    small_dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    small_dib[4..8].copy_from_slice(&1i32.to_le_bytes());
    small_dib[8..12].copy_from_slice(&2i32.to_le_bytes());
    small_dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    small_dib[14..16].copy_from_slice(&24u16.to_le_bytes());
    small_dib.extend_from_slice(&[0, 0, 0, 0]); // 1x1 24bpp row padded to 4 bytes
    small_dib.extend_from_slice(&[0, 0, 0, 0]); // AND mask

    let ico = build_ico(&[(1, 1, 24, &small_dib), (2, 2, 32, &dib)]);
    let (info, fmt) = probe_raster_with_format(&ico, ImageLimits::new()).expect("probe BMP-in-ICO");
    assert_eq!(fmt, RasterFormat::Ico);
    assert_eq!(info.encoded_size, [2, 2]);

    let (w, h, rgba, gamut) = decode_ico(&ico, ImageLimits::new()).expect("decode BMP-in-ICO");
    assert_eq!((w, h, gamut), (2, 2, ColorGamut::Srgb));
    assert_eq!(
        rgba,
        vec![
            255, 0, 0, 255, 0, 255, 0, 255,
            0, 0, 255, 255, 255, 255, 255, 0,
        ]
    );
}

#[cfg(feature = "png")]
#[test]
fn ico_decodes_png_embedded_entry_and_roundtrips_through_decode() {
    let rgba_src = vec![
        10, 20, 30, 255, 40, 50, 60, 128,
        70, 80, 90, 64, 200, 100, 50, 255,
    ];
    let png = rune_codecs::png::encode_rgba8(2, 2, &rgba_src).unwrap();
    let ico = build_ico(&[(2, 2, 32, &png)]);
    let (info, fmt) = probe_raster_with_format(&ico, ImageLimits::new()).expect("probe PNG-in-ICO");
    assert_eq!(fmt, RasterFormat::Ico);
    assert_eq!(info.encoded_size, [2, 2]);

    let (w, h, rgba, gamut) = decode_ico(&ico, ImageLimits::new()).expect("decode PNG-in-ICO");
    assert_eq!((w, h, gamut), (2, 2, ColorGamut::Srgb));
    assert_eq!(rgba, rgba_src);

    let dec = crate::decode(&ico).expect("crate::decode PNG-in-ICO");
    assert_eq!((dec.mips[0].width, dec.mips[0].height), (2, 2));
}

#[test]
fn ico_rejects_malformed_truncated_and_out_of_bounds_entries() {
    assert!(decode_ico(b"", ImageLimits::new()).is_err());
    assert!(decode_ico(&[0, 0, 1, 0, 0, 0], ImageLimits::new()).is_err()); // 0 entries
    assert!(decode_ico(&[0, 0, 3, 0, 1, 0], ImageLimits::new()).is_err()); // bad type
    assert!(decode_ico(&[0, 0, 1, 0, 5, 0, 1, 1], ImageLimits::new()).is_err()); // truncated dir

    // Entry pointing past EOF.
    let mut oob = vec![0, 0, 1, 0, 1, 0];
    oob.extend_from_slice(&[16, 16, 0, 0, 1, 0, 32, 0]);
    oob.extend_from_slice(&100u32.to_le_bytes()); // length
    oob.extend_from_slice(&1000u32.to_le_bytes()); // offset past EOF
    assert!(decode_ico(&oob, ImageLimits::new()).is_err());

    // Dimension mismatch between directory (4x4) and embedded DIB (2x2).
    let mut dib = vec![0u8; 40];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&2i32.to_le_bytes());
    dib[8..12].copy_from_slice(&4i32.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&[0u8; 16 + 8]);
    let mismatch = build_ico(&[(4, 4, 32, &dib)]);
    assert!(decode_ico(&mismatch, ImageLimits::new()).is_err());
}

fn make_ico_dib_32(w: usize, h: usize, rows_bgra: &[[u8; 4]], mask_rows: &[u8]) -> Vec<u8> {
    let mut dib = vec![0u8; 40];
    dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    dib[4..8].copy_from_slice(&(w as i32).to_le_bytes());
    dib[8..12].copy_from_slice(&((h * 2) as i32).to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&32u16.to_le_bytes());
    for y in 0..h {
        let src_y = h - 1 - y;
        for x in 0..w {
            dib.extend_from_slice(&rows_bgra[src_y * w + x]);
        }
    }
    dib.extend_from_slice(mask_rows);
    dib
}

#[test]
fn ico_and_mask_odd_widths_multi_byte_and_zero_alpha_promotion() {
    // 25x2 exercises 3 full mask bytes per row (0x00 skip, 0xFF clear, 0xA5 mixed) plus 1
    // trailing pixel with non-zero padding bits in the same byte, across both rows.
    let (w, h) = (25usize, 2usize);
    let mask_stride = w.div_ceil(32) * 4; // 4 bytes
    let mut pixels_bgra = Vec::with_capacity(w * h);
    for y in 0..h {
        for x in 0..w {
            // All-zero alpha promotes to 255 before the AND mask clears masked pixels to 0.
            pixels_bgra.push([(x as u8) * 3, (y as u8) * 90 + 10, (x as u8) * 5 + 20, 0]);
        }
    }
    let bot_mask = [0x00u8, 0xFF, 0xA5, 0b1111_1111]; // x=24 masked; lower 7 pad bits ignored
    let top_mask = [0xFFu8, 0x00, 0x5A, 0b0111_1111]; // x=24 kept; lower 7 pad bits ignored
    assert_eq!(bot_mask.len(), mask_stride);
    let mut mask_rows = Vec::new();
    mask_rows.extend_from_slice(&bot_mask);
    mask_rows.extend_from_slice(&top_mask);

    let dib = make_ico_dib_32(w, h, &pixels_bgra, &mask_rows);
    let ico = build_ico(&[(w as u8, h as u8, 32, &dib)]);
    let (dw, dh, rgba, gamut) = decode_ico(&ico, ImageLimits::new()).expect("decode 25x2 ICO");
    assert_eq!((dw, dh, gamut), (25, 2, ColorGamut::Srgb));
    for y in 0..h {
        let mrow = if y == 0 { &top_mask } else { &bot_mask };
        for x in 0..w {
            let [b, g, r, _] = pixels_bgra[y * w + x];
            let masked = (mrow[x / 8] & (1 << (7 - (x & 7)))) != 0;
            let expected_a = if masked { 0 } else { 255 };
            assert_eq!(&rgba[(y * w + x) * 4..(y * w + x) * 4 + 4], &[r, g, b, expected_a]);
        }
    }
}

#[test]
fn ico_cur_type_tie_break_rle8_and_mask_size_validation() {
    // Two 1x1 32-bit entries with equal score: first entry wins; CUR type (2) accepted.
    let red_dib = make_ico_dib_32(1, 1, &[[0, 0, 255, 255]], &[0, 0, 0, 0]);
    let blue_dib = make_ico_dib_32(1, 1, &[[255, 0, 0, 255]], &[0, 0, 0, 0]);
    let mut cur = build_ico(&[(1, 1, 32, &red_dib), (1, 1, 32, &blue_dib)]);
    cur[2] = 2; // CUR
    let (_, _, rgba, _) = decode_ico(&cur, ImageLimits::new()).expect("decode CUR");
    assert_eq!(rgba, vec![255, 0, 0, 255]);

    // BI_RLE8 BMP-in-ICO (2x2) with delta skip and trailing 1-bpp AND mask.
    let mut rle_dib = vec![0u8; 40];
    rle_dib[0..4].copy_from_slice(&40u32.to_le_bytes());
    rle_dib[4..8].copy_from_slice(&2i32.to_le_bytes());
    rle_dib[8..12].copy_from_slice(&4i32.to_le_bytes());
    rle_dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    rle_dib[14..16].copy_from_slice(&8u16.to_le_bytes());
    rle_dib[16..20].copy_from_slice(&1u32.to_le_bytes()); // BI_RLE8
    rle_dib[32..36].copy_from_slice(&1u32.to_le_bytes()); // colors_used = 1
    rle_dib.extend_from_slice(&[0, 255, 0, 0]); // index 0 = green
    // Bottom row: skip x=0 via delta(1, 0), write green at x=1; EOL; top row: 2x green; EOF.
    rle_dib.extend_from_slice(&[0, 2, 1, 0, 1, 0, 0, 0, 2, 0, 0, 1]);
    // AND mask (bottom-up): bottom = 0x00, top = 0x80 (mask x=0 transparent).
    rle_dib.extend_from_slice(&[0x00, 0, 0, 0, 0x80, 0, 0, 0]);
    let rle_ico = build_ico(&[(2, 2, 8, &rle_dib)]);
    let (_, _, rgba_rle, _) = decode_ico(&rle_ico, ImageLimits::new()).expect("decode RLE8 ICO");
    assert_eq!(
        rgba_rle,
        vec![
            0, 255, 0, 0, 0, 255, 0, 255, // top: masked green, opaque green
            0, 0, 0, 0, 0, 255, 0, 255, // bottom: skipped transparent, opaque green
        ],
    );

    // Missing AND mask is accepted when consumed == payload.len().
    let no_mask_dib = make_ico_dib_32(1, 1, &[[10, 20, 30, 200]], &[]);
    let no_mask_ico = build_ico(&[(1, 1, 32, &no_mask_dib)]);
    let (_, _, rgba_nm, _) = decode_ico(&no_mask_ico, ImageLimits::new()).expect("no AND mask");
    assert_eq!(rgba_nm, vec![30, 20, 10, 200]);

    // Truncated AND mask is rejected with size mismatch.
    let short_mask_dib = make_ico_dib_32(1, 1, &[[10, 20, 30, 200]], &[0, 0]);
    assert!(decode_ico(&build_ico(&[(1, 1, 32, &short_mask_dib)]), ImageLimits::new()).is_err());

    // Zero-length entry is rejected.
    assert!(decode_ico(&build_ico(&[(1, 1, 32, &[])]), ImageLimits::new()).is_err());

    // Invalid planes (> 256) on a lower-scored entry is still rejected.
    let mut bad_planes = build_ico(&[(1, 1, 8, &red_dib), (1, 1, 32, &red_dib)]);
    bad_planes[6 + 4..6 + 6].copy_from_slice(&300u16.to_le_bytes());
    assert!(decode_ico(&bad_planes, ImageLimits::new()).is_err());
}
