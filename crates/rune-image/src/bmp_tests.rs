#![forbid(unsafe_code)]
//! Unit tests for pure-Rust BMP decoding (`1`/`4`/`8`/`16`/`24`/`32`-bit `BI_RGB`,
//! `BI_BITFIELDS`, `BI_ALPHABITFIELDS`, `BI_RLE8`, `BI_RLE4`, OS/2 core headers, top-down and
//! bottom-up rows, and malformed/oversized bounds safety).

use super::decode_bmp;
use crate::ImageLimits;

fn make_bmp(dib: &[u8], pixel_offset: u32, tail: &[u8]) -> Vec<u8> {
    let total = 14u32 + dib.len() as u32 + tail.len() as u32;
    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&pixel_offset.to_le_bytes());
    out.extend_from_slice(dib);
    out.extend_from_slice(tail);
    out
}

fn make_dib_header(size: usize, w: i32, h: i32, bpp: u16, comp: u32, clr_used: u32) -> Vec<u8> {
    let mut dib = vec![0u8; size];
    dib[0..4].copy_from_slice(&(size as u32).to_le_bytes());
    dib[4..8].copy_from_slice(&w.to_le_bytes());
    dib[8..12].copy_from_slice(&h.to_le_bytes());
    dib[12..14].copy_from_slice(&1u16.to_le_bytes());
    dib[14..16].copy_from_slice(&bpp.to_le_bytes());
    dib[16..20].copy_from_slice(&comp.to_le_bytes());
    dib[32..36].copy_from_slice(&clr_used.to_le_bytes());
    dib
}

#[test]
fn bmp_24bit_bottom_up_and_top_down_with_row_padding() {
    // 3x2 image: row stride = ceil(3*3 / 4)*4 = 12 bytes (3 bytes padding per row).
    // Top row: red, green, blue. Bottom row: yellow, cyan, white.
    let top = [0u8, 0, 255, 0, 255, 0, 255, 0, 0, 0xAA, 0xBB, 0xCC];
    let bot = [0u8, 255, 255, 255, 255, 0, 255, 255, 255, 0x11, 0x22, 0x33];
    let expected = vec![
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255,
        255, 255, 0, 255, 0, 255, 255, 255, 255, 255, 255, 255,
    ];

    let dib_bu = make_dib_header(40, 3, 2, 24, 0, 0);
    let mut px_bu = Vec::new();
    px_bu.extend_from_slice(&bot);
    px_bu.extend_from_slice(&top);
    let bmp_bu = make_bmp(&dib_bu, 54, &px_bu);
    assert_eq!(decode_bmp(&bmp_bu, ImageLimits::new()).unwrap(), (3, 2, expected.clone()));

    let dib_td = make_dib_header(40, 3, -2, 24, 0, 0);
    let mut px_td = Vec::new();
    px_td.extend_from_slice(&top);
    px_td.extend_from_slice(&bot);
    let bmp_td = make_bmp(&dib_td, 54, &px_td);
    assert_eq!(decode_bmp(&bmp_td, ImageLimits::new()).unwrap(), (3, 2, expected));
}

#[test]
fn bmp_32bit_v4_bitfields_top_down_and_bottom_up_preserve_alpha() {
    let mut dib_td = make_dib_header(108, 2, -2, 32, 3, 0);
    dib_td[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes()); // R
    dib_td[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes()); // G
    dib_td[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes()); // B
    dib_td[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes()); // A

    let top = [10u8, 20, 30, 128, 40, 50, 60, 0];
    let bot = [70u8, 80, 90, 255, 100, 110, 120, 64];
    let expected = vec![
        30, 20, 10, 128, 60, 50, 40, 0,
        90, 80, 70, 255, 120, 110, 100, 64,
    ];

    let mut px_td = Vec::new();
    px_td.extend_from_slice(&top);
    px_td.extend_from_slice(&bot);
    let bmp_td = make_bmp(&dib_td, 122, &px_td);
    assert_eq!(decode_bmp(&bmp_td, ImageLimits::new()).unwrap(), (2, 2, expected.clone()));

    let mut dib_bu = dib_td;
    dib_bu[8..12].copy_from_slice(&2i32.to_le_bytes());
    let mut px_bu = Vec::new();
    px_bu.extend_from_slice(&bot);
    px_bu.extend_from_slice(&top);
    let bmp_bu = make_bmp(&dib_bu, 122, &px_bu);
    assert_eq!(decode_bmp(&bmp_bu, ImageLimits::new()).unwrap(), (2, 2, expected));
}

#[test]
fn bmp_1bit_4bit_8bit_palettized_and_16bit_rgb565_decode_cleanly() {
    // 1-bit 2x1: palette [black, red], pixel bits = 0b0100_0000 (0 then 1)
    let mut dib1 = make_dib_header(40, 2, -1, 1, 0, 2);
    dib1.extend_from_slice(&[0, 0, 0, 0, 0, 0, 255, 0]);
    let bmp1 = make_bmp(&dib1, 14 + dib1.len() as u32, &[0b0100_0000, 0, 0, 0]);
    assert_eq!(decode_bmp(&bmp1, ImageLimits::new()).unwrap(), (2, 1, vec![0, 0, 0, 255, 255, 0, 0, 255]));

    // 4-bit 2x1: palette [blue, green], pixel byte = 0x01
    let mut dib4 = make_dib_header(40, 2, -1, 4, 0, 2);
    dib4.extend_from_slice(&[255, 0, 0, 0, 0, 255, 0, 0]);
    let bmp4 = make_bmp(&dib4, 14 + dib4.len() as u32, &[0x01, 0, 0, 0]);
    assert_eq!(decode_bmp(&bmp4, ImageLimits::new()).unwrap(), (2, 1, vec![0, 0, 255, 255, 0, 255, 0, 255]));

    // 8-bit 2x1: palette [red, white]
    let mut dib8 = make_dib_header(40, 2, -1, 8, 0, 2);
    dib8.extend_from_slice(&[0, 0, 255, 0, 255, 255, 255, 0]);
    let bmp8 = make_bmp(&dib8, 14 + dib8.len() as u32, &[1, 0, 0, 0]);
    assert_eq!(decode_bmp(&bmp8, ImageLimits::new()).unwrap(), (2, 1, vec![255, 255, 255, 255, 255, 0, 0, 255]));

    // 16-bit RGB565 via 40-byte BI_BITFIELDS
    let mut dib16 = make_dib_header(40, 2, -1, 16, 3, 0);
    dib16.extend_from_slice(&0xF800u32.to_le_bytes());
    dib16.extend_from_slice(&0x07E0u32.to_le_bytes());
    dib16.extend_from_slice(&0x001Fu32.to_le_bytes());
    let mut px16 = Vec::new();
    px16.extend_from_slice(&0xF800u16.to_le_bytes()); // red
    px16.extend_from_slice(&0x07E0u16.to_le_bytes()); // green
    let bmp16 = make_bmp(&dib16, 14 + dib16.len() as u32, &px16);
    assert_eq!(decode_bmp(&bmp16, ImageLimits::new()).unwrap(), (2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]));
}

#[test]
fn bmp_rejects_malformed_truncated_and_over_budget_inputs() {
    assert!(decode_bmp(b"", ImageLimits::new()).is_err());
    assert!(decode_bmp(b"BM\x00\x00", ImageLimits::new()).is_err());

    // Zero / negative width, i32::MIN height, invalid bpp.
    for (w, h, bpp) in [(0, 1, 24), (-4, 4, 24), (4, 0, 24), (4, i32::MIN, 24), (4, 4, 13)] {
        let dib = make_dib_header(40, w, h, bpp, 0, 0);
        let bmp = make_bmp(&dib, 54, &[0u8; 64]);
        assert!(decode_bmp(&bmp, ImageLimits::new()).is_err(), "expected error for {w}x{h}@{bpp}");
    }

    // Truncated pixel payload.
    let dib = make_dib_header(40, 4, -4, 32, 0, 0);
    let trunc = make_bmp(&dib, 54, &[0u8; 16]);
    assert!(decode_bmp(&trunc, ImageLimits::new()).is_err());

    // Over ImageLimits max_side / max_alloc rejected before allocation.
    let huge_dib = make_dib_header(40, 10_000, -10_000, 32, 0, 0);
    let huge = make_bmp(&huge_dib, 54, &[]);
    assert!(decode_bmp(&huge, ImageLimits::new()).is_err());

    let tight_dib = make_dib_header(40, 8, -8, 32, 0, 0);
    let tight_bmp = make_bmp(&tight_dib, 54, &[0u8; 256]);
    assert!(decode_bmp(&tight_bmp, ImageLimits::new().with_max_side(4)).is_err());
    assert!(decode_bmp(&tight_bmp, ImageLimits::new().with_max_alloc(128)).is_err());
}

#[test]
fn bmp_32bit_v4_v5_bi_rgb_promotes_all_zero_bgrx_to_opaque_and_preserves_bgra_alpha() {
    // 32-bit V4 BI_RGB with all-zero alpha bytes (standard BGRX opaque bitmap) must render opaque.
    for header_size in [108usize, 124] {
        let dib = make_dib_header(header_size, 2, -1, 32, 0, 0);
        let bgrx = [10u8, 20, 30, 0, 40, 50, 60, 0];
        let bmp = make_bmp(&dib, (14 + header_size) as u32, &bgrx);
        assert_eq!(
            decode_bmp(&bmp, ImageLimits::new()).unwrap(),
            (2, 1, vec![30, 20, 10, 255, 60, 50, 40, 255]),
            "32-bit V{header_size} BI_RGB BGRX must promote all-zero alpha to opaque 255",
        );

        // Genuine 32-bit V4/V5 BI_RGB BGRA with any non-zero alpha preserves per-pixel transparency.
        let bgra = [10u8, 20, 30, 0, 40, 50, 60, 128];
        let bmp_a = make_bmp(&dib, (14 + header_size) as u32, &bgra);
        assert_eq!(
            decode_bmp(&bmp_a, ImageLimits::new()).unwrap(),
            (2, 1, vec![30, 20, 10, 0, 60, 50, 40, 128]),
            "32-bit V{header_size} BI_RGB BGRA must preserve transparency when non-zero alpha exists",
        );
    }
}