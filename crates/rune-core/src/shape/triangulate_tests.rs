use std::f32::consts::TAU;

use super::*;
use crate::shape::rounded_rect_points;

/// Exact verbatim legacy ear-clipping reference used to verify bit-identical ordered triangles
/// and 3-bit boundary AA masks across every test fixture.
fn triangulate_legacy(points: &[[f32; 2]]) -> Vec<([usize; 3], u32)> {
    let n = points.len();
    if n < 3 {
        return Vec::new();
    }
    let area: f32 = (0..n)
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    let ccw = area > 0.0;
    let cross = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| {
        let v = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if ccw { v } else { -v }
    };
    let boundary = |i: usize, j: usize| (i + 1) % n == j || (j + 1) % n == i;
    let mask = |a: usize, b: usize, c: usize| {
        (boundary(a, b) as u32) | ((boundary(b, c) as u32) << 1) | ((boundary(c, a) as u32) << 2)
    };
    let mut ring: Vec<usize> = (0..n).collect();
    let mut out = Vec::with_capacity(n - 2);
    let mut misses = 0;
    let mut i = 0;
    while ring.len() > 3 {
        let m = ring.len();
        let (ia, ib, ic) = (ring[(i + m - 1) % m], ring[i % m], ring[(i + 1) % m]);
        let (a, b, c) = (points[ia], points[ib], points[ic]);
        let convex = cross(a, b, c) > 0.0;
        let empty = convex
            && ring.iter().all(|&k| {
                k == ia || k == ib || k == ic || {
                    let p = points[k];
                    !(cross(a, b, p) >= 0.0 && cross(b, c, p) >= 0.0 && cross(c, a, p) >= 0.0)
                }
            });
        if empty || (misses >= m && cross(a, b, c) == 0.0) {
            if empty {
                out.push(([ia, ib, ic], mask(ia, ib, ic)));
            }
            ring.remove(i % m);
            misses = 0;
            i %= ring.len();
        } else {
            misses += 1;
            if misses > 2 * m {
                for k in 1..ring.len() - 1 {
                    let (x, y, z) = (ring[0], ring[k], ring[k + 1]);
                    out.push(([x, y, z], mask(x, y, z)));
                }
                return out;
            }
            i = (i + 1) % m;
        }
    }
    let (a, b, c) = (ring[0], ring[1], ring[2]);
    out.push(([a, b, c], mask(a, b, c)));
    out
}

fn assert_identical_to_legacy(label: &str, points: &[[f32; 2]]) {
    let expected = triangulate_legacy(points);
    let actual = triangulate(points);
    assert_eq!(actual, expected, "{label}: triangle/mask sequence diverged from legacy");
}

fn convex_fast_path_accepts(points: &[[f32; 2]]) -> bool {
    let n = points.len();
    if n < 4 {
        return false;
    }
    let area: f32 = (0..n)
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % n]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum();
    if !area.is_finite() || area == 0.0 {
        return false;
    }
    let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
    for &p in points {
        if !p[0].is_finite() || !p[1].is_finite() {
            return false;
        }
        min_x = min_x.min(p[0]);
        max_x = max_x.max(p[0]);
        min_y = min_y.min(p[1]);
        max_y = max_y.max(p[1]);
    }
    let dx = f64::from(max_x) - f64::from(min_x);
    let dy = f64::from(max_y) - f64::from(min_y);
    try_triangulate_strictly_convex(points, area > 0.0, dx, dy).is_some()
}

struct Lcg(u64);

impl Lcg {
    fn next_f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 40) as f32) / ((1_u32 << 24) as f32)
    }
}

fn regular_polygon(n: usize, rx: f32, ry: f32, angle_offset: f32, center: [f32; 2]) -> Vec<[f32; 2]> {
    (0..n)
        .map(|i| {
            let theta = angle_offset + TAU * (i as f32) / (n as f32);
            [center[0] + rx * theta.cos(), center[1] + ry * theta.sin()]
        })
        .collect()
}

fn star_polygon(p: usize, q: usize, radius: f32) -> Vec<[f32; 2]> {
    (0..p)
        .map(|i| {
            let theta = TAU * (((i * q) % p) as f32) / (p as f32);
            [radius * theta.cos(), radius * theta.sin()]
        })
        .collect()
}

fn sparkline_area(samples: usize, seed: u64, baseline_y: f32) -> Vec<[f32; 2]> {
    let mut rng = Lcg(seed);
    let mut pts = Vec::with_capacity(samples + 2);
    let mut y = baseline_y * 0.5;
    for i in 0..samples {
        y = (y + (rng.next_f32() - 0.5) * 12.0).clamp(1.5, baseline_y - 1.5);
        let x = 200.0 * (i as f32) / ((samples - 1) as f32);
        pts.push([x, y]);
    }
    pts.push([200.0, baseline_y]);
    pts.push([0.0, baseline_y]);
    pts
}

#[test]
fn strictly_convex_polygons_match_legacy_ccw_and_cw() {
    for &n in &[3, 4, 5, 6, 7, 8, 16, 19, 20, 32, 64, 128, 256, 300] {
        let mut poly = regular_polygon(n, 100.0, 65.0, 0.37, [120.0, 80.0]);
        assert_identical_to_legacy(&format!("convex_ccw_{n}"), &poly);
        if n >= 4 {
            assert!(convex_fast_path_accepts(&poly), "convex_ccw_{n} should hit convex fast path");
        }

        poly.reverse();
        assert_identical_to_legacy(&format!("convex_cw_{n}"), &poly);
        if n >= 4 {
            assert!(convex_fast_path_accepts(&poly), "convex_cw_{n} should hit convex fast path");
        }
    }

    // Axis-aligned rectangles and trapezoids exercise vertical/horizontal edge ties in lex_lt.
    let rect_ccw = [[0.0, 0.0], [80.0, 0.0], [80.0, 40.0], [0.0, 40.0]];
    let mut rect_cw = rect_ccw;
    rect_cw.reverse();
    assert!(convex_fast_path_accepts(&rect_ccw));
    assert!(convex_fast_path_accepts(&rect_cw));
    assert_identical_to_legacy("rect_ccw", &rect_ccw);
    assert_identical_to_legacy("rect_cw", &rect_cw);

    // Explicit verification of final triangle vertex order `[n - 3, n - 2, n - 1]`.
    let pent = regular_polygon(5, 50.0, 50.0, 0.0, [0.0, 0.0]);
    let tris = triangulate(&pent);
    assert_eq!(tris, [([4, 0, 1], 0b011), ([4, 1, 2], 0b010), ([2, 3, 4], 0b011)]);
    assert_eq!(tris, triangulate_legacy(&pent));
}

#[test]
fn star_and_multi_winding_polygons_reject_convex_fast_path_and_match_legacy() {
    for &(p, q) in &[(5, 2), (7, 2), (7, 3), (9, 2), (9, 4), (11, 5), (13, 5)] {
        let mut star = star_polygon(p, q, 100.0);
        assert!(
            !convex_fast_path_accepts(&star),
            "star {{{p}/{q}}} must reject strictly convex fast path"
        );
        assert_identical_to_legacy(&format!("star_{p}_{q}"), &star);

        star.reverse();
        assert!(
            !convex_fast_path_accepts(&star),
            "reversed star {{{p}/{q}}} must reject strictly convex fast path"
        );
        assert_identical_to_legacy(&format!("star_{p}_{q}_rev"), &star);
    }

    // Double-wrapped convex triangle and square wind twice (lex_mins == 2).
    let tri2 = [[0.0, 0.0], [10.0, 0.0], [5.0, 10.0], [0.0, 0.0], [10.0, 0.0], [5.0, 10.0]];
    assert!(!convex_fast_path_accepts(&tri2));
    assert_identical_to_legacy("double_wrapped_tri", &tri2);

    let sq2 = [
        [0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0],
        [0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0],
    ];
    assert!(!convex_fast_path_accepts(&sq2));
    assert_identical_to_legacy("double_wrapped_sq", &sq2);
}

#[test]
fn jagged_sparklines_match_legacy_at_60_140_200_and_300_samples() {
    for &samples in &[60, 140, 200, 300] {
        for seed in [1_u64, 42, 1337, 99991] {
            let mut pts = sparkline_area(samples, seed, 32.0);
            assert!(!convex_fast_path_accepts(&pts));
            assert_identical_to_legacy(&format!("spark_{samples}_s{seed}"), &pts);

            pts.reverse();
            assert_identical_to_legacy(&format!("spark_{samples}_s{seed}_rev"), &pts);
        }
    }

    // Waveform envelope (400 vertices, exceeds STACK_CAP, paired x values top & bottom).
    let top: Vec<[f32; 2]> = (0..200)
        .map(|i| [i as f32, 20.0 - ((i as f32) * 0.2).sin().abs() * 18.0 - 1.0])
        .collect();
    let mut env = top.clone();
    env.extend(top.iter().rev().map(|p| [p[0], 40.0 - p[1]]));
    assert_identical_to_legacy("waveform_400", &env);
    env.reverse();
    assert_identical_to_legacy("waveform_400_rev", &env);
}

#[test]
fn concave_spiral_and_comb_polygons_match_legacy() {
    // Classic L-shape and C-shape (small, below X_INDEX_MIN_N).
    let l_shape = [[0.0, 0.0], [20.0, 0.0], [20.0, 10.0], [10.0, 10.0], [10.0, 30.0], [0.0, 30.0]];
    assert_identical_to_legacy("l_shape", &l_shape);
    let mut l_rev = l_shape;
    l_rev.reverse();
    assert_identical_to_legacy("l_shape_rev", &l_rev);

    // Concave spiral ribbon at small, medium, and large vertex counts.
    for &steps in &[12, 30, 80] {
        let mut outer = Vec::with_capacity(steps);
        let mut inner = Vec::with_capacity(steps);
        for i in 0..steps {
            let t = i as f32;
            let theta = t * 0.45;
            let r_out = 10.0 + t * 2.5;
            let r_in = r_out - 4.0;
            outer.push([r_out * theta.cos(), r_out * theta.sin()]);
            inner.push([r_in * theta.cos(), r_in * theta.sin()]);
        }
        let mut spiral = outer;
        spiral.extend(inner.into_iter().rev());
        assert_identical_to_legacy(&format!("spiral_{steps}"), &spiral);
        spiral.reverse();
        assert_identical_to_legacy(&format!("spiral_{steps}_rev"), &spiral);
    }

    // Comb with deep vertical teeth (many vertices sharing identical x coordinates).
    let mut comb = vec![[0.0, 100.0]];
    for i in 0..30 {
        let x0 = (i as f32) * 6.0;
        comb.push([x0, 0.0]);
        comb.push([x0 + 3.0, 0.0]);
        comb.push([x0 + 3.0, 85.0]);
        comb.push([x0 + 6.0, 85.0]);
    }
    comb.push([180.0, 100.0]);
    assert_identical_to_legacy("comb_122", &comb);
    comb.reverse();
    assert_identical_to_legacy("comb_122_rev", &comb);
}

#[test]
fn collinear_duplicate_baseline_contact_and_backtracking_match_legacy() {
    // Convex square with extra collinear points along edges must reject strictly convex path.
    let col_sq = [
        [0.0, 0.0], [25.0, 0.0], [50.0, 0.0], [100.0, 0.0],
        [100.0, 50.0], [100.0, 100.0], [50.0, 100.0], [0.0, 100.0],
    ];
    assert!(!convex_fast_path_accepts(&col_sq));
    assert_identical_to_legacy("collinear_square", &col_sq);

    // Sparkline variants with baseline contact, collinear runs, duplicate points, and x-backtracking.
    for &samples in &[16, 60, 140] {
        let mut rng = Lcg(777 + samples as u64);
        for mode in 0..4 {
            let mut pts: Vec<[f32; 2]> = Vec::new();
            let mut y = 16.0_f32;
            for i in 0..samples {
                let r = rng.next_f32();
                match mode {
                    0 if i % 5 == 0 => y = 32.0, // exact baseline contact
                    1 if i % 4 == 0 => {}        // horizontal collinear run
                    _ => y = (y + (r - 0.5) * 14.0).clamp(0.0, 32.0),
                }
                let mut x = 200.0 * (i as f32) / ((samples - 1) as f32);
                if mode == 2 && i > 0 && i % 7 == 3 {
                    x = pts[pts.len() - 1][0] - 2.5; // x-backtracking
                }
                pts.push([x, y]);
                if mode == 3 && i % 6 == 0 {
                    pts.push([x, y]); // consecutive duplicate
                }
            }
            pts.push([200.0, 32.0]);
            pts.push([0.0, 32.0]);
            if mode == 3 {
                pts.push(pts[0]); // closing duplicate
            }
            assert_identical_to_legacy(&format!("edge_spark_{samples}_m{mode}"), &pts);
            pts.reverse();
            assert_identical_to_legacy(&format!("edge_spark_{samples}_m{mode}_rev"), &pts);
        }
    }
}

#[test]
fn degenerate_non_finite_ill_conditioned_and_adversarial_slivers_match_legacy() {
    // Small / degenerate vertex counts including non-finite n == 3.
    assert_identical_to_legacy("empty", &[]);
    assert_identical_to_legacy("one", &[[1.0, 2.0]]);
    assert_identical_to_legacy("two", &[[1.0, 2.0], [3.0, 4.0]]);
    assert_identical_to_legacy("three_nan", &[[f32::NAN, 0.0], [1.0, 0.0], [0.0, 1.0]]);

    // Non-finite and huge coordinates (> MAX_FAST_COORD) fall back to legacy semantics.
    let with_nan = [[0.0, 0.0], [10.0, 0.0], [f32::NAN, 5.0], [10.0, 10.0], [0.0, 10.0]];
    assert_identical_to_legacy("with_nan", &with_nan);
    let with_inf = [[0.0, 0.0], [f32::INFINITY, 0.0], [10.0, 10.0], [0.0, 10.0]];
    assert_identical_to_legacy("with_inf", &with_inf);
    let huge = [
        [0.0, 0.0], [MAX_FAST_COORD * 100.0, 0.0],
        [MAX_FAST_COORD * 100.0, MAX_FAST_COORD * 100.0], [0.0, MAX_FAST_COORD * 100.0],
    ];
    assert_identical_to_legacy("huge_coords", &huge);

    // Zero-area bowtie (ambiguous winding) and all-collinear polygon.
    let bowtie = [[0.0, 0.0], [10.0, 10.0], [10.0, 0.0], [0.0, 10.0]];
    assert_identical_to_legacy("bowtie_zero_area", &bowtie);
    let collinear = [[0.0, 0.0], [1.0, 1.0], [2.0, 2.0], [3.0, 3.0], [4.0, 4.0]];
    assert_identical_to_legacy("all_collinear", &collinear);

    // Large offset convex polygon where f32 shoelace area suffers catastrophic cancellation.
    let far_sq = [[1e6, 1e6], [1e6 + 1.0, 1e6], [1e6 + 1.0, 1e6 + 1.0], [1e6, 1e6 + 1.0]];
    assert_identical_to_legacy("far_offset_sq", &far_sq);

    // Tiny-scale polygon and negative-zero coordinates.
    let tiny = [[0.0, 0.0], [1e-13, 0.0], [1e-13, 1e-13], [0.0, 1e-13]];
    assert_identical_to_legacy("tiny_sq", &tiny);
    let neg_zero = [[-0.0, -0.0], [10.0, -0.0], [10.0, 10.0], [-0.0, 10.0]];
    assert_identical_to_legacy("neg_zero_sq", &neg_zero);

    // Adversarial nearly-collinear sliver ear where p = (-1, -1) lies outside [min_x, max_x]
    // yet satisfies all three f32 cross >= 0 predicates due to rounding; padded for x-index too.
    let mut sliver = vec![[0.0, 0.0], [1000.0, 1000.0], [500.0, 500.0001], [-1.0, -1.0]];
    for i in 0..24 {
        sliver.push([-10.0 - (i as f32), 100.0 + (i as f32) * 5.0]);
    }
    assert_identical_to_legacy("adversarial_sliver_28", &sliver);

    // Random self-intersecting polygons exercising misses > 2 * m fan fallback on both paths.
    let mut rng = Lcg(0xC0FFEE);
    for case in 0..24 {
        let n = if case < 12 { 8 + case } else { 24 + (case - 12) * 6 };
        let pts: Vec<[f32; 2]> = (0..n)
            .map(|_| [rng.next_f32() * 100.0 - 50.0, rng.next_f32() * 100.0 - 50.0])
            .collect();
        assert_identical_to_legacy(&format!("random_self_intersect_{case}_n{n}"), &pts);
    }
}

#[test]
fn threshold_boundaries_direct_and_x_indexed_match_legacy() {
    // Exercise exact threshold boundaries around X_INDEX_MIN_N and STACK_CAP.
    for &n in &[
        X_INDEX_MIN_N - 2,
        X_INDEX_MIN_N - 1,
        X_INDEX_MIN_N,
        X_INDEX_MIN_N + 1,
        STACK_CAP - 1,
        STACK_CAP,
        STACK_CAP + 1,
    ] {
        let pts = sparkline_area(n - 2, 555 + n as u64, 40.0);
        assert_eq!(pts.len(), n);
        let expected = triangulate_legacy(&pts);
        assert_eq!(triangulate(&pts), expected, "triangulate boundary n={n}");

        // Also directly compare both internal ear_clip_simple modes on the same input.
        let area: f32 = (0..n)
            .map(|i| {
                let (a, b) = (pts[i], pts[(i + 1) % n]);
                a[0] * b[1] - b[0] * a[1]
            })
            .sum();
        let ccw = area > 0.0;
        let min_x = pts.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
        let max_x = pts.iter().map(|p| p[0]).fold(f32::NEG_INFINITY, f32::max);
        let min_y = pts.iter().map(|p| p[1]).fold(f32::INFINITY, f32::min);
        let max_y = pts.iter().map(|p| p[1]).fold(f32::NEG_INFINITY, f32::max);
        let (dx, dy) = (f64::from(max_x) - f64::from(min_x), f64::from(max_y) - f64::from(min_y));

        let mut links = vec![[0_u32; 2]; n];
        assert_eq!(
            ear_clip_simple(&pts, ccw, dx, dy, &mut links, &mut []),
            expected,
            "direct mode boundary n={n}"
        );
        let mut xs = vec![(0.0_f32, 0_u32); n];
        assert_eq!(
            ear_clip_simple(&pts, ccw, dx, dy, &mut links, &mut xs),
            expected,
            "x_indexed mode boundary n={n}"
        );
    }
}

#[test]
fn compound_callers_single_and_multi_contour_match_legacy() {
    // Single simple contours routed through triangulate_compound -> triangulate.
    let rounded = rounded_rect_points([10.0, 20.0, 120.0, 48.0], [8.0, 12.0, 6.0, 10.0]);
    let mut rounded_rev = rounded.clone();
    rounded_rev.reverse();
    let spark = sparkline_area(140, 2026, 30.0);
    let mut spark_rev = spark.clone();
    spark_rev.reverse();

    for (label, contour) in [
        ("rounded_rect", rounded),
        ("rounded_rect_rev", rounded_rev),
        ("compound_spark_140", spark),
        ("compound_spark_140_rev", spark_rev),
        ("compound_convex_64", regular_polygon(64, 80.0, 40.0, 0.1, [100.0, 100.0])),
    ] {
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let (verts, tris) = triangulate_compound(std::slice::from_ref(&contour), rule);
            assert_eq!(
                tris,
                triangulate_legacy(&verts),
                "{label} ({rule:?}): triangulate_compound simple fast path diverged"
            );
        }
    }

    // Multi-contour ring with a hole stays intact under both fill rules.
    let outer = vec![[0.0, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
    let hole = vec![[30.0, 30.0], [70.0, 30.0], [70.0, 70.0], [30.0, 70.0]];
    let (verts, tris) = triangulate_compound(&[outer, hole], FillRule::EvenOdd);
    assert!(!verts.is_empty() && !tris.is_empty());
    let total_area: f32 = tris
        .iter()
        .map(|([a, b, c], _)| {
            let (pa, pb, pc) = (verts[*a], verts[*b], verts[*c]);
            ((pb[0] - pa[0]) * (pc[1] - pa[1]) - (pb[1] - pa[1]) * (pc[0] - pa[0])).abs() * 0.5
        })
        .sum();
    assert!((total_area - 8400.0).abs() < 1e-2, "expected ring area 8400, got {total_area}");
}

#[test]
fn usize_fallback_matches_legacy() {
    let mut cw_convex = regular_polygon(12, 80.0, 50.0, 0.25, [40.0, 40.0]);
    cw_convex.reverse();
    let collinear = vec![[0.0, 0.0], [10.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]];
    let mut rng = Lcg(0x5EED_F00D);
    let self_intersecting: Vec<[f32; 2]> = (0..18)
        .map(|_| [rng.next_f32() * 100.0 - 50.0, rng.next_f32() * 100.0 - 50.0])
        .collect();
    let non_finite = vec![[0.0, 0.0], [10.0, 0.0], [f32::NAN, 10.0], [0.0, 10.0]];

    for (label, pts) in [
        ("empty", Vec::new()),
        ("triangle", vec![[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]]),
        ("convex_ccw", regular_polygon(12, 80.0, 50.0, 0.25, [40.0, 40.0])),
        ("convex_cw", cw_convex),
        ("sparkline_non_convex", sparkline_area(32, 777, 40.0)),
        ("collinear", collinear),
        ("self_intersecting_fan", self_intersecting),
        ("non_finite", non_finite),
    ] {
        assert_eq!(
            fallback::triangulate_usize_fallback(&pts),
            triangulate_legacy(&pts),
            "{label}: usize fallback diverged from legacy"
        );
    }
}
