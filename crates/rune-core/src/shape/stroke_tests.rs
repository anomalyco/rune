use crate::color::Color;
use crate::shape::{
    DEFAULT_MITER_LIMIT, LineCap, LineJoin, MAX_MITER_LIMIT, MAX_STROKE_COORD,
    MAX_STROKE_DASH_ARRAY, MAX_STROKE_SPAN, MAX_STROKE_WIDTH, Op, Path, Shape, StrokeStyle,
    expand_stroke,
};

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

fn mesh_area(verts: &[[f32; 2]], tris: &[([usize; 3], u32)]) -> f64 {
    tris.iter()
        .map(|([a, b, c], _)| {
            let (pa, pb, pc) = (verts[*a], verts[*b], verts[*c]);
            let cross = (f64::from(pb[0]) - f64::from(pa[0]))
                * (f64::from(pc[1]) - f64::from(pa[1]))
                - (f64::from(pb[1]) - f64::from(pa[1]))
                    * (f64::from(pc[0]) - f64::from(pa[0]));
            cross.abs() * 0.5
        })
        .sum()
}

fn dist_to_seg(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    if l2 == 0.0 {
        return (p[0] - a[0]).hypot(p[1] - a[1]);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0);
    (p[0] - (a[0] + t * dx)).hypot(p[1] - (a[1] + t * dy))
}

fn dist_to_polyline(pts: &[[f32; 2]], closed: bool, p: [f64; 2]) -> f64 {
    let m = if closed { pts.len() } else { pts.len().saturating_sub(1) };
    let mut best = f64::INFINITY;
    for i in 0..m {
        let a = [f64::from(pts[i][0]), f64::from(pts[i][1])];
        let b = [f64::from(pts[(i + 1) % pts.len()][0]), f64::from(pts[(i + 1) % pts.len()][1])];
        best = best.min(dist_to_seg(p, a, b));
    }
    best
}

fn assert_all_finite(verts: &[[f32; 2]]) {
    assert!(
        verts.iter().all(|p| p[0].is_finite() && p[1].is_finite()),
        "non-finite output vertex"
    );
}

#[test]
fn square_cap_extends_by_half_width_and_matches_area() {
    let line = [[10.0, 20.0], [30.0, 20.0]];
    let width = 6.0;
    let butt = StrokeStyle::new().with_cap(LineCap::Butt);
    let square = StrokeStyle::new().with_cap(LineCap::Square);
    let round = StrokeStyle::new().with_cap(LineCap::Round);

    let (bv, bt) = expand_stroke(&line, false, width, &butt);
    let (sv, st) = expand_stroke(&line, false, width, &square);
    let (rv, rt) = expand_stroke(&line, false, width, &round);
    assert_all_finite(&sv);

    // Exact area: Butt = 20 * 6 = 120; Square = 26 * 6 = 156 (+width^2).
    assert!((mesh_area(&bv, &bt) - 120.0).abs() < 1e-2);
    assert!((mesh_area(&sv, &st) - 156.0).abs() < 1e-2);
    // Round area ~= 20 * 6 + pi * 3^2 ~= 148.27.
    let round_area = mesh_area(&rv, &rt);
    assert!(round_area > 142.0 && round_area < 150.0, "round area: {round_area}");

    // Points 2.5 pt past each end are covered by Square (including corners), missed by Butt.
    for probe in [[7.5, 17.5], [7.5, 22.5], [32.5, 17.5], [32.5, 22.5]] {
        assert_eq!(hits_at(&bv, &bt, probe), 0, "butt should miss {probe:?}");
        assert_eq!(hits_at(&sv, &st, probe), 1, "square should cover {probe:?} once");
        assert_eq!(hits_at(&rv, &rt, probe), 0, "round should miss outer square corner {probe:?}");
    }
    // Past hw = 3.0 is outside Square too.
    assert_eq!(hits_at(&sv, &st, [6.5, 20.0]), 0);
    assert_eq!(hits_at(&sv, &st, [33.5, 20.0]), 0);

    // Zero-length subpath: Butt empty, Square 6x6 box, Round circle.
    let dot = [[15.0, 15.0], [15.0, 15.0]];
    assert!(expand_stroke(&dot, false, width, &butt).1.is_empty());
    let (dsv, dst) = expand_stroke(&dot, false, width, &square);
    assert!((mesh_area(&dsv, &dst) - 36.0).abs() < 1e-2);
    assert_eq!(hits_at(&dsv, &dst, [17.5, 17.5]), 1);
    let (drv, drt) = expand_stroke(&dot, false, width, &round);
    assert!(!drt.is_empty());
    assert_eq!(hits_at(&drv, &drt, [15.0, 15.0]), 1);
    assert_eq!(hits_at(&drv, &drt, [17.8, 17.8]), 0);
}

#[test]
fn miter_round_bevel_joins_and_miter_limit_threshold() {
    // 90-degree left turn at (20, 10): outer corner is at (24, 6) for width = 8 (hw = 4).
    let left_turn = [[0.0, 10.0], [20.0, 10.0], [20.0, 30.0]];
    let width = 8.0;

    let miter = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Miter);
    let round = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Round);
    let bevel = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Bevel);
    let clipped_miter = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_miter_limit(1.4); // sqrt(2) ~= 1.4142 > 1.4 -> bevel

    let (mv, mt) = expand_stroke(&left_turn, false, width, &miter);
    let (rv, rt) = expand_stroke(&left_turn, false, width, &round);
    let (bv, bt) = expand_stroke(&left_turn, false, width, &bevel);
    let (cv, ct) = expand_stroke(&left_turn, false, width, &clipped_miter);

    // Outer tip (23.5, 6.5): distance from (20, 10) is ~4.95 > 4.0 -> Miter only.
    let tip = [23.5, 6.5];
    assert_eq!(hits_at(&mv, &mt, tip), 1, "miter covers tip");
    assert_eq!(hits_at(&rv, &rt, tip), 0, "round misses sharp tip");
    assert_eq!(hits_at(&bv, &bt, tip), 0, "bevel misses sharp tip");
    assert_eq!(hits_at(&cv, &ct, tip), 0, "miter_limit=1.4 falls back to bevel");

    // Mid-arc (22.5, 7.5): distance ~3.53 < 4.0, outside bevel line x - y = 14 (22.5 - 7.5 = 15).
    let arc_pt = [22.5, 7.5];
    assert_eq!(hits_at(&mv, &mt, arc_pt), 1, "miter covers arc");
    assert_eq!(hits_at(&rv, &rt, arc_pt), 1, "round covers arc");
    assert_eq!(hits_at(&bv, &bt, arc_pt), 0, "bevel cuts off arc");

    // Area ordering: Bevel < Round < Miter, and clipped miter equals Bevel.
    let (am, ar, ab, ac) = (
        mesh_area(&mv, &mt),
        mesh_area(&rv, &rt),
        mesh_area(&bv, &bt),
        mesh_area(&cv, &ct),
    );
    assert!(ab < ar && ar < am, "expected bevel ({ab}) < round ({ar}) < miter ({am})");
    assert!((ac - ab).abs() < 1e-2, "clipped miter ({ac}) should match bevel ({ab})");

    // Right-turn 90-degree corner at (20, 30): outer corner at (24, 34).
    let right_turn = [[0.0, 30.0], [20.0, 30.0], [20.0, 10.0]];
    let (rmv, rmt) = expand_stroke(&right_turn, false, width, &miter);
    let (rbv, rbt) = expand_stroke(&right_turn, false, width, &bevel);
    assert_eq!(hits_at(&rmv, &rmt, [23.5, 33.5]), 1);
    assert_eq!(hits_at(&rbv, &rbt, [23.5, 33.5]), 0);

    // Acute 20-degree interior angle: 1 / sin(10 deg) ~= 5.759.
    let rad = 20.0f32.to_radians();
    let acute = [[0.0, 0.0], [40.0, 0.0], [40.0 - 40.0 * rad.cos(), 40.0 * rad.sin()]];
    let default_lim = StrokeStyle::new().with_join(LineJoin::Miter);
    let high_lim = StrokeStyle::new().with_join(LineJoin::Miter).with_miter_limit(6.0);
    let (dv, dt) = expand_stroke(&acute, false, 4.0, &default_lim);
    let (hv, ht) = expand_stroke(&acute, false, 4.0, &high_lim);
    assert!(mesh_area(&hv, &ht) > mesh_area(&dv, &dt) + 5.0, "high miter limit extends spike");

    // Miter limit sanitization.
    assert_eq!(StrokeStyle::new().with_miter_limit(0.25).miter_limit(), 1.0);
    assert_eq!(StrokeStyle::new().with_miter_limit(1e9).miter_limit(), MAX_MITER_LIMIT);
    assert_eq!(StrokeStyle::new().with_miter_limit(f32::NAN).miter_limit(), DEFAULT_MITER_LIMIT);
    assert_eq!(
        StrokeStyle::new().with_miter_limit(f32::INFINITY).miter_limit(),
        DEFAULT_MITER_LIMIT
    );
}

#[test]
fn non_overlapping_triangles_and_round_coverage_parity() {
    let cases: &[(&str, Vec<[f32; 2]>, bool, f32)] = &[
        ("open_l", vec![[0.0, 0.0], [16.0, 0.0], [16.0, 16.0]], false, 6.0),
        ("open_z", vec![[0.0, 0.0], [16.0, 0.0], [0.0, 12.0], [18.0, 12.0]], false, 4.0),
        ("open_hairpin", vec![[0.0, 0.0], [16.0, 0.0], [4.0, 0.0]], false, 4.0),
        ("closed_ccw", vec![[0.0, 0.0], [16.0, 0.0], [16.0, 16.0], [0.0, 16.0]], true, 4.0),
        ("closed_cw", vec![[0.0, 0.0], [0.0, 16.0], [16.0, 16.0], [16.0, 0.0]], true, 4.0),
        ("closed_swallowed", vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]], true, 14.0),
        ("closed_2pt", vec![[0.0, 0.0], [14.0, 0.0]], true, 4.0),
        ("bowtie", vec![[0.0, 0.0], [16.0, 16.0], [16.0, 0.0], [0.0, 16.0]], true, 3.6),
    ];
    let style = StrokeStyle::new().with_cap(LineCap::Round).with_join(LineJoin::Round);

    for (name, pts, closed, width) in cases {
        let (verts, tris) = expand_stroke(pts, *closed, *width, &style);
        assert!(!tris.is_empty(), "{name}: expected triangles");
        assert_all_finite(&verts);
        let hw = f64::from(*width) * 0.5;
        let mut x = -10.0f32;
        while x <= 26.0 {
            let mut y = -10.0f32;
            while y <= 26.0 {
                let hits = hits_at(&verts, &tris, [x, y]);
                assert!(hits <= 1, "{name}: double-coverage ({hits}) at ({x}, {y})");
                let d = dist_to_polyline(pts, *closed, [f64::from(x), f64::from(y)]);
                if (d - hw).abs() > 0.35 {
                    let want = usize::from(d < hw);
                    assert_eq!(
                        hits, want,
                        "{name}: coverage parity mismatch at ({x}, {y}) (dist={d:.3}, hw={hw:.3})"
                    );
                }
                y += 1.13;
            }
            x += 1.07;
        }
    }
}

#[test]
fn dash_array_normalization_offset_and_zero_length_dots() {
    // Odd-length repeats once to even length.
    assert_eq!(StrokeStyle::new().with_dash_array([5.0]).dash_array(), &[5.0, 5.0]);
    assert_eq!(
        StrokeStyle::new().with_dash_array([2.0, 4.0, 6.0]).dash_array(),
        &[2.0, 4.0, 6.0, 2.0, 4.0, 6.0]
    );

    // Empty, all-zero, all-zero-gap, negative, NaN, Inf, and over-cap arrays reset to solid.
    let solids: &[&[f32]] = &[
        &[],
        &[0.0],
        &[0.0, 0.0],
        &[4.0, 0.0],
        &[3.0, 0.0, 5.0, 0.0],
        &[-1.0, 2.0],
        &[f32::NAN, 2.0],
        &[f32::INFINITY, 2.0],
        &[f32::NEG_INFINITY, 2.0],
    ];
    for &raw in solids {
        assert!(!StrokeStyle::new().with_dash_array(raw).is_dashed(), "expected solid for {raw:?}");
    }
    let over_even = vec![1.0f32; MAX_STROKE_DASH_ARRAY + 2];
    let over_odd = vec![1.0f32; (MAX_STROKE_DASH_ARRAY / 2) + 1];
    assert!(!StrokeStyle::new().with_dash_array(&over_even).is_dashed());
    assert!(!StrokeStyle::new().with_dash_array(&over_odd).is_dashed());

    // Non-finite dash offset resets to 0.0.
    assert_eq!(StrokeStyle::new().with_dash_offset(f32::NAN).dash_offset(), 0.0);
    assert_eq!(StrokeStyle::new().with_dash_offset(f32::INFINITY).dash_offset(), 0.0);

    // [4, 2] on [0..18] with offset 0 vs +4 vs -2 (equivalent modulo period 6).
    let line = [[0.0, 0.0], [18.0, 0.0]];
    let s0 = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([4.0, 2.0]);
    let (v0, t0) = expand_stroke(&line, false, 2.0, &s0);
    assert_eq!(hits_at(&v0, &t0, [2.0, 0.0]), 1);
    assert_eq!(hits_at(&v0, &t0, [5.0, 0.0]), 0);
    assert_eq!(hits_at(&v0, &t0, [8.0, 0.0]), 1);
    assert_eq!(hits_at(&v0, &t0, [11.0, 0.0]), 0);

    let s_pos = s0.clone().with_dash_offset(4.0);
    let s_neg = s0.with_dash_offset(-2.0);
    let (vp, tp) = expand_stroke(&line, false, 2.0, &s_pos);
    let (vn, tn) = expand_stroke(&line, false, 2.0, &s_neg);
    for x in [1.0, 4.0, 7.0, 10.0, 13.0, 16.0] {
        assert_eq!(hits_at(&vp, &tp, [x, 0.0]), hits_at(&vn, &tn, [x, 0.0]), "at x={x}");
    }
    assert_eq!(hits_at(&vp, &tp, [1.0, 0.0]), 0, "offset 4 starts inside 2-unit gap");
    assert_eq!(hits_at(&vp, &tp, [4.0, 0.0]), 1, "offset 4 resumes dash at x=2..6");

    // Zero-length "on" dashes: [0, 8] on [0..16].
    let line16 = [[0.0, 0.0], [16.0, 0.0]];
    let dot_butt = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([0.0, 8.0]);
    assert!(expand_stroke(&line16, false, 4.0, &dot_butt).1.is_empty());

    for cap in [LineCap::Round, LineCap::Square] {
        let dot_style = StrokeStyle::new().with_cap(cap).with_dash_array([0.0, 8.0]);
        let (dv, dt) = expand_stroke(&line16, false, 4.0, &dot_style);
        assert_eq!(hits_at(&dv, &dt, [0.0, 0.0]), 1, "{cap:?} dot at 0");
        assert_eq!(hits_at(&dv, &dt, [4.0, 0.0]), 0, "{cap:?} gap at 4");
        assert_eq!(hits_at(&dv, &dt, [8.0, 0.0]), 1, "{cap:?} dot at 8");
        assert_eq!(hits_at(&dv, &dt, [12.0, 0.0]), 0, "{cap:?} gap at 12");
        assert_eq!(hits_at(&dv, &dt, [16.0, 0.0]), 1, "{cap:?} trailing dot at 16");
    }
}

#[test]
fn closed_dash_wraps_with_proper_join_and_microscopic_dashes_fall_back() {
    // 40-unit square perimeter with [10, 10] and offset 5 merges around vertex (0, 0) with Miter.
    let sq = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    let style = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([10.0, 10.0])
        .with_dash_offset(5.0);
    let (verts, tris) = expand_stroke(&sq, true, 4.0, &style);
    // Outer miter corner at (0, 0) is (-2, -2); probe (-1.5, -1.5) must be covered once.
    assert_eq!(hits_at(&verts, &tris, [-1.5, -1.5]), 1, "wrap-around miter tip covered");
    assert_eq!(hits_at(&verts, &tris, [11.5, 11.5]), 1, "opposite miter tip covered");
    assert_eq!(hits_at(&verts, &tris, [10.0, 0.0]), 0, "corner (10, 0) is inside gap");

    // Dash longer than perimeter closes completely with miter join at vertex 0.
    let long_dash = StrokeStyle::new()
        .with_cap(LineCap::Butt)
        .with_join(LineJoin::Miter)
        .with_dash_array([100.0, 10.0]);
    let (lv, lt) = expand_stroke(&sq, true, 4.0, &long_dash);
    assert_eq!(hits_at(&lv, &lt, [-1.5, -1.5]), 1);

    // Microscopic dash intervals exceeding MAX_STROKE_DASH_SEGMENTS fall back cleanly.
    let line = [[0.0, 0.0], [100.0, 0.0]];
    let micro = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([1e-3, 1e-3]);
    let (mv, mt) = expand_stroke(&line, false, 2.0, &micro);
    assert!((mesh_area(&mv, &mt) - 200.0).abs() < 1e-1, "microscopic dash falls back to solid");

    let micro_zero = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([0.0, 1e-3]);
    assert!(expand_stroke(&line, false, 2.0, &micro_zero).1.is_empty());
}

#[test]
fn hostile_nan_zero_and_huge_coordinate_bounds_are_safe() {
    let style = StrokeStyle::new().with_cap(LineCap::Square).with_dash_array([4.0, 2.0]);
    let bad_inputs: &[(&[[f32; 2]], f32)] = &[
        (&[], 2.0),
        (&[[0.0, 0.0]], 2.0),
        (&[[0.0, 0.0], [10.0, 0.0]], 0.0),
        (&[[0.0, 0.0], [10.0, 0.0]], -3.0),
        (&[[0.0, 0.0], [10.0, 0.0]], f32::NAN),
        (&[[0.0, 0.0], [10.0, 0.0]], f32::INFINITY),
        (&[[0.0, 0.0], [10.0, 0.0]], MAX_STROKE_WIDTH + 1.0),
        (&[[f32::NAN, 0.0], [10.0, 0.0]], 2.0),
        (&[[0.0, f32::INFINITY], [10.0, 0.0]], 2.0),
        (&[[0.0, f32::NEG_INFINITY], [10.0, 0.0]], 2.0),
        (&[[0.0, 0.0], [MAX_STROKE_SPAN + 10.0, 0.0]], 2.0),
        (&[[MAX_STROKE_COORD * 2.0, 0.0], [MAX_STROKE_COORD * 2.0 + 10.0, 0.0]], 2.0),
        (&[[f32::MAX, 0.0], [-f32::MAX, 0.0]], 2.0),
    ];
    for (pts, width) in bad_inputs {
        let (v, t) = expand_stroke(pts, false, *width, &style);
        assert!(v.is_empty() && t.is_empty(), "expected empty for width={width}, pts={pts:?}");
    }

    // Valid stroke far from origin (within MAX_STROKE_COORD) preserves accurate area via re-centering.
    let base = 1_000_000.0f32;
    let far = [[base, base], [base + 20.0, base]];
    let solid = StrokeStyle::new().with_cap(LineCap::Butt);
    let (fv, ft) = expand_stroke(&far, false, 4.0, &solid);
    assert_all_finite(&fv);
    assert!((mesh_area(&fv, &ft) - 80.0).abs() < 1e-1);
}

#[test]
fn shape_styled_builders_overlaps_rotate_and_trim() {
    let style = StrokeStyle::new()
        .with_cap(LineCap::Square)
        .with_join(LineJoin::Miter)
        .with_dash_array([6.0, 4.0])
        .with_dash_offset(1.0);
    let d = "M 0 0 L 20 0 L 20 20";
    let svg = Shape::new().stroke_svg_styled(d, 2.0, &style, Color::WHITE);
    let path = Shape::new().stroke_path_styled(&Path::from_svg(d), 2.0, &style, Color::WHITE);
    assert_eq!(svg, path);
    assert!(!svg.overlaps(), "single styled stroke expands cleanly without layer isolation");

    // Non-positive or NaN width is dropped.
    assert!(Shape::new().stroke_styled([[0.0, 0.0], [10.0, 0.0]], false, 0.0, style.clone(), Color::WHITE).is_empty());
    assert!(Shape::new().stroke_styled([[0.0, 0.0], [10.0, 0.0]], false, f32::NAN, style.clone(), Color::WHITE).is_empty());

    // Rotation preserves style and transforms points.
    let rot = svg.rotated(std::f32::consts::FRAC_PI_2, [0.0, 0.0]);
    assert!(matches!(rot.ops.as_slice(), [Op::StrokeStyled { style: s, .. }] if **s == style));

    // Trimming from 25% (= 10 units of 40) advances dash_offset by 10 mod 10 = 0 -> stays 1.0.
    // Trimming from 10% (= 4 units of 40) advances dash_offset from 1.0 -> 5.0.
    let trimmed = svg.trimmed(0.1, 0.9);
    match trimmed.ops.as_slice() {
        [Op::StrokeStyled { style: s, closed: false, .. }] => {
            assert!((s.dash_offset() - 5.0).abs() < 1e-3, "got offset {}", s.dash_offset());
        }
        other => panic!("unexpected trimmed ops: {other:?}"),
    }
    assert!(svg.drawn(0.0).is_empty());
    assert_eq!(svg.drawn(1.0), svg);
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
    let (fv, ft, fig8_direct) = super::expand_stroke_with_mode(&fig8, true, 4.0, &round);
    assert!(!fig8_direct, "self-crossing figure-8 must fail closed to planar fallback");
    assert_all_finite(&fv);
    assert!(!ft.is_empty());
    // Exact center crossing (200, 200) must be covered at most once (zero double-blending).
    assert_eq!(hits_at(&fv, &ft, [200.0, 200.0]), 1);
    assert_eq!(hits_at(&fv, &ft, fig8[128]), 1);
    assert_eq!(hits_at(&fv, &ft, fig8[640]), 1);

    // Sharp hairpin zigzag + repeated coincident points.
    let mut zigzag = Vec::new();
    for i in 0..32 {
        let x = i as f32 * 4.0;
        let y = if i % 2 == 0 { 0.0 } else { 18.0 };
        zigzag.push([x, y]);
        if i % 5 == 0 {
            zigzag.push([x, y]);
        }
    }
    let (zv, zt, zigzag_direct) = super::expand_stroke_with_mode(&zigzag, false, 6.0, &round);
    assert!(!zigzag_direct, "sharp hairpin zigzag must fail closed to planar fallback");
    assert_all_finite(&zv);
    assert!(!zt.is_empty());
    for probe in [[4.0, 9.0], [16.0, 9.0], [40.0, 9.0], [80.0, 9.0]] {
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
