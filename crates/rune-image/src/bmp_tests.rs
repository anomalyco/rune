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

fn make_os2_bmp(w: u16, h: u16, bpp: u16, palette_bgr: &[u8], pixels: &[u8]) -> Vec<u8> {
    let mut dib = Vec::with_capacity(12);
    dib.extend_from_slice(&12u32.to_le_bytes());
    dib.extend_from_slice(&w.to_le_bytes());
    dib.extend_from_slice(&h.to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&bpp.to_le_bytes());
    let mut tail = Vec::with_capacity(palette_bgr.len() + pixels.len());
    tail.extend_from_slice(palette_bgr);
    tail.extend_from_slice(pixels);
    make_bmp(&dib, (14 + 12 + palette_bgr.len()) as u32, &tail)
}

#[test]
fn bmp_odd_widths_and_tile_boundaries_top_down_and_bottom_up() {
    // Include widths crossing 4-byte row padding and the 256-pixel stack tile boundary.
    let dims = [(1usize, 1usize), (3, 3), (5, 2), (7, 1), (8, 2), (9, 1), (259, 2)];
    let pal16: [[u8; 4]; 16] = core::array::from_fn(|i| {
        [(i as u8).wrapping_mul(17), (i as u8).wrapping_mul(31), (i as u8).wrapping_mul(53), 255]
    });
    let pal16_bgrx: Vec<u8> = pal16.iter().flat_map(|&[r, g, b, _]| [b, g, r, 0]).collect();

    for &(w, h) in &dims {
        for top_down in [false, true] {
            let signed_h = if top_down { -(h as i32) } else { h as i32 };

            // 1-bpp
            let stride1 = w.div_ceil(32) * 4;
            let mut px1 = vec![0xAAu8; stride1 * h];
            let mut exp1 = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let row = &mut px1[src_y * stride1..(src_y + 1) * stride1];
                for x in 0..w {
                    let bit = ((x * 3 + y * 5 + 1) & 1) as u8;
                    let shift = 7 - (x & 7);
                    row[x / 8] = (row[x / 8] & !(1 << shift)) | (bit << shift);
                    exp1.extend_from_slice(&pal16[usize::from(bit)]);
                }
            }
            let dib1 = make_dib_header(40, w as i32, signed_h, 1, 0, 2);
            let mut tail1 = pal16_bgrx[..8].to_vec();
            tail1.extend_from_slice(&px1);
            let bmp1 = make_bmp(&dib1, (14 + 40 + 8) as u32, &tail1);
            assert_eq!(decode_bmp(&bmp1, ImageLimits::new()).unwrap(), (w as u32, h as u32, exp1));

            // 4-bpp
            let stride4 = (w * 4).div_ceil(32) * 4;
            let mut px4 = vec![0xDEu8; stride4 * h];
            let mut exp4 = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let row = &mut px4[src_y * stride4..(src_y + 1) * stride4];
                for x in 0..w {
                    let nib = ((x * 7 + y * 11) & 0x0F) as u8;
                    if x & 1 == 0 {
                        row[x / 2] = (row[x / 2] & 0x0F) | (nib << 4);
                    } else {
                        row[x / 2] = (row[x / 2] & 0xF0) | nib;
                    }
                    exp4.extend_from_slice(&pal16[usize::from(nib)]);
                }
            }
            let dib4 = make_dib_header(40, w as i32, signed_h, 4, 0, 16);
            let mut tail4 = pal16_bgrx.clone();
            tail4.extend_from_slice(&px4);
            let bmp4 = make_bmp(&dib4, (14 + 40 + pal16_bgrx.len()) as u32, &tail4);
            assert_eq!(decode_bmp(&bmp4, ImageLimits::new()).unwrap(), (w as u32, h as u32, exp4));

            // 8-bpp
            let stride8 = (w * 8).div_ceil(32) * 4;
            let mut px8 = vec![0xEEu8; stride8 * h];
            let mut exp8 = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let row = &mut px8[src_y * stride8..(src_y + 1) * stride8];
                for x in 0..w {
                    let idx = ((x * 5 + y * 13) & 0x0F) as u8;
                    row[x] = idx;
                    exp8.extend_from_slice(&pal16[usize::from(idx)]);
                }
            }
            let dib8 = make_dib_header(40, w as i32, signed_h, 8, 0, 16);
            let mut tail8 = pal16_bgrx.clone();
            tail8.extend_from_slice(&px8);
            let bmp8 = make_bmp(&dib8, (14 + 40 + pal16_bgrx.len()) as u32, &tail8);
            assert_eq!(decode_bmp(&bmp8, ImageLimits::new()).unwrap(), (w as u32, h as u32, exp8));

            // 24-bpp
            let stride24 = (w * 24).div_ceil(32) * 4;
            let mut px24 = vec![0xCCu8; stride24 * h];
            let mut exp24 = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let row = &mut px24[src_y * stride24..(src_y + 1) * stride24];
                for x in 0..w {
                    let r = (x as u8).wrapping_mul(3);
                    let g = (y as u8).wrapping_mul(71);
                    let b = ((x + y) as u8).wrapping_mul(19);
                    row[x * 3..x * 3 + 3].copy_from_slice(&[b, g, r]);
                    exp24.extend_from_slice(&[r, g, b, 255]);
                }
            }
            let dib24 = make_dib_header(40, w as i32, signed_h, 24, 0, 0);
            let bmp24 = make_bmp(&dib24, 54, &px24);
            assert_eq!(decode_bmp(&bmp24, ImageLimits::new()).unwrap(), (w as u32, h as u32, exp24));

            // 32-bpp V1 BI_RGB (BGRX — fourth byte ignored even when non-zero)
            let mut px32 = vec![0u8; w * 4 * h];
            let mut exp32 = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                let src_y = if top_down { y } else { h - 1 - y };
                let row = &mut px32[src_y * w * 4..(src_y + 1) * w * 4];
                for x in 0..w {
                    let r = (x as u8).wrapping_add(11);
                    let g = (y as u8).wrapping_add(29);
                    let b = (x as u8).wrapping_mul(9);
                    row[x * 4..x * 4 + 4].copy_from_slice(&[b, g, r, 0x37]);
                    exp32.extend_from_slice(&[r, g, b, 255]);
                }
            }
            let dib32 = make_dib_header(40, w as i32, signed_h, 32, 0, 0);
            let bmp32 = make_bmp(&dib32, 54, &px32);
            assert_eq!(decode_bmp(&bmp32, ImageLimits::new()).unwrap(), (w as u32, h as u32, exp32));
        }
    }
}

#[test]
fn bmp_out_of_range_palette_indices_and_os2_core_header() {
    // 8-bpp with colors_used = 2; index 7 falls back to opaque black [0, 0, 0, 255].
    let mut dib8 = make_dib_header(40, 3, -1, 8, 0, 2);
    dib8.extend_from_slice(&[10, 20, 30, 0, 40, 50, 60, 0]);
    let bmp8 = make_bmp(&dib8, 14 + dib8.len() as u32, &[0, 7, 1, 0xFF]);
    assert_eq!(
        decode_bmp(&bmp8, ImageLimits::new()).unwrap(),
        (3, 1, vec![30, 20, 10, 255, 0, 0, 0, 255, 60, 50, 40, 255]),
    );

    // 4-bpp with colors_used = 1; low nibble 5 falls back to opaque black.
    let mut dib4 = make_dib_header(40, 2, -1, 4, 0, 1);
    dib4.extend_from_slice(&[0, 0, 200, 0]);
    let bmp4 = make_bmp(&dib4, 14 + dib4.len() as u32, &[0x05, 0, 0, 0]);
    assert_eq!(
        decode_bmp(&bmp4, ImageLimits::new()).unwrap(),
        (2, 1, vec![200, 0, 0, 255, 0, 0, 0, 255]),
    );

    // OS/2 12-byte BITMAPCOREHEADER (3-byte BGR palette entries), bottom-up 2x2 1-bpp.
    let os2 = make_os2_bmp(
        2,
        2,
        1,
        &[255, 0, 0, 0, 255, 0], // index 0 = blue, index 1 = green
        &[0b1000_0000, 0, 0, 0, 0b0100_0000, 0, 0, 0],
    );
    assert_eq!(
        decode_bmp(&os2, ImageLimits::new()).unwrap(),
        (
            2,
            2,
            vec![
                0, 0, 255, 255, 0, 255, 0, 255, // top
                0, 255, 0, 255, 0, 0, 255, 255, // bottom
            ],
        ),
    );

    // Truncated palette with in-bounds pixel slice is rejected cleanly before pixel allocation.
    let trunc_pal = make_dib_header(40, 1, -1, 8, 0, 16);
    let bmp_bad_pal = make_bmp(&trunc_pal, 54, &[0u8; 4]);
    assert!(decode_bmp(&bmp_bad_pal, ImageLimits::new()).is_err());
}

#[test]
fn bmp_16bit_and_32bit_bitfields_and_alphabitfields_exact_rounding() {
    // 16-bit BI_RGB RGB555: verify every 5-bit value 0..=31 matches rounded `(v * 255 + 15) / 31`.
    let dib555 = make_dib_header(40, 32, -1, 16, 0, 0);
    let mut px555 = Vec::with_capacity(64);
    let mut exp555 = Vec::with_capacity(128);
    for v in 0u16..32 {
        let word = (v << 10) | (v << 5) | v;
        px555.extend_from_slice(&word.to_le_bytes());
        let c = ((u32::from(v) * 255 + 15) / 31) as u8;
        exp555.extend_from_slice(&[c, c, c, 255]);
    }
    assert_eq!(exp555[3 * 4], 25); // 3 -> 25, not bit-replicated 24
    let bmp555 = make_bmp(&dib555, 54, &px555);
    assert_eq!(decode_bmp(&bmp555, ImageLimits::new()).unwrap(), (32, 1, exp555));

    // 16-bit BI_BITFIELDS RGB565: verify every 6-bit green value 0..=63.
    let mut dib565 = make_dib_header(40, 64, -1, 16, 3, 0);
    dib565.extend_from_slice(&0xF800u32.to_le_bytes());
    dib565.extend_from_slice(&0x07E0u32.to_le_bytes());
    dib565.extend_from_slice(&0x001Fu32.to_le_bytes());
    let mut px565 = Vec::with_capacity(128);
    let mut exp565 = Vec::with_capacity(256);
    for v in 0u16..64 {
        px565.extend_from_slice(&(v << 5).to_le_bytes());
        let g = ((u32::from(v) * 255 + 31) / 63) as u8;
        exp565.extend_from_slice(&[0, g, 0, 255]);
    }
    let bmp565 = make_bmp(&dib565, 14 + dib565.len() as u32, &px565);
    assert_eq!(decode_bmp(&bmp565, ImageLimits::new()).unwrap(), (64, 1, exp565));

    // 16-bit BI_ALPHABITFIELDS ARGB1555 (3x1 odd width with 2-byte row pad).
    let mut dib1555 = make_dib_header(40, 3, -1, 16, 6, 0);
    dib1555.extend_from_slice(&0x7C00u32.to_le_bytes());
    dib1555.extend_from_slice(&0x03E0u32.to_le_bytes());
    dib1555.extend_from_slice(&0x001Fu32.to_le_bytes());
    dib1555.extend_from_slice(&0x8000u32.to_le_bytes());
    let mut px1555 = Vec::new();
    px1555.extend_from_slice(&0xFC00u16.to_le_bytes()); // a=1, r=31
    px1555.extend_from_slice(&0x03E0u16.to_le_bytes()); // a=0, g=31
    px1555.extend_from_slice(&0x801Fu16.to_le_bytes()); // a=1, b=31
    px1555.extend_from_slice(&[0xFF, 0xFF]); // pad
    let bmp1555 = make_bmp(&dib1555, 14 + dib1555.len() as u32, &px1555);
    assert_eq!(
        decode_bmp(&bmp1555, ImageLimits::new()).unwrap(),
        (3, 1, vec![255, 0, 0, 255, 0, 255, 0, 0, 0, 0, 255, 255]),
    );

    // Standalone 32-bit V4 BI_BITFIELDS BGRA with all-zero alpha stays transparent (not promoted).
    let mut dib_bf = make_dib_header(108, 2, -1, 32, 3, 0);
    dib_bf[40..44].copy_from_slice(&0x00FF_0000u32.to_le_bytes());
    dib_bf[44..48].copy_from_slice(&0x0000_FF00u32.to_le_bytes());
    dib_bf[48..52].copy_from_slice(&0x0000_00FFu32.to_le_bytes());
    dib_bf[52..56].copy_from_slice(&0xFF00_0000u32.to_le_bytes());
    let bmp_bf = make_bmp(&dib_bf, 122, &[10, 20, 30, 0, 40, 50, 60, 0]);
    assert_eq!(
        decode_bmp(&bmp_bf, ImageLimits::new()).unwrap(),
        (2, 1, vec![30, 20, 10, 0, 60, 50, 40, 0]),
    );

    // 32-bit 40-byte BI_ALPHABITFIELDS with custom RGBA masks keeps all-zero alpha transparent.
    let mut dib_rgba = make_dib_header(40, 1, -1, 32, 6, 0);
    dib_rgba.extend_from_slice(&0x0000_00FFu32.to_le_bytes());
    dib_rgba.extend_from_slice(&0x0000_FF00u32.to_le_bytes());
    dib_rgba.extend_from_slice(&0x00FF_0000u32.to_le_bytes());
    dib_rgba.extend_from_slice(&0xFF00_0000u32.to_le_bytes());
    let bmp_rgba = make_bmp(&dib_rgba, 14 + dib_rgba.len() as u32, &[12, 34, 56, 0]);
    assert_eq!(decode_bmp(&bmp_rgba, ImageLimits::new()).unwrap(), (1, 1, vec![12, 34, 56, 0]));
}

#[test]
fn bmp_rle8_and_rle4_delta_skip_runs_clipping_and_truncation() {
    let pal = [
        0u8, 0, 255, 0, // 0: red
        0, 255, 0, 0, // 1: green
        255, 0, 0, 0, // 2: blue
    ];
    let r = [255u8, 0, 0, 255];
    let g = [0, 255, 0, 255];
    let b = [0, 0, 255, 255];
    let k = [0, 0, 0, 255]; // out-of-range palette fallback
    let z = [0, 0, 0, 0]; // unwritten RLE pixel (transparent black)

    // 5x4 BI_RLE8 (bottom-up: y=0 bottom .. y=3 top):
    // - y=0: run(2, 0) -> [r, r], delta(1, 0) -> skip x=2, run(4, 1) -> [g, g] (clipped past w=5)
    // - EOL -> x=0, y=1: odd abs(3) [2, 9, 1] + pad 0x00 -> [b, k, g, z, z]
    // - EOL -> x=0, y=2: even abs(4) [0, 1, 2, 0] (no pad byte) -> [r, g, b, r, z]
    // - delta(0, 1) -> x=4, y=3: run(1, 0) -> [z, z, z, z, r]
    // - EOF
    let rle8 = [
        2, 0, 0, 2, 1, 0, 4, 1, 0, 0, // y=0
        0, 3, 2, 9, 1, 0, 0, 0, // y=1 (odd abs run with 1-byte pad)
        0, 4, 0, 1, 2, 0, // y=2 (even abs run, no pad)
        0, 2, 0, 1, 1, 0, // y=3
        0, 1, // EOF
    ];
    let mut dib8 = make_dib_header(40, 5, 4, 8, 1, 3);
    dib8.extend_from_slice(&pal);
    let bmp8 = make_bmp(&dib8, 14 + dib8.len() as u32, &rle8);
    let exp8: Vec<u8> = [z, z, z, z, r, r, g, b, r, z, b, k, g, z, z, r, r, z, g, g]
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(decode_bmp(&bmp8, ImageLimits::new()).unwrap(), (5, 4, exp8));

    // 5x3 BI_RLE4 (bottom-up: y=0 bottom .. y=2 top):
    // - y=0: run(3, 0x01) -> [r, g, r], delta(1, 0) -> skip x=3, run(3, 0x20) -> [b] (clipped)
    // - EOL -> x=0, y=1: abs(5) [0x01, 0x20, 0x19] (3 bytes + 1 pad byte) -> [r, g, b, r, g]
    // - EOL -> x=0, y=2: abs(4) [0x12, 0x90] (2 bytes, no pad byte) -> [g, b, k, r, z]
    // - EOF
    let rle4 = [
        3, 0x01, 0, 2, 1, 0, 3, 0x20, 0, 0, // y=0
        0, 5, 0x01, 0x20, 0x19, 0x00, 0, 0, // y=1 (3 raw bytes -> 1 pad byte; low nibble ignored)
        0, 4, 0x12, 0x90, // y=2 (2 raw bytes -> no pad byte)
        0, 1, // EOF
    ];
    let mut dib4 = make_dib_header(40, 5, 3, 4, 2, 3);
    dib4.extend_from_slice(&pal);
    let bmp4 = make_bmp(&dib4, 14 + dib4.len() as u32, &rle4);
    let exp4: Vec<u8> = [g, b, k, r, z, r, g, b, r, g, r, g, r, z, b]
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(decode_bmp(&bmp4, ImageLimits::new()).unwrap(), (5, 3, exp4));

    // Truncated delta, truncated absolute run, and top-down RLE are rejected.
    let mut bad_delta = make_dib_header(40, 2, 2, 8, 1, 3);
    bad_delta.extend_from_slice(&pal);
    assert!(decode_bmp(&make_bmp(&bad_delta, 14 + bad_delta.len() as u32, &[0, 2, 1]), ImageLimits::new()).is_err());
    assert!(decode_bmp(&make_bmp(&bad_delta, 14 + bad_delta.len() as u32, &[0, 3, 1, 2]), ImageLimits::new()).is_err());
    let mut td_rle = make_dib_header(40, 2, -2, 8, 1, 3);
    td_rle.extend_from_slice(&pal);
    let td_err = decode_bmp(&make_bmp(&td_rle, 14 + td_rle.len() as u32, &[0, 1]), ImageLimits::new())
        .unwrap_err();
    assert_eq!(td_err.0, "BMP: top-down RLE BMP is invalid");
}
