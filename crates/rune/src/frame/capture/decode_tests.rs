//! Unit tests for 4-byte extended-range `BGR10_XR` / `BGR10_XR_sRGB` pixel decoding into
//! `LinearFramePixels` and `FramePixels`.

use super::{
    decode_region_bgr10_xr_to_straight_linear, decode_region_bgr10_xr_to_straight_rgba,
    decode_xr10_channel, encode_xr10_channel,
};
use crate::Color;

fn pack_bgr10_xr_encoded(r_enc: f32, g_enc: f32, b_enc: f32) -> [u8; 4] {
    let b = encode_xr10_channel(b_enc);
    let g = encode_xr10_channel(g_enc);
    let r = encode_xr10_channel(r_enc);
    let word = (b & 0x3ff) | ((g & 0x3ff) << 10) | ((r & 0x3ff) << 20);
    word.to_le_bytes()
}

#[test]
fn xr10_channel_endpoints_and_landmarks() {
    assert!((decode_xr10_channel(0) - (-384.0 / 510.0)).abs() < 1e-6);
    assert!((decode_xr10_channel(0) - (-0.7529412)).abs() < 1e-5);
    assert_eq!(decode_xr10_channel(384), 0.0);
    assert_eq!(decode_xr10_channel(894), 1.0);
    assert!((decode_xr10_channel(1022) - (638.0 / 510.0)).abs() < 1e-6);
    assert!((decode_xr10_channel(1022) - 1.2509804).abs() < 1e-5);
}

#[test]
fn bgr10_xr_preserves_display_p3_red_with_negative_channels() {
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let px = pack_bgr10_xr_encoded(
        crate::color::extended_srgb_encode(p3_red.r),
        crate::color::extended_srgb_encode(p3_red.g),
        crate::color::extended_srgb_encode(p3_red.b),
    );
    let lin = decode_region_bgr10_xr_to_straight_linear(&px, 4, [0, 0, 1, 1]).unwrap();
    let [r, g, b, a] = lin[0];
    assert!((r - 1.2249).abs() <= 0.004, "P3 red R={r}");
    assert!((g - (-0.0421)).abs() <= 0.004 && g < 0.0, "P3 red G={g}");
    assert!((b - (-0.0196)).abs() <= 0.004 && b < 0.0, "P3 red B={b}");
    assert_eq!(a, 1.0);

    // Straight sRGB8 capture clamps out-of-gamut P3 red cleanly to opaque red.
    let srgb8 = decode_region_bgr10_xr_to_straight_rgba(&px, 4, [0, 0, 1, 1]).unwrap();
    assert_eq!(srgb8, vec![255, 0, 0, 255]);
}

#[test]
fn bgr10_xr_preserves_all_256_srgb_grey_levels_without_merging_darks() {
    let mut buf = Vec::with_capacity(256 * 4);
    for level in 0..=255u8 {
        let enc = f32::from(level) / 255.0;
        buf.extend_from_slice(&pack_bgr10_xr_encoded(enc, enc, enc));
    }
    let lin = decode_region_bgr10_xr_to_straight_linear(&buf, 256 * 4, [0, 0, 256, 1]).unwrap();
    assert_eq!(lin.len(), 256);

    let mut prev_enc = -1.0f32;
    for (level, &[r, g, b, a]) in lin.iter().enumerate() {
        assert_eq!(r, g);
        assert_eq!(g, b);
        assert_eq!(a, 1.0);
        let enc = crate::color::extended_srgb_encode(r);
        let expected = level as f32 / 255.0;
        assert!(
            enc > prev_enc,
            "sRGB level {level} merged with previous level ({enc} <= {prev_enc})"
        );
        assert!(
            (enc - expected).abs() <= 1.0 / 512.0,
            "sRGB level {level}: encoded {enc} differs from {expected} by > 1/512"
        );
        prev_enc = enc;
    }

    // sRGB8 capture round-trips all 256 grey levels bit-identically.
    let srgb8 = decode_region_bgr10_xr_to_straight_rgba(&buf, 256 * 4, [0, 0, 256, 1]).unwrap();
    for level in 0..=255u8 {
        let i = usize::from(level) * 4;
        assert_eq!(&srgb8[i..i + 4], &[level, level, level, 255]);
    }
}

#[test]
fn bgr10_xr_top_clamp_and_cropped_stride_decode() {
    // 2×2 padded stride (256 B/row); pixel (1, 1) holds max XR10 (1022 -> ~1.67 linear).
    let mut buf = vec![0u8; 512];
    let top_word = 1022u32 | (1022u32 << 10) | (1022u32 << 20);
    buf[256 + 4..256 + 8].copy_from_slice(&top_word.to_le_bytes());

    let lin = decode_region_bgr10_xr_to_straight_linear(&buf, 256, [1, 1, 1, 1]).unwrap();
    assert_eq!(lin.len(), 1);
    for ch in &lin[0][..3] {
        assert!(
            (*ch - 1.670).abs() < 0.01,
            "max XR10 channel should decode to ~1.67 linear, got {ch}"
        );
    }
    assert_eq!(lin[0][3], 1.0);
}