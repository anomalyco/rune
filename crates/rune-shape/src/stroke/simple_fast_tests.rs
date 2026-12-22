use std::mem::size_of;
use std::ptr;

use super::super::ribbon::{stroke_scratch_bytes, with_stroke_scratch};
use super::super::{ExpandMode, expand_stroke_with_stats};
use super::{BndSeg, GridEntry, SimpleScratch, boundary_is_simple, traced_aa_boundary_is_simple};
use crate::{LineCap, LineJoin, StrokeStyle, clear_stroke_scratch, expand_stroke, trim_stroke_scratch};

fn assert_trace_empty(scratch: &SimpleScratch) {
    assert!(scratch.next_v.is_empty());
    assert!(scratch.in_seen.is_empty());
    assert!(scratch.visited.is_empty());
    assert!(scratch.rings.is_empty());
    assert!(scratch.ring_ranges.is_empty());
}

type TraceSnap = ([*const usize; 2], [*const bool; 2], *const (usize, usize), [usize; 5]);

fn assert_same_trace_alloc(a: TraceSnap, b: TraceSnap) {
    assert!(ptr::eq(a.0[0], b.0[0]) && ptr::eq(a.0[1], b.0[1]));
    assert!(ptr::eq(a.1[0], b.1[0]) && ptr::eq(a.1[1], b.1[1]));
    assert!(ptr::eq(a.2, b.2));
    assert_eq!(a.3, b.3);
}

fn trace_ptrs_and_caps(scratch: &SimpleScratch) -> TraceSnap {
    (
        [scratch.next_v.as_ptr(), scratch.rings.as_ptr()],
        [scratch.in_seen.as_ptr(), scratch.visited.as_ptr()],
        scratch.ring_ranges.as_ptr(),
        [
            scratch.next_v.capacity(),
            scratch.in_seen.capacity(),
            scratch.visited.capacity(),
            scratch.rings.capacity(),
            scratch.ring_ranges.capacity(),
        ],
    )
}

fn make_annulus(n: usize, r_outer: f32, r_inner: f32) -> (Vec<[f32; 2]>, Vec<([usize; 3], u32)>) {
    let mut verts = Vec::with_capacity(n * 2);
    for i in 0..n {
        let a = std::f32::consts::TAU * (i as f32) / (n as f32);
        verts.push([r_outer * a.cos(), r_outer * a.sin()]);
    }
    for i in 0..n {
        let a = std::f32::consts::TAU * (i as f32) / (n as f32);
        verts.push([r_inner * a.cos(), r_inner * a.sin()]);
    }
    let mut tris = Vec::with_capacity(n * 2);
    for k in 0..n {
        let kn = (k + 1) % n;
        let (o0, o1, i0, i1) = (k, kn, n + k, n + kn);
        tris.push(([o0, o1, i1], 0b001));
        tris.push(([o0, i1, i0], 0b010));
    }
    (verts, tris)
}

#[test]
fn traced_aa_boundary_reuses_all_five_pooled_buffers_without_realloc() {
    let mut scratch = SimpleScratch::new();
    assert_eq!(scratch.heap_bytes(), 0);

    let (verts, tris) = make_annulus(8, 20.0, 10.0);
    assert!(traced_aa_boundary_is_simple(&verts, &tris, &mut scratch));
    assert_trace_empty(&scratch);
    let first = trace_ptrs_and_caps(&scratch);
    assert!(first.3.iter().all(|&cap| cap > 0));

    // Repeated identical and smaller meshes reuse the exact same five allocations.
    assert!(traced_aa_boundary_is_simple(&verts, &tris, &mut scratch));
    assert_trace_empty(&scratch);
    assert_same_trace_alloc(first, trace_ptrs_and_caps(&scratch));

    let tri_verts = [[0.0_f32, 0.0], [10.0, 0.0], [0.0, 10.0]];
    let tri = [([0, 1, 2], 0b111)];
    assert!(traced_aa_boundary_is_simple(&tri_verts, &tri, &mut scratch));
    assert_trace_empty(&scratch);
    assert_same_trace_alloc(first, trace_ptrs_and_caps(&scratch));
}

#[test]
fn traced_aa_boundary_handles_grid_path_multi_loop_and_rejections() {
    let mut scratch = SimpleScratch::new();
    let mut direct_scratch = SimpleScratch::new();

    // Above DIRECT_PAIR_MAX_V (24) so the 2D spatial hash grid executes too.
    let (verts, tris) = make_annulus(32, 40.0, 20.0);
    let outer: Vec<usize> = (0..32).collect();
    let inner: Vec<usize> = (0..32).map(|k| 32 + (32 - k) % 32).collect();
    assert!(traced_aa_boundary_is_simple(&verts, &tris, &mut scratch));
    assert!(boundary_is_simple(&verts, &outer, &inner, &mut direct_scratch));
    assert_trace_empty(&scratch);

    // Mixed interior (unflagged) and AA edges forming a quad.
    let quad_v = [[0.0_f32, 0.0], [8.0, 0.0], [8.0, 8.0], [0.0, 8.0]];
    let quad_t = [([0, 1, 2], 0b011), ([0, 2, 3], 0b110), ([0, 1, 2], 0b000)];
    assert!(traced_aa_boundary_is_simple(&quad_v, &quad_t, &mut scratch));
    assert_trace_empty(&scratch);

    // Rejections across every early-exit path; none may leak stale scratch into the next call.
    assert!(!traced_aa_boundary_is_simple(&[], &[], &mut scratch));
    assert!(!traced_aa_boundary_is_simple(&quad_v, &[([0, 1, 2], 0b001)], &mut scratch));
    assert!(!traced_aa_boundary_is_simple(&quad_v, &[([0, 0, 1], 0b001)], &mut scratch));
    assert!(!traced_aa_boundary_is_simple(&quad_v, &[([0, 1, 2], 0b001), ([0, 2, 3], 0b001)], &mut scratch));
    assert!(!traced_aa_boundary_is_simple(&quad_v, &[([0, 2, 1], 0b001), ([1, 2, 3], 0b001)], &mut scratch));
    assert!(!traced_aa_boundary_is_simple(&quad_v, &[([0, 1, 2], 0b011), ([2, 3, 0], 0b001)], &mut scratch));
    assert!(!traced_aa_boundary_is_simple(&quad_v, &[([0, 1, 2], 0b001), ([1, 0, 2], 0b001), ([2, 3, 0], 0b001)], &mut scratch));

    // CW-only triangle, collinear zero-area triangle, and two disjoint CCW outer triangles.
    let cw_v = [[0.0_f32, 0.0], [0.0, 10.0], [10.0, 0.0]];
    assert!(!traced_aa_boundary_is_simple(&cw_v, &[([0, 1, 2], 0b111)], &mut scratch));
    let flat_v = [[0.0_f32, 0.0], [5.0, 0.0], [10.0, 0.0]];
    assert!(!traced_aa_boundary_is_simple(&flat_v, &[([0, 1, 2], 0b111)], &mut scratch));
    let two_ccw_v = [
        [0.0_f32, 0.0], [4.0, 0.0], [0.0, 4.0],
        [10.0, 0.0], [14.0, 0.0], [10.0, 4.0],
    ];
    let two_ccw_t = [([0, 1, 2], 0b111), ([3, 4, 5], 0b111)];
    assert!(!traced_aa_boundary_is_simple(&two_ccw_v, &two_ccw_t, &mut scratch));
    assert_trace_empty(&scratch);

    // Valid follow-up after every rejection succeeds cleanly.
    let ok_v = [[0.0_f32, 0.0], [10.0, 0.0], [0.0, 10.0]];
    assert!(traced_aa_boundary_is_simple(&ok_v, &[([0, 1, 2], 0b111)], &mut scratch));
    assert_trace_empty(&scratch);
}

#[test]
fn simple_scratch_heap_bytes_trim_and_clear_cover_all_nine_vecs() {
    let mut s = SimpleScratch::new();
    s.segs.reserve_exact(5);
    s.heads.reserve_exact(7);
    s.entries.reserve_exact(9);
    s.order.reserve_exact(11);
    s.next_v.reserve_exact(13);
    s.in_seen.reserve_exact(17);
    s.visited.reserve_exact(19);
    s.rings.reserve_exact(23);
    s.ring_ranges.reserve_exact(29);

    let expected = s.segs.capacity() * size_of::<BndSeg>()
        + (s.heads.capacity() + s.order.capacity()) * size_of::<u32>()
        + s.entries.capacity() * size_of::<GridEntry>()
        + (s.next_v.capacity() + s.rings.capacity()) * size_of::<usize>()
        + (s.in_seen.capacity() + s.visited.capacity()) * size_of::<bool>()
        + s.ring_ranges.capacity() * size_of::<(usize, usize)>();
    assert_eq!(s.heap_bytes(), expected);

    // Boundary retain: trimming at the exact highest trace capacity keeps all five trace Vecs.
    let before = trace_ptrs_and_caps(&s);
    let max_trace_cap = before.3.into_iter().max().unwrap_or(0);
    s.trim_retained(max_trace_cap);
    assert_same_trace_alloc(before, trace_ptrs_and_caps(&s));

    // Boundary drop: growing every trace Vec strictly past the limit releases all five.
    let limit = max_trace_cap;
    s.next_v.reserve_exact(limit + 1);
    s.in_seen.reserve_exact(limit + 1);
    s.visited.reserve_exact(limit + 1);
    s.rings.reserve_exact(limit + 1);
    s.ring_ranges.reserve_exact(limit + 1);
    s.trim_retained(limit);
    assert_eq!(trace_ptrs_and_caps(&s).3, [0; 5]);

    // Trimming at 0 and clear_all both release all nine Vecs to zero bytes.
    s.next_v.reserve_exact(8);
    s.trim_retained(0);
    assert_eq!(s.heap_bytes(), 0);

    s.segs.reserve_exact(4);
    s.next_v.reserve_exact(4);
    s.in_seen.reserve_exact(4);
    s.visited.reserve_exact(4);
    s.rings.reserve_exact(4);
    s.ring_ranges.reserve_exact(4);
    assert!(s.heap_bytes() > 0);
    s.clear_all();
    assert_eq!(s.heap_bytes(), 0);
    assert_eq!(trace_ptrs_and_caps(&s).3, [0; 5]);
    assert_eq!(s.segs.capacity(), 0);
    assert_eq!(s.heads.capacity(), 0);
    assert_eq!(s.entries.capacity(), 0);
    assert_eq!(s.order.capacity(), 0);
}

#[test]
fn stroke_scratch_reentrancy_and_hybrid_end_to_end_clear() {
    clear_stroke_scratch();
    assert_eq!(stroke_scratch_bytes(), 0);

    let tri_v = [[0.0_f32, 0.0], [10.0, 0.0], [0.0, 10.0]];
    let tri_t = [([0, 1, 2], 0b111)];
    with_stroke_scratch(|outer| {
        assert!(traced_aa_boundary_is_simple(&tri_v, &tri_t, &mut outer.ribbon.simple));
        let outer_snap = trace_ptrs_and_caps(&outer.ribbon.simple);
        // Nested entry falls back to a fresh temporary scratch without touching the outer slot.
        with_stroke_scratch(|inner| {
            assert_eq!(inner.ribbon.simple.heap_bytes(), 0);
            assert!(traced_aa_boundary_is_simple(&tri_v, &tri_t, &mut inner.ribbon.simple));
            assert_trace_empty(&inner.ribbon.simple);
        });
        assert_eq!(trace_ptrs_and_caps(&outer.ribbon.simple).3, outer_snap.3);
    });

    for (cap, join, closed) in [
        (LineCap::Butt, LineJoin::Miter, false),
        (LineCap::Round, LineJoin::Round, false),
        (LineCap::Square, LineJoin::Bevel, true),
    ] {
        let style = StrokeStyle::new().with_cap(cap).with_join(join);
        let pts = [[0.0_f32, 0.0], [40.0, 0.0], [40.0, 30.0], [0.0, 30.0]];
        let (v, t) = expand_stroke(&pts, closed, 4.0, &style);
        assert!(!v.is_empty() && !t.is_empty());
    }

    // Exercise the actual hybrid path (>= MIN_HYBRID_SEGS = 16) with a localized radial spike
    // on a closed 1024-gon and verify both pool population and exact reuse on a repeat call.
    clear_stroke_scratch();
    let mut hybrid_pts: Vec<[f32; 2]> = (0..1024)
        .map(|i| {
            let ang = std::f32::consts::TAU * (i as f32) / 1024.0;
            [326.0 + 200.0 * ang.cos(), 344.0 + 200.0 * ang.sin()]
        })
        .collect();
    hybrid_pts[0][0] += 20.0;
    let miter = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
    let (hv, ht, hmode) = expand_stroke_with_stats(&hybrid_pts, true, 2.66, &miter);
    assert!(matches!(hmode, ExpandMode::Hybrid { .. }) && !hv.is_empty() && !ht.is_empty());
    let hybrid_snap = with_stroke_scratch(|s| {
        assert_trace_empty(&s.ribbon.simple);
        let snap = trace_ptrs_and_caps(&s.ribbon.simple);
        assert!(snap.3.iter().all(|&cap| cap > 0));
        snap
    });
    let (hv2, ht2, hmode2) = expand_stroke_with_stats(&hybrid_pts, true, 2.66, &miter);
    assert!(matches!(hmode2, ExpandMode::Hybrid { .. }) && hv2 == hv && ht2 == ht);
    with_stroke_scratch(|s| assert_same_trace_alloc(hybrid_snap, trace_ptrs_and_caps(&s.ribbon.simple)));

    // Degenerate zero-length polyline and empty polyline stay safe and rest-clearable.
    let style = StrokeStyle::new();
    let (ev, et) = expand_stroke(&[], false, 4.0, &style);
    assert!(ev.is_empty() && et.is_empty());
    let (zv, zt) = expand_stroke(&[[5.0, 5.0], [5.0, 5.0]], false, 4.0, &style);
    assert!(zv.is_empty() == zt.is_empty());

    trim_stroke_scratch();
    clear_stroke_scratch();
    assert_eq!(stroke_scratch_bytes(), 0);
}

#[cfg(panic = "unwind")]
#[test]
fn traced_aa_boundary_and_guard_recover_after_unwind() {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    let verts = [[0.0_f32, 0.0], [10.0, 0.0], [0.0, 10.0]];
    let bad_tris = [([0, 1, 2], 0b001), ([1, 99, 2], 0b001)];
    let ok_tris = [([0, 1, 2], 0b111)];

    let mut local = SimpleScratch::new();
    let res = catch_unwind(AssertUnwindSafe(|| {
        traced_aa_boundary_is_simple(&verts, &bad_tris, &mut local)
    }));
    assert!(res.is_err());
    assert!(traced_aa_boundary_is_simple(&verts, &ok_tris, &mut local));
    assert_trace_empty(&local);

    clear_stroke_scratch();
    let tls_res = catch_unwind(|| {
        with_stroke_scratch(|s| {
            s.ribbon.simple.next_v.reserve_exact(20_000);
            traced_aa_boundary_is_simple(&verts, &bad_tris, &mut s.ribbon.simple)
        })
    });
    assert!(tls_res.is_err());
    with_stroke_scratch(|s| {
        assert_eq!(s.ribbon.simple.next_v.capacity(), 0);
        assert_trace_empty(&s.ribbon.simple);
        assert!(traced_aa_boundary_is_simple(&verts, &ok_tris, &mut s.ribbon.simple));
    });
    clear_stroke_scratch();
    assert_eq!(stroke_scratch_bytes(), 0);
}
