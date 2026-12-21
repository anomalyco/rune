use rune_core::color::Color;
use crate::{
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
    assert!(matches!(rot.ops.as_slice(), [Op::StrokeStyled(s)] if s.style == style));

    // Trimming from 25% (= 10 units of 40) advances dash_offset by 10 mod 10 = 0 -> stays 1.0.
    // Trimming from 10% (= 4 units of 40) advances dash_offset from 1.0 -> 5.0.
    let trimmed = svg.trimmed(0.1, 0.9);
    match trimmed.ops.as_slice() {
        [Op::StrokeStyled(s)] if !s.closed => {
            assert!((s.style.dash_offset() - 5.0).abs() < 1e-3, "got offset {}", s.style.dash_offset());
        }
        other => panic!("unexpected trimmed ops: {other:?}"),
    }
    assert!(svg.drawn(0.0).is_empty());
    assert_eq!(svg.drawn(1.0), svg);
}

#[test]
fn clipped_dashed_strokes_preserve_phase_and_cull_offscreen() {
    use crate::{
        expand_opaque_dashed_stroke_clipped_into, expand_opaque_dashed_stroke_into,
        expand_stroke_clipped_into,
    };

    let style = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([2.0, 4.0]);
    let clip = Some([0.0, 0.0, 1500.0, 200.0]);
    for line in [
        [[-6_000.0f32, 100.0], [7_000.0, 100.0]],
        [[-100_000.0, 100.0], [100_000.0, 100.0]],
    ] {
        let mut segs = Vec::new();
        let (mut v, mut t) = (Vec::new(), Vec::new());
        let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
            &line, false, 1.0, LineCap::Butt, LineJoin::Miter, 4.0, &[2.0, 4.0], 0.0,
            |a, b| segs.push((a, b)), &mut v, &mut t, clip,
        );
        assert!(ok && culled && t.is_empty(), "expected clipped dashed segments: ok={ok} culled={culled}");
        assert!((248..=258).contains(&segs.len()), "got {} segments", segs.len());
        assert!((segs[0].0[0] - (-6.0)).abs() <= 6.0 && (segs[0].1[0] - segs[0].0[0] - 2.0).abs() < 1e-4);

        let culled_exp = expand_stroke_clipped_into(&line, false, 1.0, &style, &mut v, &mut t, clip);
        assert!(culled_exp);
        let area = mesh_area(&v, &t);
        assert!(area > 450.0 && area < 560.0, "expected dashed area ~504, got {area}");
    }

    // Zero phase drift vs unclipped reference across pan offsets, diagonal, and fractional dashes.
    for (line, dash, offset) in [
        ([[0.0f32, 10.0], [600.0, 10.0]], [2.0f32, 4.0], 0.0f32),
        ([[-120.0, -40.0], [480.0, 260.0]], [3.5, 1.5], 0.75),
        ([[0.0, 20.0], [400.0, 20.0]], [1.3, 2.7], 0.35),
    ] {
        let mut ref_segs = Vec::new();
        let (mut rv, mut rt) = (Vec::new(), Vec::new());
        assert!(expand_opaque_dashed_stroke_into(
            &line, false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &dash, offset,
            |a, b| ref_segs.push((a, b)), &mut rv, &mut rt,
        ));
        for x0 in [40.0f32, 103.25, 217.5] {
            let win = Some([x0, -200.0, x0 + 90.0, 400.0]);
            let mut got = Vec::new();
            let (mut v, mut t) = (Vec::new(), Vec::new());
            let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
                &line, false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &dash, offset,
                |a, b| got.push((a, b)), &mut v, &mut t, win,
            );
            assert!(ok && culled && !got.is_empty());
            for &(ga, gb) in &got {
                assert!(
                    ref_segs.iter().any(|&(ra, rb)| {
                        (ga[0] - ra[0]).abs() < 1e-3 && (ga[1] - ra[1]).abs() < 1e-3
                            && (gb[0] - rb[0]).abs() < 1e-3 && (gb[1] - rb[1]).abs() < 1e-3
                    }),
                    "clipped dash ({ga:?}..{gb:?}) not in unclipped reference at x0={x0}"
                );
            }
        }
    }

    // Multi-edge enter/exit/re-enter and acute miter tip just outside clip reaching inward.
    let reenter = [[-50.0f32, 10.0], [50.0, 10.0], [50.0, 30.0], [-50.0, 30.0], [-50.0, 50.0], [50.0, 50.0]];
    let s4 = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([4.0, 4.0]);
    let (mut cv, mut ct, mut uv, mut ut) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let culled = expand_stroke_clipped_into(&reenter, false, 2.0, &s4, &mut cv, &mut ct, Some([-10.0, 0.0, 10.0, 60.0]));
    expand_stroke_clipped_into(&reenter, false, 2.0, &s4, &mut uv, &mut ut, None);
    assert!(culled && ct.len() < ut.len());
    for y in [10.0f32, 30.0, 50.0] {
        for x in [-9.0, -5.0, -1.0, 3.0, 7.0] {
            assert_eq!(hits_at(&cv, &ct, [x, y]), hits_at(&uv, &ut, [x, y]), "mismatch at ({x},{y})");
        }
    }
    let miter_poly = [[0.0f32, 0.0], [20.0, 2.0], [0.0, 4.0]];
    let miter_style = StrokeStyle::new()
        .with_cap(LineCap::Butt).with_join(LineJoin::Miter).with_miter_limit(12.0).with_dash_array([50.0, 2.0]);
    expand_stroke_clipped_into(&miter_poly, false, 4.0, &miter_style, &mut cv, &mut ct, Some([21.0, -10.0, 50.0, 14.0]));
    expand_stroke_clipped_into(&miter_poly, false, 4.0, &miter_style, &mut uv, &mut ut, None);
    assert_eq!(hits_at(&uv, &ut, [25.0, 2.0]), 1);
    assert_eq!(hits_at(&cv, &ct, [25.0, 2.0]), 1, "miter tip reaching into clip must survive");

    // Closed polyline: points[0] inside keeps wrap-around join; points[0] outside adds no false chord.
    let sq = [[0.0f32, 0.0], [100.0, 0.0], [100.0, 100.0], [0.0, 100.0]];
    let wrap_style = StrokeStyle::new()
        .with_cap(LineCap::Butt).with_join(LineJoin::Miter).with_dash_array([12.0, 8.0]).with_dash_offset(6.0);
    assert!(expand_stroke_clipped_into(&sq, true, 4.0, &wrap_style, &mut cv, &mut ct, Some([-10.0, -10.0, 20.0, 20.0])));
    assert_eq!(hits_at(&cv, &ct, [-1.5, -1.5]), 1, "wrap-around miter at points[0] preserved");
    assert!(expand_stroke_clipped_into(&sq, true, 4.0, &wrap_style, &mut cv, &mut ct, Some([80.0, 80.0, 110.0, 110.0])));
    assert_eq!(hits_at(&cv, &ct, [50.0, 50.0]), 0, "no false cross-screen chord when points[0] culled");
    assert_eq!(hits_at(&cv, &ct, [0.0, 0.0]), 0);

    // Fully off-screen & empty/inverted clips emit 0 pieces with clip_culled = true (not solid).
    for bad_clip in [Some([500.0f32, 500.0, 600.0, 600.0]), Some([10.0, 10.0, 10.0, 10.0]), Some([20.0, 0.0, 10.0, 10.0])] {
        let mut segs = Vec::new();
        let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
            &[[0.0, 0.0], [100.0, 0.0]], false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &[2.0, 4.0], 0.0,
            |a, b| segs.push((a, b)), &mut cv, &mut ct, bad_clip,
        );
        assert!(ok && culled && segs.is_empty() && ct.is_empty());
        assert!(expand_stroke_clipped_into(&[[0.0, 0.0], [100.0, 0.0]], false, 2.0, &style, &mut cv, &mut ct, bad_clip));
        assert!(ct.is_empty());
    }

    // Fully enclosed line stays unclipped (`clip_culled == false`).
    let mut segs = Vec::new();
    let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
        &[[10.0, 10.0], [30.0, 10.0]], false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &[2.0, 4.0], 0.0,
        |a, b| segs.push((a, b)), &mut cv, &mut ct, Some([0.0, 0.0, 100.0, 100.0]),
    );
    assert!(ok && !culled && segs.len() == 4);

    // Trailing round dot is suppressed when the end is clipped; zero-length gaps merge cleanly.
    segs.clear();
    let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
        &[[0.0, 0.0], [100.0, 0.0]], false, 2.0, LineCap::Round, LineJoin::Round, 4.0, &[0.0, 4.0], 0.0,
        |a, b| segs.push((a, b)), &mut cv, &mut ct, Some([0.0, -5.0, 10.0, 5.0]),
    );
    assert!(ok && culled && segs.iter().all(|&(a, _)| a[0] <= 16.0));
    segs.clear();
    let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
        &[[0.0, 0.0], [100.0, 0.0]], false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &[2.0, 0.0, 2.0, 4.0], 0.0,
        |a, b| segs.push((a, b)), &mut cv, &mut ct, Some([10.0, -5.0, 20.0, 5.0]),
    );
    assert!(ok && culled && segs.iter().all(|&(a, b)| (b[0] - a[0] - 4.0).abs() < 1e-4));

    // Microscopic dash inside clip still falls back to solid (`clip_culled == false`).
    let micro = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([1e-3, 1e-3]);
    segs.clear();
    let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
        &[[-1000.0, 0.0], [1000.0, 0.0]], false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &[1e-3, 1e-3], 0.0,
        |a, b| segs.push((a, b)), &mut cv, &mut ct, Some([0.0, -5.0, 50.0, 5.0]),
    );
    assert!(!ok && !culled);
    assert!(!expand_stroke_clipped_into(&[[-1000.0, 0.0], [1000.0, 0.0]], false, 2.0, &micro, &mut cv, &mut ct, Some([0.0, -5.0, 50.0, 5.0])));
    assert!((mesh_area(&cv, &ct) - 4000.0).abs() < 1.0);

    // ULP-stalled tiny dash at a corner-touching clip must terminate immediately as solid.
    let ulp_line = [[-100_005.0f32, 99_995.0], [99_995.0, -100_005.0]];
    let tiny = 2.0_f32.powi(-39);
    let ulp_clip = Some([0.0, 0.0, 100.0, 100.0]);
    segs.clear();
    let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
        &ulp_line, false, 2.0, LineCap::Butt, LineJoin::Round, 4.0, &[tiny, tiny], 0.0,
        |a, b| segs.push((a, b)), &mut cv, &mut ct, ulp_clip,
    );
    assert!(!ok && !culled);
    let ulp_style = StrokeStyle::new().with_cap(LineCap::Butt).with_join(LineJoin::Round).with_dash_array([tiny, tiny]);
    assert!(!expand_stroke_clipped_into(&ulp_line, false, 2.0, &ulp_style, &mut cv, &mut ct, ulp_clip));
    assert!(mesh_area(&cv, &ct) > 500_000.0);

    // Endpoint-only and near-endpoint tiny dashes must not drop the prefix jump back to 0.0.
    let end_line = [[-200_005.0f32, 0.0], [-5.0, 0.0]];
    for cap in [LineCap::Butt, LineCap::Round] {
        segs.clear();
        let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
            &end_line, false, 2.0, cap, LineJoin::Round, 4.0, &[tiny, tiny], 0.0,
            |a, b| segs.push((a, b)), &mut cv, &mut ct, ulp_clip,
        );
        assert!(!ok && !culled, "endpoint-only {cap:?} must fall back to solid");
        let st = StrokeStyle::new().with_cap(cap).with_join(LineJoin::Round).with_dash_array([tiny, tiny]);
        assert!(!expand_stroke_clipped_into(&end_line, false, 2.0, &st, &mut cv, &mut ct, ulp_clip));
        assert!(mesh_area(&cv, &ct) > 350_000.0);
    }
    let mut scratch = super::dash::DashScratch::new();
    let mut clipped = false;
    let near_rect = Some([100_000.0 - 2.0_f64.powi(-36), -1.0, 100_005.0, 1.0]);
    for cap in [LineCap::Butt, LineCap::Round] {
        assert!(matches!(
            super::dash::dash_polyline_into(
                &[[-100_000.0, 0.0], [100_000.0, 0.0]], false, &[tiny, tiny], 0.0, cap, near_rect, &mut clipped, &mut scratch,
            ),
            super::dash::DashOutcome::Solid
        ));
        assert!(!clipped);
        assert!(matches!(
            super::dash::dash_straight_segment(
                end_line[0], end_line[1], &[tiny, tiny], 0.0, cap, near_rect, &mut clipped, &mut |_, _| {},
            ),
            super::dash::DashStraightOutcome::Solid
        ));
        assert!(!clipped);
    }
    assert_eq!(super::dash::prefix_period_jump(200_000.0 - 1e-12, 200_000.0, 2.0_f64.powi(-38)), None);
    let near10 = Some([5.0 - 1e-12, -1.0, 10.0, 1.0]);
    let _ = super::dash::dash_polyline_into(
        &[[-5.0, 0.0], [5.0, 0.0]], false, &[tiny, tiny], 0.0, LineCap::Butt, near10, &mut clipped, &mut scratch,
    );
    let _ = super::dash::dash_straight_segment(
        [0.0, 0.0], [10.0, 0.0], &[tiny, tiny], 0.0, LineCap::Butt, near10, &mut clipped, &mut |_, _| {},
    );

    // Merged zero-gap pieces use identical accounting unclipped and under an enclosing clip.
    let merged_line = [[0.0f32, 0.0], [40_000.0, 0.0]];
    let merged_style = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([2.0, 0.0, 2.0, 4.0]);
    for c in [None, Some([-100.0, -100.0, 40_100.0, 100.0])] {
        segs.clear();
        let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
            &merged_line, false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &[2.0, 0.0, 2.0, 4.0], 0.0,
            |a, b| segs.push((a, b)), &mut cv, &mut ct, c,
        );
        assert!(ok && !culled && segs.len() == 5_000, "clip={c:?} got {}", segs.len());
        assert!(!expand_stroke_clipped_into(&merged_line, false, 2.0, &merged_style, &mut cv, &mut ct, c));
        assert!((mesh_area(&cv, &ct) - 40_000.0).abs() < 1.0);
    }

    // Sub-DASH_EPS positive gaps still cull disjoint/empty clips before falling back to solid.
    let sub_eps_style = StrokeStyle::new().with_cap(LineCap::Butt).with_dash_array([2.0, 1e-13]);
    let line100 = [[0.0f32, 0.0], [100.0, 0.0]];
    for c in [Some([500.0, 500.0, 600.0, 600.0]), Some([10.0, 10.0, 10.0, 10.0])] {
        segs.clear();
        let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
            &line100, false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &[2.0, 1e-13], 0.0,
            |a, b| segs.push((a, b)), &mut cv, &mut ct, c,
        );
        assert!(ok && culled && segs.is_empty() && ct.is_empty());
        assert!(expand_stroke_clipped_into(&line100, false, 2.0, &sub_eps_style, &mut cv, &mut ct, c));
        assert!(ct.is_empty());
    }
    segs.clear();
    let (ok, culled) = expand_opaque_dashed_stroke_clipped_into(
        &line100, false, 2.0, LineCap::Butt, LineJoin::Miter, 4.0, &[2.0, 1e-13], 0.0,
        |a, b| segs.push((a, b)), &mut cv, &mut ct, Some([0.0, -5.0, 50.0, 5.0]),
    );
    assert!(!ok && !culled);
    assert!(!expand_stroke_clipped_into(&line100, false, 2.0, &sub_eps_style, &mut cv, &mut ct, Some([0.0, -5.0, 50.0, 5.0])));
    assert!((mesh_area(&cv, &ct) - 200.0).abs() < 1.0);
}