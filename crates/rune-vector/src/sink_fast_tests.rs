use std::cell::Cell;
use std::ptr;

use rune_core::color::Color;
use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};
use rune_shape::{
    Area, FillRule, Gradient as ShapeGradient, LineCap, LineJoin, Op, Path, Shape, StrokeStyle,
    Subpath, rounded_rect_points,
};

use super::scratch::{
    MAX_POOLED_RINGS, SINK_REST_EPOCH, SINK_SCRATCH, SinkScratchGuard, TRIM_POOLED_POINTS,
    TRIM_POOLED_RINGS, recycle_ring, release_sink_scratch, trim_sink_scratch,
};
use super::shape_sink::rounded_rect_points_into;
use super::{ResolvedPaint, ShapeSink, VectorMatteMode, VectorSink};
use crate::clip::{dist_sq, extract_convex_clip_into};
use crate::morph::MAX_POOLED_POINTS;
use crate::{Affine2, Transform2D, VectorClip, VectorGroup, VectorMatte, VectorScene, VectorShape};

fn ref_cross2(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f64 {
    (b[0] as f64 - a[0] as f64) * (c[1] as f64 - a[1] as f64) - (b[1] as f64 - a[1] as f64) * (c[0] as f64 - a[0] as f64)
}

fn ref_extract_convex_clip(path: &Path, xf: Affine2) -> Option<Vec<[f32; 2]>> {
    if !xf.is_finite() { return None; }
    let sub = path.subpaths.iter().find(|s| s.points.len() >= 3)?;
    let mut pts: Vec<[f32; 2]> = Vec::with_capacity(sub.points.len());
    for &p in &sub.points {
        let q = xf.transform_point(p);
        if !q[0].is_finite() || !q[1].is_finite() { return None; }
        if pts.last().is_none_or(|&prev| dist_sq(prev, q) > 1e-10) { pts.push(q); }
    }
    while pts.len() > 2 && dist_sq(pts[0], pts[pts.len() - 1]) <= 1e-10 { pts.pop(); }
    if pts.len() < 3 { return None; }
    let mut area2 = 0.0f64;
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        area2 += (a[0] as f64) * (b[1] as f64) - (b[0] as f64) * (a[1] as f64);
    }
    if !area2.is_finite() || area2.abs() <= 1e-6 { return None; }
    if area2 < 0.0 { pts.reverse(); }
    let n = pts.len();
    for i in 0..n {
        if ref_cross2(pts[i], pts[(i + 1) % n], pts[(i + 2) % n]) < -1e-3 { return None; }
    }
    Some(pts)
}

fn assert_pts_bit_exact(got: &[[f32; 2]], want: &[[f32; 2]], ctx: &str) {
    assert_eq!(got.len(), want.len(), "{ctx}: len");
    for (i, (&g, &w)) in got.iter().zip(want).enumerate() {
        assert_eq!((g[0].to_bits(), g[1].to_bits()), (w[0].to_bits(), w[1].to_bits()), "{ctx}: {i}");
    }
}

struct Parked {
    clips: *const Option<crate::clip::ClipRegion>,
    clip_a: *const [f32; 2], clip_b: *const [f32; 2],
    run_scratch: *const [f32; 2], rect_pts: *const [f32; 2],
    cap_clips: usize, cap_a: usize, cap_b: usize, cap_run: usize, cap_rect: usize,
    spare: Vec<*const [f32; 2]>,
}

fn parked_at(max_rings: usize, max_points: usize) -> Option<Parked> {
    SINK_SCRATCH.try_with(|cell| {
        let slot = cell.borrow();
        let s = slot.as_ref()?;
        let sp_len: usize = s.spare_rings.iter().map(Vec::len).sum();
        assert_eq!((s.clips.len(), s.clip_a.len(), s.clip_b.len(), s.run_scratch.len(), s.rect_pts.len(), sp_len), (0, 0, 0, 0, 0, 0));
        assert!(s.clips.capacity() <= max_rings && s.spare_rings.len() <= max_rings && s.spare_rings.capacity() <= max_rings);
        assert!(s.clip_a.capacity() <= max_points && s.clip_b.capacity() <= max_points && s.run_scratch.capacity() <= max_points && s.rect_pts.capacity() <= max_points);
        for ring in &s.spare_rings { assert!(ring.capacity() >= 1 && ring.capacity() <= max_points); }
        Some(Parked {
            clips: s.clips.as_ptr(), clip_a: s.clip_a.as_ptr(), clip_b: s.clip_b.as_ptr(),
            run_scratch: s.run_scratch.as_ptr(), rect_pts: s.rect_pts.as_ptr(),
            cap_clips: s.clips.capacity(), cap_a: s.clip_a.capacity(), cap_b: s.clip_b.capacity(),
            cap_run: s.run_scratch.capacity(), cap_rect: s.rect_pts.capacity(),
            spare: s.spare_rings.iter().map(Vec::as_ptr).collect(),
        })
    }).ok().flatten()
}

fn parked() -> Option<Parked> { parked_at(MAX_POOLED_RINGS, MAX_POOLED_POINTS) }
fn epoch() -> u64 { SINK_REST_EPOCH.try_with(Cell::get).expect("tls available") }
fn concave_l() -> Path { Path::new().polygon([[0.0, 0.0], [40.0, 0.0], [40.0, 10.0], [10.0, 10.0], [10.0, 40.0], [0.0, 40.0]]) }
fn square(x: f32, y: f32, w: f32, h: f32) -> Path { Path::new().polygon([[x, y], [x + w, y], [x + w, y + h], [x, y + h]]) }

fn draw_warm_body(sink: &mut ShapeSink<'_>) {
    sink.fill_rect([15.0, 15.0, 90.0, 50.0], [6.0, 8.0, 4.0, 10.0], true, ResolvedPaint::Solid(Color::WHITE), Affine2::rotate(0.25), 1.0);
    sink.fill_path(&square(0.0, 0.0, 60.0, 60.0), FillRule::NonZero, true, ResolvedPaint::Solid(Color::BLACK), Affine2::IDENTITY, 0.8);
    sink.stroke_path(&Path::new().move_to([0.0, 50.0]).line_to([120.0, 50.0]), 2.0, LineCap::Round, Color::WHITE, true, Affine2::IDENTITY, 1.0);
}

fn run_warm_frame(out: &mut Shape, with_view_box: bool) {
    let mut sink = if with_view_box { ShapeSink::new(out) } else { ShapeSink::without_view_box(out) };
    sink.begin_scene([160.0, 120.0]);
    sink.push_clip(&square(10.0, 10.0, 80.0, 80.0), FillRule::NonZero, Affine2::IDENTITY);
    draw_warm_body(&mut sink);
    sink.pop_clip();
    sink.end_scene();
}

#[test]
fn extract_convex_clip_into_matches_reference_and_recycles_on_reject() {
    let paths = [
        Path::new(),
        Path::new().move_to([0.0, 0.0]).line_to([10.0, 0.0]),
        square(0.0, 0.0, 20.0, 20.0),
        Path::new().polygon([[0.0, 0.0], [0.0, 20.0], [20.0, 0.0]]),
        Path::new().polygon([[0.0, 0.0], [0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 0.0]]),
        Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]]),
        Path::new().polygon([[0.0, 0.0], [1e-4, 0.0], [0.0, 1e-4]]),
        concave_l(),
        Path::new().polygon([[f32::NAN, 0.0], [10.0, 0.0], [0.0, 10.0]]),
        Path::new().polygon([[f32::INFINITY, 0.0], [10.0, 0.0], [0.0, 10.0]]),
        Path { subpaths: vec![
            Subpath { points: vec![[1.0, 1.0]], closed: false },
            Subpath { points: vec![[0.0, 0.0], [15.0, 2.0], [7.0, 14.0]], closed: true },
        ] },
    ];
    let xfs = [
        Affine2::IDENTITY, Affine2::translate(5.0, -3.0), Affine2::rotate(0.7),
        Affine2::scale(-2.0, 1.5), Affine2::scale(f32::NAN, 1.0), Affine2::translate(f32::INFINITY, 0.0),
    ];
    let mut spare = Vec::new();
    for (pi, p) in paths.iter().enumerate() {
        for (xi, &xf) in xfs.iter().enumerate() {
            match (extract_convex_clip_into(p, xf, &mut spare), ref_extract_convex_clip(p, xf)) {
                (Some(g), Some(w)) => { assert_pts_bit_exact(&g, &w, &format!("p{pi}/x{xi}")); recycle_ring(g, &mut spare); }
                (None, None) => {}
                (g, w) => panic!("p{pi}/x{xi}: got={g:?} want={w:?}"),
            }
        }
    }
    spare.clear();
    let seed = Vec::with_capacity(64);
    let seed_ptr = seed.as_ptr();
    spare.push(seed);
    for rejected in [
        concave_l(),
        Path::new().polygon([[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]]),
        Path::new().polygon([[f32::NAN, 0.0], [10.0, 0.0], [0.0, 10.0]]),
    ] {
        assert!(extract_convex_clip_into(&rejected, Affine2::IDENTITY, &mut spare).is_none());
        assert!(spare.len() == 1 && spare[0].is_empty() && ptr::eq(spare[0].as_ptr(), seed_ptr));
    }
    let ok = extract_convex_clip_into(&square(0.0, 0.0, 10.0, 10.0), Affine2::IDENTITY, &mut spare).expect("valid clip");
    assert!(ptr::eq(ok.as_ptr(), seed_ptr) && spare.is_empty());
}

#[test]
fn rounded_rect_points_into_matches_rune_shape_bit_exact() {
    let cases = [
        ([0.0, 0.0, 0.0, 10.0], [0.0; 4]), ([0.0, 0.0, 10.0, -1.0], [2.0; 4]),
        ([f32::NAN, 0.0, 10.0, 10.0], [0.0; 4]), ([0.0, 0.0, f32::INFINITY, 10.0], [4.0; 4]),
        ([3.0, -4.0, 40.0, 20.0], [0.0; 4]), ([3.0, -4.0, 40.0, 20.0], [-0.0, -5.0, f32::NAN, f32::INFINITY]),
        ([0.0, 0.0, 50.0, 30.0], [6.0; 4]), ([5.0, 7.0, 80.0, 40.0], [0.0, 12.0, 1e-5, 25.0]),
        ([0.0, 0.0, 20.0, 10.0], [100.0; 4]), ([0.0, 0.0, 10.0, 20.0], [8.0, 8.0, 2.0, 2.0]),
        ([-12.5, 4.25, 1000.0, 800.0], [400.0, 50.0, 300.0, 150.0]), ([0.0, 0.0, 50_000.0, 50_000.0], [20_000.0; 4]),
    ];
    let mut buf = vec![[999.0, -999.0]; 7];
    buf.reserve(512);
    let buf_ptr = buf.as_ptr();
    for (i, &(rect, radii)) in cases.iter().enumerate() {
        rounded_rect_points_into(rect, radii, &mut buf);
        assert_pts_bit_exact(&buf, &rounded_rect_points(rect, radii), &format!("case {i}"));
    }
    assert!(ptr::eq(buf.as_ptr(), buf_ptr));
}

#[test]
fn shape_sink_parity_and_100_consecutive_frames() {
    let outer_clip = square(5.0, 5.0, 150.0, 120.0);
    let diamond = Path::new().polygon([[80.0, 10.0], [140.0, 65.0], [80.0, 120.0], [20.0, 65.0]]);
    let bad_clip = concave_l();
    let multi = square(10.0, 10.0, 100.0, 90.0).polygon([[30.0, 30.0], [70.0, 30.0], [70.0, 70.0], [30.0, 70.0]]);
    let area = Area::new(&multi, FillRule::EvenOdd);
    let open = Path::new().move_to([0.0, 65.0]).line_to([60.0, 20.0]).line_to([160.0, 65.0]);
    let grad = ShapeGradient::vertical(Color::WHITE, Color::BLACK);
    let styled = StrokeStyle::new().with_cap(LineCap::Square).with_join(LineJoin::Bevel).with_dash_array([6.0f32, 4.0]).with_dash_offset(1.5);
    let (rot, skew, flip) = (Affine2::rotate(0.45), Affine2::skew(0.2, -0.1), Affine2::scale(-1.0, 1.0));
    let translucent = Color { r: 0.2, g: 0.6, b: 0.9, a: 0.5 };

    let populate = |out: &mut Shape| {
        let mut sink = ShapeSink::new(out);
        sink.begin_scene([200.0, 160.0]);
        sink.fill_rect([0.0, 0.0, 40.0, 20.0], [0.0; 4], true, ResolvedPaint::Solid(Color::WHITE), Affine2::IDENTITY, 1.0);
        sink.fill_rect([2.0, 2.0, 30.0, 15.0], [3.0; 4], true, ResolvedPaint::Gradient(grad.clone()), Affine2::translate(4.0, 5.0), 0.9);
        sink.fill_rect([10.0, 10.0, 30.0, 20.0], [0.0; 4], true, ResolvedPaint::Solid(translucent), rot, 1.0);
        sink.fill_rect([10.0, 10.0, 30.0, 20.0], [4.0, 2.0, 6.0, 0.0], true, ResolvedPaint::Gradient(grad.clone()), skew, 0.8);
        sink.fill_rect([10.0, 10.0, 30.0, 20.0], [2.0; 4], false, ResolvedPaint::Solid(Color::BLACK), flip, 1.0);
        sink.fill_rect([0.0, 0.0, 0.0, 10.0], [0.0; 4], true, ResolvedPaint::Solid(Color::WHITE), rot, 1.0);
        sink.fill_rect([f32::NAN, 0.0, 10.0, 10.0], [0.0; 4], true, ResolvedPaint::Solid(Color::WHITE), rot, 1.0);
        sink.fill_path(&Path::new(), FillRule::NonZero, true, ResolvedPaint::Solid(Color::WHITE), Affine2::IDENTITY, 1.0);
        sink.fill_path(&multi, FillRule::EvenOdd, true, ResolvedPaint::Solid(translucent), Affine2::IDENTITY, 1.0);
        sink.fill_area(&area, true, ResolvedPaint::Gradient(grad.clone()), Affine2::IDENTITY, 0.7);
        sink.stroke_path(&open, 2.0, LineCap::Butt, Color::WHITE, true, Affine2::IDENTITY, 1.0);
        sink.stroke_path_styled(&open, 2.5, &styled, Color::BLACK, true, Affine2::IDENTITY, 0.9);
        sink.push_clip(&outer_clip, FillRule::NonZero, Affine2::IDENTITY);
        sink.push_clip(&bad_clip, FillRule::NonZero, Affine2::IDENTITY);
        for (mode, path) in [
            (VectorMatteMode::Alpha, &diamond), (VectorMatteMode::AlphaInverted, &outer_clip),
            (VectorMatteMode::Luma, &outer_clip), (VectorMatteMode::LumaInverted, &outer_clip),
        ] { sink.push_matte(mode, path, FillRule::NonZero, Affine2::IDENTITY); }
        sink.fill_rect([0.0, 0.0, 200.0, 160.0], [0.0; 4], true, ResolvedPaint::Solid(Color::WHITE), Affine2::IDENTITY, 1.0);
        sink.fill_rect([25.0, 25.0, 110.0, 80.0], [10.0, 4.0, 14.0, 6.0], true, ResolvedPaint::Gradient(grad.clone()), rot, 1.0);
        sink.fill_rect([500.0, 500.0, 20.0, 20.0], [3.0; 4], true, ResolvedPaint::Solid(Color::WHITE), Affine2::IDENTITY, 1.0);
        sink.fill_path(&multi, FillRule::EvenOdd, true, ResolvedPaint::Solid(translucent), Affine2::IDENTITY, 0.6);
        sink.fill_area(&area, true, ResolvedPaint::Solid(Color::BLACK), Affine2::IDENTITY, 0.5);
        sink.stroke_path(&open, 1.5, LineCap::Round, Color::WHITE, true, Affine2::IDENTITY, 1.0);
        sink.stroke_path_styled(&multi, 2.0, &styled, Color::WHITE, false, Affine2::IDENTITY, 1.0);
        for _ in 0..4 { sink.pop_matte(); }
        for _ in 0..3 { sink.pop_clip(); }
        sink.pop_matte();
        assert!(!sink.shape().ops.is_empty());
        sink.end_scene();
    };

    release_sink_scratch();
    let mut baseline = Shape::new();
    populate(&mut baseline);
    let want_sharp: Vec<[f32; 2]> = rounded_rect_points([10.0, 10.0, 30.0, 20.0], [0.0; 4]).into_iter().map(|p| rot.transform_point(p)).collect();
    let want_round: Vec<[f32; 2]> = rounded_rect_points([10.0, 10.0, 30.0, 20.0], [4.0, 2.0, 6.0, 0.0]).into_iter().map(|p| skew.transform_point(p)).collect();
    match (&baseline.ops[2], &baseline.ops[3]) {
        (Op::Fill { points: a, .. }, Op::FillGradient { points: b, .. }) => {
            assert_pts_bit_exact(a, &want_sharp, "rot sharp");
            assert_pts_bit_exact(b, &want_round, "skew round");
        }
        other => panic!("unexpected ops[2..=3]: {other:?}"),
    }

    let mut frame = Shape::new();
    for i in 0..100 {
        if i == 33 { run_thread_trim_hooks(); } else if i == 66 { run_thread_rest_hooks(); }
        frame.clear();
        populate(&mut frame);
        assert_eq!((frame.view_box, frame.ops.as_slice(), frame.gradients()), (baseline.view_box, baseline.ops.as_slice(), baseline.gradients()), "frame {i}");
        assert_eq!(frame, baseline, "frame {i}");
    }

    let mut keep_vb = Shape::new();
    keep_vb.view_box = Some([77.0, 88.0]);
    run_warm_frame(&mut keep_vb, false);
    assert_eq!(keep_vb.view_box, Some([77.0, 88.0]));

    let scene = VectorScene::new(100.0, 100.0).group(
        VectorGroup::new()
            .transform(Transform2D::new().translated([4.0, 4.0]))
            .clip(VectorClip::new(square(0.0, 0.0, 80.0, 80.0)))
            .matte(VectorMatte::new(VectorMatteMode::Alpha, square(10.0, 10.0, 60.0, 60.0)))
            .shape(VectorShape::rounded_rect([0.0, 0.0, 90.0, 90.0], 8.0).fill_color(Color::WHITE)),
    );
    release_sink_scratch();
    let (want_scene, mut got_scene) = (scene.sample_shape(0.0), Shape::new());
    for _ in 0..5 { scene.sample_into(0.0, &mut got_scene); assert_eq!(got_scene, want_scene); }
    run_thread_rest_hooks();
}

#[test]
fn sink_scratch_lifecycle_reuse_caps_trim_rest_and_epochs() {
    release_sink_scratch();
    assert!(parked().is_none());
    let mut out = Shape::new();
    ShapeSink::new(&mut out).fill_rect([0.0, 0.0, 10.0, 10.0], [0.0; 4], true, ResolvedPaint::Solid(Color::WHITE), Affine2::IDENTITY, 1.0);
    assert!(parked().is_none());

    for _ in 0..2 { out.clear(); run_warm_frame(&mut out, true); }
    let s1 = parked().expect("warm 1");
    assert!(s1.cap_clips > 0 && s1.cap_a > 0 && s1.cap_b > 0 && s1.cap_run > 0 && s1.cap_rect > 0 && s1.spare.len() == 1);
    out.clear();
    run_warm_frame(&mut out, true);
    let s2 = parked().expect("warm 2");
    assert!(ptr::eq(s1.clips, s2.clips) && ptr::eq(s1.run_scratch, s2.run_scratch) && ptr::eq(s1.rect_pts, s2.rect_pts));
    assert!(s2.spare.len() == 1 && ptr::eq(s1.spare[0], s2.spare[0]));
    assert!((ptr::eq(s1.clip_a, s2.clip_a) && ptr::eq(s1.clip_b, s2.clip_b)) || (ptr::eq(s1.clip_a, s2.clip_b) && ptr::eq(s1.clip_b, s2.clip_a)));

    release_sink_scratch();
    {
        let mut sink = ShapeSink::new(&mut out);
        sink.push_clip(&square(0.0, 0.0, 20.0, 20.0), FillRule::NonZero, Affine2::IDENTITY);
        sink.push_matte(VectorMatteMode::Alpha, &square(2.0, 2.0, 10.0, 10.0), FillRule::NonZero, Affine2::IDENTITY);
        sink.push_clip(&concave_l(), FillRule::NonZero, Affine2::IDENTITY);
    }
    // Rejected concave clip recycles 1 ring immediately; guard drop recycles both valid rings.
    assert_eq!(parked().expect("unbalanced recycled").spare.len(), 3);
    assert!(!ShapeSink::new(&mut out).has_active_clip());

    let mut spare = Vec::new();
    recycle_ring(Vec::new(), &mut spare); recycle_ring(Vec::with_capacity(MAX_POOLED_POINTS + 1), &mut spare);
    assert!(spare.is_empty());
    for _ in 0..(MAX_POOLED_RINGS + 4) { recycle_ring(Vec::with_capacity(8), &mut spare); }
    assert_eq!(spare.len(), MAX_POOLED_RINGS);

    {
        let mut g = SinkScratchGuard::checkout();
        g.scratch.clips.reserve(64);
        for _ in 0..40 { g.scratch.clips.push(Some(crate::clip::ClipRegion::Convex(vec![[1.0, 2.0]; 2048]))); g.scratch.spare_rings.push(Vec::with_capacity(2048)); }
        g.scratch.clips.push(None); g.scratch.spare_rings.push(Vec::new());
        g.scratch.clip_a.reserve(2048); g.scratch.clip_b.reserve(2048);
        g.scratch.run_scratch.reserve(2048); g.scratch.rect_pts.reserve(2048);
    }
    drop(parked_at(MAX_POOLED_RINGS, MAX_POOLED_POINTS));
    let e0 = epoch(); run_thread_trim_hooks(); assert_eq!(epoch(), e0.wrapping_add(1));
    drop(parked_at(TRIM_POOLED_RINGS, TRIM_POOLED_POINTS));

    release_sink_scratch();
    { let mut g = SinkScratchGuard::checkout(); g.scratch.clip_a.reserve(16); g.scratch.spare_rings.push(Vec::with_capacity(16)); }
    let small_before = parked().expect("small before");
    run_thread_trim_hooks();
    let kept = parked_at(TRIM_POOLED_RINGS, TRIM_POOLED_POINTS).expect("small kept");
    assert!(kept.cap_a >= 16 && kept.spare.len() == 1 && ptr::eq(kept.clip_a, small_before.clip_a));

    for _ in 0..8 { out.clear(); run_warm_frame(&mut out, true); }
    let e1 = epoch(); run_thread_rest_hooks(); assert!(parked().is_none() && epoch() == e1.wrapping_add(1));

    for drop_a_first in [true, false] {
        release_sink_scratch();
        let mut a = SinkScratchGuard::checkout(); a.scratch.clip_a.reserve(64);
        run_thread_rest_hooks();
        let mut b = SinkScratchGuard::checkout(); b.scratch.clip_a.reserve(16);
        let bp = b.scratch.clip_a.as_ptr();
        if drop_a_first { drop(a); assert!(parked().is_none()); drop(b); } else { drop(b); drop(a); }
        assert!(ptr::eq(parked().expect("B kept").clip_a, bp));
    }
    let mut a = SinkScratchGuard::checkout(); a.scratch.clip_a.reserve(64);
    run_thread_trim_hooks(); drop(a); assert!(parked().is_none());
    run_thread_rest_hooks();
}

#[test]
fn sink_scratch_reentrancy_and_borrow_contention() {
    let run_inner = |out: &mut Shape| {
        let mut sb = ShapeSink::new(out);
        sb.push_clip(&square(0.0, 0.0, 30.0, 30.0), FillRule::NonZero, Affine2::IDENTITY);
        sb.fill_rect([0.0, 0.0, 50.0, 50.0], [2.0; 4], true, ResolvedPaint::Solid(Color::BLACK), Affine2::IDENTITY, 1.0);
        sb.pop_clip();
    };
    release_sink_scratch();
    let (mut ref_a, mut ref_b) = (Shape::new(), Shape::new());
    run_warm_frame(&mut ref_a, true);
    run_inner(&mut ref_b);
    release_sink_scratch();
    let (mut out_a, mut out_b) = (Shape::new(), Shape::new());
    let inner_ptr: *const [f32; 2];
    {
        let mut sa = ShapeSink::new(&mut out_a);
        sa.begin_scene([160.0, 120.0]);
        sa.push_clip(&square(10.0, 10.0, 80.0, 80.0), FillRule::NonZero, Affine2::IDENTITY);
        run_inner(&mut out_b);
        inner_ptr = parked().expect("inner parked").rect_pts;
        draw_warm_body(&mut sa);
        sa.pop_clip();
        sa.end_scene();
    }
    assert!(out_a == ref_a && out_b == ref_b && ptr::eq(parked().expect("keeps inner").rect_pts, inner_ptr));

    let contended = SINK_SCRATCH.try_with(|cell| {
        let held = cell.borrow();
        let mut got = Shape::new();
        run_warm_frame(&mut got, true);
        trim_sink_scratch();
        release_sink_scratch();
        drop(held);
        got
    }).expect("tls available");
    assert_eq!(contended, ref_a);
    run_thread_rest_hooks();
}

#[cfg(panic = "unwind")]
#[test]
fn sink_scratch_discards_on_unwind() {
    use std::panic::catch_unwind;
    release_sink_scratch();
    let mut out = Shape::new();
    run_warm_frame(&mut out, true);
    let res = catch_unwind(|| {
        let mut s = Shape::new();
        let mut sink = ShapeSink::new(&mut s);
        sink.push_clip(&square(0.0, 0.0, 20.0, 20.0), FillRule::NonZero, Affine2::IDENTITY);
        sink.fill_rect([0.0, 0.0, 15.0, 15.0], [2.0; 4], true, ResolvedPaint::Solid(Color::WHITE), Affine2::IDENTITY, 1.0);
        panic!("boom");
    });
    assert!(res.is_err() && parked().is_none());
    out.clear(); run_warm_frame(&mut out, true); assert!(parked().is_some());
    run_thread_rest_hooks();
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn sink_scratch_isolated_across_threads() {
    use std::thread;
    release_sink_scratch();
    let mut out = Shape::new();
    run_warm_frame(&mut out, true);
    let mp = parked().expect("main").rect_pts;
    thread::spawn(|| {
        assert!(parked().is_none());
        let mut w = Shape::new(); run_warm_frame(&mut w, true); assert!(parked().is_some());
        run_thread_rest_hooks(); assert!(parked().is_none());
    }).join().expect("worker");
    assert!(ptr::eq(parked().expect("main intact").rect_pts, mp));
    let mut moved = SinkScratchGuard::checkout();
    moved.scratch.clip_a.reserve(16);
    thread::spawn(move || { drop(moved); assert!(parked().is_none()); }).join().expect("unhooked worker");
    let mk = || thread::spawn(|| {
        assert_eq!(epoch(), 0);
        let mut g = SinkScratchGuard::checkout(); g.scratch.clip_a.reserve(64); g
    }).join().expect("origin worker");
    let (from_a1, from_a2) = (mk(), mk());
    thread::spawn(move || {
        drop(SinkScratchGuard::checkout());
        assert!(epoch() == 0 && parked().is_none());
        drop(from_a1); assert!(parked().is_none());
        { let mut g = SinkScratchGuard::checkout(); g.scratch.clip_a.reserve(16); }
        let bp = parked().expect("dest warm").clip_a;
        drop(from_a2); assert!(ptr::eq(parked().expect("dest kept").clip_a, bp));
    }).join().expect("registered worker");
    run_thread_rest_hooks();
}
