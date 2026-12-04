use super::*;

#[test]
fn premultiplying_scales_colour_by_alpha_and_keeps_alpha() {
    let src = [255, 128, 0, 128, 10, 20, 30, 255, 40, 50, 60, 0];
    let mut out = [0u8; 12];
    premultiply(&src, &mut out);
    assert_eq!(out, [128, 64, 0, 128, 10, 20, 30, 255, 0, 0, 0, 0]);
    let mut short = [7u8; 8];
    premultiply(&src, &mut short);
    assert_eq!(short, [128, 64, 0, 128, 10, 20, 30, 255], "only the pixels both share");
}

#[test]
fn compositing_onto_white_leaves_opaque_pixels_and_fills_clear_ones() {
    assert_eq!(over_white([10, 20, 30, 255]), [10, 20, 30]);
    assert_eq!(over_white([10, 20, 30, 0]), [255, 255, 255]);
    assert_eq!(over_white([0, 0, 0, 127]), [128, 128, 128]);
    assert_eq!(over_white([255, 0, 0, 128]), [255, 127, 127]);
}

#[test]
fn platform_orders_are_bgra_argb_words_and_bgrx_on_white() {
    let px = [10, 20, 30, 200];
    assert_eq!(to_bgra_premul(&px), [24, 16, 8, 200], "B, G, R, A in X11's LSB-first order");
    let word = to_argb8888_premul(&px);
    let argb = u32::from_ne_bytes([word[0], word[1], word[2], word[3]]);
    assert_eq!(argb, (200 << 24) | (8 << 16) | (16 << 8) | 24);
    assert_eq!(to_bgrx_on_white(&[10, 20, 30, 255]), [30, 20, 10, 0xff]);
    assert_eq!(to_bgrx_on_white(&[10, 20, 30, 0]), [255, 255, 255, 0xff]);
}
