use super::*;
use crate::MAX_ITEMS;

fn blocks(src: &str) -> BlockDiagram {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::Block(b)) => b,
        _ => panic!("not a block diagram: {src:?}"),
    }
}

fn find<'a>(d: &'a BlockDiagram, id: &str) -> &'a Block {
    d.blocks.iter().find(|b| b.id == id).unwrap()
}

#[test]
fn rows_spans_groups_and_arrows() {
    let d = blocks(
        "block-beta\n  columns 3\n  a[\"Front end\"] b:2\n  space c((DB))\n  block:back:2\n    columns 2\n    d e\n  end\n  f<[\"go\"]>(right)\n  a --> b\n  b -- \"calls\" --> c\n  style a fill:#f96\n  classDef hot stroke:#f00\n  class c hot\n  g[unclosed",
    );
    assert_eq!(d.blocks[0].kind, Kind::Group { columns: Some(3), children: vec![1, 2, 3, 4, 5, 8, 9] });
    assert_eq!(find(&d, "a").label, "Front end");
    assert_eq!(find(&d, "b").span, 2);
    assert_eq!(d.blocks[3].kind, Kind::Space);
    assert_eq!(find(&d, "c").shape, NodeShape::Circle);
    assert_eq!(find(&d, "back").kind, Kind::Group { columns: Some(2), children: vec![6, 7] });
    assert_eq!(find(&d, "f").kind, Kind::Arrow(Point::Right));
    assert_eq!(find(&d, "g").label, "unclosed", "an unclosed shape keeps its text");
    assert_eq!(d.edges.len(), 2);
    assert_eq!(d.edges[1].label.as_deref(), Some("calls"));
    assert!(find(&d, "a").style.fill.is_some() && find(&d, "c").style.stroke.is_some());
    assert!(crate::parse("block-beta\n  columns 2").is_none());
    let deep = format!("block-beta\n{}x\n", "block\n".repeat(MAX_DEPTH + 1));
    assert!(crate::parse(&deep).is_none());
    let budget = format!("block-beta\n{}", (0..MAX_ITEMS).map(|i| format!("b{i}")).collect::<Vec<_>>().join(" "));
    assert!(crate::parse(&budget).is_none());
}

#[test]
fn blocks_wrap_at_their_columns() {
    let paint = DiagramStyle::neutral(false);
    let s = crate::scene("block-beta\ncolumns 2\nOne Two\nThree", &paint, None).unwrap();
    let at = |t: &str| s.labels.iter().find(|l| l.text == t).unwrap().at;
    assert!(at("One")[0] < at("Two")[0] && (at("One")[1] - at("Two")[1]).abs() < 1.0);
    assert!(at("Three")[1] > at("One")[1] + 10.0, "the third block starts a new row");
    let auto = crate::scene("block\nOne Two Three", &paint, None).unwrap();
    let ys: Vec<f32> = auto.labels.iter().map(|l| l.at[1]).collect();
    assert!(ys.iter().all(|y| (y - ys[0]).abs() < 1.0), "without columns, one row");
}

#[test]
fn reopened_child_group_enforces_max_depth() {
    use std::fmt::Write;
    use crate::MermaidError;

    let chained = |groups: usize| {
        let mut src = String::from("block-beta\n  block:g0\n    g1\n  end\n");
        for i in 1..groups {
            writeln!(src, "  block:g{i}\n    g{}\n  end", i + 1).ok();
        }
        src
    };

    // Exactly MAX_DEPTH nested groups with a leaf inside the deepest group still renders.
    let at_limit = chained(MAX_DEPTH);
    let paint = DiagramStyle::neutral(false);
    let scene = crate::try_scene(&at_limit, &paint, None).expect("MAX_DEPTH nested groups should render");
    assert!(scene.labels.iter().any(|l| l.text == format!("g{MAX_DEPTH}")));

    // One level past MAX_DEPTH via reopened child IDs must fail with DepthLimitExceeded.
    let over_limit = chained(MAX_DEPTH + 1);
    assert_eq!(
        crate::try_scene(&over_limit, &paint, None).err(),
        Some(MermaidError::DepthLimitExceeded {
            diagram: "block-beta".into(),
            limit: MAX_DEPTH,
        })
    );

    // The 1,400-deep repro with raised max_items must also fail with DepthLimitExceeded.
    let deep_repro = chained(1400);
    let high_budget = DiagramStyle::neutral(false).max_items(1500);
    assert_eq!(
        crate::try_render_svg_bare(&deep_repro, &high_budget).err(),
        Some(MermaidError::DepthLimitExceeded {
            diagram: "block-beta".into(),
            limit: MAX_DEPTH,
        })
    );

    // Reopening a child at depth 2 and nesting anonymous blocks past MAX_DEPTH must fail even when
    // the parser stack length alone has not exceeded MAX_DEPTH.
    let mut mixed = String::from("block-beta\n  block:g0\n    g1\n  end\n  block:g1\n");
    for _ in 0..(MAX_DEPTH - 1) {
        mixed.push_str("    block\n");
    }
    mixed.push_str("    leaf\n");
    for _ in 0..MAX_DEPTH {
        mixed.push_str("  end\n");
    }
    assert_eq!(
        crate::try_scene(&mixed, &paint, None).err(),
        Some(MermaidError::DepthLimitExceeded {
            diagram: "block-beta".into(),
            limit: MAX_DEPTH,
        })
    );

    // Reopening the same group id nested inside itself more than MAX_DEPTH times must also fail.
    let self_nested = format!("block-beta\n{}a\n{}", "block:g0\n".repeat(MAX_DEPTH + 1), "end\n".repeat(MAX_DEPTH + 1));
    assert_eq!(
        crate::try_scene(&self_nested, &paint, None).err(),
        Some(MermaidError::DepthLimitExceeded {
            diagram: "block-beta".into(),
            limit: MAX_DEPTH,
        })
    );
}

#[test]
fn redeclared_group_preserves_children_and_avoids_orphans() {
    let src = "block-beta\n  block:g1\n    columns 2\n    a\n    block:inner\n      b\n    end\n  end\n  block:g1\n    c\n  end";
    let d = blocks(src);
    let a = d.blocks.iter().position(|b| b.id == "a").unwrap();
    let inner = d.blocks.iter().position(|b| b.id == "inner").unwrap();
    let c = d.blocks.iter().position(|b| b.id == "c").unwrap();
    assert_eq!(
        find(&d, "g1").kind,
        Kind::Group {
            columns: Some(2),
            children: vec![a, inner, c],
        }
    );

    let paint = DiagramStyle::neutral(false);
    let scene = crate::scene(src, &paint, None).expect("redeclared group should render");
    for name in ["a", "b", "c"] {
        assert!(scene.labels.iter().any(|l| l.text == name), "missing label {name}");
    }
    // Every drawn group/node shape must have positive area (no orphaned [0, 0, 0, 0] shapes).
    for op in &scene.ops {
        let pts = match op {
            crate::canvas::Op::Fill(pts, _) => pts,
            crate::canvas::Op::Stroke { points, .. } => points,
        };
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f32::INFINITY, f32::NEG_INFINITY);
        for &[x, y] in pts {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }
        assert!(max_x - min_x > 1.0 && max_y - min_y > 1.0, "degenerate zero-size op: {pts:?}");
    }
}

#[test]
fn draw_skips_unplaced_orphaned_blocks() {
    let d = BlockDiagram {
        blocks: vec![
            Block {
                id: String::new(),
                label: String::new(),
                shape: NodeShape::Rect,
                span: 1,
                kind: Kind::Group { columns: None, children: vec![1] },
                style: NodeStyle::default(),
            },
            Block {
                id: "live".into(),
                label: "Live".into(),
                shape: NodeShape::Rect,
                span: 1,
                kind: Kind::Node,
                style: NodeStyle::default(),
            },
            Block {
                id: "orphan_group".into(),
                label: String::new(),
                shape: NodeShape::Rect,
                span: 1,
                kind: Kind::Group { columns: None, children: vec![3] },
                style: NodeStyle::default(),
            },
            Block {
                id: "orphan_leaf".into(),
                label: "Orphan".into(),
                shape: NodeShape::Rect,
                span: 1,
                kind: Kind::Node,
                style: NodeStyle::default(),
            },
        ],
        edges: Vec::new(),
    };
    let paint = DiagramStyle::neutral(false);
    let scene = draw(&d, &paint).expect("live block should render");
    assert_eq!(scene.labels.len(), 1);
    assert_eq!(scene.labels[0].text, "Live");
    assert_eq!(scene.ops.len(), 2, "only the live node (fill + stroke) should be painted");
}
