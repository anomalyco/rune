use std::f32::consts::{FRAC_PI_2, PI};

use rune_motion::{AnimPlayback, Easing, Spring, Transform as MotionTransform, Vec2};

use rune_core::color::Color;
use rune_shape::{Area, FillRule, Gradient as ShapeGradient, GradientKind, LineCap, Op, Path, Shape};

use super::*;

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn approx_pt(a: [f32; 2], b: [f32; 2], eps: f32) -> bool {
    approx(a[0], b[0], eps) && approx(a[1], b[1], eps)
}

#[test]
fn affine2_composition_inverse_and_parity_with_motion_transform() {
    let t = Transform2D::new()
        .translated([12.0, -7.5])
        .scaled_xy([2.0, 0.5])
        .rotated(0.75)
        .with_pivot([10.0, 20.0]);
    let mt = MotionTransform {
        translate: Vec2::new(12.0, -7.5),
        scale: Vec2::new(2.0, 0.5),
        rotate: 0.75,
    };
    let a = t.to_affine();
    let ma = mt.to_affine(Vec2::new(10.0, 20.0));
    for (i, (&got, &want)) in a.0.iter().zip(ma.iter()).enumerate() {
        assert!(approx(got, want, 1e-5), "lane {i}: {got} vs {want}");
    }

    let inv = a.inverse().expect("non-singular matrix has inverse");
    let p = [33.0, -14.0];
    assert!(approx_pt(inv.transform_point(a.transform_point(p)), p, 1e-4));

    // Parent * child applies child first, then parent.
    let parent = Affine2::translate(100.0, 0.0).concat(Affine2::uniform_scale(2.0));
    let child = Affine2::translate(5.0, 3.0);
    let combined = parent.concat(child);
    assert!(approx_pt(combined.transform_point([1.0, 2.0]), [112.0, 10.0], 1e-5));
    assert!(approx_pt(child.then(parent).transform_point([1.0, 2.0]), [112.0, 10.0], 1e-5));

    // Singular matrix has no inverse; non-finite skew sanitizes safely.
    assert!(Affine2::scale(0.0, 2.0).inverse().is_none());
    let sk = Affine2::skew(f32::NAN, f32::INFINITY);
    assert!(sk.is_finite());
    assert!(sk.is_identity());

    // Non-finite Transform2D components fall back to identity values.
    let bad = Transform2D {
        translate: [f32::NAN, 4.0],
        scale: [f32::INFINITY, 2.0],
        rotate: f32::NAN,
        skew: [f32::NEG_INFINITY, 0.0],
        pivot: [f32::NAN, 0.0],
    };
    assert!(approx_pt(bad.to_affine().transform_point([3.0, 5.0]), [3.0, 14.0], 1e-5));
}

#[test]
fn track_sampling_curves_out_of_order_and_step_discontinuities() {
    let linear = Track::at(0.0, 10.0_f32).linear(1.0, 30.0);
    assert!(approx(linear.sample(-1.0), 10.0, 1e-6));
    assert!(approx(linear.sample(f64::NAN), 10.0, 1e-6));
    assert!(approx(linear.sample(0.5), 20.0, 1e-6));
    assert!(approx(linear.sample(2.0), 30.0, 1e-6));
    assert_eq!(linear.key_count(), 2);
    assert!(!linear.is_constant());

    // Constant -> .to() anchors at t = 0.0.
    let promoted = Track::constant(5.0_f32).eased(1.0, 15.0, Easing::EASE_OUT);
    assert!(promoted.sample(0.5) > 10.0, "ease-out must lead linear midpoint");

    // Out-of-order insertion keeps ascending key timestamps and attaches easing to preceding key.
    let reordered = Track::at(0.0, 0.0_f32).linear(1.0, 100.0).hold(0.5, 40.0);
    assert!(approx(reordered.sample(0.25), 0.0, 1e-6), "hold before 0.5");
    assert!(approx(reordered.sample(0.5), 40.0, 1e-6), "jump at 0.5");
    assert!(approx(reordered.sample(0.75), 70.0, 1e-6), "linear after 0.5");

    // Underdamped spring keyframe overshoots 1.0 mid-segment and lands cleanly at end.
    let bouncy = Spring::new(0.4, 0.45);
    let sp = Track::at(0.0, 0.0_f32).spring(0.8, 100.0, bouncy);
    let peak = (1..40).map(|i| sp.sample(i as f64 * 0.02)).fold(0.0_f32, f32::max);
    assert!(peak > 100.0, "underdamped spring should overshoot target, peak={peak}");
    assert!(approx(sp.sample(0.8), 100.0, 1e-5));

    // Same-timestamp step pair selects the last key at the jump instant.
    let step = Track::try_from_keys([
        TrackKey::new(0.0, 0.0_f32),
        TrackKey::new(0.5, 10.0),
        TrackKey::new(0.5, 90.0),
        TrackKey::new(1.0, 100.0),
        TrackKey::new(f32::NAN, 999.0),
    ])
    .expect("valid keys");
    assert_eq!(step.key_count(), 4);
    assert!(approx(step.sample(0.25), 5.0, 1e-5));
    assert!(approx(step.sample(0.5), 90.0, 1e-5));
    assert!(approx(step.sample(0.75), 95.0, 1e-5));
    assert!(Track::<f32>::try_from_keys([TrackKey::new(f32::NAN, 1.0)]).is_none());
}

#[test]
fn track_activity_detects_flat_holds_and_piecewise_plateaus() {
    let track = Track::at(0.2, 0.0_f32)
        .linear(0.4, 1.0)
        .linear(1.2, 1.0)
        .hold(1.6, 2.0)
        .linear(2.0, 2.0);

    // Forward direction.
    assert_eq!(track.activity_at(0.0, true), TrackActivity::HoldUntil(0.2_f32 as f64));
    assert_eq!(track.activity_at(0.3, true), TrackActivity::Changing);
    assert_eq!(track.activity_at(0.5, true), TrackActivity::HoldUntil(1.6_f32 as f64));
    assert_eq!(track.activity_at(1.6, true), TrackActivity::Static);

    // Backward direction.
    assert_eq!(track.activity_at(2.5, false), TrackActivity::HoldUntil(2.0_f32 as f64));
    assert_eq!(track.activity_at(1.8, false), TrackActivity::HoldUntil(1.6_f32 as f64));
    assert_eq!(track.activity_at(1.6, false), TrackActivity::Changing);
    assert_eq!(track.activity_at(1.4, false), TrackActivity::HoldUntil(0.4_f32 as f64));
    assert_eq!(track.activity_at(0.3, false), TrackActivity::Changing);
    assert_eq!(track.activity_at(0.1, false), TrackActivity::Static);

    // Constant & equal-value tracks are always Static.
    assert_eq!(Track::constant(3.0_f32).activity_at(0.0, true), TrackActivity::Static);
    let flat = Track::at(0.0, 7.0_f32).linear(1.0, 7.0);
    assert!(flat.is_constant());
    assert_eq!(flat.activity_at(0.5, true), TrackActivity::Static);

    // Piecewise flat plateau reports exact end timestamp.
    static PLATEAU: &[[f32; 2]] = &[[0.0, 0.0], [0.25, 0.5], [0.75, 0.5], [1.0, 1.0]];
    let pw = Track::at(0.0, 0.0_f32).eased(2.0, 10.0, Easing::Piecewise(PLATEAU));
    match pw.activity_at(0.8, true) {
        TrackActivity::HoldUntil(until) => assert!((until - 1.5).abs() < 1e-4, "got {until}"),
        other => panic!("expected HoldUntil(1.5), got {other:?}"),
    }
}

#[test]
fn color_and_gradient_lerp_preserve_premul_oklab_and_mixed_stops() {
    // Fading white to transparent stays bright white (zero premul darkening).
    let half = Color::WHITE.lerp(&Color::TRANSPARENT, 0.5);
    assert!(approx(half.a, 0.5, 1e-4));
    assert!(half.r > 0.99 && half.g > 0.99 && half.b > 0.99, "got {half:?}");

    // Identical wide-gamut colour round-trips without clamping.
    let p3_red = Color::p3(1.0, 0.0, 0.0);
    assert_eq!(p3_red.lerp(&p3_red, 0.5), p3_red);

    // Mixed-stop linear gradients merge stop positions cleanly.
    let g0 = ShapeGradient::linear([0.0, 0.0], [10.0, 0.0], [(0.0, Color::BLACK), (1.0, Color::WHITE)]);
    let g1 = ShapeGradient::linear(
        [0.0, 10.0],
        [20.0, 10.0],
        [(0.0, Color::WHITE), (0.5, Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 }), (1.0, Color::BLACK)],
    );
    let gm = g0.lerp(&g1, 0.5);
    assert_eq!(gm.stops().len(), 3);
    assert_eq!(gm.kind(), GradientKind::Linear { start: [0.0, 5.0], end: [15.0, 5.0] });

    // Gradient::transformed updates linear, angle, and radial variants.
    let xf = Affine2::translate(10.0, 20.0).concat(Affine2::uniform_scale(2.0));
    let gl = g0.transformed(xf.0);
    assert_eq!(gl.kind(), GradientKind::Linear { start: [10.0, 20.0], end: [30.0, 20.0] });
    let gr = ShapeGradient::radial([5.0, 5.0], 10.0, [(0.0, Color::WHITE), (1.0, Color::BLACK)])
        .transformed(xf.0);
    assert_eq!(
        gr.kind(),
        GradientKind::Radial { center: [20.0, 30.0], radius: [20.0, 20.0], rotation: 0.0 }
    );
    let collapsed = ShapeGradient::radial([0.0, 0.0], 10.0, [(0.0, Color::WHITE), (1.0, Color::BLACK)])
        .transformed(Affine2::scale(0.0, 1.0).0);
    assert!(collapsed.is_empty());
}

#[test]
fn morph_path_aligns_closed_rings_collapses_extra_subpaths_and_trims_with_wrap() {
    let square = regular_polygon_path([50.0, 50.0], 20.0, 4, 0.0);
    let shifted_square = regular_polygon_path([50.0, 50.0], 20.0, 4, FRAC_PI_2);
    // Cyclic alignment matches rotated identical square vertices without collapsing through center.
    let mid = morph_paths(&square, &shifted_square, 0.5);
    for &p in &mid.subpaths[0].points {
        let r = ((p[0] - 50.0).powi(2) + (p[1] - 50.0).powi(2)).sqrt();
        assert!(r > 19.5, "cyclic alignment should avoid twisting inward, r={r}");
    }

    // MorphPath between square and circle produces smooth intermediate vertices.
    let circle = circle_path([50.0, 50.0], 20.0);
    let morph = MorphPath::between(square.clone(), circle.clone(), 1.0, Easing::LINEAR);
    assert_eq!(morph.sample(0.0), square);
    assert_eq!(morph.sample(1.0), circle);
    let half = morph.sample(0.5);
    assert_eq!(half.subpaths.len(), 1);
    assert!(half.subpaths[0].closed);
    assert!(half.subpaths[0].points.len() >= 4);

    // Extra subpath collapses smoothly toward its centroid.
    let two = Path::new()
        .polygon([[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]])
        .polygon([[20.0, 20.0], [30.0, 20.0], [30.0, 30.0], [20.0, 30.0]]);
    let one = Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]]);
    let halfway = morph_paths(&two, &one, 0.5);
    assert_eq!(halfway.subpaths.len(), 2);
    assert!(approx_pt(halfway.subpaths[1].points[0], [22.5, 22.5], 1e-4));

    // trim_path wrapping offset splits [0.75, 1.25] into [0.75, 1.0] and [0.0, 0.25].
    let line = Path::new().move_to([0.0, 0.0]).line_to([100.0, 0.0]);
    assert!(trim_path(&line, 0.5, 0.5, 0.0).subpaths.is_empty());
    assert!(trim_path(&line, 0.8, 0.2, 0.0).subpaths.is_empty());
    let wrapped = trim_path(&line, 0.0, 0.5, 0.75);
    assert_eq!(wrapped.subpaths.len(), 2);
    assert!(approx_pt(wrapped.subpaths[0].points[0], [75.0, 0.0], 1e-4));
    assert!(approx_pt(wrapped.subpaths[0].points[1], [100.0, 0.0], 1e-4));
    assert!(approx_pt(wrapped.subpaths[1].points[0], [0.0, 0.0], 1e-4));
    assert!(approx_pt(wrapped.subpaths[1].points[1], [25.0, 0.0], 1e-4));

    // Star helper builds 2 * points vertices.
    let star = star_path([0.0, 0.0], 10.0, 4.0, 5, -FRAC_PI_2);
    assert_eq!(star.subpaths[0].points.len(), 10);
}

#[test]
fn area_transformed_reuses_triangulation_flips_reflection_and_rejects_singular() {
    let ring = Path::new()
        .polygon([[0.0, 0.0], [40.0, 0.0], [40.0, 40.0], [0.0, 40.0]])
        .polygon([[10.0, 10.0], [30.0, 10.0], [30.0, 30.0], [10.0, 30.0]]);
    let area = Area::new(&ring, FillRule::EvenOdd);
    assert!(area.transformed(Affine2::IDENTITY.0).shares(&area));

    let moved = area.transformed(Affine2::translate(100.0, 50.0).0);
    assert_eq!(moved.triangles().1.len(), area.triangles().1.len());
    assert!(moved.contains([105.0, 55.0]));
    assert!(!moved.contains([120.0, 70.0]));

    let reflected = area.transformed(Affine2::scale(-1.0, 1.0).0);
    assert_eq!(reflected.triangles().1.len(), area.triangles().1.len());
    assert!(reflected.contains([-5.0, 5.0]));
    assert!(!reflected.contains([-20.0, 20.0]));
    // First triangle swaps ib/ic and AA bits 0 <-> 2.
    let (orig_idx, orig_aa) = area.triangles().1[0];
    let (ref_idx, ref_aa) = reflected.triangles().1[0];
    assert_eq!(ref_idx, [orig_idx[0], orig_idx[2], orig_idx[1]]);
    assert_eq!(ref_aa, (orig_aa & 0b010) | ((orig_aa & 0b001) << 2) | ((orig_aa & 0b100) >> 2));

    assert!(area.transformed(Affine2::scale(0.0, 1.0).0).is_empty());
    assert!(area.transformed([f32::NAN, 0.0, 0.0, 1.0, 0.0, 0.0]).is_empty());
}

#[test]
fn vector_scene_hierarchy_fast_paths_stroke_order_fit_and_custom_sink() {
    let grad = ShapeGradient::vertical(Color::WHITE, Color::BLACK);
    let scene = VectorScene::new(100.0, 100.0)
        .group(
            VectorGroup::new()
                .name("root")
                .opacity(0.5)
                .transform(Transform2D::new().translated([10.0, 20.0]).scaled(2.0))
                .shape(
                    VectorShape::rounded_rect([0.0, 0.0, 20.0, 10.0], 4.0)
                        .fill_gradient(grad.clone())
                        .stroke(VectorStroke::new(Color::WHITE, 2.0).non_scaling(true))
                        .stroke_first(true)
                        .opacity(0.5),
                ),
        )
        .shape(
            VectorShape::rect([0.0, 0.0, 10.0, 10.0])
                .transform(Transform2D::new().rotated(PI * 0.25))
                .fill_color(Color::WHITE),
        );

    assert_eq!(scene.node_count(), 3);
    assert!(scene.is_static());

    let mut shape = Shape::with_capacity(8);
    let init_cap = shape.ops.capacity();
    scene.sample_into(0.0, &mut shape);
    assert_eq!(shape.view_box, Some([100.0, 100.0]));
    assert_eq!(shape.ops.len(), 5);
    assert!(shape.ops.capacity() >= init_cap);

    // Multi-op translucent group (opacity 0.5) isolates its children so stroke and fill blend once.
    assert!(matches!(shape.ops[0], Op::BeginGroup { opacity } if approx(opacity, 0.5, 1e-4)));
    // 1. Stroke emitted before fill (`stroke_first`), non-scaling width stays 2.0, local alpha = 0.5.
    match &shape.ops[1] {
        Op::Stroke { width, color, .. } => {
            assert!(approx(*width, 2.0, 1e-5));
            assert!(approx(color.a, 0.5, 1e-4));
        }
        other => panic!("expected Op::Stroke first, got {other:?}"),
    }
    // 2. Axis-aligned positive transform takes Op::RectGradient fast path.
    match &shape.ops[2] {
        Op::RectGradient { rect, radii, gradient } => {
            assert_eq!(*rect, [10.0, 20.0, 40.0, 20.0]);
            assert_eq!(*radii, [8.0; 4]);
            assert!(approx(shape.gradient(*gradient).stops()[0].1.a, 0.5, 1e-4));
        }
        other => panic!("expected Op::RectGradient fast path, got {other:?}"),
    }
    assert!(matches!(shape.ops[3], Op::EndGroup));
    // 3. Rotated rect falls back to polygon Op::Fill.
    assert!(matches!(shape.ops[4], Op::Fill { .. }));

    // VectorFit::Contain centers 100x100 scene inside 400x200 viewport at x=100..300.
    let fit_shape = scene.sample_shape_in([400.0, 200.0], 0.0, VectorFit::Contain);
    assert_eq!(fit_shape.view_box, None);
    match &fit_shape.ops[2] {
        Op::RectGradient { rect, .. } => {
            assert!(approx(rect[0], 120.0, 1e-4));
            assert!(approx(rect[1], 40.0, 1e-4));
            assert!(approx(rect[2], 80.0, 1e-4));
            assert!(approx(rect[3], 40.0, 1e-4));
        }
        other => panic!("expected fitted Op::RectGradient, got {other:?}"),
    }
    assert!(scene.sample_shape_in([0.0, 200.0], 0.0, VectorFit::Contain).is_empty());

    // Custom VectorSink observes group nesting and painter order independently of Shape.
    struct TraceSink(Vec<&'static str>);
    impl VectorSink for TraceSink {
        fn begin_scene(&mut self, _: [f32; 2]) {
            self.0.push("begin_scene");
        }
        fn begin_group(&mut self, _: Affine2, _: f32) {
            self.0.push("begin_group");
        }
        fn end_group(&mut self) {
            self.0.push("end_group");
        }
        fn fill_path(
            &mut self,
            _: &Path,
            _: FillRule,
            _: bool,
            _: ResolvedPaint,
            _: Affine2,
            _: f32,
        ) {
            self.0.push("fill_path");
        }
        fn fill_area(&mut self, _: &Area, _: bool, _: ResolvedPaint, _: Affine2, _: f32) {
            self.0.push("fill_area");
        }
        fn fill_rect(
            &mut self,
            _: [f32; 4],
            _: [f32; 4],
            _: bool,
            _: ResolvedPaint,
            _: Affine2,
            _: f32,
        ) {
            self.0.push("fill_rect");
        }
        fn stroke_path(
            &mut self,
            _: &Path,
            _: f32,
            _: LineCap,
            _: Color,
            _: bool,
            _: Affine2,
            _: f32,
        ) {
            self.0.push("stroke_path");
        }
        fn end_scene(&mut self) {
            self.0.push("end_scene");
        }
    }
    let mut trace = TraceSink(Vec::new());
    scene.evaluate(0.0, &mut trace);
    assert_eq!(
        trace.0,
        ["begin_scene", "begin_group", "stroke_path", "fill_rect", "end_group", "fill_rect", "end_scene"]
    );
}

#[test]
fn vector_scene_guards_recursion_depth_and_hidden_nodes() {
    let mut leaf = VectorGroup::new().shape(
        VectorShape::rect([0.0, 0.0, 10.0, 10.0])
            .fill_color(Color::WHITE)
            .opacity(Track::at(0.0, 0.0).linear(5.0, 1.0)),
    );
    for _ in 0..(MAX_GROUP_DEPTH + 4) {
        leaf = VectorGroup::new().group(leaf);
    }
    let deep = VectorScene::new(10.0, 10.0).group(leaf);
    assert!(deep.sample_shape(1.0).is_empty(), "nodes past MAX_GROUP_DEPTH are skipped");

    let hidden = VectorScene::new(10.0, 10.0).shape(
        VectorShape::rect([0.0, 0.0, 10.0, 10.0])
            .fill_color(Color::WHITE)
            .opacity(Track::at(0.0, 0.0).linear(3.0, 1.0))
            .visible(false),
    );
    assert!(hidden.is_static());
    assert_eq!(hidden.duration(), 0.0);
    assert!(hidden.sample_shape(1.5).is_empty());
}

#[test]
fn reverse_activity_handles_same_timestamp_step_pairs_and_group_time_ranges() {
    // Same-timestamp step pair between flat holds stays Changing at the jump instant in reverse.
    let mid_step = Track::try_from_keys([
        TrackKey::new(0.0, 0.0_f32),
        TrackKey::new(0.5, 0.0),
        TrackKey::new(0.5, 1.0),
        TrackKey::new(1.0, 1.0),
    ])
    .expect("valid step keys");
    assert_eq!(mid_step.activity_at(1.0, false), TrackActivity::HoldUntil(0.5));
    assert_eq!(mid_step.activity_at(0.5, false), TrackActivity::Changing);
    assert_eq!(mid_step.activity_at(0.5 - 1e-4, false), TrackActivity::Static);

    // Leading step pair wakes when `t > 0.0`, while a cluster at `0.0` stays Static.
    let lead_step = Track::try_from_keys([
        TrackKey::new(0.5, 0.0_f32),
        TrackKey::new(0.5, 1.0),
        TrackKey::new(1.0, 1.0),
    ])
    .expect("valid leading step keys");
    assert_eq!(lead_step.activity_at(0.75, false), TrackActivity::HoldUntil(0.5));
    assert_eq!(lead_step.activity_at(0.5, false), TrackActivity::Changing);
    assert_eq!(lead_step.activity_at(0.25, false), TrackActivity::Static);

    let origin_step = Track::try_from_keys([
        TrackKey::new(0.0, 0.0_f32),
        TrackKey::new(0.0, 1.0),
        TrackKey::new(1.0, 1.0),
    ])
    .expect("valid origin step keys");
    assert_eq!(origin_step.activity_at(0.0, false), TrackActivity::Static);

    // Trailing step pair and Hold-to-duplicate-key boundary both report Changing in reverse.
    let end_step = Track::try_from_keys([
        TrackKey::new(0.0, 0.0_f32),
        TrackKey::new(1.0, 0.0),
        TrackKey::new(1.0, 1.0),
    ])
    .expect("valid trailing step keys");
    assert_eq!(end_step.activity_at(1.25, false), TrackActivity::HoldUntil(1.0));
    assert_eq!(end_step.activity_at(1.0, false), TrackActivity::Changing);
    assert_eq!(end_step.activity_at(0.75, false), TrackActivity::Static);

    let hold_dup = Track::try_from_keys([
        TrackKey::with_easing(0.0, 0.0_f32, TrackEasing::Hold),
        TrackKey::new(0.5, 1.0),
        TrackKey::new(0.5, 1.0),
        TrackKey::new(1.0, 1.0),
    ])
    .expect("valid hold keys");
    assert_eq!(hold_dup.activity_at(0.75, false), TrackActivity::HoldUntil(0.5));
    assert_eq!(hold_dup.activity_at(0.5, false), TrackActivity::Changing);
    assert_eq!(hold_dup.activity_at(0.25, false), TrackActivity::Static);

    // Trailing Hold and step jumps at `0.5` stay Changing at `0.499_999_9`, where
    // `t + 1e-7 >= 0.5` selects the final key while `(t - 0.5).abs()` exceeds `1e-7`.
    let edge = 0.499_999_9_f64;
    let trailing_hold = Track::try_from_keys([
        TrackKey::with_easing(0.0, 0.0_f32, TrackEasing::Hold),
        TrackKey::new(0.5, 1.0),
    ])
    .expect("valid trailing hold keys");
    assert!(approx(trailing_hold.sample(edge), 1.0, 1e-6));
    assert_eq!(trailing_hold.activity_at(edge, false), TrackActivity::Changing);
    assert_eq!(trailing_hold.activity_at(edge.next_down(), false), TrackActivity::Static);

    let trailing_step = Track::try_from_keys([
        TrackKey::new(0.0, 0.0_f32),
        TrackKey::new(0.5, 0.0),
        TrackKey::new(0.5, 1.0),
    ])
    .expect("valid trailing step keys");
    assert!(approx(trailing_step.sample(edge), 1.0, 1e-6));
    assert_eq!(trailing_step.activity_at(edge, false), TrackActivity::Changing);
    assert_eq!(hold_dup.activity_at(edge, false), TrackActivity::Changing);

    let step_scene = VectorScene::new(20.0, 20.0).shape(
        VectorShape::rect([0.0, 0.0, 10.0, 10.0])
            .fill_color(Color::WHITE)
            .opacity(mid_step),
    );
    let mut step_player =
        VectorPlayer::new(step_scene).with_playback(AnimPlayback::play().once().speed(-1.0));
    let st0 = step_player.step(0.0, false, true);
    assert!(st0.advancing && st0.next_wake_at == Some(0.5));
    let st_jump = step_player.step(0.5, false, true);
    assert!(st_jump.advancing && st_jump.next_wake_at == Some(0.5));
    let st_after = step_player.step(0.75, false, true);
    assert!(!st_after.advancing && st_after.next_wake_at.is_none());

    // Half-open group `[0.25, 0.75)` wakes at both `end` (appearing) and `start` (disappearing).
    let range_scene = VectorScene::new(20.0, 20.0).duration_secs(1.0).group(
        VectorGroup::new()
            .time_range(0.25, 0.75)
            .shape(VectorShape::rect([0.0, 0.0, 10.0, 10.0]).fill_color(Color::WHITE)),
    );
    let mut player = VectorPlayer::new(range_scene).with_playback(AnimPlayback::progress(1.0));
    assert!(!player.step(0.0, false, true).advancing);
    player.set_playback(AnimPlayback::play().once().speed(-1.0));
    let s0 = player.step(0.0, false, true);
    assert!(s0.advancing && s0.next_wake_at == Some(0.25));
    let s_end = player.step(0.25, false, true);
    assert!(s_end.advancing && s_end.next_wake_at == Some(0.25));
    assert!(player.sample_shape().is_empty());
    let s_mid = player.step(0.5, false, true);
    assert!(s_mid.advancing && s_mid.next_wake_at == Some(0.75));
    assert!(!player.sample_shape().is_empty());
    let s_start = player.step(0.75, false, true);
    assert!(s_start.advancing && s_start.next_wake_at == Some(0.75));
    assert!(!player.sample_shape().is_empty());
    let s_before = player.step(0.875, false, true);
    assert!(!s_before.advancing && s_before.next_wake_at.is_none());
    assert!(player.sample_shape().is_empty());

    let zero_start = VectorScene::new(20.0, 20.0).duration_secs(1.0).group(
        VectorGroup::new()
            .time_range(0.0, 0.75)
            .shape(VectorShape::rect([0.0, 0.0, 10.0, 10.0]).fill_color(Color::WHITE)),
    );
    assert_eq!(zero_start.activity_at(0.75, false), TrackActivity::Changing);
    assert_eq!(zero_start.activity_at(0.5, false), TrackActivity::Static);
    assert_eq!(zero_start.activity_at(0.0, false), TrackActivity::Static);
}

#[test]
fn color_vector_lerp_sanitizes_non_finite_channels_and_alpha() {
    let finite_color = |c: Color| {
        c.r.is_finite() && c.g.is_finite() && c.b.is_finite() && (0.0..=1.0).contains(&c.a)
    };
    let dirty_a = Color { r: f32::NAN, g: f32::NEG_INFINITY, b: f32::INFINITY, a: f32::NAN };
    let dirty_b = Color { r: f32::INFINITY, g: f32::NAN, b: f32::NEG_INFINITY, a: 2.5 };

    assert_eq!(dirty_a.lerp(&Color::WHITE, 0.0), Color { r: 0.0, g: 0.0, b: 1.0, a: 0.0 });
    assert_eq!(dirty_a.lerp(&Color::WHITE, f32::NAN), Color { r: 0.0, g: 0.0, b: 1.0, a: 0.0 });
    assert_eq!(dirty_a.lerp(&dirty_a, 0.5), Color { r: 0.0, g: 0.0, b: 1.0, a: 0.0 });
    assert_eq!(Color::BLACK.lerp(&dirty_b, 1.0), Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 });
    assert_eq!(
        Color::BLACK.lerp(&Color { r: 0.5, g: 0.5, b: 0.5, a: -1.0 }, 1.5),
        Color { r: 0.5, g: 0.5, b: 0.5, a: 0.0 }
    );

    let mid = dirty_a.lerp(&dirty_b, 0.5);
    assert!(finite_color(mid) && approx(mid.a, 0.5, 1e-4), "got {mid:?}");

    let opaque_a = Color { r: f32::NAN, g: f32::INFINITY, b: f32::NEG_INFINITY, a: f32::INFINITY };
    let opaque_mid = opaque_a.lerp(&dirty_b, 0.5);
    assert!(finite_color(opaque_mid) && approx(opaque_mid.a, 1.0, 1e-4), "got {opaque_mid:?}");

    let faded = Color { r: 0.25, g: 0.5, b: 0.75, a: f32::NAN }.lerp(&Color::WHITE, 0.5);
    assert!(finite_color(faded) && approx(faded.a, 0.5, 1e-4), "got {faded:?}");
    assert!(faded.r > 0.99 && faded.g > 0.99 && faded.b > 0.99, "got {faded:?}");

    assert_eq!(
        dirty_a.lerp(&Color { r: 1.0, g: 0.0, b: 0.0, a: f32::NEG_INFINITY }, 0.5),
        Color::TRANSPARENT
    );

    let p3_red = Color::p3(1.0, 0.0, 0.0);
    let p3_mix = p3_red.lerp(&Color::WHITE, 0.05);
    assert!(finite_color(p3_mix) && p3_mix.r > 1.0, "got {p3_mix:?}");
    assert_eq!(p3_red.lerp(&Color::WHITE, 0.0), p3_red);
}

#[test]
fn deep_vector_group_drop_clone_eq_and_debug_do_not_overflow_stack() {
    use std::fmt::Write as _;

    struct CountSink(usize);
    impl std::fmt::Write for CountSink {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            self.0 += s.len();
            Ok(())
        }
    }

    let handle = std::thread::Builder::new()
        .stack_size(512 * 1024)
        .spawn(|| {
            let depth = 10_000usize;
            let mut g = VectorGroup::new().name("leaf");
            for _ in 0..depth {
                g = VectorGroup::new().node(g);
            }
            let cloned = g.clone();
            assert_eq!(g, cloned);

            let mut other = VectorGroup::new().name("other");
            for _ in 0..depth {
                other = VectorGroup::new().node(other);
            }
            assert_ne!(g, other);

            let mut sink = CountSink(0);
            write!(&mut sink, "{g:?}").unwrap();
            assert!(sink.0 > depth);

            let node = VectorNode::Group(cloned);
            let node_copy = node.clone();
            assert_eq!(node, node_copy);
            drop(node_copy);
            drop(node);
            drop(other);
            drop(g);
        })
        .unwrap();
    handle.join().unwrap();
}