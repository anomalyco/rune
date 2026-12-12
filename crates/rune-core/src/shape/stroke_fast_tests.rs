use crate::shape::{LineCap, LineJoin, StrokeStyle, expand_stroke};

/// Exact half-open triangle ownership matching Rune's `KIND_TRIANGLE` shader (`owns`), so
/// points on shared interior diagonals or bridges are owned by exactly one triangle.
fn point_in_tri(p: [f32; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let owns = |u: [f32; 2], v: [f32; 2], w: [f32; 2]| {
        let swap = u[0] > v[0] || (u[0] == v[0] && u[1] > v[1]);
        let (lo, hi) = if swap { (v, u) } else { (u, v) };
        let e = [hi[0] - lo[0], hi[1] - lo[1]];
        let side = e[0] * (w[1] - lo[1]) - e[1] * (w[0] - lo[0]);
        let val = e[0] * (p[1] - lo[1]) - e[1] * (p[0] - lo[0]);
        if side > 0.0 { val >= 0.0 } else { val < 0.0 }
    };
    owns(a, b, c) && owns(b, c, a) && owns(c, a, b)
}

fn hits_at(verts: &[[f32; 2]], tris: &[([usize; 3], u32)], p: [f32; 2]) -> usize {
    tris.iter()
        .filter(|([a, b, c], _)| point_in_tri(p, verts[*a], verts[*b], verts[*c]))
        .count()
}

fn assert_all_finite(verts: &[[f32; 2]]) {
    assert!(
        verts.iter().all(|p| p[0].is_finite() && p[1].is_finite()),
        "non-finite output vertex"
    );
}

#[test]
fn large_1024_segment_open_and_closed_polylines_expand_in_linear_tri_count_without_overlap() {
    let open_wave: Vec<[f32; 2]> = (0..=1024)
        .map(|i| {
            let t = i as f32;
            [t * 2.5, 40.0 + (t * 0.04).sin() * 24.0]
        })
        .collect();
    let closed_loop: Vec<[f32; 2]> = (0..1024)
        .map(|i| {
            let ang = std::f32::consts::TAU * (i as f32) / 1024.0;
            let r = 320.0 + (ang * 5.0).sin() * 18.0;
            [400.0 + r * ang.cos(), 400.0 + r * ang.sin()]
        })
        .collect();

    for cap in [LineCap::Butt, LineCap::Round, LineCap::Square] {
        for join in [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel] {
            let style = StrokeStyle::new().with_cap(cap).with_join(join);

            let (ov, ot, open_direct) = super::expand_stroke_with_mode(&open_wave, false, 3.0, &style);
            assert!(
                open_direct,
                "open 1024-seg {cap:?}/{join:?} must take the direct ribbon fast path"
            );
            assert_all_finite(&ov);
            assert!(!ot.is_empty(), "open 1024-seg {cap:?}/{join:?} must emit triangles");
            assert!(
                ot.len() <= 6 * 1024 + 128,
                "open 1024-seg {cap:?}/{join:?} triangle count must stay O(N), got {}",
                ot.len()
            );
            for &([a, b, c], _) in &ot {
                assert!(a < ov.len() && b < ov.len() && c < ov.len());
            }
            for idx in [1usize, 128, 512, 896, 1023] {
                let p = open_wave[idx];
                assert_eq!(
                    hits_at(&ov, &ot, p),
                    1,
                    "open 1024-seg {cap:?}/{join:?} joint {idx} must be covered exactly once"
                );
            }

            let (cv, ct, closed_direct) = super::expand_stroke_with_mode(&closed_loop, true, 3.0, &style);
            assert!(
                closed_direct,
                "closed 1024-seg {cap:?}/{join:?} must take the direct ribbon fast path"
            );
            assert_all_finite(&cv);
            assert!(!ct.is_empty(), "closed 1024-seg {cap:?}/{join:?} must emit triangles");
            assert!(
                ct.len() <= 6 * 1024 + 128,
                "closed 1024-seg {cap:?}/{join:?} triangle count must stay O(N), got {}",
                ct.len()
            );
            for idx in [0usize, 256, 512, 768] {
                assert_eq!(
                    hits_at(&cv, &ct, closed_loop[idx]),
                    1,
                    "closed 1024-seg {cap:?}/{join:?} joint {idx} must be covered exactly once"
                );
            }
            // Center of the large closed loop must remain unfilled (interior hole).
            assert_eq!(hits_at(&cv, &ct, [400.0, 400.0]), 0);
        }
    }
}

#[test]
fn large_self_crossing_hairpin_and_coincident_polylines_never_double_cover() {
    // 1024-segment figure-8 self-crossing loop exercises planar arrangement Y-sweep fallback.
    let fig8: Vec<[f32; 2]> = (0..1024)
        .map(|i| {
            let t = std::f32::consts::TAU * (i as f32) / 1024.0;
            [200.0 + 140.0 * t.sin(), 200.0 + 70.0 * (2.0 * t).sin()]
        })
        .collect();
    let round = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
    let (fv, ft, fig8_mode) = super::expand_stroke_with_stats(&fig8, true, 4.0, &round);
    assert_eq!(
        fig8_mode,
        super::ExpandMode::Planar,
        "self-crossing figure-8 must fail closed to Planar (excluding both Direct and Hybrid)"
    );
    assert_all_finite(&fv);
    assert!(!ft.is_empty());
    // Exact center crossing (200, 200) must be covered at most once (zero double-blending).
    assert_eq!(hits_at(&fv, &ft, [200.0, 200.0]), 1);
    assert_eq!(hits_at(&fv, &ft, fig8[128]), 1);
    assert_eq!(hits_at(&fv, &ft, fig8[640]), 1);

    // Tight self-overlapping hairpin zigzag (legs spaced ~4 px apart vs 6 px stroke width)
    // plus repeated coincident points.
    let mut zigzag = Vec::new();
    for i in 0..32 {
        let x = i as f32 * 2.0;
        let y = if i % 2 == 0 { 0.0 } else { 18.0 };
        zigzag.push([x, y]);
        if i % 5 == 0 {
            zigzag.push([x, y]);
        }
    }
    let (zv, zt, zigzag_mode) = super::expand_stroke_with_stats(&zigzag, false, 6.0, &round);
    assert_eq!(
        zigzag_mode,
        super::ExpandMode::Planar,
        "self-overlapping hairpin zigzag must fail closed to Planar"
    );
    assert_all_finite(&zv);
    assert!(!zt.is_empty());
    for probe in [[4.0, 9.0], [16.0, 9.0], [32.0, 9.0], [56.0, 9.0]] {
        assert!(hits_at(&zv, &zt, probe) <= 1, "hairpin zigzag double-coverage at {probe:?}");
    }
}

#[test]
fn dashed_1024_segment_polyline_and_expand_stroke_into_buffer_reuse_match() {
    let pts: Vec<[f32; 2]> = (0..=1024)
        .map(|i| [i as f32 * 3.0, 30.0 + ((i as f32) * 0.05).sin() * 14.0])
        .collect();
    let dashed = StrokeStyle::new()
        .with_cap(LineCap::Square)
        .with_join(LineJoin::Bevel)
        .with_dash_array([12.0, 8.0])
        .with_dash_offset(3.0);
    let (v1, t1, dashed_direct) = super::expand_stroke_with_mode(&pts, false, 3.0, &dashed);
    assert!(dashed_direct, "disjoint 1024-seg dashed wave must take the direct ribbon fast path");
    assert_all_finite(&v1);
    assert!(!t1.is_empty());

    let mut reuse_v = Vec::new();
    let mut reuse_t = Vec::new();
    for _ in 0..3 {
        crate::shape::expand_stroke_into(&pts, false, 3.0, &dashed, &mut reuse_v, &mut reuse_t);
        assert_eq!(reuse_v, v1);
        assert_eq!(reuse_t, t1);
    }
}

/// Exact `f64` half-open triangle ownership for probing large-coordinate meshes without `f32`
/// probe-rounding artifacts.
fn point_in_tri_f64(p: [f64; 2], a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> bool {
    let to64 = |v: [f32; 2]| [f64::from(v[0]), f64::from(v[1])];
    let (a, b, c) = (to64(a), to64(b), to64(c));
    let owns = |u: [f64; 2], v: [f64; 2], w: [f64; 2]| {
        let swap = u[0] > v[0] || (u[0] == v[0] && u[1] > v[1]);
        let (lo, hi) = if swap { (v, u) } else { (u, v) };
        let e = [hi[0] - lo[0], hi[1] - lo[1]];
        let side = e[0] * (w[1] - lo[1]) - e[1] * (w[0] - lo[0]);
        let val = e[0] * (p[1] - lo[1]) - e[1] * (p[0] - lo[0]);
        if side > 0.0 { val >= 0.0 } else { val < 0.0 }
    };
    owns(a, b, c) && owns(b, c, a) && owns(c, a, b)
}

#[test]
fn large_coordinate_post_anchor_f32_rounding_never_flips_or_overlaps_triangles() {
    // Near 2^23 (ULP = 1.0 in f32), adding anchor back to local f32 vertices rounds vertices to
    // integers and can flip a narrow local triangle unless validated on final world f32 coords.
    let p = [8_388_624.0f32, 8_388_624.0f32];
    let pts = [[p[0] - 2.0, p[1] - 4.0], p, [p[0] - 4.0, p[1] - 3.0]];
    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel);
    let (verts, tris, used_direct) = super::expand_stroke_with_mode(&pts, false, 2.0, &style);
    assert!(!used_direct, "post-anchor flipped ribbon must fail closed to verified fallback");
    assert_all_finite(&verts);
    assert!(!tris.is_empty());

    for &([a, b, c], _) in &tris {
        let a2 = super::tri_area2_f64(verts[a], verts[b], verts[c]);
        assert!(
            a2.is_finite() && a2 > 0.0,
            "emitted triangle ({a},{b},{c}) has non-positive final f32 area2={a2}"
        );
    }

    let mut covered_samples = 0usize;
    let base = [f64::from(p[0]) - 2.0, f64::from(p[1]) - 2.0];
    for iy in -24..=24 {
        for ix in -24..=24 {
            let probe = [base[0] + f64::from(ix) * 0.25, base[1] + f64::from(iy) * 0.25];
            let hits = tris
                .iter()
                .filter(|([a, b, c], _)| point_in_tri_f64(probe, verts[*a], verts[*b], verts[*c]))
                .count();
            assert!(
                hits <= 1,
                "overlapping triangles ({hits} hits) at {probe:?} after post-anchor f32 rounding"
            );
            if hits == 1 {
                covered_samples += 1;
            }
        }
    }
    assert!(covered_samples > 0, "stroke must cover interior samples around P");
}

#[test]
fn serpentine_parallel_runs_verify_in_linear_work_on_direct_path() {
    // 64 parallel horizontal runs of 400 px spaced 8 px apart: worst-case overlapping X-intervals
    // for a 1D X-sweep, cleanly linear on the 2D uniform spatial grid.
    let mut pts = Vec::with_capacity(128);
    for row in 0..64 {
        let y = (row as f32) * 8.0;
        if row % 2 == 0 {
            pts.push([0.0, y]);
            pts.push([400.0, y]);
        } else {
            pts.push([400.0, y]);
            pts.push([0.0, y]);
        }
    }
    for join in [LineJoin::Miter, LineJoin::Bevel, LineJoin::Round] {
        let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(join);
        let (v, t, used_direct) = super::expand_stroke_with_mode(&pts, false, 2.0, &style);
        assert!(used_direct, "serpentine {join:?} must take direct ribbon path via 2D spatial grid");
        assert_all_finite(&v);
        assert!(!t.is_empty());
        assert_eq!(hits_at(&v, &t, [200.0, 0.0]), 1);
        assert_eq!(hits_at(&v, &t, [200.0, 248.0]), 1);
        assert_eq!(hits_at(&v, &t, [200.0, 4.0]), 0, "gap between serpentine rows must stay unfilled");
    }
}

#[test]
fn axis_aligned_square_cap_segment_matches_legacy_quad_diagonal_and_aa_masks() {
    let pts = [[3.25f32, 3.25], [9.25, 3.25]];
    let style = StrokeStyle::new().with_cap(LineCap::Square).with_join(LineJoin::Miter);
    let (v, t, used_direct) = super::expand_stroke_with_mode(&pts, false, 2.0, &style);
    assert!(used_direct, "single axis-aligned square-cap segment must use direct ribbon");
    assert_eq!(t.len(), 2);

    // Must match triangulate::try_triangulate_strictly_convex diagonal l0 <-> r1:
    // tri 0 = (l0, r0, r1) with AA mask 0b011; tri 1 = (r1, l1, l0) with AA mask 0b011.
    let (r0, r1, l1, l0) = ([2.25f32, 2.25], [10.25, 2.25], [10.25, 4.25], [2.25, 4.25]);
    assert_eq!([v[t[0].0[0]], v[t[0].0[1]], v[t[0].0[2]]], [l0, r0, r1]);
    assert_eq!(t[0].1, 0b011, "first quad triangle must flag start-cap and right boundary edges");
    assert_eq!([v[t[1].0[0]], v[t[1].0[1]], v[t[1].0[2]]], [r1, l1, l0]);
    assert_eq!(t[1].1, 0b011, "second quad triangle must flag end-cap and left boundary edges");
}

#[test]
fn large_coordinate_dashed_f32_ulp_rounding_never_double_covers() {
    // At 2^23 (f32 ULP = 1.0 px), two parallel dashes separated by 0.4 px in f64 can shift into
    // overlapping polygons after final world-f32 rounding even while every local triangle keeps
    // strictly positive area. ULP-padded dash clustering + snapped-world re-triangulation must
    // resolve the overlap with zero double-coverage.
    let p = [8_388_624.0f32, 8_388_624.0f32];
    let pts = [
        p,
        [p[0] + 15.0, p[1] + 20.0],
        [p[0] + 15.0, p[1] + 24.0],
        [p[0], p[1] + 4.0],
    ];
    let style = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Bevel)
        .with_dash_array([25.0, 4.0]);
    let (verts, tris) = expand_stroke(&pts, false, 2.0, &style);
    assert_all_finite(&verts);
    assert!(!tris.is_empty(), "large-coordinate dashed stroke must emit triangles");

    for &([a, b, c], _) in &tris {
        let a2 = super::tri_area2_f64(verts[a], verts[b], verts[c]);
        assert!(
            a2.is_finite() && a2 > 0.0,
            "emitted dashed triangle ({a},{b},{c}) has non-positive final f32 area2={a2}"
        );
    }

    let exact_probe = [f64::from(p[0]) + 5.5, f64::from(p[1]) + 9.5];
    let exact_hits = tris
        .iter()
        .filter(|([a, b, c], _)| point_in_tri_f64(exact_probe, verts[*a], verts[*b], verts[*c]))
        .count();
    assert!(
        exact_hits <= 1,
        "double-coverage ({exact_hits} hits) at counterexample probe P+(5.5, 9.5)"
    );

    let mut covered_samples = 0usize;
    for iy in -24..=24 {
        for ix in -24..=24 {
            let probe = [
                exact_probe[0] + f64::from(ix) * 0.25,
                exact_probe[1] + f64::from(iy) * 0.25,
            ];
            let hits = tris
                .iter()
                .filter(|([a, b, c], _)| point_in_tri_f64(probe, verts[*a], verts[*b], verts[*c]))
                .count();
            assert!(
                hits <= 1,
                "overlapping dashed triangles ({hits} hits) at {probe:?} near P+(5.5, 9.5)"
            );
            if hits == 1 {
                covered_samples += 1;
            }
        }
    }
    assert!(covered_samples > 0, "dashed stroke must cover interior samples around P+(5.5, 9.5)");

    // Also verify ULP-padded dash clustering merges axis-aligned parallel dashes separated by less
    // than 2 * coord_ulp whose f32-snapped edges touch or overlap.
    let horiz = [p, [p[0] + 20.0, p[1]], [p[0] + 20.0, p[1] + 2.0], [p[0], p[1] + 2.0]];
    let horiz_style = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([20.0, 2.0]);
    let (hv, ht) = expand_stroke(&horiz, false, 1.9, &horiz_style);
    assert_all_finite(&hv);
    assert!(!ht.is_empty());
    for ix in 0..=40 {
        for iy in -4..=12 {
            let probe = [f64::from(p[0]) + f64::from(ix) * 0.5, f64::from(p[1]) + f64::from(iy) * 0.25];
            let hits = ht
                .iter()
                .filter(|([a, b, c], _)| point_in_tri_f64(probe, hv[*a], hv[*b], hv[*c]))
                .count();
            assert!(hits <= 1, "parallel large-coord dashes overlapped ({hits} hits) at {probe:?}");
        }
    }
}

#[test]
fn collinear_midpoint_square_cap_collapses_to_exact_legacy_aa_coverage() {
    let pts_mid = [[3.25f32, 3.25], [6.25, 3.25], [9.25, 3.25]];
    let pts_ref = [[3.25f32, 3.25], [9.25, 3.25]];
    let style = StrokeStyle::new().with_cap(LineCap::Square).with_join(LineJoin::Miter);

    let (v, t, used_direct) = super::expand_stroke_with_mode(&pts_mid, false, 2.0, &style);
    let (v_ref, t_ref, ref_direct) = super::expand_stroke_with_mode(&pts_ref, false, 2.0, &style);
    assert!(used_direct, "collinear square-cap segment must use direct ribbon");
    assert!(ref_direct);
    assert_eq!(v, v_ref, "collinear midpoint must collapse to bit-exact vertices");
    assert_eq!(t, t_ref, "collinear midpoint must collapse to bit-exact triangles and AA masks");
    assert_eq!(t.len(), 2);

    // Exact KIND_TRIANGLE AA coverage at (9.5, 2.5): owned by tri 1 with hard diagonal, giving 1.0.
    let probe = [9.5f32, 2.5f32];
    let mut cov = 0.0f64;
    for &([a, b, c], mask) in &t {
        if !point_in_tri(probe, v[a], v[b], v[c]) {
            continue;
        }
        let mut min_d = f64::INFINITY;
        for (u, w, bit) in [(v[a], v[b], 0b001u32), (v[b], v[c], 0b010), (v[c], v[a], 0b100)] {
            if (mask & bit) == 0 {
                continue;
            }
            let (ex, ey) = (f64::from(w[0]) - f64::from(u[0]), f64::from(w[1]) - f64::from(u[1]));
            let len = ex.hypot(ey);
            let d = (ex * (f64::from(probe[1]) - f64::from(u[1]))
                - ey * (f64::from(probe[0]) - f64::from(u[0])))
                / len;
            min_d = min_d.min(d);
        }
        cov += (min_d + 0.5).clamp(0.0, 1.0);
    }
    assert!(
        (cov - 1.0).abs() <= 1e-6,
        "collapsed collinear square-cap stroke must match legacy AA coverage 1.0 at (9.5, 2.5), got {cov}"
    );

    // 180-degree reversals must NOT be collapsed.
    let reversal = [[0.0f32, 0.0], [10.0, 0.0], [0.0, 0.0]];
    let round_butt = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Round);
    let (rv, rt) = expand_stroke(&reversal, false, 4.0, &round_butt);
    assert_all_finite(&rv);
    assert_eq!(hits_at(&rv, &rt, [11.0, 0.0]), 1, "180-degree round reversal cap must be preserved");
}

#[test]
fn collinear_subdivisions_collapse_and_hit_direct_fast_path() {
    // 100 strictly collinear subdivisions packed into 0.1 px followed by a 1000 px run would
    // overflow a uniform 2D spatial grid bucket if uncollapsed; collapsing keeps the direct path.
    let mut pts: Vec<[f32; 2]> = (0..=100).map(|i| [(i as f32) * 0.001, 0.0]).collect();
    pts.push([1000.1, 0.0]);

    for cap in [LineCap::Butt, LineCap::Square, LineCap::Round] {
        let style = StrokeStyle::new().with_cap(cap).with_join(LineJoin::Miter);
        let (v, t, used_direct) = super::expand_stroke_with_mode(&pts, false, 2.0, &style);
        assert!(used_direct, "100 collinear subdivisions + 1000 px run ({cap:?}) must hit direct path");
        assert_all_finite(&v);
        if cap != LineCap::Round {
            assert_eq!(t.len(), 2, "all 100 collinear subdivisions ({cap:?}) must collapse into 1 quad");
        }
        assert_eq!(hits_at(&v, &t, [0.05, 0.0]), 1);
        assert_eq!(hits_at(&v, &t, [500.0, 0.0]), 1);
    }

    // With a trailing 90-degree corner, the collinear prefix still collapses while keeping the corner.
    let mut bent = pts;
    bent.push([1000.1, 50.0]);
    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel);
    let (bv, bt, bent_direct) = super::expand_stroke_with_mode(&bent, false, 2.0, &style);
    assert!(bent_direct, "100 collinear subdivisions + corner must stay on direct path");
    assert_all_finite(&bv);
    assert_eq!(bt.len(), 5, "two segments + one bevel wedge = 5 triangles after collapse");
    assert_eq!(hits_at(&bv, &bt, [1000.1, 25.0]), 1);
}

#[test]
fn moderate_coordinate_dashed_f32_rounding_never_double_covers() {
    // At P = (520, 520), f32 ULP is 2^-14 (~6.1e-5). Two parallel dashes separated by 2^-16 in f64
    // miss before rounding but shift into overlap once snapped to final world f32. Snapping
    // fallback contours to exact world f32 before `triangulate_compound` resolves the overlap at
    // every coordinate scale without relying on a ULP threshold.
    let p = [520.0f32, 520.0f32];
    let pts = [
        p,
        [p[0] + 3.0, p[1] + 4.0],
        [p[0] + 3.0, p[1] + 9.0],
        [p[0], p[1] + 5.0],
    ];
    let width = 3.0f32 - (1.0f32 / 65_536.0f32);
    let style = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_dash_array([5.0, 5.0]);
    let (verts, tris) = expand_stroke(&pts, false, width, &style);
    assert_all_finite(&verts);
    assert!(!tris.is_empty(), "moderate-coordinate dashed stroke must emit triangles");

    for &([a, b, c], _) in &tris {
        let a2 = super::tri_area2_f64(verts[a], verts[b], verts[c]);
        assert!(
            a2.is_finite() && a2 > 0.0,
            "emitted dashed triangle ({a},{b},{c}) has non-positive final f32 area2={a2}"
        );
    }

    let center = [f64::from(p[0]) + 1.5, f64::from(p[1]) + 4.5];
    let center_hits = tris
        .iter()
        .filter(|([a, b, c], _)| point_in_tri_f64(center, verts[*a], verts[*b], verts[*c]))
        .count();
    assert!(
        center_hits <= 1,
        "double-coverage ({center_hits} hits) at counterexample probe P+(1.5, 4.5)"
    );

    let mut covered_samples = 0usize;
    for iy in -24..=24 {
        for ix in -24..=24 {
            let probe = [
                center[0] + f64::from(ix) * 0.125,
                center[1] + f64::from(iy) * 0.125,
            ];
            let hits = tris
                .iter()
                .filter(|([a, b, c], _)| point_in_tri_f64(probe, verts[*a], verts[*b], verts[*c]))
                .count();
            assert!(
                hits <= 1,
                "overlapping dashed triangles ({hits} hits) at {probe:?} near P+(1.5, 4.5)"
            );
            if hits == 1 {
                covered_samples += 1;
            }
        }
    }
    for iy in -8..=8 {
        for ix in -8..=8 {
            let probe = [
                center[0] + f64::from(ix) * 1e-5,
                center[1] + f64::from(iy) * 1e-5,
            ];
            let hits = tris
                .iter()
                .filter(|([a, b, c], _)| point_in_tri_f64(probe, verts[*a], verts[*b], verts[*c]))
                .count();
            assert!(
                hits <= 1,
                "overlapping dashed triangles ({hits} hits) on fine seam grid at {probe:?}"
            );
        }
    }
    assert!(covered_samples > 0, "dashed stroke must cover interior samples around P+(1.5, 4.5)");
}

#[test]
fn closed_1024_miter_near_straight_and_displaced_anchor_avoid_full_planar_without_overlap() {
    let miter = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);

    // 1. Non-overlapping 1024-gon (near-straight 0.35° turns) with 1 anchor cleanly displaced:
    // stays 100% on the pure O(N) direct ribbon path with zero planar/triangulate_compound calls.
    let mut clean_drag: Vec<[f32; 2]> = (0..1024)
        .map(|i| {
            let ang = std::f32::consts::TAU * (i as f32) / 1024.0;
            [326.0 + 260.0 * ang.cos(), 344.0 + 260.0 * ang.sin()]
        })
        .collect();
    clean_drag[0][0] += 12.0;

    let (dv, dt, mode) = super::expand_stroke_with_stats(&clean_drag, true, 2.0, &miter);
    assert_eq!(
        mode,
        super::ExpandMode::Direct,
        "non-overlapping displaced 1024-gon with miter joins must stay on pure direct ribbon"
    );
    assert_all_finite(&dv);
    assert!(dt.len() <= 2 * 1024 + 64, "direct 1024-gon triangle count must stay O(N), got {}", dt.len());
    for &([a, b, c], _) in &dt {
        let a2 = super::tri_area2_f64(dv[a], dv[b], dv[c]);
        assert!(a2.is_finite() && a2 > 0.0, "non-positive direct triangle area2={a2}");
    }
    for idx in [0usize, 1, 2, 256, 512, 768, 1023] {
        assert_eq!(
            hits_at(&dv, &dt, clean_drag[idx]),
            1,
            "clean displaced 1024-gon anchor {idx} must be covered exactly once"
        );
    }
    assert_eq!(hits_at(&dv, &dt, [326.0, 344.0]), 0, "interior hole must stay unfilled");

    // 2. Tight single-anchor live drags on a 1024-gon (radial spike narrower than stroke width,
    // diagonal drag, and tangential drag): >94% of segments stay on the O(N) direct ribbon while
    // only the tiny local neighborhood around the dragged anchor runs planar.
    for (label, drag, width) in [
        ("radial_spike", [20.0f32, 0.0], 2.66f32),
        ("diagonal_drag", [40.0, 20.0], 2.66),
        ("tangential_drag", [0.0, 25.0], 2.66),
        ("inward_drag", [-24.0, 8.0], 2.66),
    ] {
        let mut pts: Vec<[f32; 2]> = (0..1024)
            .map(|i| {
                let ang = std::f32::consts::TAU * (i as f32) / 1024.0;
                [326.0 + 200.0 * ang.cos(), 344.0 + 200.0 * ang.sin()]
            })
            .collect();
        pts[0][0] += drag[0];
        pts[0][1] += drag[1];

        let (hv, ht, hmode) = super::expand_stroke_with_stats(&pts, true, width, &miter);
        match hmode {
            super::ExpandMode::Hybrid { direct_segs, patch_segs } => {
                assert!(
                    direct_segs >= 950 && patch_segs <= 74,
                    "{label}: expected localized hybrid patch, got direct={direct_segs}, patch={patch_segs}"
                );
            }
            other => panic!("{label}: expected Hybrid fast path, got {other:?}"),
        }
        assert_all_finite(&hv);
        assert!(!ht.is_empty());
        for &([a, b, c], _) in &ht {
            let a2 = super::tri_area2_f64(hv[a], hv[b], hv[c]);
            assert!(a2.is_finite() && a2 > 0.0, "{label}: non-positive hybrid triangle area2={a2}");
        }
        // Zero double-coverage in a dense neighborhood around the dragged anchor and cut seams.
        let mut covered = 0usize;
        for iy in -24..=24 {
            for ix in -24..=24 {
                let probe = [
                    f64::from(pts[0][0]) + f64::from(ix) * 0.5,
                    f64::from(pts[0][1]) + f64::from(iy) * 0.5,
                ];
                let hits = ht
                    .iter()
                    .filter(|([a, b, c], _)| point_in_tri_f64(probe, hv[*a], hv[*b], hv[*c]))
                    .count();
                assert!(hits <= 1, "{label}: double-coverage ({hits} hits) at {probe:?}");
                if hits == 1 {
                    covered += 1;
                }
            }
        }
        assert!(covered > 0, "{label}: dragged anchor neighborhood must be covered");
        for idx in [64usize, 256, 512, 768] {
            assert_eq!(
                hits_at(&hv, &ht, pts[idx]),
                1,
                "{label}: clean loop anchor {idx} must be covered exactly once"
            );
        }
        assert_eq!(hits_at(&hv, &ht, [326.0, 344.0]), 0, "{label}: loop center must stay unfilled");
    }

    // 3. Closed 1024-gon passed as open (`closed = false`) with closing duplicate point:
    // overlapping start/end caps stay isolated in a tiny local patch.
    let open_loop: Vec<[f32; 2]> = (0..=1024)
        .map(|i| {
            let ang = std::f32::consts::TAU * ((i % 1024) as f32) / 1024.0;
            [326.0 + 200.0 * ang.cos(), 344.0 + 200.0 * ang.sin()]
        })
        .collect();
    let (ov, ot, omode) = super::expand_stroke_with_stats(&open_loop, false, 2.0, &miter);
    match omode {
        super::ExpandMode::Hybrid { direct_segs, patch_segs } => {
            assert!(
                direct_segs >= 990 && patch_segs <= 34,
                "open loop with coincident endpoints should isolate cap overlap: direct={direct_segs}, patch={patch_segs}"
            );
        }
        other => panic!("open loop with coincident endpoints expected Hybrid, got {other:?}"),
    }
    assert_all_finite(&ov);
    assert!(hits_at(&ov, &ot, open_loop[0]) <= 1, "coincident cap seam must not double-cover");
    assert_eq!(
        hits_at(&ov, &ot, [open_loop[0][0] - 0.25, open_loop[0][1]]),
        1,
        "overlapping inner side of coincident cap seam must be covered exactly once"
    );
    assert_eq!(hits_at(&ov, &ot, open_loop[512]), 1);

    // 4. Dragging 1 anchor all the way across the opposite side genuinely self-intersects the far
    // loop edge and must fail closed to full planar arrangement with zero double-coverage.
    let mut crossed: Vec<[f32; 2]> = (0..1024)
        .map(|i| {
            let ang = std::f32::consts::TAU * (i as f32) / 1024.0;
            [326.0 + 200.0 * ang.cos(), 344.0 + 200.0 * ang.sin()]
        })
        .collect();
    crossed[0][0] -= 480.0;
    let (xv, xt, xmode) = super::expand_stroke_with_stats(&crossed, true, 2.66, &miter);
    assert_eq!(
        xmode,
        super::ExpandMode::Planar,
        "globally self-crossing dragged anchor must fail closed to Planar"
    );
    assert_all_finite(&xv);
    assert!(!xt.is_empty());
    // Sample along the far-side crossing (around x = 126, y = 344): zero double-coverage.
    for iy in -8..=8 {
        for ix in -8..=8 {
            let probe = [126.0 + f64::from(ix) * 0.5, 344.0 + f64::from(iy) * 0.5];
            let hits = xt
                .iter()
                .filter(|([a, b, c], _)| point_in_tri_f64(probe, xv[*a], xv[*b], xv[*c]))
                .count();
            assert!(hits <= 1, "globally self-crossing drag double-covered ({hits} hits) at {probe:?}");
        }
    }
}

#[test]
fn grazing_angle_65536_span_crossing_fails_closed_to_planar_without_double_cover() {
    // Direct predicate check: two 65536-span segments crossing at y = 0 with +/- 2^-26 endpoints
    // have |sin(angle)| < 1e-12 yet endpoints > 1e-9 away; orient2d must still flag the crossing.
    let eps_y = 2.0f64.powi(-26);
    assert!(super::simple::segments_touch_or_cross(
        [0.0, 0.0],
        [65_536.0, 0.0],
        [0.0, -eps_y],
        [65_536.0, eps_y],
    ));
    // Separated parallel horizontal and diagonal 65536-span segments stay provably disjoint.
    assert!(!super::simple::segments_touch_or_cross(
        [0.0, 0.0],
        [65_536.0, 0.0],
        [0.0, 2.0],
        [65_536.0, 2.0],
    ));
    assert!(!super::simple::segments_touch_or_cross(
        [0.0, 0.0],
        [65_536.0, 65_536.0],
        [1.0, -1.0],
        [65_537.0, 65_535.0],
    ));

    // End-to-end 65536-span stroke whose upper/lower ribbon boundary edges cross at a grazing
    // angle (y = 0 vs y in [-2^-26, +2^-25]): must fail closed to Planar with zero double-cover.
    let pts = [
        [0.0f32, -0.25],
        [65_536.0, -0.25],
        [65_536.0, 4.0],
        [65_520.0, 4.0],
        [65_520.0, 0.25f32.next_up()],
        [0.0, 0.25f32.next_down()],
    ];
    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel);
    let (verts, tris, mode) = super::expand_stroke_with_stats(&pts, false, 0.5, &style);
    assert_eq!(
        mode,
        super::ExpandMode::Planar,
        "grazing-angle 65536-span boundary crossing must fail closed to Planar"
    );
    assert_all_finite(&verts);
    assert!(!tris.is_empty());
    for &([a, b, c], _) in &tris {
        let a2 = super::tri_area2_f64(verts[a], verts[b], verts[c]);
        assert!(a2.is_finite() && a2 > 0.0, "non-positive triangle area2={a2}");
    }
    let mut covered = 0usize;
    for x in [1_000.0f64, 10_000.0, 21_840.0, 32_768.0, 50_000.0] {
        for y in [-0.25f64, -0.05, 0.0, 0.05, 0.25] {
            let hits = tris
                .iter()
                .filter(|([a, b, c], _)| point_in_tri_f64([x, y], verts[*a], verts[*b], verts[*c]))
                .count();
            assert!(hits <= 1, "grazing crossing double-covered ({hits} hits) at ({x}, {y})");
            if hits == 1 {
                covered += 1;
            }
        }
    }
    assert!(covered > 0, "grazing crossing stroke must cover interior samples");
}

#[test]
fn tight_overlapping_spiral_fails_closed_without_double_cover() {
    // 4-turn Archimedean spiral with 3 px pitch and 5 px stroke width: every turn overlaps its
    // neighbors and must fail closed to Planar with zero double-coverage anywhere.
    let pts: Vec<[f32; 2]> = (0..256)
        .map(|i| {
            let t = std::f32::consts::TAU * 4.0 * (i as f32) / 255.0;
            let r = 6.0 + 3.0 * (t / std::f32::consts::TAU);
            [100.0 + r * t.cos(), 100.0 + r * t.sin()]
        })
        .collect();
    let round = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
    let (verts, tris, mode) = super::expand_stroke_with_stats(&pts, false, 5.0, &round);
    assert_eq!(
        mode,
        super::ExpandMode::Planar,
        "tight overlapping spiral must fail closed to Planar"
    );
    assert_all_finite(&verts);
    assert!(!tris.is_empty());
    for &([a, b, c], _) in &tris {
        let a2 = super::tri_area2_f64(verts[a], verts[b], verts[c]);
        assert!(a2.is_finite() && a2 > 0.0, "non-positive spiral triangle area2={a2}");
    }
    let mut covered = 0usize;
    for iy in -22..=22 {
        for ix in -22..=22 {
            let probe = [100.0 + f64::from(ix), 100.0 + f64::from(iy)];
            let hits = tris
                .iter()
                .filter(|([a, b, c], _)| point_in_tri_f64(probe, verts[*a], verts[*b], verts[*c]))
                .count();
            assert!(hits <= 1, "tight spiral double-covered ({hits} hits) at {probe:?}");
            if hits == 1 {
                covered += 1;
            }
        }
    }
    assert!(covered > 0, "tight spiral must cover interior samples");
}

#[test]
fn stroke_scratch_trims_on_active_trim_and_clears_to_zero() {
    crate::shape::clear_stroke_scratch();
    assert_eq!(super::ribbon::stroke_scratch_bytes(), 0);

    let pts: Vec<[f32; 2]> = (0..=2048)
        .map(|i| {
            let t = i as f32;
            [4.0 + t * 0.75, 24.0 + (t * 0.04).sin() * 14.0]
        })
        .collect();
    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
    let (verts, tris) = expand_stroke(&pts, false, 4.0, &style);
    assert!(!verts.is_empty() && !tris.is_empty());

    let peak = super::ribbon::stroke_scratch_bytes();
    assert!(peak > 0, "expanding a 2048-segment miter stroke must populate TLS scratch");

    crate::shape::trim_stroke_scratch();
    let trimmed = super::ribbon::stroke_scratch_bytes();
    assert!(
        trimmed < peak,
        "active trim_stroke_scratch must shrink oversized TLS scratch (peak={peak}, trimmed={trimmed})"
    );

    crate::shape::clear_stroke_scratch();
    assert_eq!(
        super::ribbon::stroke_scratch_bytes(),
        0,
        "clear_stroke_scratch must release all TLS scratch buffers"
    );
}
