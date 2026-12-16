use core::f32::consts::{FRAC_PI_2, FRAC_PI_4};
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;

use bytemuck::Zeroable;

use super::{LAYER_AFFINE_PARAM, LayerTransform, affine_bounds, turned_bounds};
use crate::{
    Instance, KIND_EFFECT, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END, KIND_RECT, KIND_SHADOW,
    LAYER_FADE_STOPS_PARAM, LAYER_PERSPECTIVE_PARAM, LayerSpec, NO_CLIP, homography_bounds_f64,
    homography_jacobian_2x2,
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

#[test]
fn layer_bounds_and_rotated_glyphs_reject_nan_disjoint_and_empty_extents() {
    // NaN in `rect` must collapse to empty instead of being swallowed by `NO_CLIP` via `.max`/`.min`.
    for kind in [KIND_RECT, KIND_GLYPH, KIND_SHADOW, KIND_EFFECT] {
        for i in 0..4 {
            let mut rect = [10.0, 20.0, 30.0, 40.0];
            rect[i] = f32::NAN;
            let inst = Instance {
                rect,
                params: [0.0, kind, 2.0, 1.0],
                clip: NO_CLIP,
                ..Instance::zeroed()
            };
            assert_eq!(inst.layer_bounds_non_scope(), (0.0, 0.0, 0.0, 0.0));
            assert_eq!(inst.layer_bounds(), [0.0; 4]);
        }
    }

    // NaN `params[2]` poisons grow on kinds that consume it (`Rect`, `Shadow`).
    for kind in [KIND_RECT, KIND_SHADOW] {
        let inst = Instance {
            rect: [10.0, 20.0, 30.0, 40.0],
            params: [0.0, kind, f32::NAN, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        assert_eq!(inst.layer_bounds(), [0.0; 4]);
    }

    // NaN, empty, inverted, touching, and disjoint clips collapse to `[0.0; 4]`.
    for clip in [
        [f32::NAN, 0.0, 100.0, 100.0],
        [0.0, f32::NAN, 100.0, 100.0],
        [0.0, 0.0, f32::NAN, 100.0],
        [0.0, 0.0, 100.0, f32::NAN],
        [50.0, 0.0, 50.0, 100.0],
        [60.0, 0.0, 50.0, 100.0],
        [0.0, 60.0, 100.0, 50.0],
        [41.0, 0.0, 100.0, 100.0],
        [100.0, 100.0, 200.0, 200.0],
    ] {
        let inst = Instance {
            rect: [10.0, 20.0, 30.0, 40.0],
            params: [0.0, KIND_RECT, 0.0, 1.0],
            clip,
            ..Instance::zeroed()
        };
        assert_eq!(inst.layer_bounds_non_scope(), (0.0, 0.0, 0.0, 0.0), "clip={clip:?}");
        assert_eq!(inst.layer_bounds(), [0.0; 4], "clip={clip:?}");
    }

    // Banded shadows and rects (`uv[2] < 0`) propagate NaN from band edges instead of masking it.
    for kind in [KIND_SHADOW, KIND_RECT] {
        for uv in [
            [f32::NAN, 0.0, -50.0, 50.0],
            [0.0, f32::NAN, -50.0, 50.0],
            [0.0, 0.0, -50.0, f32::NAN],
        ] {
            let inst = Instance {
                rect: [10.0, 20.0, 30.0, 40.0],
                params: [0.0, kind, 4.0, 1.0],
                uv,
                clip: NO_CLIP,
                ..Instance::zeroed()
            };
            assert!(all_nan(inst.quad_bounds().expect("banded quad")));
            assert_eq!(inst.layer_bounds(), [0.0; 4]);
            assert_eq!(inst.pixel_bounds(640, 480), [0; 4]);
        }
    }
    let banded_indet = Instance {
        rect: [f32::INFINITY, 20.0, 30.0, 40.0],
        params: [0.0, KIND_SHADOW, 4.0, 1.0],
        uv: [f32::NEG_INFINITY, 0.0, -10.0, 50.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    assert!(all_nan(banded_indet.quad_bounds().expect("indeterminate banded shadow")));
    let banded_nan_grow = Instance {
        rect: [10.0, 20.0, 30.0, 40.0],
        params: [0.0, KIND_SHADOW, f32::NAN, 1.0],
        uv: [0.0, 0.0, -50.0, 50.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    };
    assert!(all_nan(banded_nan_grow.quad_bounds().expect("nan-grow banded shadow")));

    // Rotated glyphs propagate NaN/non-finite angle and never inflate empty or negative extents.
    for i in 0..4 {
        let mut rect = [10.0, 20.0, 8.0, 12.0];
        rect[i] = f32::NAN;
        let g = Instance {
            rect,
            params: [FRAC_PI_4, KIND_GLYPH, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        assert!(all_nan(g.quad_bounds().expect("nan rotated glyph")));
        assert_eq!(g.layer_bounds(), [0.0; 4]);
        assert_eq!(g.pixel_bounds(640, 480), [0; 4]);
    }
    for angle in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let g = Instance {
            rect: [10.0, 20.0, 8.0, 12.0],
            params: [angle, KIND_GLYPH, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        assert!(all_nan(g.quad_bounds().expect("bad-angle glyph")));
        assert_eq!(g.layer_bounds(), [0.0; 4]);
        assert_eq!(g.pixel_bounds(640, 480), [0; 4]);
    }
    for rect in [
        [10.0, 20.0, 0.0, 0.0],
        [10.0, 20.0, 0.0, 12.0],
        [10.0, 20.0, 8.0, 0.0],
        [10.0, 20.0, -2.0, 12.0],
        [10.0, 20.0, 8.0, -2.0],
    ] {
        let g = Instance {
            rect,
            params: [FRAC_PI_4, KIND_GLYPH, 0.0, 1.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        };
        assert_eq!(g.quad_bounds(), Some([0.0; 4]), "rect={rect:?}");
        assert_eq!(g.layer_bounds(), [0.0; 4], "rect={rect:?}");
        assert_eq!(g.pixel_bounds(640, 480), [0; 4], "rect={rect:?}");
    }
}

#[test]
fn instance_affine_and_perspective_gate_layer_kind_and_clear_fade_stops() {
    let mut layer = Instance::begin_layer(
        [0.0, 0.0, 80.0, 40.0],
        NO_CLIP,
        LayerSpec { opacity: 0.65, ..Default::default() },
    )
    .with_fade_stops([12.0, 34.0]);
    layer.fill[2] = 56.0;
    layer.uv[2] = 160.0;
    layer.uv[3] = 80.0;
    assert_eq!(layer.params[3], LAYER_FADE_STOPS_PARAM);

    let affine = layer.affine([1.5, 0.0, 0.0, 2.0, 3.0, -4.0]);
    assert!(affine.is_affine_layer());
    assert_eq!(affine.layer_fade_stops(), None);
    assert_eq!(affine.fill[0].to_bits(), 0);
    assert_eq!(affine.fill[1].to_bits(), 0);
    assert_eq!(affine.fill[2].to_bits(), 0);
    assert_eq!(affine.fill[3], 0.65);
    assert_eq!(affine.uv, [3.0, -4.0, 160.0, 80.0]);

    for kind in [KIND_RECT, KIND_EFFECT, KIND_LAYER_END, 14.0, f32::NAN] {
        let inst = Instance {
            rect: [1.0, 2.0, 30.0, 40.0],
            fill: [0.2, 0.4, 0.6, 0.8],
            border: [1.0, 2.0, 3.0, 4.0],
            uv: [5.0, 6.0, 7.0, 8.0],
            params: [0.0, kind, 0.0, LAYER_PERSPECTIVE_PARAM],
            ..Instance::zeroed()
        };
        let as_affine = inst.affine([2.0, 0.0, 0.0, 2.0, 9.0, 10.0]);
        let as_persp = inst.perspective([2.0, 0.0, 1.0, 0.0, 2.0, 1.0, 0.1, 0.2, 1.0]);
        assert_eq!(bytemuck::bytes_of(&as_affine), bytemuck::bytes_of(&inst));
        assert_eq!(bytemuck::bytes_of(&as_persp), bytemuck::bytes_of(&inst));
    }
}

#[test]
fn homography_bounds_and_jacobian_guard_inverted_non_finite_and_overflow() {
    let id64 = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    assert_eq!(homography_bounds_f64([10.0, 0.0, 5.0, 10.0], id64), None);
    assert_eq!(homography_bounds_f64([0.0, 10.0, 10.0, 5.0], id64), None);

    // Non-finite homogeneous `w` produced from finite inputs must return `None`.
    let huge_w = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0e308, 0.0, 0.0];
    assert_eq!(homography_bounds_f64([0.0, 0.0, 2.0, 2.0], huge_w), None);

    // Opposite-sign finite `w` whose difference `cur_w - prev_w` overflows `f64` still clips accurately.
    let overflow_sym = [1.0e308, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0e308, 0.0, 0.0];
    assert_eq!(homography_bounds_f64([-1.0, -1.0, 1.0, 1.0], overflow_sym), Some([0.0, 0.0, 1.0, 0.0]));

    let base = 1.0e308_f64;
    let overflow_asym = [1.0e-6, 0.0, 0.0, 0.0, 0.0, 0.0, base, 0.0, -0.5 * base];
    assert_eq!(homography_bounds_f64([-1.0, -1.0, 1.0, 1.0], overflow_asym), Some([0.0, 0.0, 0.5, 0.0]));

    // Preserving `w = PERSPECTIVE_W_EPS` on clipped intersections avoids recomputing `w` from
    // rounded `(x, y)`, which otherwise loses precision and collapses when `h[6]` is near `f64::MAX`.
    let clip_plane_huge_w = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 1.0e308, 0.0, 1.0e307];
    assert_eq!(
        homography_bounds_f64([-1.0, -1.0, 1.0, 1.0], clip_plane_huge_w),
        Some([-100_000.0, -1_000_000.0, 0.0, 1_000_000.0]),
    );

    // `homography_jacobian_2x2` validates `h`, `p`, `w`, and finite output on both fast and general paths.
    let id32 = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0];
    assert_eq!(homography_jacobian_2x2(id32, [2.0, 3.0]), [1.0, 0.0, 0.0, 1.0]);
    for i in 0..9 {
        let mut bad = id32;
        bad[i] = f32::NAN;
        assert_eq!(homography_jacobian_2x2(bad, [1.0, 1.0]), [0.0; 4]);
        bad[i] = f32::INFINITY;
        assert_eq!(homography_jacobian_2x2(bad, [1.0, 1.0]), [0.0; 4]);
    }
    let scaled_w = [2.0, 0.0, 0.0, 0.0, 4.0, 0.0, 0.0, 0.0, 2.0];
    assert_eq!(homography_jacobian_2x2(scaled_w, [1.0, 1.0]), [1.0, 0.0, 0.0, 2.0]);
    for bad_p in [[f32::NAN, 1.0], [1.0, f32::INFINITY], [f32::NEG_INFINITY, 0.0]] {
        assert_eq!(homography_jacobian_2x2(id32, bad_p), [0.0; 4]);
        assert_eq!(homography_jacobian_2x2(scaled_w, bad_p), [0.0; 4]);
    }
    assert_eq!(homography_jacobian_2x2([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, -1.0], [0.0, 0.0]), [0.0; 4]);
}

#[test]
fn affine_translate_and_hash_relative_stay_invariant_at_deep_scroll() {
    let hash_at = |inst: &Instance, origin: [f32; 2]| {
        let mut h = DefaultHasher::new();
        inst.hash_relative(origin, &mut h);
        h.finish()
    };
    let s = 1.0001_f32;
    let origin = [20.0_f32, 30.0_f32];
    let (dx, dy) = (500_000.0_f32, 1_000_000.0_f32);
    let mut inst = Instance::begin_layer([origin[0], origin[1], 40.0, 20.0], NO_CLIP, LayerSpec::default())
        .affine([s, 0.0, 0.0, s, 5.0, -4.0]);
    let h0 = hash_at(&inst, origin);

    inst.translate_geometry(dx, dy);
    let expected_tx = 5.0_f32 + (f64::from(dx) - f64::from(s) * f64::from(dx)) as f32;
    let expected_ty = -4.0_f32 + (f64::from(dy) - f64::from(s) * f64::from(dy)) as f32;
    assert_eq!(inst.uv[0].to_bits(), expected_tx.to_bits());
    assert_eq!(inst.uv[1].to_bits(), expected_ty.to_bits());
    assert_eq!(hash_at(&inst, [origin[0] + dx, origin[1] + dy]), h0);

    inst.translate_geometry(-dx, -dy);
    assert_eq!(inst.uv[0], 5.0);
    assert_eq!(inst.uv[1], -4.0);
    assert_eq!(hash_at(&inst, origin), h0);

    // Matching `f32` rounding of the `f64` conjugation delta keeps quantized relative translation
    // invariant even when `|dx - s * dx|` is large enough for `f32` ULP to exceed `1/64` px.
    let big_dx = 999_900.0_f32;
    let mut scaled = Instance::begin_layer([0.0, 0.0, 40.0, 20.0], NO_CLIP, LayerSpec::default())
        .affine([1.3_f32, 0.0, 0.0, 1.3_f32, 0.0, 0.0]);
    let scaled_h0 = hash_at(&scaled, [0.0, 0.0]);
    scaled.translate_geometry(big_dx, 0.0);
    assert_eq!(hash_at(&scaled, [big_dx, 0.0]), scaled_h0);
    scaled.translate_geometry(-big_dx, 0.0);
    assert_eq!(scaled.uv[0], 0.0);
    assert_eq!(scaled.uv[1], 0.0);
    assert_eq!(hash_at(&scaled, [0.0, 0.0]), scaled_h0);

    // Keep the conjugation addition in `f64` when the delta overflows `f32` on its own while
    // `tx + delta` still fits in `f32` (`2^127 + (2.5 - 2.5 * 2^127) = -1.5 * 2^127`).
    let huge_scale = f32::from_bits(0x7f00_0000);
    let huge_tx = f32::from_bits(0x7f00_0000);
    let huge_dx = 2.5_f32;
    let mut huge = Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LayerSpec::default())
        .affine([huge_scale, 0.0, 0.0, huge_scale, huge_tx, 0.0]);
    let huge_h0 = hash_at(&huge, [0.0, 0.0]);
    huge.translate_geometry(huge_dx, 0.0);
    let huge_expected =
        (f64::from(huge_tx) + (f64::from(huge_dx) - f64::from(huge_scale) * f64::from(huge_dx)))
            as f32;
    assert!(huge.uv[0].is_finite());
    assert_eq!(huge.uv[0].to_bits(), 0xff40_0000);
    assert_eq!(huge.uv[0].to_bits(), huge_expected.to_bits());
    assert_eq!(huge.uv[1].to_bits(), 0.0_f32.to_bits());
    assert_eq!(hash_at(&huge, [huge_dx, 0.0]), huge_h0);
    huge.translate_geometry(-huge_dx, 0.0);
    assert_eq!(huge.uv[0].to_bits(), huge_tx.to_bits());
    assert_eq!(hash_at(&huge, [0.0, 0.0]), huge_h0);

    // Likewise, if a finite rounded delta would overflow `tx + rounded` while the exact `f64`
    // sum remains finite, avoid spilling to `+inf`.
    let edge_b = f32::from_bits(0x7180_0000);
    let edge_dx = -f32::from_bits(0x3f7f_ffff);
    let mut edge = Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LayerSpec::default())
        .affine([huge_scale, edge_b, 0.0, 1.0, huge_tx, 0.0]);
    edge.translate_geometry(edge_dx, 1.0);
    assert_eq!(edge.uv[0].to_bits(), f32::MAX.to_bits());

    // Pure identity linear part produces zero conjugation delta and preserves `-0.0` bits.
    let mut id = Instance::begin_layer([0.0, 0.0, 10.0, 10.0], NO_CLIP, LayerSpec::default())
        .affine([1.0, 0.0, 0.0, 1.0, -0.0, -0.0]);
    id.translate_geometry(128.0, -256.0);
    assert_eq!(id.uv[0].to_bits(), (-0.0_f32).to_bits());
    assert_eq!(id.uv[1].to_bits(), (-0.0_f32).to_bits());
}
