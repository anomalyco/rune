
#![allow(clippy::excessive_precision)]

use crate::geom::{Cap, Join, Point, Transform};

use super::conic::AutoConicToQuads;
use super::dash::{DashScratch, EmitDashResult, emit_dashed, measure_contours};
use super::geom::{
    NormalizedF32, SCALAR_ROOT_2_OVER_2, eval_cubic_pos_at, eval_cubic_tangent_at,
    find_cubic_cusp, find_cubic_max_curvature, set_point_length,
};
use super::stroker::MAX_STROKE_WIDTH;
use super::{PathBuf, PathBuilder, PathStroker, Rect, Segment, Stroke, Verb, compute_resolution_scale};

#[test]
fn auto_close_triangle_stroke_matches_skia() {
    let mut pb = PathBuilder::new();
    pb.move_to(10.0, 10.0);
    pb.line_to(20.0, 50.0);
    pb.line_to(30.0, 10.0);
    pb.close();
    let path = pb.finish().unwrap();

    let stroke = Stroke::default();
    let stroke_path = PathStroker::new().stroke(&path, &stroke, 1.0).unwrap();

    let mut iter = stroke_path.segments();
    iter.set_auto_close(true);

    assert_eq!(
        iter.next().unwrap(),
        Segment::MoveTo(Point::new(10.485071, 9.878732))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(20.485071, 49.878731))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(20.0, 50.0))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(19.514929, 49.878731))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(29.514929, 9.878732))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(30.0, 10.0))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(30.0, 10.5))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(10.0, 10.5))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(10.0, 10.0))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(10.485071, 9.878732))
    );
    assert_eq!(iter.next().unwrap(), Segment::Close);
    assert_eq!(
        iter.next().unwrap(),
        Segment::MoveTo(Point::new(9.3596115, 9.5))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(30.640388, 9.5))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(20.485071, 50.121269))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(19.514929, 50.121269))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(9.514929, 10.121268))
    );
    assert_eq!(
        iter.next().unwrap(),
        Segment::LineTo(Point::new(9.3596115, 9.5))
    );
    assert_eq!(iter.next().unwrap(), Segment::Close);
}

#[test]
fn skia_stroke_edge_cases() {
    // Degenerate point cubic yields empty stroke.
    let mut pb = PathBuilder::new();
    pb.move_to(51.016136, 1511.5248);
    pb.cubic_to(
        51.016136, 1511.5248, 51.016136, 1511.5248, 51.016136, 1511.5248,
    );
    let path = pb.finish().unwrap();
    let stroke = Stroke {
        width: 0.39453757,
        ..Stroke::default()
    };
    assert!(PathStroker::new().stroke(&path, &stroke, 1.0).is_none());

    // Near-collinear cubic succeeds.
    let mut pb = PathBuilder::new();
    pb.move_to(f32::from_bits(0x424c1086), f32::from_bits(0x44bcf0cb));
    pb.cubic_to(
        f32::from_bits(0x424c107c),
        f32::from_bits(0x44bcf0cb),
        f32::from_bits(0x424c10c2),
        f32::from_bits(0x44bcf0cb),
        f32::from_bits(0x424c1119),
        f32::from_bits(0x44bcf0ca),
    );
    let path = pb.finish().unwrap();
    assert!(PathStroker::new().stroke(&path, &stroke, 1.0).is_some());

    // Extreme stroke width does not panic or fail.
    let mut pb = PathBuilder::new();
    pb.move_to(f32::from_bits(0x46380000), f32::from_bits(0xc6380000));
    pb.line_to(f32::from_bits(0x46a00000), f32::from_bits(0xc6a00000));
    pb.line_to(f32::from_bits(0x468c0000), f32::from_bits(0xc68c0000));
    pb.line_to(f32::from_bits(0x46100000), f32::from_bits(0xc6100000));
    pb.line_to(f32::from_bits(0x46380000), f32::from_bits(0xc6380000));
    pb.close();
    let path = pb.finish().unwrap();
    let big_stroke = Stroke {
        width: 1.4967907e10,
        ..Stroke::default()
    };
    assert!(PathStroker::new().stroke(&path, &big_stroke, 1.0).is_some());

    // Quad and cubic one-offs from Skia StrokerTest.
    let mut pb = PathBuilder::new();
    pb.move_to(f32::from_bits(0x43c99223), f32::from_bits(0x42b7417e));
    pb.quad_to(
        f32::from_bits(0x4285d839),
        f32::from_bits(0x43ed6645),
        f32::from_bits(0x43c941c8),
        f32::from_bits(0x42b3ace3),
    );
    let path = pb.finish().unwrap();
    let q_stroke = Stroke {
        width: 164.68355,
        ..Stroke::default()
    };
    assert!(PathStroker::new().stroke(&path, &q_stroke, 1.0).is_some());

    let mut pb = PathBuilder::new();
    pb.move_to(f32::from_bits(0x433f5370), f32::from_bits(0x43d1f4b3));
    pb.cubic_to(
        f32::from_bits(0x4331cb76),
        f32::from_bits(0x43ea3340),
        f32::from_bits(0x4388f498),
        f32::from_bits(0x42f7f08d),
        f32::from_bits(0x43f1cd32),
        f32::from_bits(0x42802ec1),
    );
    let path = pb.finish().unwrap();
    let c_stroke = Stroke {
        width: 42.835968,
        ..Stroke::default()
    };
    assert!(PathStroker::new().stroke(&path, &c_stroke, 1.0).is_some());
}

#[test]
fn conic_pow2_zero_and_direct_conic_stroking() {
    // Small quarter-circle arc fits within 0.25 tolerance as a single quad (`pow2 == 0`).
    let q = AutoConicToQuads::compute(
        Point::new(1.0, 0.0),
        Point::new(1.0, 1.0),
        Point::new(0.0, 1.0),
        SCALAR_ROOT_2_OVER_2,
        0.25,
    )
    .unwrap();
    assert_eq!(q.len, 1);

    // Direct weighted conic stroking + scratch buffer reuse produce identical outlines.
    let mut pb = PathBuilder::new();
    pb.set_keep_conics(true);
    pb.push_oval(Rect::from_ltrb(2.0, 2.0, 22.0, 22.0).unwrap());
    let oval = pb.finish().unwrap();
    assert_eq!(oval.weights().len(), 4);

    let stroke = Stroke {
        width: 2.0,
        miter_limit: 4.0,
        cap: Cap::Round,
        join: Join::Round,
    };
    let mut stroker = PathStroker::new();
    let mut out1 = PathBuf::new();
    let mut out2 = PathBuf::new();
    assert!(stroker.stroke_into(&oval, &stroke, 2.0, &mut out1));
    assert!(stroker.stroke_into(&oval, &stroke, 2.0, &mut out2));
    assert_eq!(out1, out2);
    assert!(!out1.verbs().is_empty());
}

#[test]
fn cubic_eval_curvature_and_single_round_set_point_length() {
    let src = [
        Point::new(30.0, 40.0),
        Point::new(30.0, 40.0),
        Point::new(171.0, 45.0),
        Point::new(180.0, 155.0),
    ];
    assert_eq!(
        eval_cubic_pos_at(&src, NormalizedF32::ZERO),
        Point::new(30.0, 40.0)
    );
    assert_eq!(
        eval_cubic_tangent_at(&src, NormalizedF32::ZERO),
        Point::new(141.0, 5.0)
    );

    let src2 = [
        Point::new(20.0, 160.0),
        Point::new(20.0001, 160.0),
        Point::new(160.0, 20.0),
        Point::new(160.0001, 20.0),
    ];
    let mut ts = [NormalizedF32::ZERO; 3];
    assert_eq!(
        find_cubic_max_curvature(&src2, &mut ts),
        &[NormalizedF32::ZERO, NormalizedF32::HALF, NormalizedF32::ONE]
    );

    // Double-precision single-round `set_point_length`.
    let mut pt = Point::ZERO;
    assert!(set_point_length(&mut pt, 3.0, 4.0, 10.0));
    assert_eq!(pt, Point::new(6.0, 8.0));
    assert!(!set_point_length(&mut pt, 0.0, 0.0, 1.0));
    assert_eq!(pt, Point::ZERO);

    assert_eq!(compute_resolution_scale(&Transform::scale(2.0, 3.0)), 3.0);

    // Non-finite coordinates and overflowing spans (`[-f32::MAX, f32::MAX]`) are rejected cleanly.
    let mut nan_pb = PathBuilder::new();
    nan_pb.move_to(0.0, 0.0);
    nan_pb.line_to(f32::NAN, 1.0);
    assert!(nan_pb.finish().is_none());

    let mut overflow_pb = PathBuilder::new();
    overflow_pb.move_to(-f32::MAX, 0.0);
    overflow_pb.line_to(f32::MAX, 0.0);
    assert!(overflow_pb.finish().is_none());
    assert!(Rect::from_points(&[Point::new(-f32::MAX, 0.0), Point::new(f32::MAX, 0.0)]).is_none());
}

#[test]
fn sub_ulp_gap_does_not_truncate_dash_pattern() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(16.0, 0.0);
    let path = pb.finish().unwrap();

    let mut scratch = DashScratch::default();
    let mut budget = 1024usize;
    let len = measure_contours(&path, 1.0, &mut budget, &mut scratch).unwrap();
    assert!((len - 16.0).abs() < 1e-4);

    // `4.0f32 + 1e-8f32 == 4.0f32`, so a single sub-ULP gap must not abort before completing the
    // full 16-unit line with all four 4-unit dashes.
    let mut dashed = PathBuf::new();
    let res = emit_dashed(&mut scratch, &[4.0, 1e-8], 0.0, 64, &mut dashed);
    assert_eq!(res, EmitDashResult::Dashed);

    let mut moves = 0usize;
    let mut max_x = 0.0f32;
    for seg in dashed.segments() {
        match seg {
            Segment::MoveTo(p) => {
                moves += 1;
                max_x = max_x.max(p.x);
            }
            Segment::LineTo(p) => max_x = max_x.max(p.x),
            _ => {}
        }
    }
    assert_eq!(moves, 4, "expected 4 dashes across the 16-unit line");
    assert!(
        (max_x - 16.0).abs() < 1e-4,
        "expected dashes to reach x=16, got {max_x}"
    );
}

#[test]
fn leading_degenerate_line_to_matches_clean_segment_for_non_butt_caps() {
    let mut pb_degen = PathBuilder::new();
    pb_degen.move_to(10.0, 10.0);
    pb_degen.line_to(10.0, 10.0);
    pb_degen.line_to(50.0, 10.0);
    let degen = pb_degen.finish().unwrap();

    let mut pb_clean = PathBuilder::new();
    pb_clean.move_to(10.0, 10.0);
    pb_clean.line_to(50.0, 10.0);
    let clean = pb_clean.finish().unwrap();

    // Iterator lookahead must inspect previous point before advancing to the next segment.
    let mut iter = degen.segments();
    assert_eq!(iter.next(), Some(Segment::MoveTo(Point::new(10.0, 10.0))));
    assert!(iter.has_valid_tangent());
    assert_eq!(iter.next(), Some(Segment::LineTo(Point::new(10.0, 10.0))));
    assert!(iter.has_valid_tangent());
    assert_eq!(iter.next(), Some(Segment::LineTo(Point::new(50.0, 10.0))));
    assert!(!iter.has_valid_tangent());

    for cap in [Cap::Round, Cap::Square] {
        let stroke = Stroke {
            width: 8.0,
            cap,
            ..Stroke::default()
        };
        let stroked_degen = PathStroker::new().stroke(&degen, &stroke, 1.0).unwrap();
        let stroked_clean = PathStroker::new().stroke(&clean, &stroke, 1.0).unwrap();
        assert_eq!(
            stroked_degen, stroked_clean,
            "M 10 10 L 10 10 L 50 10 must match M 10 10 L 50 10 for {cap:?}"
        );
    }

    // Leading point-reduced quadratic, cubic, and conic curves before a real segment must also
    // skip via tangent lookahead instead of locking in a bogus horizontal cap normal.
    let mut pb_quad_degen = PathBuilder::new();
    pb_quad_degen.move_to(10.0, 10.0);
    pb_quad_degen.quad_to(10.0, 10.0, 10.0, 10.0);
    pb_quad_degen.line_to(50.0, 10.0);
    let quad_degen = pb_quad_degen.finish().unwrap();

    let mut pb_cubic_degen = PathBuilder::new();
    pb_cubic_degen.move_to(10.0, 10.0);
    pb_cubic_degen.cubic_to(10.0, 10.0, 10.0, 10.0, 10.0, 10.0);
    pb_cubic_degen.line_to(50.0, 10.0);
    let cubic_degen = pb_cubic_degen.finish().unwrap();

    let mut pb_conic_degen = PathBuilder::new();
    pb_conic_degen.set_keep_conics(true);
    pb_conic_degen.move_to(10.0, 10.0);
    pb_conic_degen.conic_to(10.0, 10.0, 10.0, 10.0, SCALAR_ROOT_2_OVER_2);
    pb_conic_degen.line_to(50.0, 10.0);
    let conic_degen = pb_conic_degen.finish().unwrap();

    for cap in [Cap::Round, Cap::Square] {
        let stroke = Stroke {
            width: 8.0,
            cap,
            ..Stroke::default()
        };
        let stroked_clean = PathStroker::new().stroke(&clean, &stroke, 1.0).unwrap();
        assert_eq!(
            PathStroker::new().stroke(&quad_degen, &stroke, 1.0).unwrap(),
            stroked_clean,
            "M 10 10 Q 10 10 10 10 L 50 10 must match M 10 10 L 50 10 for {cap:?}"
        );
        assert_eq!(
            PathStroker::new().stroke(&cubic_degen, &stroke, 1.0).unwrap(),
            stroked_clean,
            "M 10 10 C 10 10 10 10 10 10 L 50 10 must match M 10 10 L 50 10 for {cap:?}"
        );
        assert_eq!(
            PathStroker::new().stroke(&conic_degen, &stroke, 1.0).unwrap(),
            stroked_clean,
            "leading degenerate conic before L 50 10 must match M 10 10 L 50 10 for {cap:?}"
        );
    }

    // Standalone zero-length segment still emits a non-Butt cap dot when no valid tangent follows.
    let mut pb_dot = PathBuilder::new();
    pb_dot.move_to(10.0, 10.0);
    pb_dot.line_to(10.0, 10.0);
    let dot = pb_dot.finish().unwrap();
    let round_stroke = Stroke {
        width: 8.0,
        cap: Cap::Round,
        ..Stroke::default()
    };
    assert!(PathStroker::new().stroke(&dot, &round_stroke, 1.0).is_some());
}

#[test]
fn cubic_cusp_and_folded_linear_cubic_keep_distinct_root_after_leading_duplicates() {
    // Crossing cusp cubic whose curvature roots clamp to [0.0, 0.0, 0.5]; deduplicating the
    // leading 0.0 pair must preserve the cusp root at t = 0.5.
    let cusp_cubic = [
        Point::new(0.0, 0.0),
        Point::new(20.0, 10.0),
        Point::new(30.0, 20.0),
        Point::new(-10.0, -10.0),
    ];
    let mut ts = [NormalizedF32::ZERO; 3];
    let roots = find_cubic_max_curvature(&cusp_cubic, &mut ts);
    assert_eq!(roots.len(), 2, "expected [0.0, 0.5], got {roots:?}");
    assert_eq!(roots[0], NormalizedF32::ZERO);
    assert!(
        (roots[1].get() - 0.5).abs() < 1e-4,
        "expected second root ~0.5, got {}",
        roots[1].get()
    );

    let cusp = find_cubic_cusp(&cusp_cubic).expect("cusp at t=0.5 must be detected");
    assert!(
        (cusp.get() - 0.5).abs() < 1e-4,
        "expected cusp near t=0.5, got {}",
        cusp.get()
    );

    // Folded linear cubic along the x-axis with curvature roots at -1.0, -0.25, and +0.5
    // (clamped to [0.0, 0.0, 0.5]).
    let folded_linear = [
        Point::new(0.0, 0.0),
        Point::new(-20.0, 0.0),
        Point::new(-30.0, 0.0),
        Point::new(10.0, 0.0),
    ];
    let mut linear_ts = [NormalizedF32::ZERO; 3];
    let linear_roots = find_cubic_max_curvature(&folded_linear, &mut linear_ts);
    assert_eq!(
        linear_roots.len(),
        2,
        "folded linear cubic must retain t=0.5 after clamping duplicate leading zeros: {linear_roots:?}"
    );
    assert_eq!(linear_roots[0], NormalizedF32::ZERO);
    assert!(
        (linear_roots[1].get() - 0.5).abs() < 1e-4,
        "expected folded-cubic reversal at ~0.5, got {}",
        linear_roots[1].get()
    );
}

#[test]
fn mixed_quad_line_and_multi_subpath_square_caps_track_first_segment_kind() {
    let square_stroke = Stroke {
        width: 10.0,
        cap: Cap::Square,
        join: Join::Miter,
        miter_limit: 4.0,
    };

    // Open contour starting with a quad and ending with a line: the start cap must treat the
    // first segment as a curve (not mutate the reversed quad endpoint via set_last_point).
    let mut pb_quad = PathBuilder::new();
    pb_quad.move_to(0.0, 0.0);
    pb_quad.quad_to(20.0, 30.0, 40.0, 0.0);
    let quad_only = pb_quad.finish().unwrap();

    let mut pb_mixed = PathBuilder::new();
    pb_mixed.move_to(0.0, 0.0);
    pb_mixed.quad_to(20.0, 30.0, 40.0, 0.0);
    pb_mixed.line_to(80.0, 0.0);
    let quad_then_line = pb_mixed.finish().unwrap();

    let stroked_quad = PathStroker::new().stroke(&quad_only, &square_stroke, 1.0).unwrap();
    let stroked_mixed = PathStroker::new()
        .stroke(&quad_then_line, &square_stroke, 1.0)
        .unwrap();

    let last_quad_end = |path: &PathBuf| -> Point {
        path.segments()
            .filter_map(|seg| match seg {
                Segment::QuadTo(_, p2) => Some(p2),
                _ => None,
            })
            .last()
            .expect("stroked quad contour must emit QuadTo segments")
    };
    assert_eq!(
        last_quad_end(&stroked_mixed),
        last_quad_end(&stroked_quad),
        "start square cap must not overwrite the reversed opening quad endpoint"
    );

    // Closed mixed quad+line contours in both orders must produce two finite closed rings.
    for reversed_order in [false, true] {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        if reversed_order {
            pb.line_to(40.0, 0.0);
            pb.quad_to(20.0, 30.0, 0.0, 0.0);
        } else {
            pb.quad_to(20.0, 30.0, 40.0, 0.0);
            pb.line_to(0.0, 0.0);
        }
        pb.close();
        let closed = pb.finish().unwrap();
        let stroked = PathStroker::new().stroke(&closed, &square_stroke, 1.0).unwrap();
        let closes = stroked
            .segments()
            .filter(|s| matches!(s, Segment::Close))
            .count();
        assert_eq!(closes, 2, "closed mixed contour must emit outer and inner rings");
    }

    // Multi-subpath Cap::Square: move_to finishing the first subpath must use its real
    // prev_is_line / first_is_line flags rather than hardcoding false.
    let thin_square = Stroke {
        width: 4.0,
        cap: Cap::Square,
        ..Stroke::default()
    };
    let mut pb_single = PathBuilder::new();
    pb_single.move_to(0.0, 0.0);
    pb_single.line_to(20.0, 0.0);
    let single = pb_single.finish().unwrap();

    let mut pb_multi = PathBuilder::new();
    pb_multi.move_to(0.0, 0.0);
    pb_multi.line_to(20.0, 0.0);
    pb_multi.move_to(0.0, 20.0);
    pb_multi.line_to(20.0, 20.0);
    let multi = pb_multi.finish().unwrap();

    let single_segs: Vec<Segment> = PathStroker::new()
        .stroke(&single, &thin_square, 1.0)
        .unwrap()
        .segments()
        .collect();
    let multi_stroked = PathStroker::new().stroke(&multi, &thin_square, 1.0).unwrap();

    let mut contours: Vec<Vec<Segment>> = Vec::new();
    let mut cur: Vec<Segment> = Vec::new();
    for seg in multi_stroked.segments() {
        let is_close = matches!(seg, Segment::Close);
        cur.push(seg);
        if is_close {
            contours.push(std::mem::take(&mut cur));
        }
    }
    assert_eq!(contours.len(), 2, "expected two stroked subpaths");
    assert_eq!(
        contours[0], single_segs,
        "first subpath finished by move_to must match standalone Cap::Square stroke"
    );
    let shifted_single: Vec<Segment> = single_segs
        .into_iter()
        .map(|seg| match seg {
            Segment::MoveTo(p) => Segment::MoveTo(Point::new(p.x, p.y + 20.0)),
            Segment::LineTo(p) => Segment::LineTo(Point::new(p.x, p.y + 20.0)),
            other => other,
        })
        .collect();
    assert_eq!(
        contours[1], shifted_single,
        "second subpath must match standalone Cap::Square stroke translated by (0, 20)"
    );
}

#[test]
fn segments_iter_auto_close_terminates_on_non_finite_coords() {
    for raw in [
        PathBuf::from_raw_for_test(
            vec![Verb::Move, Verb::Close],
            vec![Point::new(f32::NAN, 0.0)],
        ),
        PathBuf::from_raw_for_test(
            vec![Verb::Move, Verb::Line, Verb::Close],
            vec![Point::new(0.0, 0.0), Point::new(f32::NAN, 1.0)],
        ),
        PathBuf::from_raw_for_test(
            vec![Verb::Move, Verb::Line, Verb::Close],
            vec![Point::new(f32::NAN, 0.0), Point::new(1.0, 2.0)],
        ),
        PathBuf::from_raw_for_test(
            vec![Verb::Move, Verb::Line, Verb::Close],
            vec![Point::new(f32::INFINITY, 0.0), Point::new(f32::NEG_INFINITY, 0.0)],
        ),
    ] {
        let mut iter = raw.segments();
        iter.set_auto_close(true);
        let segs: Vec<Segment> = iter.take(16).collect();
        assert_eq!(segs.len(), raw.verbs().len());
        assert!(matches!(segs.last(), Some(Segment::Close)));

        // Stroker also rejects paths containing non-finite points without looping.
        assert!(PathStroker::new().stroke(&raw, &Stroke::default(), 1.0).is_none());
    }
}

#[test]
fn stroker_guards_res_scale_width_and_miter_limit() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.cubic_to(10.0, 20.0, 20.0, -20.0, 30.0, 0.0);
    let curve = pb.finish().unwrap();
    let stroke = Stroke::new(2.0);
    let mut stroker = PathStroker::new();
    let mut out = PathBuf::new();

    for bad_scale in [0.0, -0.0, -1.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(!stroker.stroke_into(&curve, &stroke, bad_scale, &mut out));
        assert!(out.verbs().is_empty());
    }

    for bad_width in [
        0.0,
        -2.0,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        f32::from_bits(1),
        f32::from_bits(MAX_STROKE_WIDTH.to_bits() + 1),
        1e30,
        f32::MAX,
    ] {
        let s = Stroke::new(bad_width);
        assert!(!stroker.stroke_into(&curve, &s, 1.0, &mut out));
        assert!(out.verbs().is_empty());
    }
    let mut lpb = PathBuilder::new();
    lpb.move_to(0.0, 0.0);
    lpb.line_to(10.0, 0.0);
    let line = lpb.finish().unwrap();
    assert!(stroker.stroke_into(&line, &Stroke::new(MAX_STROKE_WIDTH), 1.0, &mut out));
    assert!(out.points().iter().all(|p| p.x.is_finite() && p.y.is_finite()));
    assert!(!stroker.stroke_into(&line, &Stroke::new(1e30), 1.0, &mut out));
    assert!(out.verbs().is_empty());

    // Extreme finite res_scale clamps to 1e-4..=1e4 without flatness explosion or panic.
    let clamped_hi = stroker.stroke(&curve, &stroke, 1e4).unwrap();
    assert_eq!(stroker.stroke(&curve, &stroke, 1e30).unwrap(), clamped_hi);
    let clamped_lo = stroker.stroke(&curve, &stroke, 1e-4).unwrap();
    assert_eq!(stroker.stroke(&curve, &stroke, 1e-30).unwrap(), clamped_lo);

    // Non-finite or <= 1.0 miter_limit falls back to bevel join cleanly.
    let mut vpb = PathBuilder::new();
    vpb.move_to(0.0, 0.0);
    vpb.line_to(20.0, 1.0);
    vpb.line_to(0.0, 2.0);
    let vee = vpb.finish().unwrap();
    let bevel = Stroke {
        width: 4.0,
        join: Join::Bevel,
        ..Stroke::default()
    };
    let expected = stroker.stroke(&vee, &bevel, 1.0).unwrap();
    for bad_ml in [f32::NAN, -1.0, 0.0, 0.5, 1.0, f32::INFINITY, f32::NEG_INFINITY] {
        let s = Stroke {
            width: 4.0,
            join: Join::Miter,
            miter_limit: bad_ml,
            ..Stroke::default()
        };
        assert_eq!(stroker.stroke(&vee, &s, 1.0).unwrap(), expected);
    }
}

#[test]
fn dash_rejects_negative_non_finite_zero_sum_and_bounds_offsets_and_repeats() {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(16.0, 0.0);
    let line = pb.finish().unwrap();

    let mut scratch = DashScratch::default();
    let mut budget = 1024usize;
    assert!(measure_contours(&line, 1.0, &mut budget, &mut scratch).is_some());

    let mut out = PathBuf::new();
    for bad_intervals in [
        &[0.0f32, 0.0][..],
        &[-1.0, 4.0][..],
        &[10.0, -5.0][..],
        &[f32::NAN, 4.0][..],
        &[f32::INFINITY, 4.0][..],
        &[f32::MAX, f32::MAX][..],
    ] {
        assert_eq!(
            emit_dashed(&mut scratch, bad_intervals, 0.0, 64, &mut out),
            EmitDashResult::Empty
        );
        assert!(out.verbs().is_empty());
    }

    for bad_offset in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(
            emit_dashed(&mut scratch, &[4.0, 4.0], bad_offset, 64, &mut out),
            EmitDashResult::Empty
        );
        assert!(out.verbs().is_empty());
    }

    // Huge finite offsets wrap cleanly via rem_euclid (including sub-ULP negative offset).
    for offset in [1e38f32, -1e38, -1e-20, 8.0, -8.0] {
        assert_eq!(
            emit_dashed(&mut scratch, &[4.0, 4.0], offset, 64, &mut out),
            EmitDashResult::Dashed
        );
        assert!(out.points().iter().all(|p| p.x.is_finite() && p.y.is_finite()));
    }

    // Huge repeat counts hit BudgetExceeded immediately even with usize::MAX caller cap.
    assert_eq!(
        emit_dashed(&mut scratch, &[1e-10, 1e-10], 0.0, usize::MAX, &mut out),
        EmitDashResult::BudgetExceeded
    );
    assert!(out.verbs().is_empty());

    // Extreme finite res_scale in measure_contours clamps cleanly and rejects non-finite/<=0.
    let mut cpb = PathBuilder::new();
    cpb.move_to(0.0, 0.0);
    cpb.cubic_to(10.0, 20.0, 20.0, -20.0, 30.0, 0.0);
    let curve = cpb.finish().unwrap();
    for bad_scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
        let mut b = 1024usize;
        assert!(measure_contours(&curve, bad_scale, &mut b, &mut scratch).is_none());
    }
    let (mut b_hi, mut b_huge) = (16_384usize, 16_384usize);
    let len_hi = measure_contours(&curve, 1e4, &mut b_hi, &mut scratch);
    assert!(len_hi.is_some());
    assert_eq!(len_hi, measure_contours(&curve, 1e30, &mut b_huge, &mut scratch));
}

#[test]
fn push_path_builder_updates_contour_state_and_ignores_empty() {
    let mut from_empty = PathBuilder::new();
    let mut open_src = PathBuilder::new();
    open_src.move_to(10.0, 20.0);
    open_src.line_to(30.0, 40.0);
    from_empty.push_path_builder(&open_src);
    assert_eq!(from_empty.last_move_to_index, 0);
    assert!(!from_empty.move_to_required);
    from_empty.line_to(50.0, 60.0);
    assert_eq!(from_empty.verbs, vec![Verb::Move, Verb::Line, Verb::Line]);

    let mut dst = PathBuilder::new();
    dst.move_to(1.0, 2.0);
    dst.line_to(3.0, 4.0);
    let mut closed_src = PathBuilder::new();
    closed_src.move_to(10.0, 20.0);
    closed_src.line_to(30.0, 40.0);
    closed_src.move_to(50.0, 60.0);
    closed_src.line_to(70.0, 80.0);
    closed_src.close();
    dst.push_path_builder(&closed_src);
    assert_eq!(dst.last_move_to_index, 4);
    assert!(dst.move_to_required);
    dst.line_to(90.0, 100.0);
    let path = dst.finish().unwrap();
    let segs: Vec<Segment> = path.segments().collect();
    assert_eq!(segs[segs.len() - 2], Segment::MoveTo(Point::new(50.0, 60.0)));
    assert_eq!(segs[segs.len() - 1], Segment::LineTo(Point::new(90.0, 100.0)));

    let mut keep = PathBuilder::new();
    keep.move_to(1.0, 2.0);
    keep.line_to(3.0, 4.0);
    keep.move_to(5.0, 6.0);
    keep.line_to(7.0, 8.0);
    keep.push_path_builder(&PathBuilder::new());
    assert_eq!(keep.last_move_to_index, 2);
    assert!(!keep.move_to_required);
    keep.close();
    keep.push_path_builder(&PathBuilder::new());
    assert_eq!(keep.last_move_to_index, 2);
    assert!(keep.move_to_required);
}

#[test]
fn huge_coordinate_curve_stroke_stays_bounded() {
    for mag in [1e6_f32, 1e9, 1e11] {
        let mut pb = PathBuilder::new();
        pb.move_to(0.0, 0.0);
        pb.quad_to(0.0, mag, mag, 0.0);
        let path = pb.finish().unwrap();
        let mut stroker = PathStroker::new();
        let mut out = PathBuf::new();
        let ok = stroker.stroke_into(&path, &Stroke::new(mag), 1.0, &mut out);
        assert!(stroker.heap_bytes() < 8 * 1024 * 1024, "mag={mag} heap={}", stroker.heap_bytes());
        if ok {
            assert!(out.verbs.len() <= super::stroker::MAX_STROKE_STEPS);
        } else {
            assert!(out.verbs.is_empty());
        }
    }
}
