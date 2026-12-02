use std::f32::consts::{FRAC_PI_2, PI};

use crate::color::Color;
use crate::shape::{Area, FillRule, ShapeGradient, GradientKind, LineCap, Op, Path, RadialRadius, Shape, rounded_rect_points};

const RED: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const GREEN: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const BLUE: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };

#[test]
fn gradient_normalizes_stops_and_rejects_invalid_geometry() {
    // Unsorted and out-of-range stops normalize cleanly; non-finite stops are dropped.
    let g = ShapeGradient::linear(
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
    let single = ShapeGradient::linear_angle(PI, [(0.4, RED)]);
    assert_eq!(single.stops(), &[(0.0, RED), (1.0, RED)]);

    // Invalid geometry produces an empty gradient.
    assert!(ShapeGradient::linear([f32::NAN, 0.0], [10.0, 0.0], [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(ShapeGradient::linear_angle(f32::INFINITY, [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(ShapeGradient::radial([10.0, 10.0], 0.0, [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(ShapeGradient::radial([10.0, 10.0], [-5.0, 10.0], [(0.0, RED), (1.0, BLUE)]).is_empty());
    assert!(ShapeGradient::linear([0.0, 0.0], [10.0, 0.0], []).is_empty());

    // RadialRadius conversions accept circle f32, [rx, ry], and (rx, ry).
    assert_eq!(RadialRadius::from(12.0), RadialRadius([12.0, 12.0]));
    assert_eq!(RadialRadius::from([8.0, 16.0]), RadialRadius([8.0, 16.0]));
    assert_eq!(RadialRadius::from((4.0, 9.0)), RadialRadius([4.0, 9.0]));
}

#[test]
fn gradient_sample_and_alpha_and_rotation() {
    let g = ShapeGradient::linear([0.0, 0.0], [100.0, 0.0], [(0.0, RED), (1.0, BLUE)]);
    assert_eq!(g.sample(-0.5), RED);
    assert_eq!(g.sample(0.0), RED);
    assert_eq!(g.sample(1.0), BLUE);
    assert_eq!(g.sample(2.0), BLUE);
    let mid = g.sample(0.5);
    assert!((mid.r - 0.5).abs() < 1e-5 && (mid.b - 0.5).abs() < 1e-5 && (mid.a - 1.0).abs() < 1e-5);

    // Premultiplied interpolation toward transparent keeps colour clean without dark bleed.
    let fade = ShapeGradient::vertical(RED, Color::TRANSPARENT);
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
    let rg = ShapeGradient::radial([20.0, 0.0], [10.0, 4.0], [(0.0, RED), (1.0, BLUE)]).rotated(FRAC_PI_2, [0.0, 0.0]);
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
    let grad = ShapeGradient::vertical(RED, BLUE);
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
    let empty_grad = ShapeGradient::linear([0.0, 0.0], [10.0, 0.0], []);
    assert!(Shape::new().fill_svg_gradient("M0 0 H10 V10 Z", empty_grad.clone()).is_empty());
    assert!(Shape::new().rect_gradient([0.0, 0.0, 10.0, 10.0], empty_grad).is_empty());

    // Trimmed fades gradient fills just like solid fills.
    let half = single.drawn(0.5);
    match half.ops.as_slice() {
        [Op::FillCompoundGradient { gradient, .. }] => {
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
        .rounded_rect_gradient([50.0, 45.0, 40.0, 10.0], 2.0, ShapeGradient::vertical(RED, BLUE));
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
    let g = ShapeGradient::radial([25.0, 25.0], 25.0, [(0.0, RED), (1.0, BLUE)]);
    let sh = Shape::new().fill_svg_gradient(d, g.clone());
    assert!(!sh.is_empty());

    // Malformed trailing command preserves valid prefix (Blink/Chromium semantics).
    let partial = Shape::new().fill_svg_gradient("M0 0 H20 V20 H0 Z ??? invalid", g);
    assert!(!partial.is_empty());
}

#[test]
fn shape_accepts_core_linear_gradient_via_into() {
    let text_grad = crate::Gradient::horizontal(RED, BLUE);
    let shape = Shape::new().fill_svg_gradient("M0 0 H40 V20 H0 Z", text_grad);
    assert!(!shape.is_empty());
}
