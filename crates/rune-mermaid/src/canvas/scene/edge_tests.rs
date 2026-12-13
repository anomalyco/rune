use std::collections::HashMap;

use rune::{Color, LineCap, Shape, shape::Op};

use super::{Piece, project, resolve_ends, strip_turned};
use crate::canvas::model::Kind;

fn node_piece(key: &str, at: [f32; 2], size: [f32; 2]) -> Piece {
    Piece {
        route: None,
        far: None,
        key: key.to_owned(),
        kind: Some(Kind::Node),
        at,
        size,
        shape: Shape::new(),
        analytic: false,
    }
}

fn assert_all_points_finite(shape: &Shape) {
    for op in &shape.ops {
        match op {
            Op::Fill { points, .. } | Op::Stroke { points, .. } => {
                for &[x, y] in points {
                    assert!(x.is_finite() && y.is_finite(), "non-finite point [{x}, {y}] in {shape:?}");
                }
            }
            Op::Segment { a, b, .. } => {
                for &[x, y] in [a, b] {
                    assert!(x.is_finite() && y.is_finite(), "non-finite segment [{x}, {y}] in {shape:?}");
                }
            }
            _ => {}
        }
    }
}

#[test]
fn strip_turned_handles_plain_parallel_and_multi_run_turned_keys() {
    assert_eq!(strip_turned("A>B"), ("A>B", false));
    assert_eq!(strip_turned("A>B~1"), ("A>B~1", false));
    assert_eq!(strip_turned("A>B|v"), ("A>B", true));
    assert_eq!(strip_turned("A>B~1|v"), ("A>B~1", true));
    assert_eq!(strip_turned("A>B|v~1"), ("A>B", true));
    assert_eq!(strip_turned("A>B~2|v~3"), ("A>B~2", true));
    assert_eq!(strip_turned("A>B|v~notnum"), ("A>B|v~notnum", false));
}

#[test]
fn resolve_ends_tracks_turned_edges_parallel_runs_tilde_ids_and_turned_node_keys() {
    let n_a = node_piece("n:A", [10.0, 0.0], [40.0, 20.0]);
    let n_b = node_piece("n:B", [10.0, 80.0], [40.0, 20.0]);
    let n_bt = node_piece("n:B~1", [60.0, 80.0], [40.0, 20.0]);
    let nodes: HashMap<&str, &Piece> = [
        (n_a.key.as_str(), &n_a),
        (n_b.key.as_str(), &n_b),
        (n_bt.key.as_str(), &n_bt),
    ]
    .into_iter()
    .collect();

    for (edge_key, expected_to) in [
        ("e:A>B", "n:B"),
        ("e:A>B~2", "n:B"),
        ("e:A>B~2~1", "n:B"),
        ("e:A>B|v", "n:B"),
        ("e:A>B~2|v", "n:B"),
        ("e:A>B|v~1", "n:B"),
        ("e:A>B~2|v~1", "n:B"),
        ("e:A>B~1|v", "n:B~1"),
        ("e:A>B~1~1|v", "n:B~1"),
    ] {
        let [from, to] = resolve_ends(edge_key, &nodes)
            .unwrap_or_else(|| panic!("expected resolved ends for {edge_key}"));
        assert_eq!([from.key.as_str(), to.key.as_str()], ["n:A", expected_to], "key {edge_key}");
    }

    // Also resolves if node keys themselves carry `|v` when the edge is turned.
    let n_av = node_piece("n:A|v", [10.0, 0.0], [40.0, 20.0]);
    let n_bv = node_piece("n:B|v", [10.0, 80.0], [40.0, 20.0]);
    let turned_nodes: HashMap<&str, &Piece> =
        [(n_av.key.as_str(), &n_av), (n_bv.key.as_str(), &n_bv)]
            .into_iter()
            .collect();
    let [from, to] = resolve_ends("e:A>B~1|v", &turned_nodes).expect("turned node keys");
    assert_eq!([from.key.as_str(), to.key.as_str()], ["n:A|v", "n:B|v"]);
    assert!(resolve_ends("e:A>B", &turned_nodes).is_none(), "unturned edge must not match |v nodes");
}

#[test]
fn project_guards_zero_wire_sizes_without_nan_and_translates_endpoints() {
    let base = Shape::new()
        .stroke([[10.0, 10.0], [10.0, 45.0], [10.0, 90.0]], 1.5, Color::WHITE)
        .fill([[6.0, 84.0], [14.0, 84.0], [10.0, 90.0]], Color::WHITE)
        .segment([10.0, 10.0], [10.0, 90.0], 1.5, LineCap::Round, Color::WHITE);

    for (targets, frames) in [
        // Both nodes have 0.0 width & height (e.g. MD01 wire-decoded zero-size pieces).
        ([[10.0, 10.0, 0.0, 0.0], [10.0, 90.0, 0.0, 0.0]], [[25.0, 18.0, 0.0, 0.0], [35.0, 110.0, 0.0, 0.0]]),
        // Mixed zero width on source, zero height on destination, with non-zero frame sizes.
        ([[10.0, 10.0, 0.0, 24.0], [10.0, 90.0, 40.0, 0.0]], [[20.0, 14.0, 12.0, 24.0], [30.0, 102.0, 40.0, 8.0]]),
    ] {
        let mut s = base.clone();
        project(&mut s.ops, targets, frames);
        assert_all_points_finite(&s);
        let Op::Stroke { points, .. } = &s.ops[0] else { panic!("expected stroke") };
        assert!((points[0][0] - frames[0][0]).abs() < 1e-4 && (points[0][1] - frames[0][1]).abs() < 1e-4);
        assert!((points[2][0] - frames[1][0]).abs() < 1e-4 && (points[2][1] - frames[1][1]).abs() < 1e-4);
    }
}

#[test]
fn a_detour_keeps_its_dashes_on_their_side_of_the_cut_and_its_heads_on_the_ports() {
    // The label is on a bypass lane; after its gap a pair of dashes doubles back
    // close to the source, with another gap between them. Only the target moves.
    let mut shape = Shape::new()
        .stroke([[10.0, 5.0], [13.0, 5.0]], 1.5, Color::WHITE)
        .stroke([[35.0, 40.0], [38.0, 40.0]], 1.5, Color::WHITE)
        .stroke([[12.0, 25.0], [15.0, 25.0]], 1.5, Color::WHITE)
        .stroke([[90.0, 5.0], [93.0, 5.0]], 1.5, Color::WHITE)
        .fill([[100.0, 5.0], [92.0, 2.0], [92.0, 8.0]], Color::WHITE)
        .fill([[10.0, 5.0], [18.0, 2.0], [18.0, 8.0]], Color::WHITE)
        .fill([[40.0, 35.0], [60.0, 35.0], [60.0, 45.0]], Color::WHITE);
    let ports = [[0.0, 0.0, 10.0, 10.0], [100.0, 0.0, 10.0, 10.0], [40.0, 35.0, 20.0, 10.0]];
    let mut frames = ports;
    frames[1][0] += 50.0;
    super::project_route(&mut shape.ops, ports, frames, 2..5);
    let point = |i: usize| match &shape.ops[i] {
        Op::Stroke { points, .. } | Op::Fill { points, .. } => points[0],
        _ => unreachable!(),
    };
    assert_eq!(point(1), [35.0, 40.0]);
    assert!(point(2)[0] > 12.0, "the far dash must follow the target, not the nearer source");
    assert_eq!(point(4), [150.0, 5.0]);
    assert_eq!(point(5), [10.0, 5.0]);
    assert_eq!(point(6), [40.0, 35.0]);
}

#[test]
fn dashed_turn_keeps_both_heads_and_the_chip_in_paint_order() {
    use super::turn::{Pose, Presenter};

    let layout = |dir: &str| {
        let src = format!("flowchart {dir}\n  A <-.->|go| B\n");
        let scene = crate::scene(&src, &crate::DiagramStyle::neutral(true), None).unwrap();
        let part = |key: &str| scene.pieces.iter().find(|p| p.key == key).unwrap();
        let edge = part("e:A>B");
        let nodes = [part("n:A"), part("n:B")];
        let frames = nodes.map(|p| [p.at[0] - edge.at[0], p.at[1] - edge.at[1], p.size[0], p.size[1]]);
        let i = scene.label_keys.iter().position(|(key, _)| key == "e:A>B.t0").unwrap();
        let l = &scene.labels[i];
        let tag = [l.at[0] - edge.at[0] - 1.0, l.at[1] - edge.at[1], l.size[0] + 2.0, l.size[1]];
        let (p, pose) = Presenter::new(edge, nodes, frames, Some(tag)).unwrap();
        (p, pose, edge.shape.clone(), frames, tag)
    };
    let (_, a, _, _, _) = layout("LR");
    let (p, b, shape, mut frames, tag) = layout("TD");
    // The two ports and chip have moved independently of the destination diagram.
    frames[0][0] -= 50.0;
    frames[1][0] += 50.0;
    let mut out = Shape::new();
    assert!(p.draw(&Pose::mix(&a, &b, 0.5), &shape, &mut out, frames, 1.0, Some((tag, tag))));
    let (dashes, heads) = out.ops.split_at(out.ops.len() - 3);
    assert!(dashes.len() >= 4);
    assert!(dashes.iter().all(|op| matches!(op, Op::Stroke { cap: LineCap::Butt, .. })));
    let [Op::Fill { points: end, .. }, Op::Fill { points: start, .. }, chip] = heads else { panic!("lost heads") };
    for (tip, [x, y, w, h]) in [(end[0], frames[1]), (start[0], frames[0])] {
        assert!((x..=x + w).contains(&tip[0]) && (y..=y + h).contains(&tip[1]));
    }
    let Op::Fill { points, .. } = chip else { panic!("lost label") };
    assert!(points.iter().all(|p| p[0] >= tag[0] - 5.0 && p[0] <= tag[0] + tag[2] + 5.0));
    assert_all_points_finite(&out);
}
