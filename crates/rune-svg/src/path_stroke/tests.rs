
#![allow(clippy::excessive_precision)]

use zeno::{Cap, Join, Point, Transform};

use super::conic::AutoConicToQuads;
use super::dash::{DashScratch, EmitDashResult, emit_dashed, measure_contours};
use super::geom::{
    NormalizedF32, SCALAR_ROOT_2_OVER_2, eval_cubic_pos_at, eval_cubic_tangent_at,
    find_cubic_max_curvature, set_point_length,
};
use super::{PathBuf, PathBuilder, PathStroker, Rect, Segment, Stroke, compute_resolution_scale};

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
