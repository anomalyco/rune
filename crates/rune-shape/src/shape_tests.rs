use super::*;

fn area(points: &[[f32; 2]], tris: &[([usize; 3], u32)]) -> f32 {
    tris.iter()
        .map(|([a, b, c], _)| {
            let (a, b, c) = (points[*a], points[*b], points[*c]);
            ((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])).abs() * 0.5
        })
        .sum()
}

#[test]
fn a_concave_polygon_triangulates_to_its_area_with_boundary_edges_marked() {
    // An L shape, clockwise in y-down screen space.
    let l = [
        [0.0, 0.0],
        [20.0, 0.0],
        [20.0, 10.0],
        [10.0, 10.0],
        [10.0, 30.0],
        [0.0, 30.0],
    ];
    let tris = triangulate(&l);
    assert_eq!(tris.len(), 4);
    assert!((area(&l, &tris) - 400.0).abs() < 1e-3);
    let boundary_edges: u32 = tris.iter().map(|(_, m)| m.count_ones()).sum();
    assert_eq!(
        boundary_edges, 6,
        "every polygon edge once, no interior edge"
    );
}

#[test]
fn a_waveform_envelope_triangulates_completely() {
    let top: Vec<[f32; 2]> = (0..200)
        .map(|i| [i as f32, 20.0 - ((i as f32) * 0.2).sin().abs() * 18.0 - 1.0])
        .collect();
    let mut env = top.clone();
    env.extend(top.iter().rev().map(|p| [p[0], 40.0 - p[1]]));
    let tris = triangulate(&env);
    assert_eq!(tris.len(), env.len() - 2);
    let exact: f32 = (0..env.len())
        .map(|i| {
            let (a, b) = (env[i], env[(i + 1) % env.len()]);
            a[0] * b[1] - b[0] * a[1]
        })
        .sum::<f32>()
        .abs()
        * 0.5;
    assert!((area(&env, &tris) - exact).abs() < exact * 1e-3);
}

#[test]
fn curves_flatten_within_tolerance_and_end_on_their_points() {
    let p = Path::new()
        .move_to([0.0, 0.0])
        .cubic_to([0.0, 50.0], [100.0, 50.0], [100.0, 0.0])
        .close();
    let s = &p.subpaths[0];
    assert!(s.closed);
    assert_eq!(*s.points.last().unwrap(), [100.0, 0.0]);
    let mid = s.points[s.points.len() / 2];
    assert!((mid[1] - 37.5).abs() < 1.0, "{mid:?}");
}

fn strokes(s: &Shape) -> Vec<Vec<[f32; 2]>> {
    s.ops.iter().filter_map(|op| if let Op::Stroke { points, .. } = op { Some(points.clone()) } else { None }).collect()
}

fn fill_alpha(s: &Shape) -> Option<f32> {
    s.ops.iter().find_map(|op| if let Op::Fill { color, .. } = op { Some(color.a) } else { None })
}

#[test]
fn a_drawn_shape_traces_its_strokes_in_order_and_lands_its_head_last() {
    // A connector: an L-shaped line 100 points long, a second 20-point run, then its head.
    let s = Shape::new()
        .stroke(vec![[0.0, 0.0], [0.0, 60.0], [40.0, 60.0]], 1.0, Color::WHITE)
        .stroke(vec![[40.0, 70.0], [40.0, 90.0]], 1.0, Color::WHITE)
        .fill(vec![[36.0, 90.0], [44.0, 90.0], [40.0, 96.0]], Color::WHITE);
    assert_eq!(strokes(&s.drawn(0.0)), Vec::<Vec<[f32; 2]>>::new(), "nothing drawn yet");
    assert_eq!(fill_alpha(&s.drawn(0.0)), None);
    // 60 of 120 points: down the first leg, not yet round the corner.
    assert_eq!(strokes(&s.drawn(0.5)), vec![vec![[0.0, 0.0], [0.0, 60.0]]]);
    // 80 points: round the corner, halfway along the second leg.
    assert_eq!(strokes(&s.drawn(80.0 / 120.0)), vec![vec![[0.0, 0.0], [0.0, 60.0], [20.0, 60.0]]]);
    // The head fades in over the last 8 points of line.
    assert_eq!(fill_alpha(&s.drawn(108.0 / 120.0)), None);
    let a = fill_alpha(&s.drawn(116.0 / 120.0)).unwrap();
    assert!((a - 0.5).abs() < 1e-4, "{a}");
    assert_eq!(s.drawn(1.0), s, "drawn whole");
    assert_eq!(s.drawn(f32::NAN), s);
}

#[test]
fn a_closed_stroke_draws_on_round_to_its_start_and_fills_alone_fade() {
    let square = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    let s = Shape::new().stroke_with(square, true, 1.0, LineCap::Round, Color::WHITE);
    assert_eq!(strokes(&s.drawn(0.875)), vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 5.0]]]);
    let dot = Shape::new().fill(vec![[0.0, 0.0], [4.0, 0.0], [2.0, 4.0]], Color::WHITE);
    assert_eq!(fill_alpha(&dot.drawn(0.25)), Some(0.25));
}

#[test]
fn a_trimmed_shape_keeps_the_stretch_between_start_and_end() {
    let s = Shape::new()
        .stroke(vec![[0.0, 0.0], [0.0, 60.0], [40.0, 60.0]], 1.0, Color::WHITE)
        .stroke(vec![[40.0, 70.0], [40.0, 90.0]], 1.0, Color::WHITE);
    // 30 to 105 of 120 points: round the corner, then 5 points down the second stroke.
    assert_eq!(
        strokes(&s.trimmed(0.25, 0.875)),
        vec![vec![[0.0, 30.0], [0.0, 60.0], [40.0, 60.0]], vec![[40.0, 70.0], [40.0, 75.0]]]
    );
    // A cut on a vertex keeps no zero-length piece there.
    assert_eq!(strokes(&s.trimmed(0.5, 0.875)), vec![vec![[0.0, 60.0], [40.0, 60.0]], vec![[40.0, 70.0], [40.0, 75.0]]]);
    assert!(strokes(&s.trimmed(0.6, 0.6)).is_empty(), "nothing between equal ends");
    assert!(strokes(&s.trimmed(0.7, 0.2)).is_empty());
    assert_eq!(s.trimmed(0.0, 1.0), s);
    assert_eq!(s.trimmed(f32::NAN, f32::NAN), s);
    assert_eq!(s.trimmed(0.0, 0.5), s.drawn(0.5));
}

#[test]
fn a_closed_stroke_trims_across_its_closing_edge() {
    let square = vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0]];
    let s = Shape::new().stroke_with(square, true, 1.0, LineCap::Round, Color::WHITE);
    assert_eq!(strokes(&s.trimmed(0.625, 1.0)), vec![vec![[5.0, 10.0], [0.0, 10.0], [0.0, 0.0]]]);
}

#[test]
fn empty_and_degenerate_ops_are_dropped() {
    let s = Shape::new()
        .stroke(vec![[0.0, 0.0]], 1.0, Color::WHITE)
        .fill(vec![[0.0, 0.0], [1.0, 1.0]], Color::WHITE);
    assert!(s.is_empty());
}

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

fn rect_cw(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<[f32; 2]> {
    vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

fn rect_ccw(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<[f32; 2]> {
    vec![[x0, y0], [x0, y1], [x1, y1], [x1, y0]]
}

fn pentagram(cx: f32, cy: f32, r: f32) -> Vec<[f32; 2]> {
    let order = [0usize, 2, 4, 1, 3];
    order
        .iter()
        .map(|&k| {
            let a = k as f32 * std::f32::consts::TAU / 5.0 - std::f32::consts::FRAC_PI_2;
            [cx + a.cos() * r, cy + a.sin() * r]
        })
        .collect()
}

fn aa_edge_count(tris: &[([usize; 3], u32)]) -> u32 {
    tris.iter().map(|(_, m)| m.count_ones()).sum()
}

#[test]
fn compound_frame_cuts_transparent_hole_and_leaves_bridges_unmarked() {
    let contours = vec![rect_cw(0.0, 0.0, 200.0, 200.0), rect_ccw(50.0, 50.0, 150.0, 150.0)];
    let (verts, tris) = triangulate_compound(&contours, FillRule::NonZero);
    assert!((area(&verts, &tris) - 30_000.0).abs() < 1e-2, "area={}", area(&verts, &tris));
    assert_eq!(hits_at(&verts, &tris, [100.0, 100.0]), 0, "center hole must be uncovered");
    for pt in [[25.0, 100.0], [175.0, 100.0], [100.0, 25.0], [100.0, 175.0]] {
        assert_eq!(hits_at(&verts, &tris, pt), 1, "frame point {pt:?} covered once");
    }
    assert_eq!(aa_edge_count(&tris), 8, "4 outer + 4 hole boundary edges only; no bridge/diagonal AA");
    // Explicitly confirm no edge connecting an outer vertex to an inner vertex carries an AA bit.
    let is_outer = |p: [f32; 2]| p[0] == 0.0 || p[0] == 200.0 || p[1] == 0.0 || p[1] == 200.0;
    for &([ia, ib, ic], m) in &tris {
        for (bit, (u, v)) in [(1, (ia, ib)), (2, (ib, ic)), (4, (ic, ia))] {
            if is_outer(verts[u]) != is_outer(verts[v]) {
                assert_eq!(m & bit, 0, "bridge edge ({:?} -> {:?}) must not be AA-marked", verts[u], verts[v]);
            }
        }
    }
}

#[test]
fn same_winding_inner_ring_fills_under_nonzero_and_cuts_hole_under_evenodd() {
    let contours = vec![rect_cw(0.0, 0.0, 100.0, 100.0), rect_cw(25.0, 25.0, 75.0, 75.0)];
    let (vn, tn) = triangulate_compound(&contours, FillRule::NonZero);
    assert!((area(&vn, &tn) - 10_000.0).abs() < 1e-2);
    assert_eq!(hits_at(&vn, &tn, [50.0, 50.0]), 1, "NonZero covers inner ring once without double-fill");
    assert_eq!(aa_edge_count(&tn), 4, "redundant inner contour emits no AA edges");

    let (ve, te) = triangulate_compound(&contours, FillRule::EvenOdd);
    assert!((area(&ve, &te) - 7_500.0).abs() < 1e-2);
    assert_eq!(hits_at(&ve, &te, [50.0, 50.0]), 0, "EvenOdd cuts transparent hole");
    assert_eq!(hits_at(&ve, &te, [10.0, 50.0]), 1);
    assert_eq!(aa_edge_count(&te), 8);
}

#[test]
fn multiple_holes_and_concave_outer_visibility_triangulate_cleanly() {
    // Concave U-shaped outer polygon with a hanging prong that blocks direct horizontal rays
    // from a hole in the left lobe to the right outer wall.
    let u_outer = vec![
        [0.0, 0.0], [100.0, 0.0], [100.0, 80.0], [120.0, 80.0],
        [120.0, 0.0], [220.0, 0.0], [220.0, 160.0], [0.0, 160.0],
    ];
    let left_hole = rect_ccw(20.0, 20.0, 70.0, 60.0);
    let right_hole = rect_ccw(150.0, 20.0, 200.0, 60.0);
    let bottom_hole = rect_ccw(60.0, 100.0, 160.0, 140.0);
    let expected_area = (220.0 * 160.0 - 20.0 * 80.0) - (50.0 * 40.0 + 50.0 * 40.0 + 100.0 * 40.0);
    let (verts, tris) = triangulate_compound(
        &[u_outer, left_hole, right_hole, bottom_hole],
        FillRule::NonZero,
    );
    assert!((area(&verts, &tris) - expected_area).abs() < 1e-1, "got {}", area(&verts, &tris));
    assert_eq!(hits_at(&verts, &tris, [45.0, 40.0]), 0, "left hole");
    assert_eq!(hits_at(&verts, &tris, [175.0, 40.0]), 0, "right hole");
    assert_eq!(hits_at(&verts, &tris, [110.0, 120.0]), 0, "bottom hole");
    assert_eq!(hits_at(&verts, &tris, [110.0, 40.0]), 0, "outside notch");
    assert_eq!(hits_at(&verts, &tris, [10.0, 40.0]), 1);
    assert_eq!(hits_at(&verts, &tris, [110.0, 90.0]), 1);
    assert_eq!(aa_edge_count(&tris), 8 + 4 + 4 + 4);
}

#[test]
fn nested_island_inside_hole_and_four_level_bullseye() {
    let contours = vec![
        rect_cw(0.0, 0.0, 200.0, 200.0),
        rect_ccw(20.0, 20.0, 180.0, 180.0),
        rect_cw(40.0, 40.0, 160.0, 160.0),
        rect_ccw(70.0, 70.0, 130.0, 130.0),
    ];
    let expected = (200.0 * 200.0 - 160.0 * 160.0) + (120.0 * 120.0 - 60.0 * 60.0);
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        let (verts, tris) = triangulate_compound(&contours, rule);
        assert!((area(&verts, &tris) - expected).abs() < 1e-1, "{rule:?}: {}", area(&verts, &tris));
        assert_eq!(hits_at(&verts, &tris, [10.0, 100.0]), 1, "outer ring");
        assert_eq!(hits_at(&verts, &tris, [30.0, 100.0]), 0, "outer hole");
        assert_eq!(hits_at(&verts, &tris, [55.0, 100.0]), 1, "island ring");
        assert_eq!(hits_at(&verts, &tris, [100.0, 100.0]), 0, "inner hole");
        assert_eq!(aa_edge_count(&tris), 16);
    }
}

#[test]
fn self_crossing_pentagram_star_respects_nonzero_and_evenodd() {
    let star = vec![pentagram(100.0, 100.0, 80.0)];
    let (vn, tn) = triangulate_compound(&star, FillRule::NonZero);
    let (ve, te) = triangulate_compound(&star, FillRule::EvenOdd);

    // NonZero fills the center pentagon once with no interior AA edges.
    assert_eq!(hits_at(&vn, &tn, [100.0, 100.0]), 1, "NonZero fills star center");
    assert_eq!(hits_at(&vn, &tn, [100.0, 35.0]), 1, "NonZero fills top spike");
    assert_eq!(aa_edge_count(&tn), 10, "NonZero pentagram has only 10 outer boundary edges");

    // EvenOdd leaves the center pentagon empty while filling all 5 spikes.
    assert_eq!(hits_at(&ve, &te, [100.0, 100.0]), 0, "EvenOdd leaves star center hollow");
    assert_eq!(hits_at(&ve, &te, [100.0, 35.0]), 1, "EvenOdd fills top spike");
    assert_eq!(aa_edge_count(&te), 15, "EvenOdd pentagram has 5 triangular spikes = 15 boundary edges");
    assert!(area(&vn, &tn) > area(&ve, &te) + 1000.0, "NonZero area must exceed EvenOdd by inner pentagon");
}

#[test]
fn self_intersecting_zero_net_area_bowtie_and_figure_eight_fill_both_lobes() {
    let bowtie = vec![vec![[0.0, 0.0], [30.0, 30.0], [30.0, 0.0], [0.0, 30.0]]];
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        let (verts, tris) = triangulate_compound(&bowtie, rule);
        assert!((area(&verts, &tris) - 450.0).abs() < 1e-2, "{rule:?}: area={}", area(&verts, &tris));
        assert_eq!(hits_at(&verts, &tris, [5.0, 15.0]), 1, "{rule:?}: left lobe filled");
        assert_eq!(hits_at(&verts, &tris, [25.0, 15.0]), 1, "{rule:?}: right lobe filled");
        assert_eq!(hits_at(&verts, &tris, [15.0, 5.0]), 0, "{rule:?}: top exterior empty");
        assert_eq!(hits_at(&verts, &tris, [15.0, 25.0]), 0, "{rule:?}: bottom exterior empty");
        assert_eq!(aa_edge_count(&tris), 6, "{rule:?}: 3 outer boundary edges per lobe");
    }

    // Pinched figure-eight touching at the shared center vertex (also zero net signed area).
    let pinched = vec![vec![
        [0.0, 0.0],
        [15.0, 15.0],
        [30.0, 0.0],
        [30.0, 30.0],
        [15.0, 15.0],
        [0.0, 30.0],
    ]];
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        let (verts, tris) = triangulate_compound(&pinched, rule);
        assert!((area(&verts, &tris) - 450.0).abs() < 1e-2, "{rule:?}: area={}", area(&verts, &tris));
        assert_eq!(hits_at(&verts, &tris, [5.0, 15.0]), 1, "{rule:?}: left lobe filled");
        assert_eq!(hits_at(&verts, &tris, [25.0, 15.0]), 1, "{rule:?}: right lobe filled");
    }
}

#[test]
fn overlapping_contours_merge_under_nonzero_and_xor_under_evenodd() {
    let contours = vec![rect_cw(0.0, 0.0, 100.0, 100.0), rect_cw(50.0, 50.0, 150.0, 150.0)];
    let (vn, tn) = triangulate_compound(&contours, FillRule::NonZero);
    assert!((area(&vn, &tn) - 17_500.0).abs() < 1e-1, "union area={}", area(&vn, &tn));
    assert_eq!(hits_at(&vn, &tn, [75.0, 75.0]), 1, "overlap filled once without double-blending");
    assert_eq!(aa_edge_count(&tn), 8, "8-edge union outline");

    let (ve, te) = triangulate_compound(&contours, FillRule::EvenOdd);
    assert!((area(&ve, &te) - 15_000.0).abs() < 1e-1, "xor area={}", area(&ve, &te));
    assert_eq!(hits_at(&ve, &te, [75.0, 75.0]), 0, "overlap hollow under EvenOdd");
    assert_eq!(hits_at(&ve, &te, [25.0, 25.0]), 1);
    assert_eq!(hits_at(&ve, &te, [125.0, 125.0]), 1);
}

#[test]
fn compound_edges_handle_empty_degenerate_non_finite_and_trimming() {
    let empty = Shape::new().fill_path_with(&Path::new(), FillRule::EvenOdd, Color::WHITE);
    assert!(empty.is_empty());

    let degenerate = vec![
        vec![[0.0, 0.0], [10.0, 0.0], [20.0, 0.0]],
        vec![[0.0, 0.0], [10.0, 10.0], [20.0, 20.0]],
        vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [10.0, 0.0]],
        vec![[f32::NAN, 0.0], [10.0, 0.0], [10.0, 10.0]],
        vec![[f32::INFINITY, 0.0], [10.0, 0.0], [10.0, 10.0]],
    ];
    let (_, tris) = triangulate_compound(&degenerate, FillRule::NonZero);
    assert!(tris.is_empty());

    // Duplicate closing vertex matches clean polygon.
    let closed_dup = vec![vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 10.0], [0.0, 0.0]]];
    let (v, t) = triangulate_compound(&closed_dup, FillRule::NonZero);
    assert!((area(&v, &t) - 100.0).abs() < 1e-2);

    // Single compound fill does not self-overlap; drawn() fades it.
    let path = Path::new()
        .move_to([0.0, 0.0]).line_to([40.0, 0.0]).line_to([40.0, 40.0]).line_to([0.0, 40.0]).close()
        .move_to([10.0, 10.0]).line_to([10.0, 30.0]).line_to([30.0, 30.0]).line_to([30.0, 10.0]).close();
    let s = Shape::new().fill_path(&path, Color::WHITE);
    assert!(!s.overlaps());
    let half = s.drawn(0.5);
    match &half.ops[0] {
        Op::FillCompound { color, rule, .. } => {
            assert_eq!(*rule, FillRule::NonZero);
            assert!((color.a - 0.5).abs() < 1e-4);
        }
        other => panic!("expected FillCompound, got {other:?}"),
    }
}

#[test]
fn curved_bezier_ring_and_touching_hole_triangulate_without_overlap() {
    // Approximate a circle with 4 cubic Bezier arcs.
    let add_circle = |mut p: Path, cx: f32, cy: f32, r: f32, ccw: bool| -> Path {
        let k = r * 0.552_284_8;
        if !ccw {
            p = p.move_to([cx + r, cy])
                .cubic_to([cx + r, cy + k], [cx + k, cy + r], [cx, cy + r])
                .cubic_to([cx - k, cy + r], [cx - r, cy + k], [cx - r, cy])
                .cubic_to([cx - r, cy - k], [cx - k, cy - r], [cx, cy - r])
                .cubic_to([cx + k, cy - r], [cx + r, cy - k], [cx + r, cy])
                .close();
        } else {
            p = p.move_to([cx + r, cy])
                .cubic_to([cx + r, cy - k], [cx + k, cy - r], [cx, cy - r])
                .cubic_to([cx - k, cy - r], [cx - r, cy - k], [cx - r, cy])
                .cubic_to([cx - r, cy + k], [cx - k, cy + r], [cx, cy + r])
                .cubic_to([cx + k, cy + r], [cx + r, cy + k], [cx + r, cy])
                .close();
        }
        p
    };
    let ring = add_circle(add_circle(Path::new(), 50.0, 50.0, 40.0, false), 50.0, 50.0, 20.0, true);
    let contours: Vec<Vec<[f32; 2]>> = ring.subpaths.iter().map(|s| s.points.clone()).collect();
    let (verts, tris) = triangulate_compound(&contours, FillRule::NonZero);
    let expected = std::f32::consts::PI * (40.0 * 40.0 - 20.0 * 20.0);
    assert!((area(&verts, &tris) - expected).abs() < 40.0, "got {}", area(&verts, &tris));
    assert_eq!(hits_at(&verts, &tris, [50.0, 50.0]), 0, "center hole empty");
    assert_eq!(hits_at(&verts, &tris, [80.0, 50.0]), 1, "ring wall covered once");

    // Hole whose corner touches the outer boundary edge.
    let touching = vec![
        rect_cw(0.0, 0.0, 100.0, 100.0),
        vec![[50.0, 0.0], [25.0, 50.0], [50.0, 75.0], [75.0, 50.0]],
    ];
    let (vt, tt) = triangulate_compound(&touching, FillRule::EvenOdd);
    assert_eq!(hits_at(&vt, &tt, [50.0, 40.0]), 0, "touching diamond hole empty");
    assert_eq!(hits_at(&vt, &tt, [10.0, 50.0]), 1);
    assert_eq!(hits_at(&vt, &tt, [90.0, 50.0]), 1);
    let hole_area = 0.5 * 50.0 * 75.0;
    assert!((area(&vt, &tt) - (10_000.0 - hole_area)).abs() < 1e-1, "got {}", area(&vt, &tt));
}

#[test]
fn rect_ops_validate_bounds_sanitize_radii_overlap_and_trim() {
    let empty = Shape::new()
        .rect([0.0, 0.0, 0.0, 10.0], Color::WHITE)
        .rect([0.0, 0.0, 10.0, -1.0], Color::WHITE)
        .rect([f32::NAN, 0.0, 10.0, 10.0], Color::WHITE)
        .rounded_rect([0.0, f32::INFINITY, 10.0, 10.0], 2.0, Color::WHITE);
    assert!(empty.is_empty());

    let one = Shape::new().rounded_rect_corners([1.0, 2.0, 10.0, 20.0], [3.0, -1.0, f32::NAN, 4.0], Color::WHITE);
    assert!(!one.is_empty());
    assert!(!one.overlaps(), "single rect cannot overlap itself");
    assert_eq!(
        one.ops,
        vec![Op::RectCorners(Box::new(RectCornersOp {
            rect: [1.0, 2.0, 10.0, 20.0],
            radii: [3.0, 0.0, 0.0, 4.0],
            color: Color::WHITE,
        }))]
    );

    // Uniform rect, rounded_rect, and uniform rounded_rect_corners stay inline in Op::Rect.
    let uniform = Shape::new()
        .rect([1.0, 2.0, 10.0, 20.0], Color::WHITE)
        .rounded_rect([1.0, 2.0, 10.0, 20.0], 4.0, Color::WHITE)
        .rounded_rect_corners([1.0, 2.0, 10.0, 20.0], [4.0; 4], Color::WHITE);
    assert_eq!(
        uniform.ops,
        vec![
            Op::Rect { rect: [1.0, 2.0, 10.0, 20.0], radius: 0.0, color: Color::WHITE },
            Op::Rect { rect: [1.0, 2.0, 10.0, 20.0], radius: 4.0, color: Color::WHITE },
            Op::Rect { rect: [1.0, 2.0, 10.0, 20.0], radius: 4.0, color: Color::WHITE },
        ]
    );

    let two = one.clone().rect([4.0, 5.0, 6.0, 7.0], Color::BLACK);
    assert!(two.overlaps(), "two rects can overlap");

    let half = one.drawn(0.5);
    assert_eq!(
        half.ops,
        vec![Op::RectCorners(Box::new(RectCornersOp {
            rect: [1.0, 2.0, 10.0, 20.0],
            radii: [3.0, 0.0, 0.0, 4.0],
            color: Color { a: 0.5, ..Color::WHITE },
        }))]
    );
    assert!(one.drawn(0.0).is_empty());
}

#[test]
fn triangles_op_handles_empty_short_truncation_overlap_and_trim() {
    let empty = Shape::new()
        .triangles(Vec::<[f32; 2]>::new(), [Color::WHITE])
        .triangles([[0.0, 0.0], [10.0, 0.0]], [Color::WHITE])
        .triangles([[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]], Vec::<Color>::new());
    assert!(empty.is_empty());

    // Trailing incomplete vertices and excess colors beyond the triangle count are trimmed.
    let one = Shape::new().triangles(
        [[0.0, 0.0], [10.0, 0.0], [0.0, 10.0], [5.0, 5.0], [6.0, 6.0]],
        [Color::WHITE, Color::BLACK],
    );
    assert!(!one.is_empty());
    assert!(!one.overlaps(), "single triangle mesh does not force layer isolation");
    assert_eq!(
        one.ops,
        vec![Op::Tris(Box::new(TrisOp {
            points: vec![[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]],
            colors: vec![Color::WHITE],
        }))]
    );

    // Combining triangles with another op reports overlap.
    let with_stroke = one.clone().line([0.0, 0.0], [10.0, 0.0], 1.0, LineCap::Butt, Color::BLACK);
    assert!(with_stroke.overlaps());

    // Short color list is kept and all colors fade proportionally under drawn()/trimmed().
    let two = Shape::new().triangles(
        [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
        [Color::WHITE],
    );
    assert_eq!(
        two.drawn(0.5).ops,
        vec![Op::Tris(Box::new(TrisOp {
            points: vec![[0.0, 0.0], [10.0, 0.0], [10.0, 10.0], [0.0, 0.0], [10.0, 10.0], [0.0, 10.0]],
            colors: vec![Color { a: 0.5, ..Color::WHITE }],
        }))]
    );
    assert!(two.drawn(0.0).is_empty());
}

#[test]
fn crisp_fill_builders_clear_anti_alias_and_survive_trim_and_rotate() {
    let tri = [[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]];
    let ring_d = "M0 0 H20 V20 H0 Z M5 5 H15 V15 H5 Z";
    let ring_path = Path::from_svg(ring_d);
    let area = Area::new(&ring_path, FillRule::EvenOdd);

    // Empty / degenerate inputs still add nothing.
    let empty = Shape::new()
        .fill_crisp([[0.0, 0.0], [1.0, 1.0]], Color::BLACK)
        .fill_path_crisp(&Path::new(), Color::BLACK)
        .fill_svg_crisp("", Color::BLACK)
        .fill_svg_crisp_with("M0 0 L5 5", FillRule::EvenOdd, Color::BLACK)
        .fill_area_crisp(&Area::new(&Path::new(), FillRule::NonZero), Color::BLACK);
    assert!(empty.is_empty());

    // SVG crisp builders match path crisp builders and differ from antialiased defaults.
    let svg_nz = Shape::new().fill_svg_crisp(ring_d, Color::BLACK);
    assert_eq!(svg_nz, Shape::new().fill_path_crisp(&ring_path, Color::BLACK));
    assert_ne!(svg_nz, Shape::new().fill_svg(ring_d, Color::BLACK));
    assert!(!svg_nz.overlaps(), "single crisp compound fill needs no isolation layer");

    let svg_eo = Shape::new().fill_svg_crisp_with(ring_d, FillRule::EvenOdd, Color::BLACK);
    assert_eq!(svg_eo, Shape::new().fill_path_crisp_with(&ring_path, FillRule::EvenOdd, Color::BLACK));
    assert_ne!(svg_eo, Shape::new().fill_svg_with(ring_d, FillRule::EvenOdd, Color::BLACK));

    let combined = Shape::new()
        .fill_crisp(tri, Color::BLACK)
        .fill_path_crisp_with(&ring_path, FillRule::EvenOdd, Color::BLACK)
        .fill_area_crisp(&area, Color::BLACK);
    let check_all_crisp = |sh: &Shape, label: &str| {
        assert_eq!(sh.ops.len(), 3, "{label}");
        assert!(matches!(sh.ops[0], Op::Fill { anti_alias: false, .. }), "{label}: Fill");
        assert!(
            matches!(sh.ops[1], Op::FillCompound { rule: FillRule::EvenOdd, anti_alias: false, .. }),
            "{label}: FillCompound"
        );
        assert!(matches!(sh.ops[2], Op::FillArea { anti_alias: false, .. }), "{label}: FillArea");
    };
    check_all_crisp(&combined, "original");
    check_all_crisp(&combined.drawn(0.5), "drawn(0.5)");
    check_all_crisp(&combined.trimmed(0.0, 0.5), "trimmed");
    check_all_crisp(&combined.rotated(0.4, [10.0, 10.0]), "rotated");

    // Default builders keep anti_alias == true.
    let smooth = Shape::new()
        .fill(tri, Color::BLACK)
        .fill_svg(ring_d, Color::BLACK)
        .fill_area(&area, Color::BLACK);
    assert!(matches!(smooth.ops[0], Op::Fill { anti_alias: true, .. }));
    assert!(matches!(smooth.ops[1], Op::FillCompound { anti_alias: true, .. }));
    assert!(matches!(smooth.ops[2], Op::FillArea { anti_alias: true, .. }));
}

#[test]
fn with_capacity_and_clear_preserve_op_buffer_capacity() {
    let mut sh = Shape::with_capacity(64);
    assert!(sh.is_empty());
    assert!(sh.ops.capacity() >= 64);
    sh = sh.view_box(100.0, 50.0).rect([0.0, 0.0, 10.0, 20.0], Color::WHITE);
    assert_eq!(sh.ops.len(), 1);
    assert_eq!(sh.view_box, Some([100.0, 50.0]));
    let cap = sh.ops.capacity();
    sh.clear();
    assert!(sh.is_empty());
    assert_eq!(sh.view_box, None);
    assert_eq!(sh.ops.capacity(), cap);
}

#[test]
fn packed_op_size_retained_bytes_and_transforms_cover_all_boxed_variants() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Op>(), 48);

    // 1. Uniform Op::Rect allocates zero extra heap beyond Vec<Op>; non-uniform Op::RectCorners adds RectCornersOp.
    let uniform = Shape::new().rounded_rect([0.0, 0.0, 20.0, 10.0], 3.0, Color::WHITE);
    assert_eq!(uniform.retained_bytes(), uniform.ops.capacity() * std::mem::size_of::<Op>());

    let corners = Shape::new().rounded_rect_corners([0.0, 0.0, 20.0, 10.0], [3.0, 1.0, 0.0, 2.0], Color::WHITE);
    assert_eq!(
        corners.retained_bytes(),
        corners.ops.capacity() * std::mem::size_of::<Op>() + std::mem::size_of::<RectCornersOp>()
    );

    // 2. Boxed StrokeStyled/Tris ops and arena-backed Gradient ops account for owned buffers.
    let style = StrokeStyle::new().with_join(LineJoin::Miter).with_dash_array([4.0, 2.0]);
    let styled = Shape::new().stroke_styled([[0.0, 0.0], [10.0, 0.0], [10.0, 10.0]], false, 2.0, style, Color::WHITE);
    let Op::StrokeStyled(st) = &styled.ops[0] else { panic!("expected Op::StrokeStyled") };
    assert_eq!(
        styled.retained_bytes(),
        styled.ops.capacity() * std::mem::size_of::<Op>()
            + std::mem::size_of::<StyledStrokeOp>()
            + st.points.capacity() * std::mem::size_of::<[f32; 2]>()
            + st.style.heap_bytes()
    );

    let tris = Shape::new().triangles([[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]], [Color::WHITE]);
    let Op::Tris(tr) = &tris.ops[0] else { panic!("expected Op::Tris") };
    assert_eq!(
        tris.retained_bytes(),
        tris.ops.capacity() * std::mem::size_of::<Op>()
            + std::mem::size_of::<TrisOp>()
            + tr.points.capacity() * std::mem::size_of::<[f32; 2]>()
            + tr.colors.capacity() * std::mem::size_of::<Color>()
    );

    let grad2 = Gradient::vertical(Color::WHITE, Color::BLACK);
    let grad_rect = Shape::new().rounded_rect_corners_gradient([0.0, 0.0, 20.0, 10.0], [2.0, 0.0, 2.0, 0.0], grad2);
    assert_eq!(
        grad_rect.retained_bytes(),
        grad_rect.ops.capacity() * std::mem::size_of::<Op>()
            + grad_rect.gradients.capacity() * std::mem::size_of::<Gradient>()
    );

    let grad3 = Gradient::linear(
        [0.0, 0.0],
        [20.0, 0.0],
        [(0.0, Color::WHITE), (0.5, Color::BLACK), (1.0, Color::WHITE)],
    );
    let grad_fill = Shape::new().fill_gradient([[0.0, 0.0], [20.0, 0.0], [20.0, 10.0]], grad3);
    let Op::FillGradient { points, gradient } = &grad_fill.ops[0] else { panic!("expected Op::FillGradient") };
    assert_eq!(
        grad_fill.retained_bytes(),
        grad_fill.ops.capacity() * std::mem::size_of::<Op>()
            + grad_fill.gradients.capacity() * std::mem::size_of::<Gradient>()
            + points.capacity() * std::mem::size_of::<[f32; 2]>()
            + grad_fill.gradient(*gradient).heap_bytes()
    );

    // 3. Rotation and trimming work identically across uniform Rect, non-uniform RectCorners, Tris, and Gradient ops.
    let rot_uniform = uniform.rotated(std::f32::consts::FRAC_PI_2, [10.0, 5.0]);
    let rot_corners = corners.rotated(std::f32::consts::FRAC_PI_2, [10.0, 5.0]);
    assert!(matches!(rot_uniform.ops.as_slice(), [Op::Fill { anti_alias: true, .. }]));
    assert!(matches!(rot_corners.ops.as_slice(), [Op::Fill { anti_alias: true, .. }]));
    assert!(matches!(tris.rotated(std::f32::consts::FRAC_PI_2, [0.0, 0.0]).ops.as_slice(), [Op::Tris(..)]));
    assert!(matches!(
        grad_rect.rotated(std::f32::consts::FRAC_PI_2, [10.0, 5.0]).ops.as_slice(),
        [Op::FillGradient { .. }]
    ));

    let faded_rect = uniform.drawn(0.5);
    assert!(matches!(
        faded_rect.ops.as_slice(),
        [Op::Rect { radius, color, .. }] if *radius == 3.0 && (color.a - 0.5).abs() < 1e-5
    ));
    let faded_grad = grad_rect.drawn(0.25);
    match faded_grad.ops.as_slice() {
        [Op::RectGradient { gradient, .. }] => {
            let gradient = faded_grad.gradient(*gradient);
            assert!((gradient.stops()[0].1.a - 0.25).abs() < 1e-5);
            assert!((gradient.stops()[1].1.a - 0.25).abs() < 1e-5);
        }
        other => panic!("expected Op::RectGradient, got {other:?}"),
    }
}

#[test]
fn gradient_side_arena_reuses_capacity_and_preserves_equality_and_live_read() {
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Op>(), 48);

    // Shapes without gradients never allocate the gradient side arena.
    let solid = Shape::with_capacity(16).rect([0.0, 0.0, 10.0, 10.0], Color::WHITE);
    assert!(solid.gradients().is_empty());
    assert_eq!(solid.gradients.capacity(), 0);

    // Empty gradients do not occupy side-arena slots.
    let empty_grad = Gradient::linear([0.0, 0.0], [10.0, 0.0], []);
    let mut sh = Shape::new().rect_gradient([0.0, 0.0, 10.0, 10.0], empty_grad);
    assert!(sh.is_empty());
    assert!(sh.gradients().is_empty());
    assert_eq!(sh.gradients.capacity(), 0);

    let make_bar_grad = |i: usize| {
        let top = Color { a: (i + 1) as f32 * 0.1, ..Color::WHITE };
        Gradient::vertical(top, Color::BLACK)
    };
    let fill_bars = |mut s: Shape, count: usize| {
        for i in 0..count {
            s = s.rect_gradient([i as f32 * 4.0, 0.0, 3.0, 12.0], make_bar_grad(i));
        }
        s
    };

    // Warm up the arena with 8 gradient bars, including one spilled 3-stop gradient.
    sh = fill_bars(sh, 7).rect_gradient(
        [28.0, 0.0, 3.0, 12.0],
        Gradient::linear(
            [0.0, 0.0],
            [0.0, 12.0],
            [(0.0, Color::WHITE), (0.5, Color::TRANSPARENT), (1.0, Color::BLACK)],
        ),
    );
    let spilled = sh.gradient(7).heap_bytes();
    assert!(spilled > 0);
    let grad_ptr = sh.gradients().as_ptr();
    let grad_cap = sh.gradients.capacity();
    let ops_ptr = sh.ops.as_ptr();
    assert_eq!(
        sh.retained_bytes(),
        sh.ops.capacity() * std::mem::size_of::<Op>()
            + grad_cap * std::mem::size_of::<Gradient>()
            + spilled
    );

    // Clearing drops live gradients (and spilled stop buffers) while retaining arena capacity.
    for _ in 0..3 {
        sh.clear();
        assert!(sh.is_empty());
        assert!(sh.gradients().is_empty());
        assert_eq!(sh.gradients.capacity(), grad_cap);
        assert_eq!(sh.gradients().as_ptr(), grad_ptr);
        assert_eq!(
            sh.retained_bytes(),
            sh.ops.capacity() * std::mem::size_of::<Op>()
                + grad_cap * std::mem::size_of::<Gradient>()
        );
        sh = fill_bars(sh, 8);
        assert_eq!(sh.ops.as_ptr(), ops_ptr);
        assert_eq!(sh.gradients().as_ptr(), grad_ptr);
        assert_eq!(sh.gradients.capacity(), grad_cap);
        assert_eq!(sh.gradients().len(), 8);
    }

    // Clone, PartialEq, and trimmed stay exact across multiple gradients.
    let g1 = Gradient::vertical(Color::WHITE, Color::BLACK);
    let g2 = Gradient::vertical(Color::BLACK, Color::WHITE);
    let a = Shape::new()
        .view_box(100.0, 50.0)
        .rect_gradient([0.0, 0.0, 10.0, 10.0], g1.clone())
        .fill_gradient([[0.0, 0.0], [20.0, 0.0], [20.0, 10.0]], g2.clone());
    let b = a.clone();
    let c = Shape::new()
        .view_box(100.0, 50.0)
        .rect_gradient([0.0, 0.0, 10.0, 10.0], g1.clone())
        .fill_gradient([[0.0, 0.0], [20.0, 0.0], [20.0, 10.0]], g1.clone());
    assert_eq!(a, b);
    assert_ne!(a, c);
    assert_eq!(b.gradient(0), &g1);
    assert_eq!(b.gradient(1), &g2);

    let rot = a.rotated(std::f32::consts::FRAC_PI_2, [50.0, 25.0]);
    assert_eq!(rot.gradients(), &[g1.rotated(std::f32::consts::FRAC_PI_2, [50.0, 25.0]), g2.rotated(std::f32::consts::FRAC_PI_2, [50.0, 25.0])]);

    let stroked = Shape::new()
        .segment([0.0, 0.0], [100.0, 0.0], 1.0, LineCap::Butt, Color::WHITE)
        .rect_gradient([0.0, 0.0, 10.0, 10.0], g1.clone())
        .segment([0.0, 10.0], [100.0, 10.0], 1.0, LineCap::Butt, Color::WHITE)
        .rect_gradient([10.0, 0.0, 10.0, 10.0], g2.clone());
    let half = stroked.drawn(0.5);
    assert_eq!(half.gradients().len(), 1);
    assert_eq!(half.gradient(0), &g1.with_alpha(1.0));
    let zero = stroked.drawn(0.0);
    assert!(zero.gradients().is_empty());
    assert_eq!(zero.gradients.capacity(), 0);

    // LiveShape::read_into copies gradients and reuses the destination arena buffer.
    let live = LiveShape::new(a.clone());
    let mut sampled = Shape::new();
    assert_eq!(live.read_into(&mut sampled), 0);
    assert_eq!(sampled, a);
    let sampled_ptr = sampled.gradients().as_ptr();
    let sampled_cap = sampled.gradients.capacity();
    assert!(live.update(|buf| buf.rect_gradient([0.0, 0.0, 8.0, 8.0], g2.clone())));
    assert_eq!(live.read_into(&mut sampled), 1);
    assert_eq!(sampled.gradients(), std::slice::from_ref(&g2));
    assert_eq!(sampled.gradients().as_ptr(), sampled_ptr);
    assert_eq!(sampled.gradients.capacity(), sampled_cap);
}

#[test]
fn large_finite_and_non_finite_segments_never_overflow_dist_or_poison_drawn_alphas() {
    assert_eq!(dist([0.0, 0.0], [3.0, 4.0]), 5.0);
    assert_eq!(dist([0.0, 0.0], [1e20, 0.0]), 1e20);
    assert_eq!(segments(0.0), 1);
    assert_eq!(segments(-1.0), 1);
    assert_eq!(segments(f32::NAN), 1);
    assert_eq!(segments(f32::NEG_INFINITY), 1);
    assert_eq!(segments(f32::INFINITY), 256);

    let assert_all_alphas_finite = |sh: &Shape, label: &str| {
        for op in &sh.ops {
            match op {
                Op::Fill { color, .. }
                | Op::FillCompound { color, .. }
                | Op::FillArea { color, .. }
                | Op::FillDiagram { color, .. }
                | Op::Rect { color, .. } => assert!(color.a.is_finite(), "{label}: non-finite alpha {color:?}"),
                Op::RectCorners(rc) => assert!(rc.color.a.is_finite(), "{label}: non-finite alpha {:?}", rc.color),
                Op::Tris(tris) => {
                    for c in &tris.colors {
                        assert!(c.a.is_finite(), "{label}: non-finite tri alpha {c:?}");
                    }
                }
                Op::FillGradient { gradient, .. }
                | Op::FillCompoundGradient { gradient, .. }
                | Op::FillAreaGradient { gradient, .. }
                | Op::RectGradient { gradient, .. } => {
                    for &(_, c) in sh.gradient(*gradient).stops() {
                        assert!(c.a.is_finite(), "{label}: non-finite gradient alpha {c:?}");
                    }
                }
                Op::Segment { a, b, .. } => {
                    assert!(a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite(), "{label}: {a:?}..{b:?}");
                }
                _ => {}
            }
        }
    };

    // Issue #12286 repro: finite segment >= 1.84e19 followed by fills/rects/gradients.
    let huge = Shape::new()
        .segment([0.0, 0.0], [1e20, 0.0], 2.0, LineCap::Butt, Color::WHITE)
        .fill([[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]], Color::WHITE)
        .rect([0.0, 0.0, 10.0, 10.0], Color::WHITE)
        .rect_gradient([0.0, 0.0, 10.0, 10.0], Gradient::vertical(Color::WHITE, Color::BLACK))
        .drawn(0.5);
    assert_all_alphas_finite(&huge, "1e20 segment drawn(0.5)");
    assert_eq!(huge.ops.len(), 1, "fills after halfway-drawn segment must be omitted, not NaN");
    assert_eq!(
        huge.ops[0],
        Op::Segment { a: [0.0, 0.0], b: [0.5e20, 0.0], width: 2.0, cap: LineCap::Butt, color: Color::WHITE }
    );

    // Finite segment whose length fits in f32 (2e38) trims cleanly.
    let span = Shape::new()
        .segment([-1e38, 0.0], [1e38, 0.0], 2.0, LineCap::Butt, Color::WHITE)
        .fill([[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]], Color::WHITE)
        .drawn(0.5);
    assert_all_alphas_finite(&span, "2e38 span drawn(0.5)");
    assert_eq!(span.ops.len(), 1);
    assert_eq!(
        span.ops[0],
        Op::Segment { a: [-1e38, 0.0], b: [0.0, 0.0], width: 2.0, cap: LineCap::Butt, color: Color::WHITE }
    );

    // Combined length overflowing f32::MAX (+inf total): a fill after a short completed segment
    // still shows at alpha 1.0, while fills after the overflow are omitted rather than NaN.
    let overflow_total = Shape::new()
        .segment([0.0, 0.0], [10.0, 0.0], 2.0, LineCap::Butt, Color::WHITE)
        .fill([[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]], Color::WHITE)
        .segment([0.0, 0.0], [3e38, 0.0], 2.0, LineCap::Butt, Color::WHITE)
        .segment([0.0, 0.0], [3e38, 0.0], 2.0, LineCap::Butt, Color::WHITE)
        .rect([0.0, 0.0, 10.0, 10.0], Color::WHITE)
        .drawn(0.5);
    assert_all_alphas_finite(&overflow_total, "short + two 3e38 segments drawn(0.5)");
    assert_eq!(fill_alpha(&overflow_total), Some(1.0));
    assert!(!overflow_total.ops.iter().any(|op| matches!(op, Op::Rect { .. })));

    // Direct non-finite segment coordinates never poison subsequent fill/rect alphas with NaN.
    for bad in [f32::INFINITY, f32::NAN] {
        let poisoned = Shape::new()
            .segment([0.0, 0.0], [bad, 0.0], 2.0, LineCap::Butt, Color::WHITE)
            .fill([[0.0, 0.0], [10.0, 0.0], [0.0, 10.0]], Color::WHITE)
            .rect([0.0, 0.0, 10.0, 10.0], Color::WHITE)
            .drawn(0.5);
        assert_eq!(fill_alpha(&poisoned), None, "non-finite segment ({bad}) must not emit NaN fill");
        assert!(!poisoned.ops.iter().any(|op| matches!(op, Op::Rect { .. })));
    }
}
