use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};
use std::sync::Arc;

use rune_core::color::Color;
use crate::{Area, FillRule, Gradient, GradientKind, LineCap, Op, Path, RadialRadius, Shape, rounded_rect_points};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

#[test]
fn gradient_normalizes_stops_and_rejects_invalid_geometry() {
    // Unsorted and out-of-range stops normalize cleanly; non-finite stops are dropped.
    let g = Gradient::linear(
        [0.0, 0.0],
        [100.0, 0.0],
        [(1.5, BLUE), (f32::NAN, GREEN), (-0.2, RED), (0.5, GREEN)],
    );
    assert!(!g.is_empty());
    assert_eq!(g.stops().len(), 3);
    assert_eq!(g.stops()[0], (0.0, RED));
    assert_eq!(g.stops()[1], (0.5, GREEN));
    assert_eq!(g.stops()[2], (1.0, BLUE));

    // Single stop expands to [0.0, 1.0].
    let single = Gradient::linear_angle(PI, [(0.4, RED)]);
    assert_eq!(single.stops(), &[(0.0, RED), (1.0, RED)]);

    // Invalid geometry produces an empty gradient.
    assert!(Gradient::linear([f32::NAN, 0.0], [10.0, 0.0], [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(Gradient::linear_angle(f32::INFINITY, [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(Gradient::radial([10.0, 10.0], 0.0, [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(Gradient::radial([10.0, 10.0], [-5.0, 10.0], [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(Gradient::linear([0.0, 0.0], [10.0, 0.0], []).is_empty());

    // RadialRadius conversions accept circle f32, [rx, ry], and (rx, ry).
    assert_eq!(RadialRadius::from(12.0), RadialRadius([12.0, 12.0]));
    assert_eq!(RadialRadius::from([8.0, 16.0]), RadialRadius([8.0, 16.0]));
    assert_eq!(RadialRadius::from((4.0, 9.0)), RadialRadius([4.0, 9.0]));
}

#[test]
fn gradient_sample_and_alpha_and_rotation() {
    let g = Gradient::linear([0.0, 0.0], [100.0, 0.0], [(0.0, RED), (1.0, BLUE)]);
    assert_eq!(g.sample(-0.5), RED);
    assert_eq!(g.sample(0.0), RED);
    assert_eq!(g.sample(1.0), BLUE);
    assert_eq!(g.sample(2.0), BLUE);
    let mid = g.sample(0.5);
    assert!((mid.r - 0.5).abs() < 1e-5 && (mid.b - 0.5).abs() < 1e-5 && (mid.a - 1.0).abs() < 1e-5);

    // Premultiplied interpolation toward transparent keeps colour clean without dark bleed.
    let fade = Gradient::vertical(RED, Color::TRANSPARENT);
    let half = fade.sample(0.5);
    assert!((half.r - 1.0).abs() < 1e-5 && (half.a - 0.5).abs() < 1e-5);

    let dimmed = g.with_alpha(0.5);
    assert!((dimmed.stops()[0].1.a - 0.5).abs() < 1e-5);
    assert!((dimmed.stops()[1].1.a - 0.5).abs() < 1e-5);

    // Clockwise 90 deg rotation about [0, 0] turns [100, 0] to [0, 100].
    let rot = g.rotated(FRAC_PI_2, [0.0, 0.0]);
    match rot.kind() {
        GradientKind::Linear { start, end } => {
            assert!(start[0].abs() < 1e-4 && start[1].abs() < 1e-4);
            assert!(end[0].abs() < 1e-4 && (end[1] - 100.0).abs() < 1e-4);
        }
        other => panic!("expected Linear, got {other:?}"),
    }

    // Radial gradient rotates center and records ellipse rotation.
    let rg = Gradient::radial([20.0, 0.0], [10.0, 4.0], [(0.0, RED), (1.0, BLUE)]).rotated(FRAC_PI_2, [0.0, 0.0]);
    match rg.kind() {
        GradientKind::Radial { center, radius, rotation } => {
            assert!(center[0].abs() < 1e-4 && (center[1] - 20.0).abs() < 1e-4);
            assert_eq!(radius, [10.0, 4.0]);
            assert!((rotation - FRAC_PI_2).abs() < 1e-5);
        }
        other => panic!("expected Radial, got {other:?}"),
    }
}

#[test]
fn shape_gradient_builders_overlaps_and_trimmed() {
    let grad = Gradient::vertical(RED, BLUE);
    let ring = "M 0 0 H 40 V 40 H 0 Z M 10 10 H 30 V 30 H 10 Z";

    // Single gradient op does not overlap with itself (partitioned triangles are disjoint).
    let single = Shape::new().fill_svg_gradient_with(ring, FillRule::EvenOdd, grad.clone());
    assert!(!single.is_empty());
    assert!(!single.overlaps());
    assert!(matches!(
        single.ops.as_slice(),
        [Op::FillCompoundGradient { contours, rule: FillRule::EvenOdd, .. }] if contours.len() == 2
    ));

    // Empty gradient adds nothing.
    let empty_grad = Gradient::linear([0.0, 0.0], [10.0, 0.0], []);
    assert!(Shape::new().fill_svg_gradient("M0 0 H10 V10 Z", empty_grad.clone()).is_empty());
    assert!(Shape::new().rect_gradient([0.0, 0.0, 10.0, 10.0], empty_grad).is_empty());

    // Trimmed fades gradient fills just like solid fills.
    let half = single.drawn(0.5);
    match half.ops.as_slice() {
        [Op::FillCompoundGradient { gradient, .. }] => {
            let gradient = half.gradient(*gradient);
            assert!((gradient.stops()[0].1.a - 0.5).abs() < 1e-5);
            assert!((gradient.stops()[1].1.a - 0.5).abs() < 1e-5);
        }
        other => panic!("expected FillCompoundGradient, got {other:?}"),
    }

    // Multiple ops count as overlapping for opacity layer isolation.
    let combo = Shape::new()
        .rect_gradient([0.0, 0.0, 20.0, 20.0], grad.clone())
        .stroke_svg("M0 0 L20 20", 2.0, LineCap::Round, Color::WHITE);
    assert!(combo.overlaps());
}

#[test]
fn path_area_and_shape_rotated_preserve_geometry_and_containment() {
    // Arm extending right from pivot [50, 50]: [50, 45]..[90, 55].
    let arm = Path::from_svg("M 50 45 H 90 V 55 H 50 Z");
    let area = Area::new(&arm, FillRule::NonZero);
    assert!(area.contains([75.0, 50.0]));
    assert!(!area.contains([50.0, 75.0]));

    // Rotate 90 deg clockwise about [50, 50]: arm now extends downward to [45..55, 50..90].
    let rot_area = area.rotated(FRAC_PI_2, [50.0, 50.0]);
    assert!(rot_area.contains([50.0, 75.0]));
    assert!(!rot_area.contains([75.0, 50.0]));
    assert_eq!(rot_area.triangles().1, area.triangles().1, "reuses cached triangulation");

    // Path::rotated matches Area::rotated.
    let rot_path = arm.rotated(FRAC_PI_2, [50.0, 50.0]);
    let area_from_rot_path = Area::new(&rot_path, FillRule::NonZero);
    assert!(area_from_rot_path.contains([50.0, 75.0]));
    assert!(!area_from_rot_path.contains([75.0, 50.0]));

    // Shape::rotated converts Op::Rect and Op::RectGradient into rotated polygons.
    let sh = Shape::new()
        .rect([50.0, 45.0, 40.0, 10.0], RED)
        .rounded_rect_gradient([50.0, 45.0, 40.0, 10.0], 2.0, Gradient::vertical(RED, BLUE));
    let rot_sh = sh.rotated(FRAC_PI_2, [50.0, 50.0]);
    assert!(matches!(rot_sh.ops[0], Op::Fill { .. }));
    assert!(matches!(rot_sh.ops[1], Op::FillGradient { .. }));

    // Rounded rect flattening clamps oversized radii and produces a valid closed polygon.
    let pill = rounded_rect_points([0.0, 0.0, 20.0, 10.0], [20.0; 4]);
    assert!(pill.len() >= 8);
    assert!(pill.iter().all(|p| p[0] >= -1e-4 && p[0] <= 20.0 + 1e-4 && p[1] >= -1e-4 && p[1] <= 10.0 + 1e-4));
}

#[test]
fn svg_path_all_commands_and_malformed_resilience_with_gradient() {
    // Exercise every SVG 2 command (M/m, L/l, H/h, V/v, C/c, S/s, Q/q, T/t, A/a, Z/z) + gradient fill.
    let d = "M 10 10 L 30 10 h 10 v 10 C 45 25 45 35 40 40 S 30 45 25 40 Q 20 35 15 40 T 10 30 A 5 5 0 0 1 10 20 a 5 5 0 0 0 0 -10 Z";
    let g = Gradient::radial([25.0, 25.0], 25.0, [(0.0, RED), (1.0, BLUE)]);
    let sh = Shape::new().fill_svg_gradient(d, g.clone());
    assert!(!sh.is_empty());

    // Malformed trailing command preserves valid prefix (Blink/Chromium semantics).
    let partial = Shape::new().fill_svg_gradient("M0 0 H20 V20 H0 Z ??? invalid", g);
    assert!(!partial.is_empty());
}

fn hash_of<T: std::hash::Hash>(value: &T) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::Hasher;
    let mut h = DefaultHasher::new();
    value.hash(&mut h);
    h.finish()
}

fn reference_normalize(raw: &[(f32, Color)]) -> Vec<(f32, Color)> {
    let mut stops: Vec<(f32, Color)> = raw
        .iter()
        .copied()
        .filter(|(t, _)| t.is_finite())
        .map(|(t, c)| (t.clamp(0.0, 1.0), c))
        .collect();
    if stops.is_empty() {
        return stops;
    }
    stops.sort_by(|a, b| a.0.total_cmp(&b.0));
    stops.truncate(super::MAX_STOPS);
    if stops.len() == 1 {
        let c = stops[0].1;
        stops = vec![(0.0, c), (1.0, c)];
    }
    stops
}

#[test]
fn gradient_inline_storage_for_zero_one_and_two_stops() {
    // 0 stops (empty, all-non-finite, invalid geometry) stay inline with zero heap allocation.
    let empties = [
        Gradient::linear([0.0, 0.0], [10.0, 0.0], []),
        Gradient::linear_angle(PI, [(f32::NAN, RED), (f32::INFINITY, BLUE), (f32::NEG_INFINITY, GREEN)]),
        Gradient::radial([5.0, 5.0], 0.0, [(0.0, RED), (1.0, BLUE)]),
    ];
    for g in &empties {
        assert!(g.is_empty());
        assert!(g.stops.is_inline());
        assert!(g.clone().stops.is_inline());
        assert!(g.with_alpha(0.5).stops.is_inline());
        assert!(g.rotated(FRAC_PI_2, [0.0, 0.0]).stops.is_inline());
    }

    // 1 finite stop expands to 2 stops inline.
    let single = Gradient::linear_angle(PI, [(f32::NAN, BLUE), (0.35, RED)]);
    assert!(single.stops.is_inline());
    assert_eq!(single.stops(), &[(0.0, RED), (1.0, RED)]);

    // 2 stops across all constructors stay inline across clone, with_alpha, and rotated.
    let pair_grads = [
        Gradient::vertical(RED, BLUE),
        Gradient::linear([0.0, 0.0], [100.0, 0.0], [(1.5, BLUE), (-0.25, RED)]),
        Gradient::linear_angle(FRAC_PI_2, [(f32::NAN, GREEN), (0.8, BLUE), (f32::INFINITY, GREEN), (0.2, RED)]),
        Gradient::radial([20.0, 20.0], [10.0, 12.0], [(0.0, RED), (1.0, BLUE)]),
    ];
    for g in &pair_grads {
        assert!(g.stops.is_inline());
        assert_eq!(g.stops().len(), 2);
        let cloned = g.clone();
        assert!(cloned.stops.is_inline());
        assert_eq!(&cloned, g);
        let dimmed = g.with_alpha(0.4);
        assert!(dimmed.stops.is_inline());
        let turned = g.rotated(FRAC_PI_2, [10.0, 10.0]);
        assert!(turned.stops.is_inline());
    }

    // Equal positions preserve input order (stable sort) and -0.0 sorts before +0.0 per total_cmp.
    let tied = Gradient::linear_angle(PI, [(0.5, RED), (0.5, BLUE)]);
    assert!(tied.stops.is_inline());
    assert_eq!(tied.stops(), &[(0.5, RED), (0.5, BLUE)]);

    let signed_zero = Gradient::linear_angle(PI, [(0.0, BLUE), (-0.0, RED)]);
    assert!(signed_zero.stops.is_inline());
    assert_eq!(signed_zero.stops()[0].0.to_bits(), (-0.0f32).to_bits());
    assert_eq!(signed_zero.stops()[0].1, RED);
    assert_eq!(signed_zero.stops()[1].0.to_bits(), 0.0f32.to_bits());
    assert_eq!(signed_zero.stops()[1].1, BLUE);

    // Gradient::vertical matches Gradient::linear_angle(PI, [(0.0, top), (1.0, bottom)]) identically.
    let v = Gradient::vertical(RED, BLUE);
    let la = Gradient::linear_angle(PI, [(0.0, RED), (1.0, BLUE)]);
    assert_eq!(v, la);
    assert_eq!(format!("{v:?}"), format!("{la:?}"));
}

#[test]
fn gradient_heap_promotion_and_trait_parity_across_stop_counts() {
    let c2 = [(0.0, RED), (1.0, BLUE)];
    let c3 = [(1.0, BLUE), (0.0, RED), (0.5, GREEN)];
    let c5 = [
        (0.9, BLUE),
        (f32::NAN, RED),
        (0.25, Color { r: 1.0, g: 0.5, b: 0.0, a: 0.8 }),
        (0.0, RED),
        (0.6, GREEN),
        (1.2, Color::WHITE),
    ];

    let g2 = Gradient::linear_angle(PI, c2);
    let g3 = Gradient::linear_angle(PI, c3);
    let g5 = Gradient::linear_angle(PI, c5);
    assert!(g2.stops.is_inline());
    assert!(!g3.stops.is_inline());
    assert!(!g5.stops.is_inline());

    for (raw, grad) in [(c2.as_slice(), &g2), (c3.as_slice(), &g3), (c5.as_slice(), &g5)] {
        let expected = reference_normalize(raw);
        assert_eq!(grad.stops(), expected.as_slice());

        let as_heap = super::Stops::Heap(Arc::from(expected.as_slice()));
        assert_eq!(grad.stops, as_heap);
        assert_eq!(format!("{:?}", grad.stops), format!("{expected:?}"));
        assert_eq!(hash_of(&grad.stops), hash_of(&as_heap));

        let dimmed = grad.with_alpha(0.5);
        assert_eq!(dimmed.stops.is_inline(), grad.stops.is_inline());
        let expected_dim: Vec<(f32, Color)> =
            expected.iter().map(|&(t, c)| (t, Color { a: c.a * 0.5, ..c })).collect();
        assert_eq!(dimmed.stops(), expected_dim.as_slice());

        let turned = grad.rotated(FRAC_PI_2, [0.0, 0.0]);
        assert_eq!(turned.stops.is_inline(), grad.stops.is_inline());
        assert_eq!(turned.stops(), expected.as_slice());
    }

    // Empty inline and empty heap agree on PartialEq, Debug, and Hash.
    let empty_heap = super::Stops::Heap(Arc::from([]));
    assert_eq!(super::Stops::Empty, empty_heap);
    assert_eq!(format!("{:?}", super::Stops::Empty), format!("{empty_heap:?}"));
    assert_eq!(hash_of(&super::Stops::Empty), hash_of(&empty_heap));

    // -0.0 and +0.0 compare equal and hash identically.
    let neg_zero = super::Stops::Pair([(-0.0, RED), (1.0, BLUE)]);
    let pos_zero = super::Stops::Pair([(0.0, RED), (1.0, BLUE)]);
    assert_eq!(neg_zero, pos_zero);
    assert_eq!(hash_of(&neg_zero), hash_of(&pos_zero));

    // Inputs longer than MAX_STOPS sort all finite stops before truncating.
    let mut many: Vec<(f32, Color)> = (1..=70)
        .map(|i| (i as f32 / 70.0, Color { r: i as f32 / 70.0, g: 0.0, b: 1.0, a: 1.0 }))
        .collect();
    many.push((0.0, RED));
    let g_many = Gradient::linear_angle(PI, &many);
    assert!(!g_many.stops.is_inline());
    assert_eq!(g_many.stops(), reference_normalize(&many).as_slice());
    assert_eq!(g_many.stops().len(), super::MAX_STOPS);
    assert_eq!(g_many.stops()[0], (0.0, RED));
}

#[cfg(target_pointer_width = "64")]
#[test]
fn gradient_size_invariants() {
    assert_eq!(std::mem::size_of::<super::Stops>(), 48);
    assert_eq!(std::mem::size_of::<Gradient>(), 72);
    assert_eq!(std::mem::size_of::<Op>(), 48);
    assert_eq!(std::mem::size_of::<Shape>(), 64);
}

#[test]
fn gradient_transformed_handles_reflections_rotated_ellipses_shears_and_singular_matrices() {
    let stops = [(0.0, RED), (1.0, BLUE)];
    let angle_dir = |g: &Gradient| match g.kind() {
        GradientKind::LinearAngle { angle } => {
            let (s, c) = angle.sin_cos();
            [s, -c]
        }
        other => panic!("expected LinearAngle, got {other:?}"),
    };
    let shape_tensor = |radius: [f32; 2], rotation: f32| {
        let (s, c) = f64::from(rotation).sin_cos();
        let (ux, uy) = (f64::from(radius[0]) * c, f64::from(radius[0]) * s);
        let (vx, vy) = (-f64::from(radius[1]) * s, f64::from(radius[1]) * c);
        [ux * ux + vx * vx, ux * uy + vx * vy, uy * uy + vy * vy]
    };

    // Reflections transform the CSS gradient direction vector instead of adding `atan2(b, a)`.
    let x_mirror = [-1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    let y_mirror = [1.0, 0.0, 0.0, -1.0, 0.0, 0.0];
    let vert = Gradient::vertical(RED, BLUE);
    let horiz = Gradient::linear_angle(FRAC_PI_2, stops);
    for (grad, affine, expected) in [
        (&vert, x_mirror, [0.0f32, 1.0]),
        (&vert, y_mirror, [0.0, -1.0]),
        (&horiz, x_mirror, [-1.0, 0.0]),
        (&horiz, y_mirror, [1.0, 0.0]),
    ] {
        let out = grad.transformed(affine);
        assert!(!out.is_empty());
        let dir = angle_dir(&out);
        assert!(
            (dir[0] - expected[0]).abs() < 1e-5 && (dir[1] - expected[1]).abs() < 1e-5,
            "expected direction {expected:?}, got {dir:?} for {affine:?}"
        );
    }

    // A 90-degree rotated [10, 4] ellipse stretched 2x horizontally becomes axis-aligned [8, 10].
    let r90 = Gradient::radial([0.0, 0.0], [10.0, 4.0], stops).rotated(FRAC_PI_2, [0.0, 0.0]);
    for stretched in [
        r90.transformed([2.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
        Gradient::radial([0.0, 0.0], [10.0, 4.0], stops).transformed([0.0, 1.0, -2.0, 0.0, 0.0, 0.0]),
    ] {
        match stretched.kind() {
            GradientKind::Radial { center, radius, rotation } => {
                assert_eq!(center, [0.0, 0.0]);
                assert!((radius[0] - 8.0).abs() < 1e-4 && (radius[1] - 10.0).abs() < 1e-4);
                assert_eq!(rotation, 0.0);
            }
            other => panic!("expected Radial, got {other:?}"),
        }
    }

    // A 45-degree rotated ellipse preserves its J * J^T shape tensor under reflections, shears,
    // and general invertible affines.
    let c0 = [3.0f32, -2.0];
    let r0 = [10.0f32, 4.0];
    let r45 = Gradient::radial(c0, r0, stops).rotated(FRAC_PI_4, c0);
    for affine in [
        x_mirror,
        [1.0, 0.5, 0.25, 1.0, 4.0, -6.0],
        [1.5, -0.75, 0.5, 2.0, 10.0, -5.0],
    ] {
        let out = r45.transformed(affine);
        assert!(!out.is_empty());
        let [a, b, c, d, tx, ty] = affine.map(f64::from);
        let (s, co) = f64::from(FRAC_PI_4).sin_cos();
        let (u0x, u0y) = (f64::from(r0[0]) * co, f64::from(r0[0]) * s);
        let (v0x, v0y) = (-f64::from(r0[1]) * s, f64::from(r0[1]) * co);
        let (ux, uy) = (a * u0x + c * u0y, b * u0x + d * u0y);
        let (vx, vy) = (a * v0x + c * v0y, b * v0x + d * v0y);
        let expected_s = [ux * ux + vx * vx, ux * uy + vx * vy, uy * uy + vy * vy];
        let expected_c = [
            (a * f64::from(c0[0]) + c * f64::from(c0[1]) + tx) as f32,
            (b * f64::from(c0[0]) + d * f64::from(c0[1]) + ty) as f32,
        ];
        match out.kind() {
            GradientKind::Radial { center, radius, rotation } => {
                assert!(
                    (center[0] - expected_c[0]).abs() < 1e-4 && (center[1] - expected_c[1]).abs() < 1e-4,
                    "center mismatch: got {center:?}, expected {expected_c:?}"
                );
                let got_s = shape_tensor(radius, rotation);
                for i in 0..3 {
                    assert!(
                        (got_s[i] - expected_s[i]).abs() < 1e-3,
                        "tensor[{i}] mismatch for {affine:?}: got {}, expected {}",
                        got_s[i],
                        expected_s[i]
                    );
                }
            }
            other => panic!("expected Radial, got {other:?}"),
        }
    }

    // Singular transforms that collapse a gradient's geometry return empty gradients.
    assert!(Gradient::linear([0.0, 0.0], [10.0, 0.0], stops).transformed([0.0, 0.0, 0.0, 1.0, 5.0, 2.0]).is_empty());
    assert!(Gradient::linear_angle(0.0, stops).transformed([1.0, 0.0, 0.0, 0.0, 0.0, 0.0]).is_empty());
    assert!(vert.transformed([1.0, 0.0, 0.0, 0.0, 0.0, 0.0]).is_empty());
    assert!(vert.transformed([0.0, 0.0, 0.0, 0.0, 0.0, 0.0]).is_empty());
    assert!(Gradient::radial([0.0, 0.0], r0, stops).transformed([1.0, 2.0, 2.0, 4.0, 0.0, 0.0]).is_empty());
    assert!(r45.transformed([3.0, 5.0, 6.0, 10.0, 0.0, 0.0]).is_empty());

    // Highly anisotropic radial transforms must not snap onto the axis-aligned fast path.
    let needle = Gradient::radial([0.0, 0.0], 1.0, stops).transformed([0.5, 1e6, 0.01, 0.0, 0.0, 0.0]);
    assert!(!needle.is_empty());
    match needle.kind() {
        GradientKind::Radial { radius, .. } => {
            let minor = radius[0].min(radius[1]);
            assert!((minor - 0.01).abs() < 1e-4, "expected minor radius ~0.01, got {radius:?}");
        }
        other => panic!("expected Radial, got {other:?}"),
    }
    match Gradient::linear_angle(5e-7, stops).transformed([1e6, 0.0, 0.0, 1.0, 0.0, 0.0]).kind() {
        GradientKind::LinearAngle { angle } => assert!((angle - 0.5_f32.atan()).abs() < 1e-4),
        other => panic!("expected LinearAngle, got {other:?}"),
    }
    // Huge angles whose f32 ULP exceeds FRAC_PI_2 must not snap onto a cardinal axis.
    let huge = angle_dir(&Gradient::linear_angle(1e8_f32, stops).transformed(x_mirror));
    assert!(huge[0].abs() > 0.1 && huge[1].abs() > 0.1, "1e8 rad snapped to {huge:?}");
}

#[test]
fn gradient_heap_stops_share_arc_across_clones_transforms_and_unity_alpha() {
    let shares_heap = |a: &Gradient, b: &Gradient| match (&a.stops, &b.stops) {
        (super::Stops::Heap(lhs), super::Stops::Heap(rhs)) => Arc::ptr_eq(lhs, rhs),
        _ => false,
    };
    let stops = [(0.0, RED), (0.5, Color { a: 0.5, ..GREEN }), (1.0, BLUE)];
    let g = Gradient::linear([0.0, 0.0], [100.0, 0.0], stops);
    assert!(!g.stops.is_inline());

    let cloned = g.clone();
    assert!(shares_heap(&g, &cloned));
    assert_eq!(g, cloned);

    let rotated = g.rotated(FRAC_PI_2, [0.0, 0.0]);
    assert!(shares_heap(&g, &rotated));
    assert_eq!(g.stops, rotated.stops);

    let transformed = g.transformed([2.0, 0.0, 0.0, 1.5, 10.0, -4.0]);
    assert!(shares_heap(&g, &transformed));
    assert_eq!(g.stops, transformed.stops);

    for alpha in [1.0, 2.0, f32::NAN] {
        let same = g.with_alpha(alpha);
        assert!(shares_heap(&g, &same));
        assert_eq!(g, same);
    }

    let dimmed = g.with_alpha(0.5);
    assert!(!dimmed.stops.is_inline());
    assert!(!shares_heap(&g, &dimmed));
    assert_ne!(g, dimmed);
    assert!((dimmed.stops()[0].1.a - 0.5).abs() < 1e-5);
    assert!((dimmed.stops()[1].1.a - 0.25).abs() < 1e-5);
    assert!((dimmed.stops()[2].1.a - 0.5).abs() < 1e-5);

    let distinct = Gradient::linear([0.0, 0.0], [100.0, 0.0], stops);
    assert!(!shares_heap(&g, &distinct));
    assert_eq!(g, distinct);
    assert_eq!(super::Stops::Empty, super::Stops::Heap(Arc::from([])));
}
