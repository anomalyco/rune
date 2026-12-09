use std::f32::consts::{FRAC_PI_2, PI, TAU};
use std::hash::{BuildHasher, Hash, RandomState};

use super::*;
use crate::color::srgb_encode;

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx4(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    (0..4).all(|i| approx(a[i], b[i], eps))
}

fn approx_mat(a: ColorMatrix, b: ColorMatrix, eps: f32) -> bool {
    a.to_array().iter().zip(b.to_array()).all(|(x, y)| approx(*x, y, eps))
}

fn hash_of(x: impl Hash, s: &RandomState) -> u64 {
    s.hash_one(x)
}

#[test]
fn identity_default_and_round_trip_conversions() {
    assert_eq!(ColorMatrix::default(), ColorMatrix::IDENTITY);
    assert!(ColorMatrix::IDENTITY.is_identity());
    assert!(ColorMatrix::IDENTITY.is_finite());

    let rows = [
        [1.0, 2.0, 3.0, 4.0, 5.0],
        [6.0, 7.0, 8.0, 9.0, 10.0],
        [11.0, 12.0, 13.0, 14.0, 15.0],
        [16.0, 17.0, 18.0, 19.0, 20.0],
    ];
    let m = ColorMatrix::from_rows(rows);
    assert_eq!(m.to_rows(), rows);
    assert_eq!(ColorMatrix::from(rows), m);
    assert_eq!(ColorMatrix::from(m.to_array()), m);
    assert_eq!(m.as_slice(), &m.to_array());
    assert!(!m.is_identity());

    let (cols, offset) = m.to_columns_4x4_and_offset();
    let v = [0.25_f32, 0.5, 0.75, 0.9];
    let mut from_cols = offset;
    for c in 0..4 {
        for r in 0..4 {
            from_cols[r] += cols[c][r] * v[c];
        }
    }
    assert!(approx4(from_cols, m.apply_srgb_unclamped(v), 1e-5));
}

#[test]
fn hash_matches_partial_eq_for_signed_zero_and_nan() {
    let s = RandomState::new();
    let mut neg = ColorMatrix::IDENTITY.to_array();
    neg[1] = -0.0;
    let m_neg = ColorMatrix::from_array(neg);
    assert_eq!(m_neg, ColorMatrix::IDENTITY);
    assert!(m_neg.is_identity());
    assert_eq!(hash_of(m_neg, &s), hash_of(ColorMatrix::IDENTITY, &s));
    assert_eq!(m_neg.canonicalize().to_array()[1].to_bits(), 0.0_f32.to_bits());

    let mut nan_a = ColorMatrix::IDENTITY.to_array();
    let mut nan_b = ColorMatrix::IDENTITY.to_array();
    nan_a[0] = f32::NAN;
    nan_b[0] = -f32::NAN;
    let ma = ColorMatrix::from_array(nan_a);
    let mb = ColorMatrix::from_array(nan_b);
    assert!(!ma.is_finite());
    assert!(!ma.is_identity());
    assert_eq!(hash_of(ma, &s), hash_of(mb, &s));
}

#[test]
fn non_finite_inputs_return_identity_for_all_presets() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(ColorMatrix::brightness(bad), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::contrast(bad), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::saturate(bad), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::grayscale(bad), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::sepia(bad), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::invert(bad), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::hue_rotate(bad), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::hue_rotate_deg(bad), ColorMatrix::IDENTITY);
        assert_eq!(ColorMatrix::opacity(bad), ColorMatrix::IDENTITY);
    }
}

#[test]
fn brightness_matches_color_brightness_in_srgb() {
    let sample = Color { r: srgb_decode(0.5), g: srgb_decode(0.4), b: srgb_decode(0.9), a: 0.75 };
    assert_eq!(ColorMatrix::brightness(1.0), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::brightness(-2.0), ColorMatrix::brightness(0.0));

    for k in [0.0_f32, 0.25, 0.5, 1.0, 1.25, 2.5] {
        let a = ColorMatrix::brightness(k).apply(sample);
        let b = sample.brightness(k);
        assert!(approx4([a.r, a.g, a.b, a.a], [b.r, b.g, b.b, b.a], 1e-6), "k={k}: {a:?} vs {b:?}");
    }
}

#[test]
fn contrast_preserves_midpoint_and_flattens_at_zero() {
    assert_eq!(ColorMatrix::contrast(1.0), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::contrast(-1.0), ColorMatrix::contrast(0.0));

    let mid = [0.5_f32, 0.5, 0.5, 0.6];
    for c in [0.0_f32, 0.4, 1.0, 1.8, 3.0] {
        assert!(approx4(ColorMatrix::contrast(c).apply_srgb(mid), mid, 1e-6));
    }
    let flat = ColorMatrix::contrast(0.0).apply_srgb([0.1, 0.8, 0.3, 0.9]);
    assert!(approx4(flat, [0.5, 0.5, 0.5, 0.9], 1e-6));

    let boosted = ColorMatrix::contrast(2.0).apply_srgb([0.75, 0.25, 0.9, 1.0]);
    assert!(approx4(boosted, [1.0, 0.0, 1.0, 1.0], 1e-6));
}

#[test]
fn saturate_and_grayscale_agree_and_preserve_neutrals() {
    assert_eq!(ColorMatrix::saturate(1.0), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::grayscale(0.0), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::grayscale(-0.5), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::grayscale(2.0), ColorMatrix::grayscale(1.0));
    assert_eq!(ColorMatrix::grayscale(1.0), ColorMatrix::saturate(0.0));
    assert_eq!(ColorMatrix::grayscale(0.35), ColorMatrix::saturate(1.0 - 0.35));

    // Achromatic greys stay unchanged across saturation boosts and desaturation.
    for v in [0.0_f32, 0.2, 0.5, 0.85, 1.0] {
        let grey = [v, v, v, 0.8];
        for s in [0.0_f32, 0.5, 1.0, 1.8, 2.5] {
            assert!(
                approx4(ColorMatrix::saturate(s).apply_srgb(grey), grey, 1e-6),
                "grey={v} s={s}"
            );
        }
    }

    // Pure green maps to Rec. 709 luminance 0.7152 in grayscale(1.0).
    let g = ColorMatrix::grayscale(1.0).apply_srgb([0.0, 1.0, 0.0, 0.7]);
    assert!(approx4(g, [0.7152, 0.7152, 0.7152, 0.7], 1e-6));
}

#[test]
fn sepia_invert_opacity_and_luminance_to_alpha_match_spec() {
    assert_eq!(ColorMatrix::sepia(0.0), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::sepia(1.5), ColorMatrix::sepia(1.0));
    let sep = ColorMatrix::sepia(1.0).apply_srgb([1.0, 0.0, 0.0, 0.5]);
    assert!(approx4(sep, [0.393, 0.349, 0.272, 0.5], 1e-6));

    assert_eq!(ColorMatrix::invert(0.0), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::invert(2.0), ColorMatrix::invert(1.0));
    let inv_full = ColorMatrix::invert(1.0).apply_srgb([0.2, 0.6, 0.9, 0.4]);
    assert!(approx4(inv_full, [0.8, 0.4, 0.1, 0.4], 1e-6));
    let inv_half = ColorMatrix::invert(0.5).apply_srgb([0.1, 0.9, 0.3, 0.8]);
    assert!(approx4(inv_half, [0.5, 0.5, 0.5, 0.8], 1e-6));

    assert_eq!(ColorMatrix::opacity(1.0), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::opacity(2.0), ColorMatrix::IDENTITY);
    assert!(approx4(
        ColorMatrix::opacity(0.4).apply_srgb([0.8, 0.2, 0.5, 0.5]),
        [0.8, 0.2, 0.5, 0.2],
        1e-6,
    ));

    let l2a = ColorMatrix::luminance_to_alpha().apply_srgb([1.0, 0.5, 0.0, 0.2]);
    let expected_a = 0.2126 + 0.7152 * 0.5;
    assert!(approx4(l2a, [0.0, 0.0, 0.0, expected_a], 1e-6));
}

#[test]
fn hue_rotate_preserves_greys_and_wraps_full_turn() {
    assert_eq!(ColorMatrix::hue_rotate(0.0), ColorMatrix::IDENTITY);
    assert_eq!(ColorMatrix::hue_rotate_deg(0.0), ColorMatrix::IDENTITY);
    assert!(approx_mat(ColorMatrix::hue_rotate(TAU), ColorMatrix::IDENTITY, 1e-5));
    assert!(approx_mat(ColorMatrix::hue_rotate_deg(90.0), ColorMatrix::hue_rotate(FRAC_PI_2), 1e-6));
    assert!(approx_mat(ColorMatrix::hue_rotate_deg(180.0), ColorMatrix::hue_rotate(PI), 1e-6));

    for angle in [0.3_f32, FRAC_PI_2, PI, -1.1, 4.7] {
        let m = ColorMatrix::hue_rotate(angle);
        for v in [0.0_f32, 0.35, 0.7, 1.0] {
            let grey = [v, v, v, 0.9];
            assert!(approx4(m.apply_srgb(grey), grey, 1e-5), "angle={angle} v={v}");
        }
    }

    // Two 180-degree rotations return close to identity.
    let round = ColorMatrix::hue_rotate(PI).then(ColorMatrix::hue_rotate(PI));
    assert!(approx_mat(round, ColorMatrix::IDENTITY, 1e-5));
}

#[test]
fn then_composes_left_to_right_associatively_and_double_invert_cancels() {
    let double_inv = ColorMatrix::invert(1.0).then(ColorMatrix::invert(1.0));
    assert_eq!(double_inv, ColorMatrix::IDENTITY);

    let a = ColorMatrix::brightness(2.0);
    let b = ColorMatrix::invert(1.0);
    let x = [0.3_f32, 0.2, 0.1, 0.8];

    // a then b: 0.3 -> 0.6 -> 0.4
    let ab = a.then(b).apply_srgb_unclamped(x);
    let seq_ab = b.apply_srgb_unclamped(a.apply_srgb_unclamped(x));
    assert!(approx4(ab, seq_ab, 1e-6));
    assert!(approx(ab[0], 0.4, 1e-6));

    // b then a: 0.3 -> 0.7 -> 1.4 (distinct from a then b)
    let ba = b.then(a).apply_srgb_unclamped(x);
    let seq_ba = a.apply_srgb_unclamped(b.apply_srgb_unclamped(x));
    assert!(approx4(ba, seq_ba, 1e-6));
    assert!(approx(ba[0], 1.4, 1e-6));

    // Associativity: (a.then(b)).then(c) == a.then(b.then(c))
    let c = ColorMatrix::sepia(0.6);
    assert!(approx_mat(a.then(b).then(c), a.then(b.then(c)), 1e-5));

    // Identity short-circuits preserve values.
    assert_eq!(ColorMatrix::IDENTITY.then(c), c);
    assert_eq!(c.then(ColorMatrix::IDENTITY), c);
}

#[test]
fn mix_interpolates_endpoints_and_handles_non_finite() {
    let a = ColorMatrix::IDENTITY;
    let b = ColorMatrix::sepia(1.0);
    assert_eq!(a.mix(b, 0.0), a);
    assert_eq!(a.mix(b, 1.0), b);
    assert_eq!(a.mix(b, f32::NAN), a);
    assert_eq!(a.mix(b, f32::INFINITY), a);
    assert!(approx_mat(a.mix(b, 0.5), ColorMatrix::sepia(0.5), 1e-6));
}

#[test]
fn apply_handles_identity_nan_and_display_p3_channels() {
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    assert_eq!(ColorMatrix::IDENTITY.apply(p3_red), p3_red, "identity skips clamping");

    let filtered = ColorMatrix::grayscale(1.0).apply(p3_red);
    assert!(filtered.r.is_finite() && filtered.g.is_finite() && filtered.b.is_finite());
    assert!(approx(filtered.r, filtered.g, 1e-6) && approx(filtered.g, filtered.b, 1e-6));
    assert!((0.0..=1.0).contains(&filtered.r));

    let nan_mat = ColorMatrix::from_array([f32::NAN; 20]);
    assert_eq!(nan_mat.apply_srgb([0.5, 0.5, 0.5, 1.0]), [0.0, 0.0, 0.0, 0.0]);
}

#[test]
fn apply_premul_matches_straight_in_srgb_and_linear() {
    let c = Color { r: srgb_decode(0.8), g: srgb_decode(0.3), b: srgb_decode(0.2), a: 0.5 };
    let m = ColorMatrix::saturate(1.4).then(ColorMatrix::invert(0.75)).then(ColorMatrix::opacity(0.6));
    let expected = m.apply(c);

    let out_srgb = m.apply_premul(c.premul_srgb(1.0), true);
    assert!(approx4(out_srgb, expected.premul_srgb(1.0), 1e-5), "srgb: {out_srgb:?}");

    let out_lin = m.apply_premul(c.premul(1.0), false);
    assert!(approx4(out_lin, expected.premul(1.0), 1e-5), "lin: {out_lin:?}");

    // Transparent input stays transparent when alpha offset is 0.
    assert_eq!(ColorMatrix::invert(1.0).apply_premul([0.0; 4], true), [0.0; 4]);
    assert_eq!(ColorMatrix::invert(1.0).apply_premul([0.0; 4], false), [0.0; 4]);

    // Transparent input picks up explicit RGB/alpha offset row entries.
    let mut fill_half_red = ColorMatrix::IDENTITY.to_array();
    fill_half_red[4] = 1.0;
    fill_half_red[19] = 0.5;
    let offset_m = ColorMatrix::from_array(fill_half_red);
    assert!(approx4(offset_m.apply_premul([0.0; 4], true), [0.5, 0.0, 0.0, 0.5], 1e-6));
    assert!(approx4(offset_m.apply_premul([0.0; 4], false), [0.5, 0.0, 0.0, 0.5], 1e-6));
}

#[test]
fn cpu_pixel_buffer_passes_transform_rgba8_bgra8_and_f32_with_tail_safety() {
    // Straight RGBA8 with 2 trailing garbage bytes left untouched.
    let mut rgba = vec![255, 0, 102, 200, 0, 255, 0, 255, 0xAA, 0xBB];
    let orig = rgba.clone();
    ColorMatrix::IDENTITY.apply_rgba_u8(&mut rgba);
    assert_eq!(rgba, orig);

    ColorMatrix::invert(1.0).apply_rgba_u8(&mut rgba);
    assert_eq!(&rgba[0..4], &[0, 255, 153, 200]);
    assert_eq!(&rgba[4..8], &[255, 0, 255, 255]);
    assert_eq!(&rgba[8..10], &[0xAA, 0xBB]);

    // Premultiplied BGRA8: 50% opaque red (B=0, G=0, R=128, A=128) -> 50% opaque cyan.
    let mut bgra = vec![0, 0, 128, 128, 0, 0, 0, 0, 0xCC];
    ColorMatrix::invert(1.0).apply_bgra_premul_u8(&mut bgra);
    assert_eq!(&bgra[0..4], &[128, 128, 0, 128]);
    assert_eq!(&bgra[4..8], &[0, 0, 0, 0]);
    assert_eq!(bgra[8], 0xCC);

    // Premultiplied float slice in linear space.
    let c = Color { r: srgb_decode(0.6), g: srgb_decode(0.2), b: srgb_decode(0.8), a: 0.5 };
    let m = ColorMatrix::grayscale(1.0);
    let mut fpx = vec![c.premul(1.0)];
    m.apply_premul_f32(&mut fpx, false);
    assert!(approx4(fpx[0], m.apply(c).premul(1.0), 1e-5));
    let enc = srgb_encode(m.apply(c).r);
    assert!(approx(enc, 0.2126 * 0.6 + 0.7152 * 0.2 + 0.0722 * 0.8, 1e-5));
}