use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

use super::*;

fn approx(a: f32, b: f32, eps: f32) {
    assert!((a - b).abs() <= eps, "expected {a} ≈ {b} (eps {eps})");
}

#[test]
fn arc_clockwise_and_counterclockwise_geometry_and_tangents() {
    // Top quarter-circle clockwise: 12 o'clock (-π/2) to 3 o'clock (0).
    let cw = Path::arc([100.0, 100.0], 50.0, -FRAC_PI_2, 0.0);
    assert!(!cw.is_empty());
    approx(cw.length(), 50.0 * FRAC_PI_2, 0.25);

    let s0 = cw.sample_at(0.0).expect("start sample");
    approx(s0.point[0], 100.0, 1e-4);
    approx(s0.point[1], 50.0, 1e-4);
    // Tangent near 12 o'clock clockwise points right (+x, angle ≈ 0).
    assert!(s0.tangent[0] > 0.99 && s0.tangent[1].abs() < 0.1, "{s0:?}");
    assert!(s0.angle.abs() < 0.1, "{s0:?}");

    let smid = cw.sample_at(cw.length() * 0.5).expect("mid sample");
    let expected_mid = 100.0 + 50.0 * FRAC_PI_4.cos();
    approx(smid.point[0], expected_mid, 0.25);
    approx(smid.point[1], 100.0 - 50.0 * FRAC_PI_4.sin(), 0.25);
    approx(smid.angle, FRAC_PI_4, 0.08);
    approx(smid.tangent[0].hypot(smid.tangent[1]), 1.0, 1e-5);

    let send = cw.sample_at(cw.length()).expect("end sample");
    approx(send.point[0], 150.0, 1e-4);
    approx(send.point[1], 100.0, 1e-4);
    // Tangent near 3 o'clock clockwise points down (+y, angle ≈ π/2).
    assert!(send.tangent[1] > 0.99 && send.angle > FRAC_PI_2 - 0.1, "{send:?}");

    // Bottom arc counter-clockwise: 7:30 (3π/4) to 4:30 (π/4) moves left-to-right along bottom.
    let ccw = Path::arc([100.0, 100.0], 60.0, 3.0 * FRAC_PI_4, FRAC_PI_4);
    approx(ccw.length(), 60.0 * FRAC_PI_2, 0.25);
    let bottom_mid = ccw.sample_at(ccw.length() * 0.5).expect("bottom mid");
    approx(bottom_mid.point[0], 100.0, 0.25);
    approx(bottom_mid.point[1], 160.0, 0.25);
    // Counter-clockwise at 6 o'clock moves rightward (+x, angle ≈ 0).
    assert!(bottom_mid.tangent[0] > 0.99 && bottom_mid.angle.abs() < 0.08, "{bottom_mid:?}");
}

#[test]
fn arc_guards_invalid_and_degenerate_inputs() {
    assert!(Path::arc([0.0, 0.0], 0.0, 0.0, PI).is_empty());
    assert!(Path::arc([0.0, 0.0], -10.0, 0.0, PI).is_empty());
    assert!(Path::arc([0.0, 0.0], f32::NAN, 0.0, PI).is_empty());
    assert!(Path::arc([0.0, 0.0], f32::INFINITY, 0.0, PI).is_empty());
    assert!(Path::arc([f32::NAN, 0.0], 10.0, 0.0, PI).is_empty());
    assert!(Path::arc([0.0, f32::INFINITY], 10.0, 0.0, PI).is_empty());
    assert!(Path::arc([0.0, 0.0], 10.0, f32::NAN, PI).is_empty());
    assert!(Path::arc([0.0, 0.0], 10.0, 0.0, f32::INFINITY).is_empty());
    assert!(Path::arc([0.0, 0.0], 10.0, 1.0, 1.0).is_empty());
    assert_eq!(Path::arc([0.0, 0.0], 10.0, 1.0, 1.0).length(), 0.0);

    // Huge sweep stays bounded and finite.
    let huge = Path::arc([0.0, 0.0], 10.0, 0.0, 10_000.0 * TAU);
    assert!(!huge.is_empty());
    assert!(huge.subpaths[0].points.len() <= MAX_ARC_SEGMENTS + 1);
    assert!(huge.length().is_finite());
}

#[test]
fn polyline_closed_multi_subpath_and_boundary_sampling() {
    // Empty and single-point paths.
    let empty = Path::new();
    assert!(empty.is_empty());
    assert_eq!(empty.length(), 0.0);
    assert_eq!(empty.sample_at(0.0), None);
    assert_eq!(empty.bounds(), None);

    let dot = Path::new().move_to([5.0, 5.0]).line_to([5.0, 5.0]);
    assert_eq!(dot.length(), 0.0);
    assert_eq!(dot.sample_at(0.0), None);

    // Closed square 10×10 -> perimeter 40.
    let sq = Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]);
    approx(sq.length(), 40.0, 1e-5);
    assert_eq!(sq.bounds(), Some([0.0, 0.0, 10.0, 10.0]));

    let top = sq.sample_at(5.0).unwrap();
    approx(top.point[0], 5.0, 1e-5);
    approx(top.point[1], 0.0, 1e-5);
    approx(top.angle, 0.0, 1e-5);

    let closing = sq.sample_at(35.0).unwrap();
    approx(closing.point[0], 0.0, 1e-5);
    approx(closing.point[1], 5.0, 1e-5);
    approx(closing.angle, -FRAC_PI_2, 1e-5);

    // Out-of-bounds and non-finite queries clip to None.
    assert_eq!(sq.sample_at(-0.001), None);
    assert_eq!(sq.sample_at(40.001), None);
    assert_eq!(sq.sample_at(f32::NAN), None);
    assert_eq!(sq.sample_at(f32::INFINITY), None);
    assert_eq!(sq.sample_at(f32::NEG_INFINITY), None);
    assert!(sq.sample_at(0.0).is_some());
    assert!(sq.sample_at(sq.length()).is_some());

    // Multi-subpath path concatenates drawn segment lengths without counting the move jump.
    let two = Path::new()
        .move_to([0.0, 0.0])
        .line_to([10.0, 0.0])
        .move_to([100.0, 50.0])
        .line_to([100.0, 70.0]);
    approx(two.length(), 30.0, 1e-5);
    let s = two.sample_at(20.0).unwrap();
    approx(s.point[0], 100.0, 1e-5);
    approx(s.point[1], 60.0, 1e-5);
    approx(s.angle, FRAC_PI_2, 1e-5);
}

#[test]
fn transformed_sampler_scales_length_and_tangents_for_view_box() {
    let diag = Path::new().move_to([0.0, 0.0]).line_to([10.0, 10.0]);
    // Stretch 2× in x and 1× in y -> [0,0] -> [20, 10], offset by [5, 7].
    let sampler = diag.transformed_sampler([5.0, 7.0], [2.0, 1.0]);
    approx(sampler.length(), 20.0f32.hypot(10.0), 1e-4);
    let mid = sampler.sample_at(sampler.length() * 0.5).unwrap();
    approx(mid.point[0], 15.0, 1e-4);
    approx(mid.point[1], 12.0, 1e-4);
    approx(mid.angle, 10.0f32.atan2(20.0), 1e-5);

    // Non-finite or zero scale produces an empty sampler.
    assert_eq!(diag.transformed_sampler([0.0, 0.0], [0.0, 0.0]).length(), 0.0);
    assert_eq!(diag.transformed_sampler([f32::NAN, 0.0], [1.0, 1.0]).length(), 0.0);
}

#[test]
fn svg_path_length_and_hash_eq_bits() {
    let p = Path::from_svg("M 0 0 L 30 40");
    approx(p.length(), 50.0, 1e-4);
    let mid = p.sample_at(25.0).unwrap();
    approx(mid.point[0], 15.0, 1e-4);
    approx(mid.point[1], 20.0, 1e-4);
    approx(mid.tangent[0], 0.6, 1e-5);
    approx(mid.tangent[1], 0.8, 1e-5);

    let p2 = Path::from_svg("M 0 0 L 30 40");
    assert!(p.eq_bits(&p2));
    assert_eq!(p.hash_bits(), p2.hash_bits());
    assert!(p.retained_bytes() > 0);
}

#[test]
fn conic_to_quarter_circle_and_weight_edge_cases() {
    // Exact quarter circle of radius 100 centered at the origin: weight = cos(pi/4) = sqrt(2)/2.
    let r = 100.0f32;
    let w = std::f32::consts::FRAC_1_SQRT_2;
    let q = Path::new().move_to([r, 0.0]).conic_to([r, r], [0.0, r], w);
    let pts = &q.subpaths[0].points;
    assert!(pts.len() >= 4 && pts.len() <= (1 << MAX_CONIC_DEPTH) + 1);
    for &pt in pts {
        approx(pt[0].hypot(pt[1]), r, 1e-3);
    }
    approx(q.length(), r * FRAC_PI_2, 0.5);
    assert_eq!(*pts.last().unwrap(), [0.0, r]);

    // Tighter tolerance produces at least as many segments.
    let fine = Path::new()
        .move_to([r, 0.0])
        .conic_to_with_tolerance([r, r], [0.0, r], w, 0.02);
    assert!(fine.subpaths[0].points.len() > pts.len());
    approx(fine.length(), r * FRAC_PI_2, 0.05);

    // Non-positive or NaN weight collapses to a straight line to `p` (matching Skia).
    for bad_w in [0.0, -1.0, f32::NAN, f32::NEG_INFINITY] {
        let line = Path::new().move_to([0.0, 0.0]).conic_to([50.0, 50.0], [100.0, 0.0], bad_w);
        assert_eq!(line.subpaths[0].points, vec![[0.0, 0.0], [100.0, 0.0]]);
    }

    // +inf weight becomes the two-segment corner through `c`.
    let corner = Path::new()
        .move_to([0.0, 0.0])
        .conic_to([50.0, 50.0], [100.0, 0.0], f32::INFINITY);
    assert_eq!(
        corner.subpaths[0].points,
        vec![[0.0, 0.0], [50.0, 50.0], [100.0, 0.0]]
    );

    // Very large finite weight pulls the midpoint close to the control point and stays bounded.
    let sharp = Path::new().move_to([0.0, 0.0]).conic_to([50.0, 50.0], [100.0, 0.0], 1000.0);
    assert!(sharp.subpaths[0].points.len() <= (1 << MAX_CONIC_DEPTH) + 1);
    let max_y = sharp.subpaths[0].points.iter().map(|p| p[1]).fold(0.0f32, f32::max);
    assert!(max_y > 49.5, "expected sharp conic peak near 50, got {max_y}");

    // Non-finite coordinates are ignored cleanly.
    let untouched = Path::new().move_to([1.0, 2.0]).conic_to([f32::NAN, 0.0], [3.0, 4.0], 0.5);
    assert_eq!(untouched.subpaths[0].points, vec![[1.0, 2.0]]);
}