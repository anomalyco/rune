use super::*;

#[test]
fn decode_mask_unpacks_1_2_4_and_8_bpp_packed_and_byte_aligned() {
    // 1bpp packed: 3x2 = 6 pixels -> 0b101_010_00 = 0xA8
    let m1p = MaskData { bpp: 1, is_packed: true, data: &[0b1010_1000] };
    assert_eq!(decode_mask(&m1p, 3, 2).unwrap(), vec![255, 0, 255, 0, 255, 0]);

    // 1bpp byte-aligned rows: 3x2 -> 1 byte per row
    let m1a = MaskData { bpp: 1, is_packed: false, data: &[0b1010_0000, 0b0100_0000] };
    assert_eq!(decode_mask(&m1a, 3, 2).unwrap(), vec![255, 0, 255, 0, 255, 0]);

    // 2bpp packed: 4x1 = [0, 1, 2, 3] -> 0b00_01_10_11 = 0x1B
    let m2p = MaskData { bpp: 2, is_packed: true, data: &[0x1B] };
    assert_eq!(decode_mask(&m2p, 4, 1).unwrap(), vec![0, 85, 170, 255]);

    // 2bpp byte-aligned: 3x2 -> 1 byte per row
    let m2a = MaskData { bpp: 2, is_packed: false, data: &[0b11_10_01_00, 0b00_01_10_00] };
    assert_eq!(decode_mask(&m2a, 3, 2).unwrap(), vec![255, 170, 85, 0, 85, 170]);

    // 4bpp packed: 3x2 -> [15, 8, 1, 0, 15, 7]
    let m4p = MaskData { bpp: 4, is_packed: true, data: &[0xF8, 0x10, 0xF7] };
    assert_eq!(decode_mask(&m4p, 3, 2).unwrap(), vec![255, 136, 17, 0, 255, 119]);

    // 4bpp byte-aligned: 3x2 -> 2 bytes per row
    let m4a = MaskData { bpp: 4, is_packed: false, data: &[0xF8, 0x10, 0x0F, 0x70] };
    assert_eq!(decode_mask(&m4a, 3, 2).unwrap(), vec![255, 136, 17, 0, 255, 119]);

    // 8bpp byte-aligned
    let m8 = MaskData { bpp: 8, is_packed: false, data: &[10, 20, 30, 40] };
    assert_eq!(decode_mask(&m8, 2, 2).unwrap(), vec![10, 20, 30, 40]);

    // Truncated input returns None instead of panicking.
    let short = MaskData { bpp: 8, is_packed: true, data: &[1, 2] };
    assert!(decode_mask(&short, 2, 2).is_none());
}

#[test]
fn decode_bgra_swaps_red_and_blue_channels() {
    let bgra = [10u8, 20, 30, 255, 40, 50, 60, 128];
    let (w, h, rgba) = decode_bgra(&bgra, 2, 1).unwrap();
    assert_eq!((w, h), (2, 1));
    assert_eq!(rgba, vec![30, 20, 10, 255, 60, 50, 40, 128]);
    assert!(decode_bgra(&bgra[..4], 2, 1).is_none());
}

#[test]
fn bilinear_resamplers_preserve_solid_fills_and_dimensions() {
    let solid_rgba = [200u8, 100, 50, 255].repeat(4);
    let up = bilinear_rgba(2, 2, &solid_rgba, 5, 4);
    assert_eq!(up.len(), 5 * 4 * 4);
    assert!(up.as_chunks::<4>().0.iter().all(|px| *px == [200, 100, 50, 255]));

    let solid_a = vec![180u8; 4];
    let up_a = bilinear_alpha(2, 2, &solid_a, 5, 3);
    assert_eq!(up_a, vec![180u8; 15]);
}
