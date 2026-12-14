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
    let mut png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().unwrap();
        w.write_image_data(&rgba_src).unwrap();
    }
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