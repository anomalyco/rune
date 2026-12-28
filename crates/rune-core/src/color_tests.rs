use super::*;
use std::hash::{BuildHasher, Hash, RandomState};

fn hash(x: impl Hash, s: &RandomState) -> u64 {
    s.hash_one(x)
}

#[test]
fn equal_colours_hash_equal() {
    let s = RandomState::new();
    let a = oklcha(0.6, 0.1, 250.0, 0.5);
    assert_eq!(hash(a, &s), hash(oklcha(0.6, 0.1, 250.0, 0.5), &s));
    let zero = Color { r: 0.0, ..Color::BLACK };
    let negative = Color { r: -0.0, ..Color::BLACK };
    assert_eq!(zero, negative);
    assert_eq!(hash(zero, &s), hash(negative, &s));
    assert_ne!(hash(a, &s), hash(a.alpha(0.6), &s));
    assert_eq!(hash(Color { a: f32::NAN, ..a }, &s), hash(Color { a: -f32::NAN, ..a }, &s));
}

#[test]
fn display_p3_primaries_preserve_extended_linear_srgb_channels() {
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    assert!((p3_red.r - 1.224_940_2).abs() < 1e-5, "p3 red r={}", p3_red.r);
    assert!((p3_red.g - -0.042_056_955).abs() < 1e-5, "p3 red g={}", p3_red.g);
    assert!((p3_red.b - -0.019_637_555).abs() < 1e-5, "p3 red b={}", p3_red.b);
    assert_eq!(p3_red.a, 1.0);

    let p3_green = Color::p3(0.0, 1.0, 0.0);
    assert!((p3_green.r - -0.224_940_18).abs() < 1e-5, "p3 green r={}", p3_green.r);
    assert!((p3_green.g - 1.042_057).abs() < 1e-5, "p3 green g={}", p3_green.g);
    assert!((p3_green.b - -0.078_636_05).abs() < 1e-5, "p3 green b={}", p3_green.b);

    let p3_blue = Color::p3(0.0, 0.0, 1.0);
    assert!(p3_blue.r.abs() < 1e-6);
    assert!(p3_blue.g.abs() < 1e-6);
    assert!((p3_blue.b - 1.098_273_6).abs() < 1e-5, "p3 blue b={}", p3_blue.b);

    // linear_p3_to_srgb matches Color::p3 on linear primaries and is linear in scaling.
    assert_eq!(linear_p3_to_srgb([1.0, 0.0, 0.0]), [p3_red.r, p3_red.g, p3_red.b]);
    let half = linear_p3_to_srgb([0.5, 0.0, 0.0]);
    assert!((half[0] - p3_red.r * 0.5).abs() < 1e-6);
    assert!((half[1] - p3_red.g * 0.5).abs() < 1e-6);
    assert!((half[2] - p3_red.b * 0.5).abs() < 1e-6);
    let white = linear_p3_to_srgb([1.0, 1.0, 1.0]);
    assert!((white[0] - 1.0).abs() < 1e-5 && (white[1] - 1.0).abs() < 1e-5 && (white[2] - 1.0).abs() < 1e-5);
}

#[test]
fn display_p3_neutrals_and_round_trip_match_css_color_4() {
    for v in [0.0_f32, 0.25, 0.5, 0.75, 1.0] {
        let gray = Color::p3(v, v, v);
        let lin = srgb_decode(v);
        assert!((gray.r - lin).abs() < 1e-5, "v={v}: r={} lin={lin}", gray.r);
        assert!((gray.g - lin).abs() < 1e-5, "v={v}: g={} lin={lin}", gray.g);
        assert!((gray.b - lin).abs() < 1e-5, "v={v}: b={} lin={lin}", gray.b);
    }

    for [r, g, b, a] in [
        [1.0_f32, 0.0, 0.0, 1.0],
        [0.0, 1.0, 0.0, 0.5],
        [0.0, 0.0, 1.0, 0.25],
        [0.92, 0.21, 0.48, 0.8],
        [0.12, 0.84, 0.31, 1.0],
    ] {
        let c = Color::p3a(r, g, b, a);
        let back = c.to_p3();
        let want = [r, g, b, a];
        assert!((back[0] - r).abs() < 1e-4, "r mismatch: {back:?} vs {want:?}");
        assert!((back[1] - g).abs() < 1e-4, "g mismatch: {back:?} vs {want:?}");
        assert!((back[2] - b).abs() < 1e-4, "b mismatch: {back:?} vs {want:?}");
        assert!((back[3] - a).abs() < 1e-6);
    }

    assert_eq!(Color::p3a(1.0, 0.0, 0.0, 2.0).a, 1.0);
    assert_eq!(Color::p3a(1.0, 0.0, 0.0, -0.5).a, 0.0);
}

#[test]
fn oklch_wide_preserves_out_of_srgb_gamut_while_oklch_stays_clamped() {
    // High-chroma red/green inside Display P3 but outside sRGB.
    let clamped = oklch(0.65, 0.29, 29.0);
    let wide = oklch_wide(0.65, 0.29, 29.0);

    assert!(
        (0.0..=1.0).contains(&clamped.r)
            && (0.0..=1.0).contains(&clamped.g)
            && (0.0..=1.0).contains(&clamped.b),
        "default oklch must remain clamped to sRGB: {clamped:?}"
    );
    assert!(
        wide.r > 1.0 || wide.g < 0.0 || wide.b < 0.0,
        "oklch_wide must preserve out-of-sRGB-gamut linear channels: {wide:?}"
    );
    assert_ne!(clamped, wide);

    let wide_alpha = oklcha_wide(0.65, 0.29, 29.0, 0.4);
    assert_eq!(wide_alpha.r, wide.r);
    assert_eq!(wide_alpha.g, wide.g);
    assert_eq!(wide_alpha.b, wide.b);
    assert_eq!(wide_alpha.a, 0.4);
    assert_eq!(Color::from_oklab_unclamped([0.65, 0.25, 0.12, 1.5]).a, 1.0);
    assert_eq!(Color::from_oklab_unclamped([0.65, 0.25, 0.12, -0.5]).a, 0.0);

    // In-gamut colours match between clamped and unclamped constructors.
    let in_gamut_clamped = oklch(0.6, 0.08, 240.0);
    let in_gamut_wide = oklch_wide(0.6, 0.08, 240.0);
    assert_eq!(in_gamut_clamped, in_gamut_wide);
}

#[test]
fn brightness_scales_srgb_clamps_and_preserves_alpha() {
    let mid = Color { r: srgb_decode(0.5), g: srgb_decode(0.4), b: srgb_decode(0.9), a: 0.7 };
    let wide = Color::p3a(1.0, 0.0, 0.0, 0.8);
    assert_eq!(wide.brightness(1.0), wide);
    assert_eq!(wide.brightness(f32::NAN), wide);
    assert_eq!(wide.brightness(f32::INFINITY), wide);
    assert_eq!(mid.brightness(0.0), Color { r: 0.0, g: 0.0, b: 0.0, a: 0.7 });
    assert_eq!(mid.brightness(-2.0), Color { r: 0.0, g: 0.0, b: 0.0, a: 0.7 });
    let bright = mid.brightness(1.25);
    assert!((srgb_encode(bright.r) - 0.625).abs() < 1e-5);
    assert!((srgb_encode(bright.g) - 0.5).abs() < 1e-5);
    assert!((srgb_encode(bright.b) - 1.0).abs() < 1e-5);
    assert_eq!(bright.a, 0.7);
}

fn oklch_hue_deg(a: f32, b: f32) -> f32 {
    b.atan2(a).to_degrees().rem_euclid(360.0)
}

fn hue_error_deg(h1: f32, h2: f32) -> f32 {
    let d = (h1 - h2).abs().rem_euclid(360.0);
    if d > 180.0 { 360.0 - d } else { d }
}

fn assert_in_srgb(c: Color, label: &str) {
    assert!(
        c.r.is_finite()
            && c.g.is_finite()
            && c.b.is_finite()
            && (0.0..=1.0).contains(&c.r)
            && (0.0..=1.0).contains(&c.g)
            && (0.0..=1.0).contains(&c.b),
        "{label}: expected finite linear sRGB in [0, 1], got {c:?}"
    );
}

fn assert_in_p3(c: Color, label: &str) {
    assert!(
        c.r.is_finite() && c.g.is_finite() && c.b.is_finite(),
        "{label}: expected finite extended linear sRGB, got {c:?}"
    );
    let p3 = linear_srgb_to_p3([c.r, c.g, c.b]);
    for (idx, ch) in p3.into_iter().enumerate() {
        assert!(
            ch.is_finite() && (-1e-5..=1.0 + 1e-5).contains(&ch),
            "{label}: expected linear Display P3 ch[{idx}] in [0, 1], got {p3:?} (sRGB {c:?})"
        );
    }
}

#[test]
fn gamut_map_in_gamut_identity_has_zero_drift() {
    // sRGB grid: map_gamut_srgb and map_gamut_p3 return exact bit-identical values.
    for ri in 0..=4 {
        for gi in 0..=4 {
            for bi in 0..=4 {
                let c = Color {
                    r: ri as f32 * 0.25,
                    g: gi as f32 * 0.25,
                    b: bi as f32 * 0.25,
                    a: 0.73,
                };
                assert_eq!(c.map_gamut_srgb(), c, "sRGB identity failed for {c:?}");
                assert_eq!(c.map_gamut_p3(), c, "P3 identity failed for sRGB {c:?}");
            }
        }
    }

    // In-gamut OKLCH / OKLab constructors match clamped and unclamped forms bit-for-bit.
    for (l, c, h) in [
        (0.0, 0.0, 0.0),
        (1.0, 0.0, 0.0),
        (0.5, 0.0, 120.0),
        (0.6, 0.08, 240.0),
        (0.86, 0.15, 85.0),
        (0.42, 0.06, 15.0),
        (0.72, 0.10, 160.0),
    ] {
        let clamped = oklch(l, c, h);
        let mapped = oklch_mapped(l, c, h);
        assert_eq!(mapped, clamped, "in-gamut oklch_mapped drifted for ({l}, {c}, {h})");
        let (s, co) = h.to_radians().sin_cos();
        let lab = [l, c * co, c * s, 0.65];
        assert_eq!(
            Color::from_oklab_mapped(lab),
            Color::from_oklab(lab),
            "in-gamut from_oklab_mapped drifted for ({l}, {c}, {h})"
        );
    }

    // Display P3 primaries and interior samples remain bit-identical under map_gamut_p3.
    for [r, g, b] in [
        [1.0_f32, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [1.0, 1.0, 0.0],
        [0.0, 1.0, 1.0],
        [1.0, 0.0, 1.0],
        [0.92, 0.21, 0.48],
        [0.12, 0.84, 0.31],
    ] {
        let p3 = Color::p3a(r, g, b, 0.55);
        assert_eq!(p3.map_gamut_p3(), p3, "Display P3 identity failed for {p3:?}");
        let rt = linear_srgb_to_p3(linear_p3_to_srgb([r, g, b]));
        for ch in 0..3 {
            assert!((rt[ch] - [r, g, b][ch]).abs() < 1e-6, "p3 matrix round-trip: {rt:?}");
        }
    }
}

#[test]
fn gamut_map_preserves_hue_and_lightness_better_than_naive_clamp() {
    // High-chroma out-of-gamut colours where naive channel clipping swings hue sharply.
    for (l, c, h) in [
        (0.60_f32, 0.35, 240.0),
        (0.65, 0.40, 45.0),
        (0.50, 0.35, 250.0),
        (0.80, 0.30, 160.0),
        (0.88, 0.28, 100.0),
    ] {
        let naive = oklch(l, c, h);
        let mapped = oklch_mapped(l, c, h);
        let via_wide = oklch_wide(l, c, h).map_gamut_srgb();
        assert_in_srgb(mapped, "oklch_mapped");
        assert_in_srgb(via_wide, "oklch_wide.map_gamut_srgb");
        assert_ne!(naive, mapped, "expected chroma reduction to differ from naive clamp for ({l}, {c}, {h})");

        let naive_lab = naive.to_oklab();
        let mapped_lab = mapped.to_oklab();
        let naive_hue_err = hue_error_deg(h, oklch_hue_deg(naive_lab[1], naive_lab[2]));
        let mapped_hue_err = hue_error_deg(h, oklch_hue_deg(mapped_lab[1], mapped_lab[2]));
        assert!(
            mapped_hue_err < naive_hue_err,
            "({l}, {c}, {h}): mapped hue err {mapped_hue_err:.2}° should beat naive {naive_hue_err:.2}°"
        );
        // `oklch_wide(...).map_gamut_srgb()` matches `oklch_mapped(...)` closely.
        assert!(
            delta_e_ok(
                [mapped_lab[0], mapped_lab[1], mapped_lab[2]],
                [via_wide.to_oklab()[0], via_wide.to_oklab()[1], via_wide.to_oklab()[2]],
            ) < 1e-3,
            "({l}, {c}, {h}): mapped {mapped:?} vs via_wide {via_wide:?}"
        );
    }

    // Lightness preservation on vivid blue where naive clip darkens significantly.
    let naive_blue = oklch(0.55, 0.35, 260.0);
    let mapped_blue = oklch_mapped(0.55, 0.35, 260.0);
    assert!(
        (mapped_blue.to_oklab()[0] - 0.55).abs() < (naive_blue.to_oklab()[0] - 0.55).abs(),
        "expected mapped blue lightness {} closer to 0.55 than naive {}",
        mapped_blue.to_oklab()[0],
        naive_blue.to_oklab()[0]
    );

    // Default `oklch` / `Color::from_oklab` must still perform naive [0, 1] clamping.
    let raw = oklab_to_linear([0.60, 0.35 * 240.0_f32.to_radians().cos(), 0.35 * 240.0_f32.to_radians().sin()]);
    let expected_clamp = Color { r: raw[0].clamp(0.0, 1.0), g: raw[1].clamp(0.0, 1.0), b: raw[2].clamp(0.0, 1.0), a: 1.0 };
    assert_eq!(oklch(0.60, 0.35, 240.0), expected_clamp);
}

#[test]
fn gamut_map_lightness_extremes_map_to_white_and_black() {
    for l in [1.0_f32, 1.001, 2.5, f32::INFINITY] {
        assert_eq!(
            oklcha_mapped(l, 0.3, 120.0, 0.4),
            Color { r: 1.0, g: 1.0, b: 1.0, a: 0.4 },
            "L={l} must map to white"
        );
        assert_eq!(
            Color::from_oklab_mapped([l, 0.25, -0.18, 0.6]),
            Color { r: 1.0, g: 1.0, b: 1.0, a: 0.6 },
            "from_oklab_mapped L={l} must map to white"
        );
    }
    for l in [0.0_f32, -0.001, -2.5, f32::NEG_INFINITY] {
        assert_eq!(
            oklcha_mapped(l, 0.3, 120.0, 0.4),
            Color { r: 0.0, g: 0.0, b: 0.0, a: 0.4 },
            "L={l} must map to black"
        );
        assert_eq!(
            Color::from_oklab_mapped([l, 0.25, -0.18, 0.6]),
            Color { r: 0.0, g: 0.0, b: 0.0, a: 0.6 },
            "from_oklab_mapped L={l} must map to black"
        );
    }

    let hdr_white = Color { r: 2.0, g: 2.0, b: 2.0, a: 0.85 };
    assert_eq!(hdr_white.map_gamut_srgb(), Color { r: 1.0, g: 1.0, b: 1.0, a: 0.85 });
    assert_eq!(hdr_white.map_gamut_p3(), Color { r: 1.0, g: 1.0, b: 1.0, a: 0.85 });

    let sub_black = Color { r: -0.5, g: -0.5, b: -0.5, a: 0.25 };
    assert_eq!(sub_black.map_gamut_srgb(), Color { r: 0.0, g: 0.0, b: 0.0, a: 0.25 });
    assert_eq!(sub_black.map_gamut_p3(), Color { r: 0.0, g: 0.0, b: 0.0, a: 0.25 });
}

#[test]
fn gamut_map_p3_primaries_to_srgb_and_wide_to_p3() {
    for (name, p3_in) in [
        ("red", Color::p3a(1.0, 0.0, 0.0, 0.9)),
        ("green", Color::p3a(0.0, 1.0, 0.0, 0.7)),
    ] {
        let orig_lab = p3_in.to_oklab();
        let naive = Color {
            r: p3_in.r.clamp(0.0, 1.0),
            g: p3_in.g.clamp(0.0, 1.0),
            b: p3_in.b.clamp(0.0, 1.0),
            a: p3_in.a,
        };
        let mapped = p3_in.map_gamut_srgb();
        assert_in_srgb(mapped, name);
        assert_eq!(mapped.a, p3_in.a);
        assert_ne!(mapped, naive, "P3 {name} exceeds 1 JND and should chroma-reduce");
        let mapped_lab = mapped.to_oklab();
        let naive_lab = naive.to_oklab();
        let orig_h = oklch_hue_deg(orig_lab[1], orig_lab[2]);
        assert!(
            hue_error_deg(orig_h, oklch_hue_deg(mapped_lab[1], mapped_lab[2]))
                <= hue_error_deg(orig_h, oklch_hue_deg(naive_lab[1], naive_lab[2])),
            "P3 {name} hue should not worsen"
        );
        assert!(
            (mapped_lab[0] - orig_lab[0]).abs() < (naive_lab[0] - orig_lab[0]).abs(),
            "P3 {name} lightness should be closer than naive clip"
        );
    }

    // Display P3 shares sRGB's blue primary direction and sits within 1 JND (ΔE_OK ≈ 0.0175 < 0.02),
    // so CSS Color 4 local-MINDE resolves it cleanly to sRGB blue while preserving alpha.
    let p3_blue = Color::p3a(0.0, 0.0, 1.0, 0.6);
    assert_eq!(p3_blue.map_gamut_srgb(), Color { r: 0.0, g: 0.0, b: 1.0, a: 0.6 });

    // Extreme OKLCH outside Display P3: map_gamut_p3 retains strictly more chroma than map_gamut_srgb.
    for (l, c, h) in [(0.65_f32, 0.40, 29.0), (0.85, 0.45, 145.0), (0.50, 0.45, 260.0), (0.75, 0.42, 195.0)] {
        let wide = oklcha_wide(l, c, h, 0.8);
        let to_srgb = wide.map_gamut_srgb();
        let to_p3 = wide.map_gamut_p3();
        assert_in_srgb(to_srgb, "wide->srgb");
        assert_in_p3(to_p3, "wide->p3");
        assert_eq!(to_srgb.a, 0.8);
        assert_eq!(to_p3.a, 0.8);
        let s_lab = to_srgb.to_oklab();
        let p_lab = to_p3.to_oklab();
        let s_chroma = s_lab[1].hypot(s_lab[2]);
        let p_chroma = p_lab[1].hypot(p_lab[2]);
        assert!(
            p_chroma > s_chroma,
            "({l}, {c}, {h}): Display P3 chroma {p_chroma} should exceed sRGB chroma {s_chroma}"
        );
        assert!(
            !in_unit_range([to_p3.r, to_p3.g, to_p3.b]),
            "({l}, {c}, {h}): P3-mapped colour should retain extended sRGB range: {to_p3:?}"
        );
        // Both mappings are idempotent.
        assert_eq!(to_srgb.map_gamut_srgb(), to_srgb);
        assert_eq!(to_p3.map_gamut_p3(), to_p3);
    }
}

#[test]
fn gamut_map_handles_nan_inf_negative_chroma_and_alpha() {
    let weird_lch = [
        (f32::NAN, 0.2, 30.0, 0.5),
        (0.5, f32::NAN, 30.0, 0.5),
        (0.5, 0.2, f32::NAN, 0.5),
        (0.5, 0.2, f32::INFINITY, 0.5),
        (0.5, 0.2, f32::NEG_INFINITY, 0.5),
        (0.6, f32::INFINITY, 29.0, 0.5),
        (0.6, f32::NEG_INFINITY, 29.0, 0.5),
        (0.6, -0.25, 29.0, 0.5),
        (0.6, 1e20, 29.0, 0.5),
        (0.6, 0.1, 29.0, f32::NAN),
        (0.6, 0.1, 29.0, 2.5),
        (0.6, 0.1, 29.0, -1.0),
    ];
    for (l, c, h, a) in weird_lch {
        let out = oklcha_mapped(l, c, h, a);
        assert_in_srgb(out, "oklcha_mapped non-finite");
        assert!(out.a.is_finite() && (0.0..=1.0).contains(&out.a), "alpha out of range: {out:?}");
    }

    // Negative chroma clamps to neutral grey matching C = 0.
    assert_eq!(oklch_mapped(0.6, -0.25, 29.0), oklch_mapped(0.6, 0.0, 29.0));
    // Infinite positive chroma with finite hue still preserves hue along the gamut boundary.
    let inf_red = oklch_mapped(0.65, f32::INFINITY, 29.0);
    assert!(inf_red.r > 0.9 && inf_red.g < 0.2 && inf_red.b < 0.2, "inf_red={inf_red:?}");
    // Alpha clamping details.
    assert_eq!(oklcha_mapped(0.6, 0.1, 29.0, f32::NAN).a, 0.0);
    assert_eq!(oklcha_mapped(0.6, 0.1, 29.0, 2.5).a, 1.0);
    assert_eq!(oklcha_mapped(0.6, 0.1, 29.0, -1.0).a, 0.0);

    for lab in [
        [f32::NAN, 0.1, 0.1, 0.5],
        [0.5, f32::NAN, 0.1, 0.5],
        [0.5, 0.1, f32::INFINITY, 0.5],
        [0.5, f32::NEG_INFINITY, f32::INFINITY, 0.5],
        [0.5, f32::MAX, f32::MAX, 0.5],
        [0.5, 0.1, 0.1, f32::NAN],
    ] {
        let out = Color::from_oklab_mapped(lab);
        assert_in_srgb(out, "from_oklab_mapped non-finite");
        assert!(out.a.is_finite() && (0.0..=1.0).contains(&out.a));
    }

    for c in [
        Color { r: f32::NAN, g: 0.5, b: 0.2, a: 0.3 },
        Color { r: f32::INFINITY, g: f32::INFINITY, b: f32::INFINITY, a: 0.4 },
        Color { r: f32::NEG_INFINITY, g: 0.5, b: 0.5, a: 0.5 },
        Color { r: f32::INFINITY, g: f32::NEG_INFINITY, b: 0.0, a: 0.6 },
        Color { r: f32::MAX, g: f32::MAX, b: f32::MAX, a: 0.7 },
    ] {
        let s = c.map_gamut_srgb();
        let p = c.map_gamut_p3();
        assert_in_srgb(s, "map_gamut_srgb non-finite");
        assert_in_p3(p, "map_gamut_p3 non-finite");
        assert_eq!(s.a, c.a);
        assert_eq!(p.a, c.a);
    }
}

#[test]
fn gamut_map_delta_e_ok_stays_within_jnd_across_sweep() {
    let lightnesses = [0.001_f32, 0.05, 0.2, 0.35, 0.5, 0.65, 0.8, 0.95, 0.999];
    let chromas = [0.05_f32, 0.15, 0.30, 0.50, 2.0];
    for l in lightnesses {
        for c in chromas {
            for hi in 0..24 {
                let h = hi as f32 * 15.0;
                let (s, co) = h.to_radians().sin_cos();
                let mapped = oklch_mapped(l, c, h);
                assert_in_srgb(mapped, "sweep srgb");
                assert_eq!(mapped.map_gamut_srgb(), mapped, "sweep srgb idempotent");

                // Closest point on the constant-(L, H) half-line {(l, t*co, t*s) : t >= 0}.
                let m_lab = mapped.to_oklab();
                let t = (m_lab[1] * co + m_lab[2] * s).max(0.0);
                let ray_de = delta_e_ok([m_lab[0], m_lab[1], m_lab[2]], [l, t * co, t * s]);
                assert!(
                    ray_de <= GAMUT_MAP_JND,
                    "({l}, {c}, {h}): ΔE_OK to constant-(L,H) ray {ray_de} exceeded JND {GAMUT_MAP_JND}"
                );

                // Display P3 sweep satisfies the same JND bound and idempotence.
                let mapped_p3 = oklch_wide(l, c, h).map_gamut_p3();
                assert_in_p3(mapped_p3, "sweep p3");
                assert_eq!(mapped_p3.map_gamut_p3(), mapped_p3, "sweep p3 idempotent");
                let p_lab = mapped_p3.to_oklab();
                let tp = (p_lab[1] * co + p_lab[2] * s).max(0.0);
                let p_ray_de = delta_e_ok([p_lab[0], p_lab[1], p_lab[2]], [l, tp * co, tp * s]);
                assert!(
                    p_ray_de <= GAMUT_MAP_JND + 1e-4,
                    "({l}, {c}, {h}): P3 ΔE_OK to ray {p_ray_de} exceeded JND"
                );
            }
        }
    }
}

#[test]
fn linear_bt2020_to_srgb_preserves_white_black_and_extended_primaries() {
    assert_eq!(linear_bt2020_to_srgb([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
    assert_eq!(linear_bt2020_to_srgb([1.0, 1.0, 1.0]), [1.0, 1.0, 1.0]);
    let red = linear_bt2020_to_srgb([1.0, 0.0, 0.0]);
    assert!((red[0] - 1.660_491).abs() < 1e-6 && red[1] < -0.12 && red[2] < -0.01, "{red:?}");
    let green = linear_bt2020_to_srgb([0.0, 1.0, 0.0]);
    assert!(green[0] < -0.58 && (green[1] - 1.132_899_9).abs() < 1e-6 && green[2] < -0.10, "{green:?}");
    let blue = linear_bt2020_to_srgb([0.0, 0.0, 1.0]);
    assert!(blue[0] < -0.07 && blue[1] < -0.008 && (blue[2] - 1.118_729_7).abs() < 1e-6, "{blue:?}");
    // Matrix is linear in scaling.
    let half_red = linear_bt2020_to_srgb([0.5, 0.0, 0.0]);
    for c in 0..3 {
        assert!((half_red[c] - red[c] * 0.5).abs() < 1e-6);
    }
}

#[test]
fn linear_srgb_to_bt2020_inverts_bt2020_to_srgb_and_preserves_white_and_black() {
    assert_eq!(linear_srgb_to_bt2020([0.0, 0.0, 0.0]), [0.0, 0.0, 0.0]);
    assert_eq!(linear_srgb_to_bt2020([1.0, 1.0, 1.0]), [1.0, 1.0, 1.0]);
    for sample in [
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [0.0, 0.0, 1.0],
        [0.5, 0.25, 0.75],
        [4.93, 1.0, 19.7],
        linear_p3_to_srgb([1.0, 0.0, 0.0]),
        linear_p3_to_srgb([0.0, 1.0, 0.0]),
        linear_p3_to_srgb([0.0, 0.0, 1.0]),
    ] {
        let bt2020 = linear_srgb_to_bt2020(sample);
        let back = linear_bt2020_to_srgb(bt2020);
        for c in 0..3 {
            let tol = (sample[c].abs() * 1e-5).max(1e-5);
            assert!((back[c] - sample[c]).abs() < tol, "sample={sample:?}, bt2020={bt2020:?}, back={back:?}");
        }
    }
    // Every sRGB primary lies strictly inside BT.2020 with non-negative channels.
    for primary in [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]] {
        let out = linear_srgb_to_bt2020(primary);
        assert!(out.iter().all(|&v| v > 0.0 && v < 1.0), "primary={primary:?} -> {out:?}");
    }
}

#[test]
fn extended_srgb_encode_and_decode_preserve_negative_and_wide_gamut_channels() {
    // Non-negative values match `srgb_encode` / `srgb_decode` bit-for-bit.
    for v in [0.0_f32, -0.0, 0.001, 0.003_130_8, 0.040_45, 0.25, 0.5, 1.0, 1.224_940_2, 2.0] {
        assert_eq!(extended_srgb_encode(v).to_bits(), srgb_encode(v).to_bits(), "encode {v}");
        assert_eq!(extended_srgb_decode(v).to_bits(), srgb_decode(v).to_bits(), "decode {v}");
    }
    // Negative channels mirror symmetrically around zero (IEC 61966-2-1 extended sRGB) and round-trip.
    for v in [-0.001_f32, -0.019_637_555, -0.042_056_955, -0.25, -0.5, -1.0] {
        let enc = extended_srgb_encode(v);
        assert_eq!(enc, -srgb_encode(-v), "odd symmetry encode {v}");
        assert!((extended_srgb_decode(enc) - v).abs() < 1e-6, "round-trip {v} -> {enc}");
    }
    // `Color::premul_srgb` encodes Display P3 primaries without distorting negative channels
    // (old non-sign-preserving `srgb_encode(-0.04206)` produced `-0.543` instead of `-0.227`).
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let encoded = p3_red.premul_srgb(1.0);
    assert!(encoded[0] > 1.09 && encoded[0] < 1.10, "P3 red R: {:?}", encoded);
    assert!(encoded[1] < -0.22 && encoded[1] > -0.24, "P3 red G (sign-preserving): {:?}", encoded);
    assert!(encoded[2] < -0.14 && encoded[2] > -0.16, "P3 red B (sign-preserving): {:?}", encoded);
    let round_trip = Color {
        r: extended_srgb_decode(encoded[0]),
        g: extended_srgb_decode(encoded[1]),
        b: extended_srgb_decode(encoded[2]),
        a: encoded[3],
    }
    .to_p3();
    assert!((round_trip[0] - 1.0).abs() < 1e-5 && round_trip[1].abs() < 1e-5 && round_trip[2].abs() < 1e-5);
}

#[test]
fn achromatic_oklch_and_oklab_have_exact_neutral_channels_across_hues() {
    let hues = [0.0_f32, -0.0, 30.0, 90.0, 120.0, 180.0, 240.0, 270.0, 360.0, -45.0, 720.0];
    let non_finite_hues = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];

    // Pure white and pure black are bit-exact (no 1-ULP blue rounding or signed-zero drift).
    for h in hues.into_iter().chain(non_finite_hues) {
        for c in [0.0_f32, -0.0] {
            let white = oklch(1.0, c, h);
            assert_eq!(white, Color::WHITE, "oklch(1.0, {c}, {h}) drifted");
            assert_eq!(white.b.to_bits(), 1.0_f32.to_bits());
            assert_eq!(oklch_mapped(1.0, c, h), Color::WHITE);
            assert_eq!(oklch_wide(1.0, c, h), Color::WHITE);
            assert_eq!(oklcha(1.0, c, h, 0.4), Color { r: 1.0, g: 1.0, b: 1.0, a: 0.4 });
            assert_eq!(oklcha_mapped(1.0, c, h, 0.4), Color { r: 1.0, g: 1.0, b: 1.0, a: 0.4 });
            assert_eq!(oklcha_wide(1.0, c, h, 0.4), Color { r: 1.0, g: 1.0, b: 1.0, a: 0.4 });

            for l_zero in [0.0_f32, -0.0] {
                let black = oklch(l_zero, c, h);
                assert_eq!(black, Color::BLACK, "oklch({l_zero}, {c}, {h}) drifted");
                assert_eq!(
                    [black.r.to_bits(), black.g.to_bits(), black.b.to_bits()],
                    [0.0_f32.to_bits(); 3],
                    "expected canonical +0.0 bits for oklch({l_zero}, {c}, {h})"
                );
                assert_eq!(oklch_mapped(l_zero, c, h), Color::BLACK);
                assert_eq!(oklch_wide(l_zero, c, h), Color::BLACK);
            }
        }
    }

    // Neutral greys share identical r == g == b == L^3 bits across constructors and hues.
    let lightnesses = [0.001_f32, 0.1, 0.25, 0.4, 0.5, 0.6, 0.75, 0.9, 0.985, 0.999];
    for l in lightnesses {
        let expected_y = l * l * l;
        let expected = Color { r: expected_y, g: expected_y, b: expected_y, a: 1.0 };
        for h in hues.into_iter().chain(non_finite_hues) {
            let clamped = oklch(l, 0.0, h);
            let mapped = oklch_mapped(l, 0.0, h);
            let wide = oklch_wide(l, 0.0, h);
            assert_eq!(clamped, expected, "oklch({l}, 0.0, {h})");
            assert_eq!(mapped, clamped, "oklch_mapped({l}, 0.0, {h})");
            assert_eq!(wide, clamped, "oklch_wide({l}, 0.0, {h})");
            assert_eq!(clamped.r.to_bits(), clamped.g.to_bits());
            assert_eq!(clamped.g.to_bits(), clamped.b.to_bits());
        }
    }

    // Direct OKLab entry points normalize signed-zero a/b and tiny negative L underflow.
    for (a_zero, b_zero) in [(0.0_f32, 0.0_f32), (-0.0, 0.0), (0.0, -0.0), (-0.0, -0.0)] {
        assert_eq!(
            Color::from_oklab([1.0, a_zero, b_zero, 0.65]),
            Color { r: 1.0, g: 1.0, b: 1.0, a: 0.65 }
        );
        assert_eq!(
            Color::from_oklab_mapped([1.0, a_zero, b_zero, 0.65]),
            Color { r: 1.0, g: 1.0, b: 1.0, a: 0.65 }
        );
        assert_eq!(
            Color::from_oklab_unclamped([1.0, a_zero, b_zero, 0.65]),
            Color { r: 1.0, g: 1.0, b: 1.0, a: 0.65 }
        );
        let mid = Color::from_oklab([0.5, a_zero, b_zero, 1.0]);
        assert_eq!(mid, Color { r: 0.125, g: 0.125, b: 0.125, a: 1.0 });
        assert_eq!(Color::from_oklab_mapped([0.5, a_zero, b_zero, 1.0]), mid);
        assert_eq!(Color::from_oklab_unclamped([0.5, a_zero, b_zero, 1.0]), mid);
        let underflow = Color::from_oklab([-1e-20, a_zero, b_zero, 1.0]);
        assert_eq!(
            [underflow.r.to_bits(), underflow.g.to_bits(), underflow.b.to_bits()],
            [0.0_f32.to_bits(); 3]
        );
    }

    // Extended-range neutral endpoints preserve exact L^3 while clamped constructors saturate.
    assert_eq!(oklch(1.5, 0.0, 90.0), Color::WHITE);
    assert_eq!(oklch_wide(1.5, 0.0, 90.0), Color { r: 3.375, g: 3.375, b: 3.375, a: 1.0 });
    assert_eq!(oklch(-0.5, 0.0, 90.0), Color::BLACK);
    assert_eq!(oklch_wide(-0.5, 0.0, 90.0), Color { r: -0.125, g: -0.125, b: -0.125, a: 1.0 });
}

#[test]
fn linear_and_encoded_srgb_oklab_lanes_match_without_double_decode() {
    use rune_motion::{Animatable, Color as MotionColor};

    // Identical physical colour produces bit-identical premultiplied OKLab lanes.
    let srgb_pairs: [([f32; 4], &str); 5] = [
        ([0.5, 0.5, 0.5, 1.0], "mid gray"),
        ([0.92, 0.28, 0.14, 1.0], "opaque non-neutral"),
        ([0.18, 0.64, 0.88, 0.45], "semi-transparent non-neutral"),
        ([0.73, 0.41, 0.62, 0.0], "zero alpha"),
        ([0.0, 0.0, 0.0, 1.0], "black"),
    ];
    for ([r, g, b, a], label) in srgb_pairs {
        let enc = MotionColor::rgba(r, g, b, a);
        let lin = Color { r: srgb_decode(r), g: srgb_decode(g), b: srgb_decode(b), a };
        let (mut enc_lanes, mut lin_lanes) = ([0.0_f32; 4], [0.0_f32; 4]);
        enc.write_lanes(&mut enc_lanes);
        lin.write_lanes(&mut lin_lanes);
        assert_eq!(
            enc_lanes.map(f32::to_bits),
            lin_lanes.map(f32::to_bits),
            "lane mismatch for {label}"
        );
    }

    // `Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 }` is linear 0.5, NOT encoded sRGB 0.5 (~0.214 lin).
    let raw_lin_half = Color { r: 0.5, g: 0.5, b: 0.5, a: 1.0 };
    let enc_half = MotionColor::rgba(0.5, 0.5, 0.5, 1.0);
    assert!(raw_lin_half.to_oklab()[0] > 0.79 && enc_half.to_oklab()[0] < 0.60);

    // Non-neutral, semi-transparent, and alpha == 0 interpolation matches pre-unification math.
    let cases = [
        ([0.90_f32, 0.25, 0.15, 1.0], [0.10, 0.45, 0.95, 1.0], 0.35),
        ([0.85, 0.55, 0.20, 0.8], [0.20, 0.75, 0.40, 0.3], 0.5),
        ([0.70, 0.20, 0.80, 0.6], [0.10, 0.90, 0.30, 0.0], 0.5),
        ([0.70, 0.20, 0.80, 0.0], [0.10, 0.90, 0.30, 0.0], 0.5),
    ];
    for ([r0, g0, b0, a0], [r1, g1, b1, a1], t) in cases {
        let enc_a = MotionColor::rgba(r0, g0, b0, a0);
        let enc_b = MotionColor::rgba(r1, g1, b1, a1);
        let lin_a = Color { r: srgb_decode(r0), g: srgb_decode(g0), b: srgb_decode(b0), a: a0 };
        let lin_b = Color { r: srgb_decode(r1), g: srgb_decode(g1), b: srgb_decode(b1), a: a1 };

        let got_enc = enc_a.lerp(enc_b, t);
        let got_lin = lin_a.lerp(lin_b, t);

        // Reference premultiplied OKLab linear blend.
        let lab0 = linear_to_oklab(lin_a.r, lin_a.g, lin_a.b);
        let lab1 = linear_to_oklab(lin_b.r, lin_b.g, lin_b.b);
        let mix_a = a0 + (a1 - a0) * t;
        if mix_a <= 1e-6 {
            assert_eq!(got_enc, MotionColor::TRANSPARENT);
            assert_eq!(got_lin, Color::TRANSPARENT);
        } else {
            let mix_lab = [
                (lab0[0] * a0 + (lab1[0] * a1 - lab0[0] * a0) * t) / mix_a,
                (lab0[1] * a0 + (lab1[1] * a1 - lab0[1] * a0) * t) / mix_a,
                (lab0[2] * a0 + (lab1[2] * a1 - lab0[2] * a0) * t) / mix_a,
            ];
            let want_lin = oklab_to_linear(mix_lab).map(|c| c.clamp(0.0, 1.0));
            let want_enc = want_lin.map(srgb_encode);
            assert_eq!([got_lin.r, got_lin.g, got_lin.b].map(f32::to_bits), want_lin.map(f32::to_bits));
            assert_eq!(got_lin.a.to_bits(), mix_a.to_bits());
            assert_eq!([got_enc.r, got_enc.g, got_enc.b].map(f32::to_bits), want_enc.map(f32::to_bits));
            assert_eq!(got_enc.a.to_bits(), mix_a.to_bits());
        }
    }

    // Alpha overshoot (> 1.0) during spring fade-in recovers original chromaticity and lightness.
    let base = Color { r: 0.4, g: 0.2, b: 0.7, a: 1.0 };
    let lab = base.to_oklab();
    let overshot = Color::read_lanes(&[lab[0] * 1.2, lab[1] * 1.2, lab[2] * 1.2, 1.2]);
    assert_eq!(overshot.a, 1.0);
    assert!((overshot.r - base.r).abs() < 1e-5);
    assert!((overshot.g - base.g).abs() < 1e-5);
    assert!((overshot.b - base.b).abs() < 1e-5);
}

#[test]
fn wide_gamut_and_extended_neutral_round_trip_and_size_invariants() {
    assert_eq!(std::mem::size_of::<Color>(), 16);
    assert_eq!(std::mem::size_of::<rune_motion::Color>(), 16);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<crate::Gradient>(), 32);

    // Extended-range wide-gamut colours (Display P3 primaries, high-chroma OKLCH, negative/HDR).
    let wide_samples = [
        Color::p3(1.0, 0.0, 0.0),
        Color::p3(0.0, 1.0, 0.0),
        Color::p3(0.0, 0.0, 1.0),
        oklch_wide(0.72, 0.31, 145.0),
        Color { r: 1.8, g: -0.15, b: 2.2, a: 0.75 },
        Color { r: 1.5, g: 1.5, b: 1.5, a: 1.0 },
        Color { r: -0.25, g: -0.25, b: -0.25, a: 0.5 },
        Color { r: -0.0, g: -0.0, b: -0.0, a: 1.0 },
        Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 },
    ];
    for c in wide_samples {
        let lab = c.to_oklab();
        let back = Color::from_oklab_unclamped(lab);
        assert!((back.r - c.r).abs() < 1e-4, "r clipped/drifted: {c:?} -> {back:?}");
        assert!((back.g - c.g).abs() < 1e-4, "g clipped/drifted: {c:?} -> {back:?}");
        assert!((back.b - c.b).abs() < 1e-4, "b clipped/drifted: {c:?} -> {back:?}");
        assert_eq!(back.a, c.a);
        if c.r == 0.0 && c.g == 0.0 && c.b == 0.0 {
            assert!(!back.r.is_sign_negative() && !back.g.is_sign_negative() && !back.b.is_sign_negative());
        }
    }
}

#[test]
fn hex_rejects_non_ascii_and_invalid_strings_without_panicking() {
    for bad in [
        "",
        "#",
        "ff0000",
        "#12",
        "#1234",
        "#12345",
        "#1234567",
        "#123456789",
        "#ggg",
        "#+1+2+3",
        "#+1+2+3+4",
        "#é1",
        "#1é",
        "#€",
        "#é12",
        "#🦀",
        "#é1234",
        "#12é34",
        "#é123456",
        "#€€",
    ] {
        assert_eq!(hex(bad), None, "expected None for {bad:?}");
    }

    let orange = Color { r: srgb_decode(1.0), g: srgb_decode(136.0 / 255.0), b: 0.0, a: 1.0 };
    assert_eq!(hex("#f80"), Some(orange));
    assert_eq!(hex("#F80"), Some(orange));
    assert_eq!(hex("#ff8800"), Some(orange));
    assert_eq!(hex("#FF8800"), Some(orange));
    assert_eq!(hex("#000"), Some(Color::BLACK));
    assert_eq!(hex("#fff"), Some(Color::WHITE));
    assert_eq!(hex("#ff880080"), Some(Color { a: 128.0 / 255.0, ..orange }));
    assert_eq!(hex("#00000000"), Some(Color::TRANSPARENT));
}

#[test]
fn contrast_matches_wcag2_endpoints_symmetry_and_reference_values() {
    let bw = Color::BLACK.contrast(Color::WHITE);
    assert!((1.0..=21.0).contains(&bw), "expected in 1..=21, got {bw}");
    assert!((bw - 21.0).abs() < 1e-5, "expected ~21.0, got {bw}");
    assert_eq!(bw, Color::WHITE.contrast(Color::BLACK));

    for c in [Color::BLACK, Color::WHITE, Color::srgb(0x336699), Color::srgb(0x767676)] {
        assert_eq!(c.contrast(c), 1.0);
    }

    // Classic WCAG AA 4.5:1 boundary greys against white (#767676 passes, #777777 falls short).
    let pass = Color::srgb(0x767676);
    let fail = Color::srgb(0x777777);
    assert!(pass.contrast(Color::WHITE) >= 4.5);
    assert!(fail.contrast(Color::WHITE) < 4.5);
    assert_eq!(pass.contrast(Color::WHITE), Color::WHITE.contrast(pass));

    // Pure sRGB red on white: (1.0 + 0.05) / (0.2126 + 0.05) = 3.998476...
    let red_on_white = Color::srgb(0xff0000).contrast(Color::WHITE);
    assert!((red_on_white - (1.05 / 0.2626)).abs() < 1e-5, "got {red_on_white}");

    // Alpha is ignored; callers composite translucent colours first.
    assert_eq!(Color::BLACK.alpha(0.0).contrast(Color::WHITE), bw);
    assert_eq!(Color::BLACK.contrast(Color::WHITE.alpha(0.25)), bw);
}

#[test]
fn contrast_clamps_out_of_gamut_and_non_finite_channels() {
    // Negative luminance at -0.05 would divide by zero without clamping.
    let neg = Color { r: -0.05, g: -0.05, b: -0.05, a: 1.0 };
    let hdr = Color { r: 2.5, g: 3.0, b: 1.5, a: 1.0 };
    assert_eq!(neg.contrast(Color::WHITE), Color::BLACK.contrast(Color::WHITE));
    assert_eq!(hdr.contrast(Color::BLACK), Color::WHITE.contrast(Color::BLACK));
    assert_eq!(neg.contrast(hdr), Color::BLACK.contrast(Color::WHITE));

    // Display P3 red has r > 1 and g, b < 0; per-channel clamping matches sRGB red.
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    assert_eq!(p3_red.contrast(Color::WHITE), Color::srgb(0xff0000).contrast(Color::WHITE));

    // Non-finite channels stay bounded in 1.0..=21.0 (NaN and -inf -> 0.0, +inf -> 1.0).
    let nan = Color { r: f32::NAN, g: f32::NEG_INFINITY, b: f32::NAN, a: 1.0 };
    let inf = Color { r: f32::INFINITY, g: f32::INFINITY, b: f32::INFINITY, a: 1.0 };
    assert_eq!(nan.contrast(inf), Color::BLACK.contrast(Color::WHITE));
    assert_eq!(nan.contrast(Color::BLACK), 1.0);
    assert!((1.0..=21.0).contains(&nan.contrast(Color::srgb(0x4080c0))));
}
