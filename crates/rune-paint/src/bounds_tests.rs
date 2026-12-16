use core::f32::consts::{FRAC_PI_2, FRAC_PI_4};

use bytemuck::Zeroable;

use super::{LAYER_AFFINE_PARAM, LayerTransform, affine_bounds, turned_bounds};
use crate::{
    Instance, KIND_EFFECT, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END, KIND_RECT,
    LAYER_PERSPECTIVE_PARAM, LayerSpec, NO_CLIP,
};

fn all_nan(r: [f32; 4]) -> bool {
    r.iter().all(|v| v.is_nan())
}

#[test]
fn affine_bounds_handles_nan_indeterminate_and_inverted_rects() {
    let id = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let unit = [0.0, 0.0, 10.0, 20.0];

    for i in 0..4 {
        let mut r = unit;
        r[i] = f32::NAN;
        assert!(all_nan(affine_bounds(r, id)));
    }
    for i in 0..6 {
        let mut m = id;
        m[i] = f32::NAN;
        assert!(all_nan(affine_bounds(unit, m)));
    }

    // Indeterminate corner arithmetic (`0.0 * inf`, `inf - inf`) must not be masked by min/max.
    assert!(all_nan(affine_bounds([0.0, 0.0, f32::INFINITY, 10.0], id)));
    assert!(all_nan(affine_bounds(unit, [1.0, 0.0, 0.0, f32::INFINITY, 0.0, 0.0])));
    assert!(all_nan(affine_bounds(
        [f32::NEG_INFINITY, 0.0, 1.0, f32::INFINITY],
        [1.0, 1.0, 1.0, 1.0, 0.0, 0.0],
    )));

    // Strictly inverted rects collapse to empty; NaN inputs take precedence.
    assert_eq!(affine_bounds([10.0, 0.0, 5.0, 20.0], id), [0.0; 4]);
    assert_eq!(affine_bounds([0.0, 20.0, 10.0, 5.0], id), [0.0; 4]);
    assert!(all_nan(affine_bounds([10.0, f32::NAN, 5.0, 20.0], id)));
    assert!(all_nan(affine_bounds(
        [10.0, 0.0, 5.0, 20.0],
        [f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0],
    )));

    // Zero-area non-inverted rects remain mapped.
    assert_eq!(
        affine_bounds([3.0, 4.0, 3.0, 4.0], [2.0, 0.0, 0.0, 3.0, 1.0, -2.0]),
        [7.0, 10.0, 7.0, 10.0],
    );
}

#[test]
fn turned_bounds_handles_nan_non_finite_angle_and_inverted_rects() {
    let unit = [0.0, 0.0, 10.0, 20.0];

    for i in 0..4 {
        let mut r = unit;
        r[i] = f32::NAN;
        assert!(all_nan(turned_bounds(r, 0.0, [0.0, 0.0])));
    }
    for angle in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(all_nan(turned_bounds(unit, angle, [0.0, 0.0])));
    }
    assert!(all_nan(turned_bounds(unit, 0.5, [f32::NAN, 0.0])));
    assert!(all_nan(turned_bounds(unit, 0.5, [0.0, f32::NAN])));

    // Indeterminate corner arithmetic (`0.0 * inf`, `inf - inf`).
    assert!(all_nan(turned_bounds([0.0, 0.0, f32::INFINITY, 10.0], 0.0, [0.0, 0.0])));
    assert!(all_nan(turned_bounds(unit, 0.0, [f32::INFINITY, 0.0])));

    // Strictly inverted rects collapse to empty; non-finite angle takes precedence.
    assert_eq!(turned_bounds([10.0, 0.0, 5.0, 20.0], FRAC_PI_4, [0.0, 0.0]), [0.0; 4]);
    assert_eq!(turned_bounds([0.0, 20.0, 10.0, 5.0], FRAC_PI_4, [0.0, 0.0]), [0.0; 4]);
    assert!(all_nan(turned_bounds([10.0, 0.0, 5.0, 20.0], f32::INFINITY, [0.0, 0.0])));

    // Zero-area non-inverted rects remain mapped.
    let pt = turned_bounds([10.0, 0.0, 10.0, 0.0], FRAC_PI_2, [0.0, 0.0]);
    assert!(pt[0].abs() < 1e-4 && (pt[1] - 10.0).abs() < 1e-4);
    assert!(pt[2].abs() < 1e-4 && (pt[3] - 10.0).abs() < 1e-4);
}

#[test]
fn layer_transform_inverse_bounds_rejects_invalid_and_behind_camera() {
    let rot = LayerTransform::Rotate { angle: FRAC_PI_4, pivot: [0.0, 0.0] };
    let aff = LayerTransform::Affine([2.0, 0.0, 0.0, 2.0, 0.0, 0.0]);
    let persp_id = LayerTransform::Perspective([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    for bad_r in [
        [f32::NAN, 0.0, 10.0, 10.0],
        [0.0, 0.0, f32::INFINITY, 10.0],
        [f32::NEG_INFINITY, 0.0, 10.0, 10.0],
        [10.0, 0.0, 5.0, 10.0],
        [0.0, 10.0, 10.0, 5.0],
    ] {
        assert_eq!(rot.inverse_bounds(bad_r), None);
        assert_eq!(aff.inverse_bounds(bad_r), None);
        assert_eq!(persp_id.inverse_bounds(bad_r), None);
    }

    // Invertible homography whose inverse places all corners behind the camera (`w < 0`).
    let behind = LayerTransform::Perspective([
        -1.0, 0.0, 0.0,
        0.0, -1.0, 0.0,
        0.0, 0.0, -1.0,
    ]);
    assert_eq!(behind.inverse_bounds([0.0, 0.0, 10.0, 10.0]), None);

    // Non-finite or singular transforms and overflowing inverse bounds return `None`.
    assert_eq!(
        LayerTransform::Rotate { angle: f32::NAN, pivot: [0.0, 0.0] }
            .inverse_bounds([0.0, 0.0, 1.0, 1.0]),
        None,
    );
    assert_eq!(
        LayerTransform::Rotate { angle: 0.0, pivot: [f32::INFINITY, 0.0] }
            .inverse_bounds([0.0, 0.0, 1.0, 1.0]),
        None,
    );
    assert_eq!(
        LayerTransform::Affine([f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0])
            .inverse_bounds([0.0, 0.0, 1.0, 1.0]),
        None,
    );
    assert_eq!(LayerTransform::Affine([0.0; 6]).inverse_bounds([0.0, 0.0, 1.0, 1.0]), None);
    assert_eq!(rot.inverse_bounds([0.0, 0.0, f32::MAX, f32::MAX]), None);
    assert_eq!(
        LayerTransform::Affine([0.5, 0.0, 0.0, 0.5, 0.0, 0.0])
            .inverse_bounds([0.0, 0.0, f32::MAX, 1.0]),
        None,
    );

    assert_eq!(aff.inverse_bounds([2.0, 4.0, 10.0, 20.0]), Some([1.0, 2.0, 5.0, 10.0]));
    assert_eq!(persp_id.inverse_bounds([1.0, 2.0, 5.0, 10.0]), Some([1.0, 2.0, 5.0, 10.0]));
}

#[test]
fn instance_affine_clears_prior_perspective_fill_only() {
    let mut layer = Instance::begin_layer(
        [0.0, 0.0, 100.0, 50.0],
        NO_CLIP,
        LayerSpec { opacity: 0.75, ..Default::default() },
    );
    layer.uv[2] = 200.0;
    layer.uv[3] = 100.0;
    let layer = layer
        .perspective([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.002, -0.003, 1.5])
        .affine([1.0, 0.0, 0.0, 1.0, 5.0, -6.0]);
    assert!(layer.is_affine_layer());
    assert!(!layer.is_perspective_layer());
    assert_eq!(layer.params[3], LAYER_AFFINE_PARAM);
    assert_eq!(layer.fill, [0.0, 0.0, 0.0, 0.75]);
    assert_eq!(layer.uv, [5.0, -6.0, 200.0, 100.0]);

    let mut plain = Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LayerSpec::default());
    plain.fill = [0.25, 0.5, 0.75, 1.0];
    let plain = plain.affine([1.0, 0.0, 0.0, 1.0, 2.0, 3.0]);
    assert_eq!(plain.fill, [0.25, 0.5, 0.75, 1.0]);
}

#[test]
fn layer_transform_returns_none_for_non_layer_kinds() {
    for kind in [KIND_RECT, KIND_EFFECT, KIND_LAYER_END, 14.0, f32::NAN] {
        for p3 in [0.0, LAYER_AFFINE_PARAM, LAYER_PERSPECTIVE_PARAM] {
            let inst = Instance {
                params: [0.0, kind, 0.0, p3],
                border: [1.0, 0.5, 0.25, 1.0],
                ..Instance::zeroed()
            };
            assert_eq!(inst.layer_transform(), None);
        }
    }

    let rotated = Instance {
        params: [0.0, KIND_LAYER, 0.0, 0.0],
        border: [0.0, 0.5, 10.0, 20.0],
        ..Instance::zeroed()
    };
    assert_eq!(
        rotated.layer_transform(),
        Some(LayerTransform::Rotate { angle: 0.5, pivot: [10.0, 20.0] }),
    );
}

#[test]
fn layer_bounds_non_scope_clamps_effect_bleed() {
    let clip = [0.0, 0.0, 200.0, 200.0];
    for bleed in [-100.0, -0.5, f32::NEG_INFINITY, f32::NAN, 0.0] {
        let eff = Instance {
            rect: [10.0, 20.0, 30.0, 40.0],
            params: [0.0, KIND_EFFECT, bleed, 1.0],
            clip,
            ..Instance::zeroed()
        };
        assert_eq!(eff.layer_bounds_non_scope(), (9.0, 19.0, 41.0, 61.0));
        assert_eq!(eff.layer_bounds(), [9.0, 19.0, 41.0, 61.0]);
        assert_eq!(eff.damage_quad_bounds(), Some((9.0, 19.0, 41.0, 61.0)));
    }

    let expanded = Instance {
        rect: [10.0, 20.0, 30.0, 40.0],
        params: [0.0, KIND_EFFECT, 5.0, 1.0],
        clip,
        ..Instance::zeroed()
    };
    assert_eq!(expanded.layer_bounds_non_scope(), (4.0, 14.0, 46.0, 66.0));

    let inf = Instance {
        rect: [10.0, 20.0, 30.0, 40.0],
        params: [0.0, KIND_EFFECT, f32::INFINITY, 1.0],
        clip,
        ..Instance::zeroed()
    };
    assert_eq!(inf.layer_bounds_non_scope(), (0.0, 0.0, 200.0, 200.0));
}

#[test]
fn pixel_bounds_guards_non_positive_and_f32_rounding_overflow() {
    let rect = Instance {
        rect: [0.0, 0.0, 100.0, 100.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    for (w, h) in [(0, 100), (100, 0), (-1, 100), (100, -1), (i32::MIN, i32::MIN)] {
        assert_eq!(rect.pixel_bounds(w, h), [0; 4]);
    }

    let wide_clip = [0.0, 0.0, 20_000_000.0, 20_000_000.0];
    let huge = Instance {
        rect: [0.0, 0.0, 20_000_000.0, 20_000_000.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: wide_clip,
        ..Instance::zeroed()
    };

    let odd_lo = (1 << 24) + 1; // 16_777_217: rounds down to 16_777_216.0 in f32
    assert!(((odd_lo as f32) as i32) < odd_lo);
    assert_eq!(huge.pixel_bounds(odd_lo, odd_lo), [0, 0, odd_lo, odd_lo]);

    // Upright glyph (zero pad) sitting on the final column/row must not be dropped by `w as f32`.
    let last_col = Instance {
        rect: [16_777_216.0, 0.0, 2.0, 100.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: wide_clip,
        ..Instance::zeroed()
    };
    assert_eq!(last_col.pixel_bounds(odd_lo, odd_lo), [16_777_216, 0, odd_lo, 100]);

    let last_row = Instance {
        rect: [0.0, 16_777_216.0, 100.0, 2.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: wide_clip,
        ..Instance::zeroed()
    };
    assert_eq!(last_row.pixel_bounds(odd_lo, odd_lo), [0, 16_777_216, 100, odd_lo]);

    let past_lo = Instance {
        rect: [16_777_218.0, 0.0, 100.0, 100.0],
        params: [0.0, KIND_GLYPH, 0.0, 1.0],
        clip: wide_clip,
        ..Instance::zeroed()
    };
    assert_eq!(past_lo.pixel_bounds(odd_lo, odd_lo), [0; 4]);

    let odd_hi = (1 << 24) + 3; // 16_777_219: rounds up to 16_777_220.0 in f32
    assert!(((odd_hi as f32) as i32) > odd_hi);
    assert_eq!(huge.pixel_bounds(odd_hi, odd_hi), [0, 0, odd_hi, odd_hi]);

    let past_hi = Instance {
        rect: [16_777_220.0, 0.0, 100.0, 100.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: wide_clip,
        ..Instance::zeroed()
    };
    assert_eq!(past_hi.pixel_bounds(odd_hi, odd_hi), [0; 4]);

    let near_max = i32::MAX - 1;
    let giant = Instance {
        rect: [0.0, 0.0, 1e12, 1e12],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: [0.0, 0.0, 1e12, 1e12],
        ..Instance::zeroed()
    };
    assert_eq!(giant.pixel_bounds(near_max, near_max), [0, 0, near_max, near_max]);
    assert_eq!(giant.pixel_bounds(i32::MAX, i32::MAX), [0, 0, i32::MAX, i32::MAX]);
}

#[test]
fn pixel_bounds_rejects_nan_and_clamps_infinite_bounds() {
    let clips = [NO_CLIP, [10.0, 10.0, 200.0, 200.0]];
    for clip in clips {
        let base = Instance::begin_layer([10.0, 20.0, 30.0, 40.0], clip, LayerSpec::default());
        assert_eq!(base.affine([f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]).pixel_bounds(640, 480), [0; 4]);
        assert_eq!(base.affine([1.0, 0.0, 0.0, 1.0, f32::NAN, 0.0]).pixel_bounds(640, 480), [0; 4]);
        assert_eq!(
            base.affine([f32::INFINITY, f32::NEG_INFINITY, 0.0, 1.0, 0.0, 0.0])
                .pixel_bounds(640, 480),
            [0; 4],
        );
        assert_eq!(base.turned(f32::NAN, [0.0, 0.0]).pixel_bounds(640, 480), [0; 4]);
        assert_eq!(base.turned(f32::INFINITY, [0.0, 0.0]).pixel_bounds(640, 480), [0; 4]);
        assert_eq!(base.turned(0.5, [f32::NAN, 0.0]).pixel_bounds(640, 480), [0; 4]);
    }

    for i in 0..4 {
        let mut r = [10.0, 20.0, 30.0, 40.0];
        r[i] = f32::NAN;
        let inst = Instance {
            rect: r,
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        assert_eq!(inst.pixel_bounds(640, 480), [0; 4]);
    }

    // Overflowing affine transform maps `[-11, -11, 11, 11]` to `[-inf, -inf, +inf, +inf]`
    // without indeterminate `0.0 * inf`; infinite spans clamp cleanly to the viewport.
    let inf_layer = Instance::begin_layer(
        [-10.0, -10.0, 20.0, 20.0],
        [f32::NEG_INFINITY, f32::NEG_INFINITY, f32::INFINITY, f32::INFINITY],
        LayerSpec::default(),
    )
    .affine([f32::MAX, 0.0, 0.0, f32::MAX, 0.0, 0.0]);
    assert_eq!(inf_layer.pixel_bounds(640, 480), [0, 0, 640, 480]);
}
