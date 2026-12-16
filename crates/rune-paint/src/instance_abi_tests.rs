//! Deterministic ABI and NaN/non-finite hardening tests for [`Instance`](super::Instance).

#![forbid(unsafe_code)]

use super::{
    Color, Instance, KIND_EFFECT, KIND_GRADIENT, KIND_RECT, LAYER_FADE_STOPS_PARAM, LayerSpec,
    NO_CLIP, Zeroable,
};
use crate::{LAYER_AFFINE_PARAM, LAYER_PERSPECTIVE_PARAM, LayerTransform};

fn effect_with_fallback(rect: [f32; 4], opacity: f32, slant: f32) -> Instance {
    let (packed, bw) = Instance::pack_effect_fallback(Color::WHITE, 2.0, Color::BLACK);
    Instance {
        rect,
        fill: [packed[0], packed[1], packed[2], opacity],
        border: [7.0, 0.0, slant, bw],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

#[test]
fn effect_fallback_rect_guards_non_finite_rect_opacity_and_slant() {
    let valid = effect_with_fallback([0.0, 0.0, 100.0, 50.0], 1.0, 0.25)
        .effect_fallback_rect()
        .expect("valid effect fallback");
    assert_eq!(valid.params[1], KIND_RECT);
    assert_eq!(valid.params[3], 1.0);
    assert_eq!(valid.uv, [0.25, 0.0, 0.0, -1.0]);

    let clamped_pos = effect_with_fallback([0.0, 0.0, 100.0, 50.0], 1.0, 5.0)
        .effect_fallback_rect()
        .expect("positive slant clamps to w / h");
    assert_eq!(clamped_pos.uv, [2.0, 0.0, 0.0, -1.0]);

    let clamped_neg = effect_with_fallback([0.0, 0.0, 100.0, 50.0], 1.0, -5.0)
        .effect_fallback_rect()
        .expect("negative slant clamps to -w / h");
    assert_eq!(clamped_neg.uv, [-2.0, 0.0, 0.0, -1.0]);

    // Non-finite rects (which previously panicked in `slant.clamp(-max_t, max_t)`) and
    // non-positive extents must return `None`.
    let bad_vals = [
        f32::NAN,
        f32::from_bits(0xffc0_0000),
        f32::from_bits(0x7f80_0001),
        f32::INFINITY,
        f32::NEG_INFINITY,
    ];
    for lane in 0..4 {
        for bad in bad_vals {
            let mut rect = [0.0, 0.0, 100.0, 50.0];
            rect[lane] = bad;
            assert!(
                effect_with_fallback(rect, 1.0, 0.5).effect_fallback_rect().is_none(),
                "lane={lane} bad={bad:?}"
            );
        }
    }
    for rect in [
        [0.0, 0.0, 0.0, 50.0],
        [0.0, 0.0, -0.0, 50.0],
        [0.0, 0.0, -1.0, 50.0],
        [0.0, 0.0, 100.0, 0.0],
        [0.0, 0.0, 100.0, -0.0],
        [0.0, 0.0, 100.0, -1.0],
    ] {
        assert!(effect_with_fallback(rect, 1.0, 0.5).effect_fallback_rect().is_none());
    }

    // Non-finite and non-positive opacity returns `None`; finite opacity > 1 clamps to 1.
    for bad_opacity in [
        f32::NAN,
        f32::from_bits(0xffc0_0000),
        f32::INFINITY,
        f32::NEG_INFINITY,
        0.0,
        -0.0,
        -0.5,
    ] {
        assert!(
            effect_with_fallback([0.0, 0.0, 100.0, 50.0], bad_opacity, 0.25)
                .effect_fallback_rect()
                .is_none(),
            "opacity={bad_opacity:?}"
        );
    }
    let over_one = effect_with_fallback([0.0, 0.0, 100.0, 50.0], 2.5, 0.0)
        .effect_fallback_rect()
        .expect("finite opacity > 1 clamps to 1");
    assert_eq!(over_one.params[3].to_bits(), 1.0_f32.to_bits());
    assert_eq!(over_one.fill[3].to_bits(), 1.0_f32.to_bits());

    // Non-finite or zero slant drops slant without rejecting the fallback.
    for slant in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.0] {
        let fb = effect_with_fallback([0.0, 0.0, 100.0, 50.0], 1.0, slant)
            .effect_fallback_rect()
            .expect("upright fallback survives bad slant");
        assert_eq!(fb.uv, [0.0; 4], "slant={slant:?}");
    }

    // Overflowing `rect[2] / rect[3]` produces a non-finite `max_t`; drop slant cleanly.
    let overflow = effect_with_fallback([0.0, 0.0, f32::MAX, f32::MIN_POSITIVE], 1.0, 0.5)
        .effect_fallback_rect()
        .expect("overflowing aspect ratio stays upright");
    assert_eq!(overflow.uv, [0.0; 4]);
}

#[test]
fn begin_layer_sanitizes_opacity_to_canonical_unit_interval() {
    let bounds = [0.0, 0.0, 80.0, 40.0];
    let cases = [
        (f32::NAN, 0.0_f32),
        (f32::from_bits(0xffc0_0000), 0.0),
        (f32::from_bits(0x7f80_0001), 0.0),
        (f32::NEG_INFINITY, 0.0),
        (f32::INFINITY, 1.0),
        (-0.0, 0.0),
        (0.0, 0.0),
        (-0.25, 0.0),
        (0.375, 0.375),
        (1.0, 1.0),
        (4.0, 1.0),
    ];
    for (input, want) in cases {
        let inst = Instance::begin_layer(
            bounds,
            NO_CLIP,
            LayerSpec { opacity: input, ..Default::default() },
        );
        assert_eq!(
            inst.fill[3].to_bits(),
            want.to_bits(),
            "input={input:?} ({:#010x})",
            input.to_bits()
        );
    }
}

#[test]
fn scale_opacity_sanitizes_invalid_factors_and_preserves_payloads() {
    let grad = Instance {
        rect: [1.0, 2.0, 30.0, 40.0],
        radii: [3.0, 4.0, 5.0, 6.0],
        fill: [0.4, -0.5, f32::INFINITY, f32::NAN],
        border: [-0.0, 0.2, 0.6, 0.8],
        params: [2.0, KIND_GRADIENT, 5.0, 0.75],
        uv: [0.1, -0.2, 0.3, 1.0],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let bad_factors = [
        f32::NAN,
        f32::from_bits(0xffc0_0000),
        f32::INFINITY,
        f32::NEG_INFINITY,
        -0.0,
        -1.0,
        0.0,
    ];
    for factor in bad_factors {
        let mut inst = grad;
        inst.scale_opacity(factor);
        assert_eq!(inst.fill.map(f32::to_bits), [0; 4], "factor={factor:?}");
        assert_eq!(inst.border.map(f32::to_bits), [0; 4], "factor={factor:?}");
        assert_eq!(inst.uv.map(f32::to_bits), [0; 4], "factor={factor:?}");
        assert_eq!(inst.params[3].to_bits(), 0, "factor={factor:?}");
        assert_eq!(inst.rect, grad.rect);
        assert_eq!(inst.radii, grad.radii);
        assert_eq!(inst.params[0], grad.params[0]);
        assert_eq!(inst.params[1], grad.params[1]);
        assert_eq!(inst.params[2], grad.params[2]);
    }

    // Factor 1.0 and finite factors > 1.0 clamp to 1.0 (bit-exact no-op; opaque stays 1.0).
    let opaque_rect = Instance {
        fill: [0.25, 0.5, 0.75, 1.0],
        border: [0.1, 0.2, 0.3, 1.0],
        params: [1.0, KIND_RECT, 0.0, 1.0],
        ..Instance::zeroed()
    };
    let translucent_layer = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec { opacity: 0.75, ..Default::default() },
    );
    for factor in [1.0, 1.5, 2.0, f32::MAX] {
        let mut noop = grad;
        noop.scale_opacity(factor);
        assert_eq!(noop.border[0].to_bits(), (-0.0_f32).to_bits(), "factor={factor:?}");
        assert_eq!(noop.params[3].to_bits(), 0.75_f32.to_bits(), "factor={factor:?}");

        let mut rect = opaque_rect;
        rect.scale_opacity(factor);
        assert_eq!(rect.fill.map(f32::to_bits), opaque_rect.fill.map(f32::to_bits));
        assert_eq!(rect.border.map(f32::to_bits), opaque_rect.border.map(f32::to_bits));
        assert_eq!(rect.params[3].to_bits(), 1.0_f32.to_bits());

        let mut layer = translucent_layer;
        layer.scale_opacity(factor);
        assert_eq!(layer.fill[3].to_bits(), 0.75_f32.to_bits());
    }

    // Affine layers store the hardware-bilinear flag in `fill[0]` and must scale only `fill[3]`.
    let mut affine_base = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec { opacity: 0.75, ..Default::default() },
    )
    .affine([1.25, 0.0, 0.0, 1.25, 4.0, 6.0]);
    affine_base.fill[0] = 1.0;
    let mut affine_half = affine_base;
    affine_half.scale_opacity(0.5);
    assert_eq!(affine_half.fill[0].to_bits(), 1.0_f32.to_bits());
    assert_eq!(affine_half.fill[1].to_bits(), 0);
    assert_eq!(affine_half.fill[2].to_bits(), 0);
    assert_eq!(affine_half.fill[3].to_bits(), 0.375_f32.to_bits());
    assert_eq!(affine_half.params[3], LAYER_AFFINE_PARAM);
    assert_eq!(affine_half.border, affine_base.border);
    assert_eq!(affine_half.uv, affine_base.uv);

    for factor in bad_factors {
        let mut inst = affine_base;
        inst.scale_opacity(factor);
        assert_eq!(inst.fill[0].to_bits(), 1.0_f32.to_bits(), "factor={factor:?}");
        assert_eq!(inst.fill[3].to_bits(), 0, "factor={factor:?}");
        assert_eq!(inst.params[3], LAYER_AFFINE_PARAM);
    }

    let mut affine_over = affine_base;
    affine_over.scale_opacity(2.0);
    assert_eq!(affine_over.fill[0].to_bits(), 1.0_f32.to_bits());
    assert_eq!(affine_over.fill[3].to_bits(), 0.75_f32.to_bits());

    // Perspective and fade-stops layers only scale `fill[3]`, leaving packed payloads intact.
    let mut persp_base = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec { opacity: 0.8, ..Default::default() },
    )
    .perspective([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.001, -0.002, 1.0]);
    persp_base.fill[3] = -0.8;
    for factor in bad_factors {
        let mut inst = persp_base;
        inst.scale_opacity(factor);
        assert_eq!(inst.fill[0..3], [0.001, -0.002, 1.0]);
        assert_eq!(inst.fill[3].to_bits(), 0, "factor={factor:?}");
        assert_eq!(inst.params[3], LAYER_PERSPECTIVE_PARAM);
    }

    let stops_base = Instance::begin_layer(
        [0.0, 0.0, 100.0, 100.0],
        NO_CLIP,
        LayerSpec { opacity: 0.8, ..Default::default() },
    )
    .with_fade_stops([12.0, 34.0]);
    for factor in bad_factors {
        let mut inst = stops_base;
        inst.scale_opacity(factor);
        assert_eq!(inst.fill[0..2], [12.0, 34.0]);
        assert_eq!(inst.fill[3].to_bits(), 0, "factor={factor:?}");
        assert_eq!(inst.params[3], LAYER_FADE_STOPS_PARAM);
    }

    // `Kind::Effect` has no opacity fields and remains unchanged under invalid factors.
    let eff = effect_with_fallback([0.0, 0.0, 40.0, 20.0], 0.5, 0.1);
    let mut scaled_eff = eff;
    scaled_eff.scale_opacity(f32::NAN);
    assert_eq!(scaled_eff.fill.map(f32::to_bits), eff.fill.map(f32::to_bits));
    assert_eq!(scaled_eff.border.map(f32::to_bits), eff.border.map(f32::to_bits));
}

#[test]
fn turned_clears_matrix_tags_while_preserving_cache_and_fade_stops() {
    let mut base = Instance::begin_layer(
        [0.0, 0.0, 100.0, 80.0],
        NO_CLIP,
        LayerSpec { opacity: 0.75, ..Default::default() },
    );
    base.uv[2] = 200.0;
    base.uv[3] = 160.0;

    let from_affine = base
        .affine([2.0, 0.5, -0.5, 3.0, 10.0, 20.0])
        .turned(0.4, [50.0, 40.0]);
    assert!(!from_affine.is_affine_layer());
    assert!(!from_affine.is_perspective_layer());
    assert_eq!(from_affine.params[3].to_bits(), 0);
    assert_eq!(from_affine.uv[0..2].iter().map(|v| v.to_bits()).collect::<Vec<_>>(), [0, 0]);
    assert_eq!(from_affine.uv[2..4], [200.0, 160.0]);
    assert_eq!(from_affine.fill[3], 0.75);
    assert_eq!(from_affine.border, [0.0, 0.4, 50.0, 40.0]);
    assert_eq!(
        from_affine.layer_transform(),
        Some(LayerTransform::Rotate { angle: 0.4, pivot: [50.0, 40.0] })
    );

    let from_persp = base
        .perspective([1.0, 0.2, 15.0, -0.1, 1.5, 25.0, 0.001, 0.002, 1.0])
        .turned(-0.3, [30.0, 20.0]);
    assert!(!from_persp.is_perspective_layer());
    assert!(!from_persp.is_affine_layer());
    assert_eq!(from_persp.params[3].to_bits(), 0);
    assert_eq!(from_persp.uv[0].to_bits(), 0);
    assert_eq!(from_persp.uv[1].to_bits(), 0);
    assert_eq!(from_persp.fill[0].to_bits(), 0);
    assert_eq!(from_persp.fill[1].to_bits(), 0);
    assert_eq!(from_persp.fill[2].to_bits(), 0);
    assert_eq!(from_persp.uv[2..4], [200.0, 160.0]);
    assert_eq!(from_persp.fill[3], 0.75);
    assert_eq!(from_persp.border, [0.0, -0.3, 30.0, 20.0]);

    // `El::cache` (`params[3] == 1.0`) is preserved.
    let mut cached = base;
    cached.params[3] = 1.0;
    cached.uv[0] = 3.0;
    cached.uv[1] = 4.0;
    cached.fill[0] = 5.0;
    cached.fill[1] = 6.0;
    cached.fill[2] = 7.0;
    let turned_cached = cached.turned(0.25, [10.0, 12.0]);
    assert_eq!(turned_cached.params[3], 1.0);
    assert_eq!(turned_cached.uv, [3.0, 4.0, 200.0, 160.0]);
    assert_eq!(turned_cached.fill, [5.0, 6.0, 7.0, 0.75]);
    assert_eq!(turned_cached.border, [0.0, 0.25, 10.0, 12.0]);

    // `LAYER_FADE_STOPS_PARAM` (`params[3] == 9.0`) is preserved.
    let mut stops = base.with_fade_stops([123.0, 456.0]);
    stops.uv[0] = 8.0;
    stops.uv[1] = 9.0;
    let turned_stops = stops.turned(0.5, [12.0, 14.0]);
    assert_eq!(turned_stops.params[3], LAYER_FADE_STOPS_PARAM);
    assert_eq!(turned_stops.layer_fade_stops(), Some([123.0, 456.0]));
    assert_eq!(turned_stops.uv[0..2], [8.0, 9.0]);
    assert_eq!(turned_stops.fill[3], 0.75);
    assert_eq!(turned_stops.border, [0.0, 0.5, 12.0, 14.0]);

    // Non-layer records carrying matching `params[3]` tags keep `params[3]`, `uv`, and `fill`.
    for tag in [LAYER_AFFINE_PARAM, LAYER_PERSPECTIVE_PARAM] {
        let rect = Instance {
            params: [0.0, KIND_RECT, 0.0, tag],
            uv: [1.0, 2.0, 3.0, 4.0],
            fill: [5.0, 6.0, 7.0, 8.0],
            ..Instance::zeroed()
        };
        let turned_rect = rect.turned(0.1, [2.0, 3.0]);
        assert_eq!(turned_rect.params[3], tag);
        assert_eq!(turned_rect.uv, [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(turned_rect.fill, [5.0, 6.0, 7.0, 8.0]);
        assert_eq!(turned_rect.border, [0.0, 0.1, 2.0, 3.0]);
    }
}

#[test]
fn with_fade_stops_clears_prior_matrix_fields_and_preserves_rotation() {
    let mut base = Instance::begin_layer(
        [0.0, 0.0, 100.0, 80.0],
        NO_CLIP,
        LayerSpec { opacity: 0.6, ..Default::default() },
    );
    base.uv[2] = 300.0;
    base.uv[3] = 200.0;

    let mut from_affine = base.affine([2.0, 0.5, -0.5, 3.0, 10.0, 20.0]);
    from_affine.fill[2] = 99.0;
    let from_affine = from_affine.with_fade_stops([11.0, 22.0]);
    assert_eq!(from_affine.params[3], LAYER_FADE_STOPS_PARAM);
    assert_eq!(from_affine.layer_fade_stops(), Some([11.0, 22.0]));
    assert!(!from_affine.is_affine_layer());
    assert_eq!(from_affine.layer_transform(), None);
    assert_eq!(from_affine.border.map(f32::to_bits), [0; 4]);
    assert_eq!(from_affine.uv[0].to_bits(), 0);
    assert_eq!(from_affine.uv[1].to_bits(), 0);
    assert_eq!(from_affine.fill[2].to_bits(), 0);
    assert_eq!(from_affine.uv[2..4], [300.0, 200.0]);
    assert_eq!(from_affine.fill[3], 0.6);

    let from_persp = base
        .perspective([1.0, 0.2, 15.0, -0.1, 1.5, 25.0, 0.001, 0.002, 1.0])
        .with_fade_stops([33.0, 44.0]);
    assert_eq!(from_persp.params[3], LAYER_FADE_STOPS_PARAM);
    assert_eq!(from_persp.layer_fade_stops(), Some([33.0, 44.0]));
    assert!(!from_persp.is_perspective_layer());
    assert_eq!(from_persp.layer_transform(), None);
    assert_eq!(from_persp.border.map(f32::to_bits), [0; 4]);
    assert_eq!(from_persp.uv[0].to_bits(), 0);
    assert_eq!(from_persp.uv[1].to_bits(), 0);
    assert_eq!(from_persp.fill[2].to_bits(), 0);
    assert_eq!(from_persp.uv[2..4], [300.0, 200.0]);
    assert_eq!(from_persp.fill[3], 0.6);

    // Plain turned layer retains its rotation and pivot in `border`.
    let from_turned = base.turned(0.4, [50.0, 40.0]).with_fade_stops([55.0, 66.0]);
    assert_eq!(from_turned.params[3], LAYER_FADE_STOPS_PARAM);
    assert_eq!(from_turned.layer_fade_stops(), Some([55.0, 66.0]));
    assert_eq!(from_turned.border, [0.0, 0.4, 50.0, 40.0]);
    assert_eq!(
        from_turned.layer_transform(),
        Some(LayerTransform::Rotate { angle: 0.4, pivot: [50.0, 40.0] })
    );

    // Non-layer records are untouched.
    let rect = Instance {
        params: [0.0, KIND_RECT, 0.0, LAYER_PERSPECTIVE_PARAM],
        border: [1.0, 2.0, 3.0, 4.0],
        uv: [5.0, 6.0, 7.0, 8.0],
        fill: [9.0, 10.0, 11.0, 1.0],
        ..Instance::zeroed()
    };
    let unchanged = rect.with_fade_stops([1.0, 2.0]);
    assert_eq!(unchanged.params[3], LAYER_PERSPECTIVE_PARAM);
    assert_eq!(unchanged.border, rect.border);
    assert_eq!(unchanged.uv, rect.uv);
    assert_eq!(unchanged.fill, rect.fill);
}
