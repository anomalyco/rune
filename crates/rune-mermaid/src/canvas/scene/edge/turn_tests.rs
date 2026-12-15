use super::*;

#[test]
fn cylinder_ports_follow_the_body_even_on_a_shared_lid_arc() {
    for shape in ["cyl", "lin-cyl", "h-cyl"] {
        let src = format!("flowchart TD\n  A --> B@{{shape: {shape}, label: \"Database\"}}\n");
        let scene = crate::scene(&src, &crate::DiagramStyle::neutral(true), None).unwrap();
        let node = scene.pieces.iter().find(|p| p.key == "n:B").unwrap();
        let mut outlines = node.shape.ops.iter().filter_map(|op| match op {
            Op::Stroke { points, closed: true, .. } => Some(points),
            _ => None,
        });
        let body = outlines.next().unwrap();
        let lid = outlines.next().unwrap();
        // The 48-sided lid and 40-sided barrel sample this arc differently.
        // Pick a cap vertex just inside the tolerance of the outer polygon.
        let tip = if shape == "h-cyl" { lid[1] } else { lid[35] };
        let (rail, at) = Rail::new(node, tip).unwrap();
        let frame = [0.0, 0.0, node.size[0], node.size[1]];
        assert!(dist(place(rail.point(at), frame), tip) < 0.1);
        for &p in body {
            assert!(rail.knots.iter().any(|&(_, q)| dist(place(q, frame), p) < 1e-4),
                "{shape}: rail misses exterior point {p:?}");
        }
    }
}

#[test]
fn repeated_retargets_keep_endpoints_and_a_bounded_tangent_stroke() {
    let a = [4.0, 15.0];
    let b = [160.0, 20.0];
    let dirs = [[1.0, 0.0]; 2];
    let path = |x| Shape::new().stroke(
        [a, [x, 35.0], [159.9999, 19.9999], b], 1.5, rune::Color::WHITE);
    let pen = path(40.0);
    let draw = |s: &Span| {
        let mut out = Shape::new();
        s.draw(&mut out, &pen.ops[0], [a, b], dirs, 1.0, None);
        let Op::Stroke { points, .. } = out.ops.pop().unwrap() else { panic!() };
        points
    };
    let mut start = Span::new(&pen.ops, a, b, dirs);
    for i in 0..400 {
        let goal = Span::new(&path(20.0 + i as f32 * 0.25).ops, a, b, dirs);
        assert_eq!(draw(&start), draw(&Span::mix(&start, &goal, 0.0)));
        start = Span::mix(&start, &goal, 0.23);
        let points = draw(&start);
        let last = points.len() - 1;
        assert!(last <= STEPS && start.bend.len() <= STEPS + 1);
        assert_eq!([points[0], points[last]], [a, b]);
        for [p, q] in [[a, points[1]], [points[last - 1], b]] {
            assert!(q[0] - p[0] > 0.1 && p[1] == q[1], "stub: {p:?} → {q:?}");
        }
    }
}

#[test]
fn another_labels_cut_closes_inside_the_shaft_not_at_the_port() {
    let pen = Shape::new().stroke([[0.0, 0.0], [128.0, 0.0]], 1.5, rune::Color::WHITE);
    let split = Shape::new()
        .stroke([[0.0, 0.0], [88.0, 0.0]], 1.5, rune::Color::WHITE)
        .stroke([[96.0, 0.0], [128.0, 0.0]], 1.5, rune::Color::WHITE);
    let [a, b] = [[0.0, 0.0], [128.0, 0.0]];
    let dirs = [[1.0, 0.0]; 2];
    let (from, to) = (Span::new(&split.ops, a, b, dirs), Span::new(&pen.ops, a, b, dirs));
    for t in [0.0, 0.3, 0.99, 0.99999, 1.0] {
        let span = Span::mix(&from, &to, t);
        let mut out = Shape::new();
        span.draw(&mut out, &pen.ops[0], [a, b], dirs, 1.0, None);
        let [Op::Stroke { points: first, .. }, Op::Stroke { points: last, .. }] = &out.ops[..] else { panic!() };
        assert_eq!([first[0], *last.last().unwrap()], [a, b]);
        assert!(dist(last[last.len() - 2], b) > 1.0);
        assert!((dist(*first.last().unwrap(), last[0]) - 8.0 * (1.0 - t)).abs() < 1e-4);
    }
}
