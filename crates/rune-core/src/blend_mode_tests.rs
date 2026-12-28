use std::collections::HashSet;

use crate::{Blend, BlendMode};

fn approx4(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() <= eps)
}

#[test]
fn discriminants_aliases_names_and_blend_conversion_roundtrip() {
    assert_eq!(BlendMode::default(), BlendMode::Normal);
    assert_eq!(BlendMode::SRC_OVER, BlendMode::Normal);
    assert_eq!(BlendMode::ADD, BlendMode::PlusLighter);
    assert_eq!(BlendMode::PLUS, BlendMode::PlusLighter);
    assert_eq!(BlendMode::from(Blend::SourceOver), BlendMode::Normal);
    assert_eq!(BlendMode::from(Blend::PlusLighter), BlendMode::PlusLighter);
    assert_eq!(BlendMode::from_u8(BlendMode::COUNT as u8), None);
    assert_eq!(BlendMode::from_u8(u8::MAX), None);

    let mut names = HashSet::new();
    for (idx, &mode) in BlendMode::ALL.iter().enumerate() {
        assert_eq!(mode.as_u8(), idx as u8);
        assert_eq!(BlendMode::from_u8(idx as u8), Some(mode));
        assert_eq!(mode.is_normal(), mode == BlendMode::Normal);
        assert!(names.insert(mode.name()), "duplicate name {}", mode.name());
    }
}

#[test]
fn transparent_source_invariance_matches_contract() {
    let dst_samples: &[[f32; 4]] = &[
        [0.0, 0.0, 0.0, 0.0],
        [0.4, 0.6, 0.8, 1.0],
        [0.2, 0.1, 0.3, 0.5],
        [1.0, 0.0, 0.5, 1.0],
    ];
    for &mode in &BlendMode::ALL {
        for &dst in dst_samples {
            let out = mode.blend_premul_unorm([0.0; 4], dst);
            if mode.preserves_transparent_source() {
                assert!(
                    approx4(out, dst, 1e-6),
                    "{mode:?} should preserve dst={dst:?} for transparent src, got {out:?}"
                );
            } else {
                match mode {
                    BlendMode::SrcIn
                    | BlendMode::DstIn
                    | BlendMode::Clear
                    | BlendMode::Src
                    | BlendMode::SrcOut
                    | BlendMode::DstAtop
                    | BlendMode::Modulate => assert!(
                        approx4(out, [0.0; 4], 1e-6),
                        "{mode:?} with transparent src must zero RGBA: got {out:?}"
                    ),
                    other => panic!("unexpected non-preserving mode {other:?}"),
                }
            }
        }
    }
}

#[test]
fn premul_float_equations_match_exact_math_for_every_mode() {
    let s = [0.4f32, 0.2, 0.1, 0.5];
    let d = [0.2f32, 0.4, 0.6, 0.8];

    assert!(approx4(BlendMode::Normal.blend_premul_f32(s, d), [0.50, 0.40, 0.40, 0.90], 1e-6));
    assert!(approx4(BlendMode::PlusLighter.blend_premul_f32(s, d), [0.60, 0.60, 0.70, 1.30], 1e-6));
    assert!(approx4(BlendMode::PlusLighter.blend_premul_unorm(s, d), [0.60, 0.60, 0.70, 1.00], 1e-6));
    assert!(approx4(BlendMode::Multiply.blend_premul_f32(s, d), [0.26, 0.32, 0.38, 0.90], 1e-6));
    assert!(approx4(BlendMode::Screen.blend_premul_f32(s, d), [0.52, 0.52, 0.64, 0.90], 1e-6));
    assert!(approx4(BlendMode::Darken.blend_premul_f32(s, d), [0.28, 0.40, 0.40, 0.90], 1e-6));
    assert!(approx4(BlendMode::Lighten.blend_premul_f32(s, d), [0.50, 0.44, 0.62, 0.90], 1e-6));
    // Multiply, Darken, and Lighten over empty destination yield source unchanged (Skia/W3C).
    for mode in [BlendMode::Multiply, BlendMode::Darken, BlendMode::Lighten] {
        assert!(mode.reads_backdrop(), "{mode:?} must read backdrop for translucent operands");
        assert!(mode.preserves_transparent_source(), "{mode:?} must preserve transparent src");
        assert!(approx4(mode.blend_premul_unorm(s, [0.0; 4]), s, 1e-6), "{mode:?} over empty dst");
    }
    assert!(approx4(BlendMode::DstOver.blend_premul_f32(s, d), [0.28, 0.44, 0.62, 0.90], 1e-6));
    assert!(approx4(BlendMode::SrcAtop.blend_premul_f32(s, d), [0.42, 0.36, 0.38, 0.80], 1e-6));
    assert!(approx4(BlendMode::DstOut.blend_premul_f32(s, d), [0.10, 0.20, 0.30, 0.40], 1e-6));
    assert!(approx4(BlendMode::Xor.blend_premul_f32(s, d), [0.18, 0.24, 0.32, 0.50], 1e-6));
    assert!(approx4(BlendMode::SrcIn.blend_premul_f32(s, d), [0.32, 0.16, 0.08, 0.40], 1e-6));
    assert!(approx4(BlendMode::DstIn.blend_premul_f32(s, d), [0.10, 0.20, 0.30, 0.40], 1e-6));
    assert!(approx4(BlendMode::Clear.blend_premul_f32(s, d), [0.0; 4], 1e-6));
    assert!(approx4(BlendMode::Src.blend_premul_f32(s, d), s, 1e-6));
    assert!(approx4(BlendMode::Dst.blend_premul_f32(s, d), d, 1e-6));
    assert!(approx4(BlendMode::SrcOut.blend_premul_f32(s, d), [0.08, 0.04, 0.02, 0.10], 1e-6));
    assert!(approx4(BlendMode::DstAtop.blend_premul_f32(s, d), [0.18, 0.24, 0.32, 0.50], 1e-6));
    assert!(approx4(BlendMode::Modulate.blend_premul_f32(s, d), [0.08, 0.08, 0.06, 0.40], 1e-6));
    assert!(approx4(BlendMode::Difference.blend_premul_f32(s, d), [0.40, 0.28, 0.54, 0.90], 1e-6));

    // Opaque Multiply and Screen match CSS sRGB channel formulas over opaque backdrop.
    let s_op = [0.6f32, 0.2, 0.8, 1.0];
    let d_op = [0.5f32, 0.5, 0.5, 1.0];
    assert!(approx4(BlendMode::Multiply.blend_premul_unorm(s_op, d_op), [0.30, 0.10, 0.40, 1.0], 1e-6));
    assert!(approx4(BlendMode::Screen.blend_premul_unorm(s_op, d_op), [0.80, 0.60, 0.90, 1.0], 1e-6));
    assert!(approx4(BlendMode::Darken.blend_premul_unorm(s_op, d_op), [0.50, 0.20, 0.50, 1.0], 1e-6));
    assert!(approx4(BlendMode::Lighten.blend_premul_unorm(s_op, d_op), [0.60, 0.50, 0.80, 1.0], 1e-6));
    assert!(approx4(BlendMode::DstOver.blend_premul_unorm(s_op, d_op), d_op, 1e-6));
    assert!(approx4(BlendMode::SrcAtop.blend_premul_unorm(s_op, d_op), s_op, 1e-6));
    assert!(approx4(BlendMode::DstOut.blend_premul_unorm(s_op, d_op), [0.0; 4], 1e-6));
    assert!(approx4(BlendMode::Xor.blend_premul_unorm(s_op, d_op), [0.0; 4], 1e-6));
    assert!(approx4(BlendMode::SrcIn.blend_premul_unorm(s_op, d_op), s_op, 1e-6));
    assert!(approx4(BlendMode::DstIn.blend_premul_unorm(s_op, d_op), d_op, 1e-6));
    assert!(approx4(BlendMode::Clear.blend_premul_unorm(s_op, d_op), [0.0; 4], 1e-6));
    assert!(approx4(BlendMode::Src.blend_premul_unorm(s_op, d_op), s_op, 1e-6));
    assert!(approx4(BlendMode::Dst.blend_premul_unorm(s_op, d_op), d_op, 1e-6));
    assert!(approx4(BlendMode::SrcOut.blend_premul_unorm(s_op, d_op), [0.0; 4], 1e-6));
    assert!(approx4(BlendMode::DstAtop.blend_premul_unorm(s_op, d_op), d_op, 1e-6));
    assert!(approx4(BlendMode::Modulate.blend_premul_unorm(s_op, d_op), [0.30, 0.10, 0.40, 1.0], 1e-6));
    assert!(approx4(BlendMode::Difference.blend_premul_unorm(s_op, d_op), [0.10, 0.30, 0.30, 1.0], 1e-6));
    assert!(approx4(BlendMode::Exclusion.blend_premul_f32(s, d), [0.44, 0.44, 0.58, 0.90], 1e-6));
    assert!(approx4(BlendMode::Exclusion.blend_premul_unorm(s_op, d_op), [0.50, 0.50, 0.50, 1.0], 1e-6));
    assert!(approx4(BlendMode::Overlay.blend_premul_unorm(s_op, d_op), [0.60, 0.20, 0.80, 1.0], 1e-6));
    assert!(approx4(BlendMode::HardLight.blend_premul_unorm(s_op, d_op), [0.60, 0.20, 0.80, 1.0], 1e-6));
    assert!(approx4(BlendMode::ColorDodge.blend_premul_unorm([0.5, 0.0, 1.0, 1.0], [0.25, 0.4, 0.0, 1.0]), [0.5, 0.4, 0.0, 1.0], 1e-6));
    assert!(approx4(BlendMode::ColorDodge.blend_premul_unorm([1.0, 0.8, 0.2, 1.0], [0.5, 0.5, 0.4, 1.0]), [1.0, 1.0, 0.5, 1.0], 1e-6));
    assert!(approx4(BlendMode::ColorBurn.blend_premul_unorm([0.5, 0.0, 0.0, 1.0], [0.75, 0.4, 1.0, 1.0]), [0.5, 0.0, 1.0, 1.0], 1e-6));
    assert!(approx4(BlendMode::SoftLight.blend_premul_unorm([0.5, 0.25, 0.75, 1.0], [0.4, 0.5, 0.25, 1.0]), [0.4, 0.375, 0.375, 1.0], 1e-6));
    // SoftLight low-backdrop branch (cd <= 0.25) matches W3C polynomial and is continuous at 0.25.
    let sl_low = BlendMode::SoftLight.blend_premul_unorm([1.0, 1.0, 1.0, 1.0], [0.1, 0.25, 0.64, 1.0]);
    assert!(approx4(sl_low, [0.296, 0.5, 0.8, 1.0], 1e-6));
    // Non-separable HSL modes preserve expected luminance / saturation / hue invariants.
    let lum = |c: [f32; 4]| 0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2];
    let hsl_s = [0.8f32, 0.2, 0.4, 1.0];
    let hsl_d = [0.2f32, 0.6, 0.9, 1.0];
    assert!((lum(BlendMode::Hue.blend_premul_unorm(hsl_s, hsl_d)) - lum(hsl_d)).abs() <= 1e-5);
    assert!((lum(BlendMode::Saturation.blend_premul_unorm(hsl_s, hsl_d)) - lum(hsl_d)).abs() <= 1e-5);
    assert!((lum(BlendMode::Color.blend_premul_unorm(hsl_s, hsl_d)) - lum(hsl_d)).abs() <= 1e-5);
    assert!((lum(BlendMode::Luminosity.blend_premul_unorm(hsl_s, hsl_d)) - lum(hsl_s)).abs() <= 1e-5);
    // Zero-saturation source yields achromatic gray at dst luminance for Saturation and Color.
    let gray_d = lum(hsl_d);
    assert!(approx4(BlendMode::Saturation.blend_premul_unorm([0.5, 0.5, 0.5, 1.0], hsl_d), [gray_d, gray_d, gray_d, 1.0], 1e-5));
    assert!(approx4(BlendMode::Color.blend_premul_unorm([0.5, 0.5, 0.5, 1.0], hsl_d), [gray_d, gray_d, gray_d, 1.0], 1e-5));
    // Translucent non-separable and separable modes stay in [0, out_a] and match source-over alpha.
    for mode in [
        BlendMode::Overlay,
        BlendMode::ColorDodge,
        BlendMode::ColorBurn,
        BlendMode::HardLight,
        BlendMode::SoftLight,
        BlendMode::Hue,
        BlendMode::Saturation,
        BlendMode::Color,
        BlendMode::Luminosity,
    ] {
        assert!(mode.reads_backdrop(), "{mode:?} must read backdrop");
        let out = mode.blend_premul_unorm(s, d);
        assert!((out[3] - 0.90).abs() <= 1e-6, "{mode:?} alpha");
        for ch in 0..3 {
            assert!(out[ch] >= 0.0 && out[ch] <= out[3] + 1e-6, "{mode:?} premul bound ch={ch}: {out:?}");
        }
        // Transparent destination yields source unchanged.
        assert!(approx4(mode.blend_premul_unorm(s, [0.0; 4]), s, 1e-6), "{mode:?} over empty dst");
    }
    assert!(BlendMode::Difference.reads_backdrop());
    assert!(!BlendMode::Exclusion.reads_backdrop());
    assert!(!BlendMode::Normal.reads_backdrop());

    // Semi-transparent gradient stop over solid white mask glyph: SrcIn produces exact src * mask.a
    // with zero white bleed (unlike SrcAtop), and DstIn masks a semi-transparent fill by glyph alpha.
    let grad_stop = [0.5f32, 0.25, 0.0, 0.5];
    let white_glyph = [1.0f32, 1.0, 1.0, 1.0];
    let aa_glyph = [0.5f32, 0.5, 0.5, 0.5];
    assert!(approx4(BlendMode::SrcIn.blend_premul_unorm(grad_stop, white_glyph), grad_stop, 1e-6));
    assert!(approx4(BlendMode::SrcIn.blend_premul_unorm(grad_stop, [0.0; 4]), [0.0; 4], 1e-6));
    assert!(approx4(BlendMode::SrcIn.blend_premul_unorm(grad_stop, aa_glyph), [0.25, 0.125, 0.0, 0.25], 1e-6));
    assert!(approx4(BlendMode::DstIn.blend_premul_unorm(white_glyph, grad_stop), grad_stop, 1e-6));
    assert!(approx4(BlendMode::DstIn.blend_premul_unorm(aa_glyph, grad_stop), [0.25, 0.125, 0.0, 0.25], 1e-6));
}

#[test]
fn bgra_u8_matches_unorm_math_across_every_mode_and_handles_non_finite() {
    let pairs: &[([u8; 4], [u8; 4])] = &[
        ([204, 102, 51, 255], [128, 179, 64, 255]),
        ([102, 51, 26, 128], [51, 102, 153, 204]),
        ([255, 255, 255, 255], [255, 255, 255, 255]),
        ([0, 0, 0, 0], [80, 120, 160, 200]),
        ([90, 140, 210, 220], [0, 0, 0, 0]),
    ];
    for &mode in &BlendMode::ALL {
        for &(src_rgba_u8, dst_rgba_u8) in pairs {
            let src_f = src_rgba_u8.map(|v| v as f32 / 255.0);
            let dst_f = dst_rgba_u8.map(|v| v as f32 / 255.0);
            let expected_rgba = mode.blend_premul_unorm(src_f, dst_f).map(|v| (v * 255.0).round() as u8);
            let mut px = [dst_rgba_u8[2], dst_rgba_u8[1], dst_rgba_u8[0], dst_rgba_u8[3]];
            mode.blend_bgra_u8(&mut px, src_f);
            let actual_rgba = [px[2], px[1], px[0], px[3]];
            for ch in 0..4 {
                assert!(
                    actual_rgba[ch].abs_diff(expected_rgba[ch]) <= 1,
                    "{mode:?} src={src_rgba_u8:?} dst={dst_rgba_u8:?} ch={ch}: got {actual_rgba:?}, expected {expected_rgba:?}",
                );
            }
        }
        // Non-finite inputs never panic or produce garbage.
        let mut px = [64, 128, 192, 255];
        mode.blend_bgra_u8(&mut px, [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::NAN]);
        let expected_zero = mode.blend_premul_unorm([0.0; 4], [192.0 / 255.0, 128.0 / 255.0, 64.0 / 255.0, 1.0]);
        let actual_rgba = [px[2], px[1], px[0], px[3]];
        for ch in 0..4 {
            assert!(actual_rgba[ch].abs_diff((expected_zero[ch] * 255.0).round() as u8) <= 1);
        }
    }
}