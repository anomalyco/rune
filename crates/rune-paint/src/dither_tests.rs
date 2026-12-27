#![forbid(unsafe_code)]

use rune_core::color::{srgb_decode, srgb_encode};

use crate::dither::{
    DITHER_ZERO_GATE, GRADIENT_ALPHA_DITHER, GRADIENT_RGB_DITHER, SHADOW_ALPHA_DITHER,
    can_skip_dithered_alpha_8bit, dither_alpha, dither_gradient, grain, pcg2d, zero_gate,
};

#[test]
fn pcg2d_matches_known_vectors() {
    let vectors = [
        ([0, 0], [0x18e4_31a7, 0x055d_f4d1]),
        ([1, 0], [0x9dcb_f1ca, 0x857b_19df]),
        ([0, 1], [0x89e0_6047, 0xf003_be1c]),
        ([42, 99], [0x18cd_f8e0, 0xa249_bfd4]),
        ([u32::MAX, u32::MAX], [0x1e26_8a18, 0x6c46_3194]),
        ([0x8000_0000, 0xdead_beef], [0x48c4_6fb9, 0x6cad_d197]),
    ];
    for (input, expected) in vectors {
        assert_eq!(pcg2d(input), expected, "pcg2d({input:?})");
    }
}

#[test]
fn grain_is_tpdf_in_unit_half_open_interval_and_safe_on_edge_coords() {
    let mut sum = 0.0f64;
    let mut sum_sq = 0.0f64;
    let side = 256;
    for y in 0..side {
        for x in 0..side {
            let g = grain([x as f32 + 0.5, y as f32 + 0.5]);
            assert!((-1.0..1.0).contains(&g), "grain out of range at ({x}, {y}): {g}");
            let gd = f64::from(g);
            sum += gd;
            sum_sq += gd * gd;
        }
    }
    let n = f64::from(side * side);
    let mean = sum / n;
    let variance = sum_sq / n - mean * mean;
    assert!(mean.abs() < 0.01, "expected grain mean near 0, got {mean}");
    assert!((variance - 1.0 / 6.0).abs() < 0.01, "expected variance near 1/6, got {variance}");

    // Same integer cell floors identically; negative, wrapping, and huge finite coords stay valid.
    assert_eq!(grain([3.1, -2.2]), grain([3.9, -2.99]));
    for p in [
        [-0.25, -0.75],
        [-1024.5, 2048.5],
        [f32::MAX, f32::MIN],
        [1e30, -1e30],
    ] {
        let g = grain(p);
        assert!(g.is_finite() && (-1.0..1.0).contains(&g), "bad grain at {p:?}: {g}");
    }
    // Non-finite coordinates return exact 0.0.
    for p in [
        [f32::NAN, 0.0],
        [0.0, f32::NAN],
        [f32::INFINITY, 1.0],
        [1.0, f32::NEG_INFINITY],
    ] {
        assert_eq!(grain(p), 0.0, "non-finite {p:?} must return 0.0");
    }
}

#[test]
fn dither_gradient_preserves_equal_stops_transparency_opacity_and_premul() {
    let stop_a = [0.1, 0.2, 0.3, 0.6];
    let stop_b = [0.2, 0.3, 0.4, 0.8];
    let local = [7.5, 13.5];

    // Equal stops and transparent/non-finite alpha return verbatim.
    assert_eq!(dither_gradient(stop_a, stop_a, stop_a, local, true).map(f32::to_bits), stop_a.map(f32::to_bits));
    let zero = [0.0, 0.0, 0.0, 0.0];
    assert_eq!(dither_gradient(zero, stop_a, stop_b, local, true), zero);
    let neg_zero = [0.0, 0.0, 0.0, -0.0];
    assert_eq!(dither_gradient(neg_zero, stop_a, stop_b, local, true).map(f32::to_bits), neg_zero.map(f32::to_bits));
    let nan_a = [0.1, 0.2, 0.3, f32::NAN];
    assert!(dither_gradient(nan_a, stop_a, stop_b, local, true)[3].is_nan());
    let inf_a = [0.1, 0.2, 0.3, f32::INFINITY];
    assert!(dither_gradient(inf_a, stop_a, stop_b, local, true)[3].is_infinite());

    // Opaque stops strictly preserve alpha == 1.0 across all cells.
    let op_a = [0.2, 0.4, 0.6, 1.0];
    let op_b = [0.25, 0.45, 0.65, 1.0];
    let mid_op = [0.225, 0.425, 0.625, 1.0];
    let mut saw_rgb_delta = false;
    for y in 0..32 {
        for x in 0..32 {
            let out = dither_gradient(mid_op, op_a, op_b, [x as f32 + 0.5, y as f32 + 0.5], true);
            assert_eq!(out[3], 1.0, "opaque gradient dropped alpha at ({x}, {y})");
            for c in 0..3 {
                assert!(out[c] >= 0.0 && out[c] <= 1.0);
                if out[c] != mid_op[c] {
                    saw_rgb_delta = true;
                }
            }
        }
    }
    assert!(saw_rgb_delta);

    // Translucent stops stay bounded and strictly premultiplied (`rgb <= a`).
    let mut saw_alpha_delta = false;
    for y in 0..64 {
        for x in 0..64 {
            let p = [x as f32 + 0.5, y as f32 + 0.5];
            let col = [0.008, 0.008, 0.008, 0.008];
            let out = dither_gradient(col, [0.0; 4], [1.0; 4], p, true);
            assert!((0.0..=1.0).contains(&out[3]));
            assert!((out[3] - col[3]).abs() <= GRADIENT_ALPHA_DITHER + 1e-6);
            for c in 0..3 {
                assert!(out[c] >= 0.0 && out[c] <= out[3], "premul violated: {out:?}");
            }
            if (out[3] - col[3]).abs() > 1e-5 {
                saw_alpha_delta = true;
            }
        }
    }
    assert!(saw_alpha_delta);
}

#[test]
fn dither_gradient_distinguishes_srgb_and_linear_blend_spaces() {
    let p = (0..128)
        .map(|x| [x as f32 + 0.5, 3.5])
        .find(|&q| grain(q).abs() > 0.5)
        .expect("strong grain sample");
    let n = grain(p);
    let a = [0.005, 0.005, 0.005, 1.0];
    let b = [0.02, 0.02, 0.02, 1.0];
    let col = [0.01, 0.01, 0.01, 1.0];

    let srgb_out = dither_gradient(col, a, b, p, true);
    let lin_out = dither_gradient(col, a, b, p, false);
    assert_ne!(srgb_out[0], lin_out[0]);

    let want_srgb = (0.01 + n * GRADIENT_RGB_DITHER).clamp(0.0, 1.0);
    let want_lin = srgb_decode((srgb_encode(0.01) + n * GRADIENT_RGB_DITHER).clamp(0.0, 1.0));
    assert!((srgb_out[0] - want_srgb).abs() <= 1e-7);
    assert!((lin_out[0] - want_lin).abs() <= 1e-7);
}

#[test]
fn dither_alpha_zero_gate_and_skip_boundary() {
    assert_eq!(zero_gate(-1.0), 0.0);
    assert_eq!(zero_gate(0.0), 0.0);
    assert!((zero_gate(DITHER_ZERO_GATE * 0.5) - 0.5).abs() <= 1e-6);
    assert_eq!(zero_gate(DITHER_ZERO_GATE), 1.0);
    assert_eq!(zero_gate(1.0), 1.0);

    // Transparent and non-finite alpha pass through unchanged.
    assert_eq!(dither_alpha([0.0; 4], [1.5, 2.5]), [0.0; 4]);
    assert!(dither_alpha([0.0, 0.0, 0.0, f32::NAN], [1.5, 2.5])[3].is_nan());
    assert!(dither_alpha([0.0, 0.0, 0.0, f32::INFINITY], [1.5, 2.5])[3].is_infinite());

    // Premultiplied white stays strictly `rgb <= a` and within gated amplitude.
    for alpha in [0.5 / 255.0, 2.0 / 255.0, 12.0 / 255.0, 0.5, 0.99] {
        let col = [alpha, alpha * 0.5, 0.0, alpha];
        let max_delta = SHADOW_ALPHA_DITHER * zero_gate(alpha);
        for x in 0..64 {
            let out = dither_alpha(col, [x as f32 + 0.5, 11.5]);
            assert!((0.0..=1.0).contains(&out[3]));
            assert!((out[3] - alpha).abs() <= max_delta + 1e-6);
            for c in 0..3 {
                assert!(out[c] >= 0.0 && out[c] <= out[3], "premul violated: {out:?}");
            }
        }
    }

    // `can_skip_dithered_alpha_8bit` accounts for gated maximum dither boost.
    assert!(can_skip_dithered_alpha_8bit([0.0; 4]));
    assert!(can_skip_dithered_alpha_8bit([0.35 / 255.0; 4]));
    assert!(can_skip_dithered_alpha_8bit([0.40 / 255.0; 4]));
    assert!(!can_skip_dithered_alpha_8bit([0.45 / 255.0; 4]));
    assert!(!can_skip_dithered_alpha_8bit([0.49 / 255.0; 4]));
    assert!(!can_skip_dithered_alpha_8bit([0.0, 0.0, 0.0, f32::NAN]));
}

#[test]
fn dither_sanitizes_non_finite_rgb_channels_zero_gate_and_skip_predicate() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(zero_gate(bad).to_bits(), 0, "zero_gate({bad:?})");
        for ch in 0..4 {
            let mut c = [0.0; 4];
            c[ch] = bad;
            assert!(!can_skip_dithered_alpha_8bit(c), "skip({c:?})");
        }
    }

    let local = [0.5, 0.5];
    let stop_sets = [
        ([0.1, 0.1, 0.1, 0.4], [0.9, 0.9, 0.9, 1.0], 0.6),
        ([0.1, 0.1, 0.1, 1.0], [0.9, 0.9, 0.9, 1.0], 1.0),
    ];
    for (a, b, alpha) in stop_sets {
        for srgb_blend in [true, false] {
            let out = dither_gradient([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, alpha], a, b, local, srgb_blend);
            assert!(out[3].is_finite() && out[3] > 0.0 && out[3] <= 1.0);
            for ch in 0..3 {
                assert_eq!(out[ch], 0.0, "srgb={srgb_blend} alpha={alpha} ch={ch} out={out:?}");
            }

            let mixed = dither_gradient([f32::NAN, 0.25, 0.5, 0.8], a, b, local, srgb_blend);
            assert_eq!(mixed[0], 0.0);
            assert!(mixed[1].is_finite() && (0.0..=mixed[3]).contains(&mixed[1]) && mixed[1] > 0.1);
            assert!(mixed[2].is_finite() && (0.0..=mixed[3]).contains(&mixed[2]) && mixed[2] > 0.3);
        }
    }

    let da = dither_alpha([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.6], local);
    assert!(da[3].is_finite() && da[3] > 0.0 && da[3] <= 1.0);
    assert_eq!([da[0], da[1], da[2]], [0.0; 3]);

    let da_mixed = dither_alpha([0.3, f32::NAN, f32::INFINITY, 0.6], local);
    assert!(da_mixed[0].is_finite() && (0.1..=da_mixed[3]).contains(&da_mixed[0]));
    assert_eq!(da_mixed[1], 0.0);
    assert_eq!(da_mixed[2], 0.0);

    let da_faint = dither_alpha([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.001], local);
    assert!(da_faint.iter().all(|v| v.is_finite()));
    assert_eq!([da_faint[0], da_faint[1], da_faint[2]], [0.0; 3]);
}

#[test]
fn layer_dither_flags_roundtrip_and_preserve_exact_endpoints() {
    use crate::dither::{LayerDither, dither_layer};
    use crate::{Blend, Instance, KIND_GRADIENT, KIND_INSET, KIND_RECT, KIND_SHADOW, LayerSpec, NO_CLIP};
    use bytemuck::Zeroable;
    use rune_core::BlendMode;

    // Flag packing in params[0] bits 12..=13 survives with_blend_mode, with_isolated, and with_layer_mips.
    let base = Instance::begin_layer(
        [0.0, 0.0, 32.0, 32.0],
        NO_CLIP,
        LayerSpec { blend: Blend::PlusLighter, ..LayerSpec::default() },
    );
    assert_eq!(base.layer_dither(), LayerDither::None);
    for mode in [LayerDither::None, LayerDither::Alpha, LayerDither::Full] {
        let tagged = base
            .with_layer_dither(mode)
            .with_blend_mode(BlendMode::Multiply)
            .with_isolated(true)
            .with_layer_mips(true);
        assert_eq!(tagged.layer_dither(), mode);
        assert_eq!(tagged.layer_blend(), Blend::PlusLighter);
        assert_eq!(tagged.layer_blend_mode(), BlendMode::Multiply);
        assert!(tagged.layer_isolated());
        assert!(tagged.layer_mips());
    }

    // `of_instance` classifies flat, shadow/inset (Alpha), and gradient (Full).
    let rect = Instance { params: [0.0, KIND_RECT, 0.0, 1.0], fill: [0.5; 4], ..Instance::zeroed() };
    let soft_sh = Instance { params: [0.0, KIND_SHADOW, 4.0, 1.0], fill: [0.0, 0.0, 0.0, 0.5], ..Instance::zeroed() };
    let crisp_sh = Instance { params: [0.0, KIND_SHADOW, 0.5, 1.0], fill: [0.0, 0.0, 0.0, 0.5], ..Instance::zeroed() };
    let soft_in = Instance { params: [0.0, KIND_INSET, 1.0, 1.0], fill: [0.0, 0.0, 0.0, 0.5], ..Instance::zeroed() };
    let grad = Instance { params: [0.0, KIND_GRADIENT, 0.0, 1.0], fill: [0.1; 4], uv: [0.2; 4], ..Instance::zeroed() };
    let eq_grad = Instance { params: [0.0, KIND_GRADIENT, 0.0, 1.0], fill: [0.1; 4], uv: [0.1; 4], ..Instance::zeroed() };
    assert_eq!(LayerDither::of_instance(&rect), LayerDither::None);
    assert_eq!(LayerDither::of_instance(&crisp_sh), LayerDither::None);
    assert_eq!(LayerDither::of_instance(&eq_grad), LayerDither::None);
    assert_eq!(LayerDither::of_instance(&soft_sh), LayerDither::Alpha);
    assert_eq!(LayerDither::of_instance(&soft_in), LayerDither::Alpha);
    assert_eq!(LayerDither::of_instance(&grad), LayerDither::Full);
    assert_eq!(LayerDither::Alpha.union(LayerDither::Full), LayerDither::Full);
    assert_eq!(LayerDither::Full.union(LayerDither::Alpha), LayerDither::Full);

    // `dither_layer` keeps transparent and opaque alpha exact.
    let p = [3.5, 7.5];
    assert_eq!(dither_layer([0.0; 4], LayerDither::Full, p, true), [0.0; 4]);
    let opaque = [0.25, 0.5, 0.75, 1.0];
    assert_eq!(dither_layer(opaque, LayerDither::None, p, true), opaque);
    assert_eq!(dither_layer(opaque, LayerDither::Alpha, p, true), opaque);
    let mut saw_rgb_diff = false;
    let mut saw_alpha_diff = false;
    for x in 0..16 {
        let lp = [x as f32 + 0.5, 5.5];
        let full_op = dither_layer(opaque, LayerDither::Full, lp, true);
        assert_eq!(full_op[3], 1.0, "opaque alpha must stay exact");
        if full_op[0] != opaque[0] { saw_rgb_diff = true; }
        let trans = [0.1, 0.2, 0.3, 0.5];
        let al = dither_layer(trans, LayerDither::Alpha, lp, true);
        assert!(al[0] <= al[3] && al[1] <= al[3] && al[2] <= al[3]);
        if al[3] != trans[3] { saw_alpha_diff = true; }
        let fl = dither_layer(trans, LayerDither::Full, lp, false);
        assert!(fl[0] <= fl[3] && fl[1] <= fl[3] && fl[2] <= fl[3]);
    }
    assert!(saw_rgb_diff && saw_alpha_diff);
}
