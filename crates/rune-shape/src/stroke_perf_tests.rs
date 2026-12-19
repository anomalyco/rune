use std::f32::consts::{PI, TAU};

use crate::{LineCap, LineJoin, StrokeStyle};

use super::{ExpandMode, expand_stroke_with_stats, tri_area2_f64};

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

fn hits_at_f64(verts: &[[f32; 2]], tris: &[([usize; 3], u32)], p: [f64; 2]) -> usize {
    tris.iter().filter(|([a, b, c], _)| point_in_tri_f64(p, verts[*a], verts[*b], verts[*c])).count()
}

fn assert_valid_mesh(label: &str, verts: &[[f32; 2]], tris: &[([usize; 3], u32)]) {
    assert!(!verts.is_empty() && !tris.is_empty(), "{label}: empty stroke mesh");
    assert!(verts.iter().all(|p| p[0].is_finite() && p[1].is_finite()), "{label}: non-finite vert");
    for &([a, b, c], _) in tris {
        assert!(a < verts.len() && b < verts.len() && c < verts.len(), "{label}: index OOB");
        let a2 = tri_area2_f64(verts[a], verts[b], verts[c]);
        assert!(a2.is_finite() && a2 > 0.0, "{label}: non-positive tri ({a},{b},{c}) area2={a2}");
    }
}

fn assert_grid_no_double_cover(
    label: &str,
    verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    center: [f64; 2],
    half_steps: i32,
    step: f64,
    require_covered: bool,
) {
    let r = f64::from(half_steps) * step + 1e-6;
    let (gx0, gx1, gy0, gy1) = (center[0] - r, center[0] + r, center[1] - r, center[1] + r);
    let local: Vec<([usize; 3], u32)> = tris
        .iter()
        .copied()
        .filter(|([a, b, c], _)| {
            let (pa, pb, pc) = (verts[*a], verts[*b], verts[*c]);
            let (x0, x1) = (pa[0].min(pb[0]).min(pc[0]), pa[0].max(pb[0]).max(pc[0]));
            let (y0, y1) = (pa[1].min(pb[1]).min(pc[1]), pa[1].max(pb[1]).max(pc[1]));
            f64::from(x1) >= gx0
                && f64::from(x0) <= gx1
                && f64::from(y1) >= gy0
                && f64::from(y0) <= gy1
        })
        .collect();
    let mut covered = 0usize;
    for iy in -half_steps..=half_steps {
        for ix in -half_steps..=half_steps {
            let p = [center[0] + f64::from(ix) * step, center[1] + f64::from(iy) * step];
            let hits = hits_at_f64(verts, &local, p);
            assert!(hits <= 1, "{label}: double-coverage ({hits} hits) at {p:?}");
            if hits == 1 {
                covered += 1;
            }
        }
    }
    if require_covered {
        assert!(covered > 0, "{label}: expected at least one covered probe near {center:?}");
    }
}

fn quantize_64(v: f32) -> f32 {
    (v * 64.0).round() / 64.0
}

/// Smooth closed curve with one dragged anchor, subdivided edges (like a flattened cubic Bézier),
/// and 1/64 px quantization matching `push_expanded_stroke`.
fn subdivided_drag_curve(n: usize, t: f32) -> Vec<[f32; 2]> {
    let r0 = 283.7f32;
    let mut anchors: Vec<[f32; 2]> = (0..n)
        .map(|i| {
            let a = TAU * (i as f32) / (n as f32);
            let r = if i == 0 { r0 } else { r0 * (0.92 + 0.06 * (a * 5.0).cos()) };
            [308.0 + r * a.cos(), 351.0 + r * a.sin()]
        })
        .collect();
    anchors[0][0] += 80.0 * t;
    anchors[0][1] -= 60.0 * t;

    let mut out: Vec<[f32; 2]> = Vec::new();
    for i in 0..n {
        let (a, b) = (anchors[i], anchors[(i + 1) % n]);
        let steps = (((a[0] - b[0]).hypot(a[1] - b[1]) / 2.0).ceil() as usize).clamp(1, 16);
        for s in 0..steps {
            let u = (s as f32) / (steps as f32);
            let p = [a[0] + (b[0] - a[0]) * u, a[1] + (b[1] - a[1]) * u];
            if out.last().is_none_or(|&q| (p[0] - q[0]).hypot(p[1] - q[1]) >= 1.5) {
                out.push(p);
            }
        }
    }
    out.into_iter().map(|[x, y]| [quantize_64(x * 2.0), quantize_64(y * 2.0)]).collect()
}

/// Serrated closed polygon with alternating radial teeth and optional single-anchor drag.
fn wavy_star(n: usize, drag: bool) -> Vec<[f32; 2]> {
    let mut pts: Vec<[f32; 2]> = (0..n)
        .map(|i| {
            let a = TAU * (i as f32) / (n as f32);
            let rad = 568.0 + if i == 0 { 42.5 } else if i % 2 == 0 { 34.0 } else { -34.0 };
            [560.0 + rad * a.cos(), 660.0 + rad * a.sin()]
        })
        .collect();
    if drag {
        pts[0][0] += 160.0;
        pts[0][1] -= 120.0;
    }
    pts
}

/// Smooth open polyline with a narrow pinched neck (4 px gap < 6 px width) and an R = 5 px (> hw)
/// rounded U-turn so every corner passes local miter classification (`failed_seg == None`).
fn smooth_rounded_hairpin() -> Vec<[f32; 2]> {
    let mut pts = Vec::with_capacity(484);
    for i in 0..200 {
        pts.push([(i as f32) * 2.0, -30.0 + ((i as f32) * 0.15).sin() * 2.0]);
    }
    for i in 1..=20 {
        let t = (i as f32) / 20.0;
        pts.push([398.0 + (i as f32) * 2.0, -30.0 + 28.0 * (0.5 - 0.5 * (t * PI).cos())]);
    }
    for i in 1..=15 {
        let t = (i as f32) / 15.0;
        pts.push([438.0 + (i as f32) * 2.0, -2.0 - 3.0 * (0.5 - 0.5 * (t * PI).cos())]);
    }
    for i in 1..16 {
        let a = -PI * 0.5 + PI * (i as f32) / 16.0;
        pts.push([468.0 + 5.0 * a.cos(), 5.0 * a.sin()]);
    }
    for i in 0..15 {
        let t = (i as f32) / 15.0;
        pts.push([468.0 - (i as f32) * 2.0, 5.0 - 3.0 * (0.5 - 0.5 * (t * PI).cos())]);
    }
    for i in 0..20 {
        let t = (i as f32) / 20.0;
        pts.push([438.0 - (i as f32) * 2.0, 2.0 + 28.0 * (0.5 - 0.5 * (t * PI).cos())]);
    }
    for i in 1..=200 {
        pts.push([398.0 - (i as f32) * 2.0, 30.0 + ((i as f32) * 0.15).sin() * 2.0]);
    }
    pts
}

#[test]
fn subdivided_single_anchor_drag_stays_on_hybrid_fast_path() {
    let pts = subdivided_drag_curve(1000, 0.40);
    for width in [2.4f32, 6.4] {
        for (cap, join) in [(LineCap::Round, LineJoin::Round), (LineCap::Butt, LineJoin::Miter)] {
            let label = format!("subdiv_drag w={width} {cap:?}/{join:?}");
            let style = StrokeStyle::new().with_cap(cap).with_join(join);
            let (verts, tris, mode) = expand_stroke_with_stats(&pts, true, width, &style);
            match mode {
                ExpandMode::Hybrid { direct_segs, patch_segs } => {
                    assert!(
                        direct_segs >= 850 && patch_segs <= 80,
                        "{label}: expected localized hybrid patch, got direct={direct_segs}, patch={patch_segs}"
                    );
                }
                other => panic!("{label}: expected Hybrid, got {other:?}"),
            }
            assert_valid_mesh(&label, &verts, &tris);
            let tip = [f64::from(pts[0][0]), f64::from(pts[0][1])];
            assert_grid_no_double_cover(&label, &verts, &tris, tip, 24, 0.5, true);
            let neck = [f64::from(pts[10][0]), f64::from(pts[10][1])];
            assert_grid_no_double_cover(&label, &verts, &tris, neck, 20, 0.5, true);
            let far = pts[pts.len() / 2];
            assert_eq!(hits_at_f64(&verts, &tris, [f64::from(far[0]), f64::from(far[1])]), 1);
            assert_eq!(hits_at_f64(&verts, &tris, [616.0, 702.0]), 0);
        }
    }
}

#[test]
fn long_diagonal_drag_on_1024_gon_stays_hybrid_without_overlap() {
    for (drag, extra_probe) in [([-80.0f32, 140.0], None), ([-40.0, 150.0], Some([500.0, 444.0]))] {
        let mut pts: Vec<[f32; 2]> = (0..1024)
            .map(|i| {
                let ang = TAU * (i as f32) / 1024.0;
                [326.0 + 200.0 * ang.cos(), 344.0 + 200.0 * ang.sin()]
            })
            .collect();
        pts[0][0] += drag[0];
        pts[0][1] += drag[1];

        for (cap, join) in [(LineCap::Butt, LineJoin::Miter), (LineCap::Round, LineJoin::Round)] {
            let label = format!("diag_drag {drag:?} {cap:?}/{join:?}");
            let style = StrokeStyle::new().with_cap(cap).with_join(join);
            let (verts, tris, mode) = expand_stroke_with_stats(&pts, true, 2.66, &style);
            match mode {
                ExpandMode::Hybrid { direct_segs, patch_segs } => {
                    assert!(
                        direct_segs >= 880 && patch_segs <= 128,
                        "{label}: expected localized hybrid patch, got direct={direct_segs}, patch={patch_segs}"
                    );
                }
                other => panic!("{label}: expected Hybrid, got {other:?}"),
            }
            assert_valid_mesh(&label, &verts, &tris);
            let tip = [f64::from(pts[0][0]), f64::from(pts[0][1])];
            assert_grid_no_double_cover(&label, &verts, &tris, tip, 24, 0.5, true);
            if let Some(cross_pt) = extra_probe {
                assert_grid_no_double_cover(&label, &verts, &tris, cross_pt, 20, 0.5, true);
            }
            let far = pts[512];
            assert_eq!(hits_at_f64(&verts, &tris, [f64::from(far[0]), f64::from(far[1])]), 1);
            assert_eq!(hits_at_f64(&verts, &tris, [326.0, 344.0]), 0);
        }
    }
}

#[test]
fn locally_rounded_narrow_hairpin_with_valid_corners_stays_hybrid() {
    let pts = smooth_rounded_hairpin();
    let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
    let (verts, tris, mode) = expand_stroke_with_stats(&pts, false, 6.0, &style);
    match mode {
        ExpandMode::Hybrid { direct_segs, patch_segs } => {
            assert!(
                direct_segs >= 350 && patch_segs <= 100,
                "rounded hairpin: expected localized hybrid patch, got direct={direct_segs}, patch={patch_segs}"
            );
        }
        other => panic!("rounded hairpin: expected Hybrid, got {other:?}"),
    }
    assert_valid_mesh("rounded_hairpin", &verts, &tris);
    assert_grid_no_double_cover("rounded_hairpin_pinch", &verts, &tris, [438.0, 0.0], 24, 0.5, true);
    assert_grid_no_double_cover("rounded_hairpin_bulb", &verts, &tris, [468.0, 0.0], 20, 0.5, true);
    for idx in [50usize, pts.len() - 50] {
        let p = pts[idx];
        assert_eq!(hits_at_f64(&verts, &tris, [f64::from(p[0]), f64::from(p[1])]), 1);
    }
}

#[test]
fn wavy_star_drag_expands_cleanly_without_double_coverage() {
    let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
    for (n, width, expect_planar) in [(500usize, 6.4f32, false), (500, 14.0, true), (1000, 6.4, true)]
    {
        let label = format!("wavy_star n={n} w={width}");
        let pts = wavy_star(n, true);
        let t0 = rune_core::time::now();
        let (verts, tris, mode) = expand_stroke_with_stats(&pts, true, width, &style);
        let elapsed = t0.elapsed().as_secs_f64();
        assert!(elapsed < 10.0, "{label}: exceeded generous debug budget ({elapsed:.2}s)");
        if expect_planar {
            assert_eq!(mode, ExpandMode::Planar, "{label}: expected Planar, got {mode:?}");
        } else {
            assert_ne!(mode, ExpandMode::Direct, "{label}: self-overlapping drag cannot be Direct");
        }
        assert_valid_mesh(&label, &verts, &tris);
        let tip = [f64::from(pts[0][0]), f64::from(pts[0][1])];
        assert_grid_no_double_cover(&label, &verts, &tris, tip, 16, 0.5, true);
        let crossed = [f64::from(pts[n - 3][0]), f64::from(pts[n - 3][1])];
        assert_grid_no_double_cover(&label, &verts, &tris, crossed, 16, 0.5, true);
        let far = [f64::from(pts[n / 2][0]), f64::from(pts[n / 2][1])];
        assert_grid_no_double_cover(&label, &verts, &tris, far, 12, 0.5, true);
        assert_eq!(hits_at_f64(&verts, &tris, [560.0, 660.0]), 0);
    }
}

#[test]
fn degenerate_overlapping_foldback_fails_closed_to_planar() {
    let pts: Vec<[f32; 2]> = (0..64).map(|i| [if i % 2 == 0 { 0.0 } else { 10.0 }, 0.0]).collect();
    let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);
    let (verts, tris, mode) = expand_stroke_with_stats(&pts, false, 4.0, &style);
    assert_eq!(mode, ExpandMode::Planar);
    assert_valid_mesh("foldback_64", &verts, &tris);
    assert_grid_no_double_cover("foldback_64", &verts, &tris, [5.0, 0.0], 16, 0.5, true);
}

#[test]
fn orthogonal_serpentines_charge_primary_sweep_budget_and_finish_cleanly() {
    let (rows, cols) = (200usize, 200usize);
    let mut pts = Vec::with_capacity((rows + cols) * 2 + 8);
    for r in 0..rows {
        let y = (r as f32) * 6.0;
        if r % 2 == 0 {
            pts.push([0.0, y]);
            pts.push([500.0, y]);
        } else {
            pts.push([500.0, y]);
            pts.push([0.0, y]);
        }
    }
    // Disjoint bridge with a single sub-half-width kink so direct ribbon delegates to hybrid.
    pts.extend_from_slice(&[
        [0.0, 1200.0],
        [500.0, 1200.0],
        [500.25, 1200.5],
        [501.0, 1200.0],
        [990.0, 1200.0],
        [990.0, 994.0],
        [1000.0, 994.0],
    ]);
    for c in 0..cols {
        let x = 1000.0 + (c as f32) * 6.0;
        if c % 2 == 0 {
            pts.push([x, 1000.0]);
            pts.push([x, 1500.0]);
        } else {
            pts.push([x, 1500.0]);
            pts.push([x, 1000.0]);
        }
    }
    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel);
    let t0 = rune_core::time::now();
    let (verts, tris, mode) = expand_stroke_with_stats(&pts, false, 2.0, &style);
    let elapsed = t0.elapsed().as_secs_f64();
    assert!(elapsed < 10.0, "orthogonal serpentines exceeded generous debug budget ({elapsed:.2}s)");
    assert_eq!(mode, ExpandMode::Planar, "orthogonal serpentines must hit sweep budget fail-closed");
    assert_valid_mesh("ortho_serpentines", &verts, &tris);
    assert_eq!(hits_at_f64(&verts, &tris, [250.0, 0.0]), 1);
    assert_eq!(hits_at_f64(&verts, &tris, [250.0, 3.0]), 0);
    assert_eq!(hits_at_f64(&verts, &tris, [1000.0, 1250.0]), 1);
    assert_eq!(hits_at_f64(&verts, &tris, [1003.0, 1250.0]), 0);
    assert_grid_no_double_cover("ortho_serpentines_kink", &verts, &tris, [500.0, 1200.0], 10, 0.25, true);
}

#[test]
fn open_endpoint_wrap_exceeding_single_patch_limit_fails_closed_to_planar() {
    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
    // (64, 959) on m=1024 has (64+1) + (1024-959) = 130 > 128 inclusive wrap segments (caught in
    // mark_overlapping_segments); (60, 963) has 122 <= 128 before margin expansion and > 128 after
    // expansion (caught by the merge_ends combined-run guard in hybrid.rs).
    for (src_idx, dst_idx) in [(64usize, 959usize), (60, 963)] {
        let mut pts: Vec<[f32; 2]> = (0..=1024)
            .map(|i| {
                let ang = TAU * ((i % 1024) as f32) / 1024.0;
                [326.0 + 200.0 * ang.cos(), 344.0 + 200.0 * ang.sin()]
            })
            .collect();
        let target = pts[dst_idx];
        pts[src_idx] = target;
        let (verts, tris, mode) = expand_stroke_with_stats(&pts, false, 2.0, &style);
        assert_eq!(
            mode,
            ExpandMode::Planar,
            "open wrap ({src_idx}, {dst_idx}) must fail closed to Planar"
        );
        assert_valid_mesh("open_wrap_limit", &verts, &tris);
        assert_grid_no_double_cover(
            "open_wrap_limit_cross",
            &verts,
            &tris,
            [f64::from(target[0]), f64::from(target[1])],
            12,
            0.5,
            true,
        );
    }
}
