use super::*;
use crate::DiagramStyle;
use crate::canvas::dist;
use crate::layout::draw::boundary;

fn flow(src: &str) -> Flowchart {
    match crate::parse(src).map(|p| p.diagram) {
        Some(crate::Diagram::Flowchart(f)) => f,
        _ => panic!("not a flowchart: {src:?}"),
    }
}

fn edges(f: &Flowchart) -> Vec<(&str, &str)> {
    f.edges.iter().map(|e| (f.nodes[e.from].id.as_str(), f.nodes[e.to].id.as_str())).collect()
}

#[test]
fn directions_shapes_and_labels() {
    let f = flow(
        "flowchart LR\n  A[Start] --> B(Round)\n  B --> C([Stadium]) --> D[[Sub]]\n  D --> E[(Database)] & F((Circle))\n  F --> G>Flag] --> H{Decide?} --> I{{Hex}}\n  I --> J[/Lean/] --> K[/Trap\\]\n  K --> L[\\Back\\] --> M[\\Top/] --> N(((Stop)))",
    );
    assert_eq!(f.dir, Dir::Right);
    let shapes: Vec<(&str, &str, NodeShape)> = f.nodes.iter().map(|n| (n.id.as_str(), n.label.as_str(), n.shape)).collect();
    assert_eq!(
        shapes,
        vec![
            ("A", "Start", NodeShape::Rect),
            ("B", "Round", NodeShape::Round),
            ("C", "Stadium", NodeShape::Stadium),
            ("D", "Sub", NodeShape::Subroutine),
            ("E", "Database", NodeShape::Cylinder),
            ("F", "Circle", NodeShape::Circle),
            ("G", "Flag", NodeShape::Asymmetric),
            ("H", "Decide?", NodeShape::Diamond),
            ("I", "Hex", NodeShape::Hexagon),
            ("J", "Lean", NodeShape::LeanRight),
            ("K", "Trap", NodeShape::TrapBottom),
            ("L", "Back", NodeShape::LeanLeft),
            ("M", "Top", NodeShape::TrapTop),
            ("N", "Stop", NodeShape::DoubleCircle),
        ]
    );
    assert_eq!(edges(&f)[3..5], [("D", "E"), ("D", "F")], "`&` fans out");
}

#[test]
fn v11_at_shapes_subgraph_endpoints_and_link_styles() {
    let f = flow(
        "flowchart TD\n\
         App[Viewer] --> core\n\
         subgraph core [Rune Core]\n\
           El[El tree] --> Store@{ shape: cyl, label: \"AnimationStore\" }\n\
         end\n\
         core --> GPU@{ shape: hex, label: \"wgpu\" }\n\
         linkStyle 0 stroke:#22c55e,stroke-width:2px",
    );
    assert_eq!(f.nodes.len(), 4, "placeholder node for `core` was redirected and removed");
    assert_eq!(edges(&f), [("App", "El"), ("El", "Store"), ("Store", "GPU")]);
    let store = f.nodes.iter().find(|n| n.id == "Store").unwrap();
    assert_eq!((store.shape, store.label.as_str()), (NodeShape::Cylinder, "AnimationStore"));
    assert!(f.edges[0].style.stroke.is_some());
    assert_eq!(f.edges[0].style.width, Some(2.0));
}

#[test]
fn every_v11_shape_name_reads_and_draws() {
    let names = [
        ("rect", NodeShape::Rect),
        ("event", NodeShape::Round),
        ("pill", NodeShape::Stadium),
        ("subproc", NodeShape::Subroutine),
        ("db", NodeShape::Cylinder),
        ("circ", NodeShape::Circle),
        ("dbl-circ", NodeShape::DoubleCircle),
        ("odd", NodeShape::Asymmetric),
        ("question", NodeShape::Diamond),
        ("prepare", NodeShape::Hexagon),
        ("in-out", NodeShape::LeanRight),
        ("out-in", NodeShape::LeanLeft),
        ("priority", NodeShape::TrapBottom),
        ("manual", NodeShape::TrapTop),
        ("start", NodeShape::SmallCircle),
        ("junction", NodeShape::FilledCircle),
        ("stop", NodeShape::FramedCircle),
        ("summary", NodeShape::CrossedCircle),
        ("bang", NodeShape::Bang),
        ("cloud", NodeShape::Cloud),
        ("card", NodeShape::Card),
        ("collate", NodeShape::Hourglass),
        ("com-link", NodeShape::Bolt),
        ("comment", NodeShape::BraceLeft),
        ("brace-r", NodeShape::BraceRight),
        ("braces", NodeShape::Braces),
        ("delay", NodeShape::Delay),
        ("das", NodeShape::HCylinder),
        ("disk", NodeShape::LinedCylinder),
        ("display", NodeShape::CurvedTrapezoid),
        ("div-proc", NodeShape::DividedRect),
        ("document", NodeShape::Document),
        ("lin-doc", NodeShape::LinedDocument),
        ("docs", NodeShape::Documents),
        ("tag-doc", NodeShape::TaggedDocument),
        ("extract", NodeShape::Triangle),
        ("manual-file", NodeShape::FlippedTriangle),
        ("join", NodeShape::Fork),
        ("internal-storage", NodeShape::WindowPane),
        ("shaded-process", NodeShape::LinedRect),
        ("loop-limit", NodeShape::NotchedPentagon),
        ("manual-input", NodeShape::SlopedRect),
        ("processes", NodeShape::StackedRect),
        ("paper-tape", NodeShape::Flag),
        ("stored-data", NodeShape::BowRect),
        ("tag-rect", NodeShape::TaggedRect),
        ("text", NodeShape::Text),
    ];
    let mut src = String::from("flowchart TD\n");
    for (i, (name, _)) in names.iter().enumerate() {
        src += &format!("  n{i}@{{ shape: {name}, label: \"Step {i}\" }}\n");
        if i > 0 {
            src += &format!("  n{} --> n{i}\n", i - 1);
        }
    }
    let f = flow(&src);
    let got: Vec<NodeShape> = f.nodes.iter().map(|n| n.shape).collect();
    let want: Vec<NodeShape> = names.iter().map(|&(_, s)| s).collect();
    assert_eq!(got, want);
    assert!(f.nodes.iter().all(|n| n.label.starts_with("Step ")));
    assert!(crate::scene(&src, &DiagramStyle::neutral(false), None).is_some());
}

#[test]
fn icons_and_images_draw_as_their_frame() {
    let f = flow("flowchart TD\n  A@{ icon: \"fa:user\", form: \"circle\", label: \"User\" }\n  B@{ img: \"https://example.com/a.png\", label: \"Pic\" }\n  A --> B");
    let nodes: Vec<(&str, NodeShape)> = f.nodes.iter().map(|n| (n.label.as_str(), n.shape)).collect();
    assert_eq!(nodes, [("User", NodeShape::Circle), ("Pic", NodeShape::Rect)]);
}

#[test]
fn named_edges_and_their_settings_add_no_nodes() {
    let f = flow("flowchart LR\n  A e1@--> B\n  B e2@-.-> C\n  e1@{ animate: true }\n  e2@{ animation: fast }");
    assert_eq!(edges(&f), [("A", "B"), ("B", "C")]);
    assert_eq!(f.edges[1].line, Line::Dotted);
    assert_eq!(f.nodes.len(), 3);
}

#[test]
fn link_styles_heads_lengths_and_labels() {
    let f = flow(
        "graph TD\nA --> B\nA --- C\nA -.-> D\nA ==> E\nA -- yes --> F\nA -->|no| G\nA <--> H\nA --o I\nA --x J\nA ---> K\nA -. maybe .-> L\nA == sure ==> M\nA ~~~ N\nA-->O;O-->P",
    );
    let e = |to: &str| f.edges.iter().find(|e| f.nodes[e.to].id == to).expect(to);
    assert_eq!((e("B").line, e("B").end, e("B").minlen), (Line::Solid, Head::Arrow, 1));
    assert_eq!((e("C").line, e("C").end), (Line::Solid, Head::None));
    assert_eq!((e("D").line, e("D").end), (Line::Dotted, Head::Arrow));
    assert_eq!((e("E").line, e("E").end), (Line::Thick, Head::Arrow));
    assert_eq!(e("F").label.as_deref(), Some("yes"));
    assert_eq!(e("G").label.as_deref(), Some("no"));
    assert_eq!((e("H").start, e("H").end), (Head::Arrow, Head::Arrow));
    assert_eq!(e("I").end, Head::Circle);
    assert_eq!(e("J").end, Head::Cross);
    assert_eq!(e("K").minlen, 2);
    assert_eq!((e("L").line, e("L").label.as_deref()), (Line::Dotted, Some("maybe")));
    assert_eq!((e("M").line, e("M").label.as_deref()), (Line::Thick, Some("sure")));
    assert_eq!(e("N").line, Line::Invisible);
    assert_eq!(e("P").from, f.nodes.iter().position(|n| n.id == "O").unwrap(), "`;` separates statements");
}

#[test]
fn quoted_edge_labels_nested_brackets_and_styles() {
    let f = flow(
        "flowchart LR\n\
         A[Audio] --> B[Parakeet writes text<br/>'went to the capuchin']\n\
         B --> C{Any word that looks<br/>or sounds like a term?}\n\
         C -- no --> F[Paste as is]\n\
         C -- \"capuchin ≈ Cappuccino\" --> D[Score the same audio twice:<br/>as 'capuchin' and as 'Cappuccino']\n\
         D --> E(Call fn(x)) --> G[items[0]]\n\
         G -->|\"a | b\"| F\n\
         style D fill:#dcf5dc",
    );
    let to_d = f.edges.iter().find(|e| f.nodes[e.to].id == "D").unwrap();
    assert_eq!(to_d.label.as_deref(), Some("capuchin ≈ Cappuccino"));
    let to_f = f.edges.iter().rfind(|e| f.nodes[e.to].id == "F").unwrap();
    assert_eq!(to_f.label.as_deref(), Some("a | b"));
    assert_eq!(f.nodes.iter().find(|n| n.id == "E").unwrap().label, "Call fn(x)");
    assert_eq!(f.nodes.iter().find(|n| n.id == "G").unwrap().label, "items[0]");
    assert!(f.nodes.iter().find(|n| n.id == "D").unwrap().style.fill.is_some());
}

#[test]
fn subgraphs_nest_and_claim_nodes() {
    let f = flow(
        "graph TB\n  c1-->a2\n  subgraph one [The first]\n    a1-->a2\n    subgraph inner\n      x1\n    end\n  end\n  subgraph \"two\"\n    b1-->b2\n  end\n  classDef hot fill:#f00\n  class a1 hot\n  style b1 fill:#0f0\n  click b2 callback\n  a1:::hot --> b1",
    );
    let titles: Vec<&str> = f.subgraphs.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["The first", "inner", "two"]);
    assert_eq!(f.subgraphs[1].parent, Some(0));
    let cluster = |id: &str| f.nodes.iter().find(|n| n.id == id).unwrap().cluster;
    assert_eq!(cluster("c1"), None);
    assert_eq!(cluster("a2"), Some(0), "first used outside, then inside");
    assert_eq!(cluster("x1"), Some(1));
    assert_eq!(cluster("b2"), Some(2));
    assert!(f.nodes.iter().find(|n| n.id == "a1").unwrap().style.fill.is_some());
    assert!(f.nodes.iter().find(|n| n.id == "b1").unwrap().style.fill.is_some());
}

#[test]
fn quoted_labels_breaks_and_dashed_ids() {
    let f = flow("graph TD\n  web-server[\"Web (edge) server\"] --> db[(\"Postgres<br/>primary\")]");
    assert_eq!(f.nodes[0].id, "web-server");
    assert_eq!(f.nodes[0].label, "Web (edge) server");
    assert_eq!(f.nodes[1].label, "Postgres\nprimary");
}

#[test]
fn only_sources_where_nothing_reads_are_rejected() {
    for src in ["graph TD", "graph TD\nend", "graph TD\n-->", "graph LR\n  this is not valid", "graph TD\n%% just a comment", "notADiagram\nA --> B"] {
        assert!(crate::parse(src).is_none(), "{src:?}");
    }
}

#[test]
fn an_unclosed_shape_is_a_rectangle_with_its_text_as_written() {
    // Mermaid itself rejects `[/…]` without its `/]`; we draw it as a plain rectangle on purpose,
    // so one stray slash doesn't turn the whole chart back into source.
    let src = "flowchart LR\n  A[List + count] --> B[/items split view]\n  B --> C[Details]\n  C --> D[Pause / Resume / Delete]";
    let f = flow(src);
    let nodes: Vec<(&str, &str, NodeShape)> = f.nodes.iter().map(|n| (n.id.as_str(), n.label.as_str(), n.shape)).collect();
    assert_eq!(
        nodes,
        [
            ("A", "List + count", NodeShape::Rect),
            ("B", "/items split view", NodeShape::Rect),
            ("C", "Details", NodeShape::Rect),
            ("D", "Pause / Resume / Delete", NodeShape::Rect),
        ]
    );
    assert_eq!(edges(&f), [("A", "B"), ("B", "C"), ("C", "D")]);
    assert!(crate::scene(src, &DiagramStyle::neutral(true), None).is_some(), "the whole chart draws, no fallback");
    let label = |src: &str| flow(src).nodes[0].label.clone();
    assert_eq!(label("graph TD\nA[\\back slash]"), "\\back slash");
    assert_eq!(label("graph TD\nA(open round"), "open round");
    assert_eq!(label("graph TD\nA[unclosed --> B"), "unclosed --> B");
    assert_eq!(label("flowchart TD\n  A{\"quote never closes} --> B"), "\"quote never closes} --> B");
    assert_eq!(flow("graph TD\nA@{ shape: not_a_shape } --> B").nodes[0].shape, NodeShape::Rect);
    assert_eq!(flow("graph TD\nA@{ unclosed --> B").nodes[0].label, "A");
}

#[test]
fn punctuation_in_labels_is_plain_text() {
    // `->` inside a cylinder is its label, not an edge; `_`, `*`, `+` and `.` are plain text; and
    // the unclosed `[/…]` (which Mermaid itself rejects) is a rectangle on purpose.
    let src = "flowchart LR\n  a[setting.some_name] --> b[run_* + /go]\n  c[(store -> row)] --> d[Item.Worker]\n  d --> e[/api/v2/item]";
    let f = flow(src);
    let nodes: Vec<(&str, &str, NodeShape)> = f.nodes.iter().map(|n| (n.id.as_str(), n.label.as_str(), n.shape)).collect();
    assert_eq!(
        nodes,
        [
            ("a", "setting.some_name", NodeShape::Rect),
            ("b", "run_* + /go", NodeShape::Rect),
            ("c", "store -> row", NodeShape::Cylinder),
            ("d", "Item.Worker", NodeShape::Rect),
            ("e", "/api/v2/item", NodeShape::Rect),
        ]
    );
    assert_eq!(edges(&f), [("a", "b"), ("c", "d"), ("d", "e")]);
    assert!(crate::scene(src, &DiagramStyle::neutral(false), None).is_some(), "the whole chart draws, no fallback");
}

#[test]
fn a_statement_that_does_not_read_is_skipped() {
    for (src, want) in [
        ("graph XY\nA-->B", vec![("A", "B")]),
        ("graph TD\nA -- --> B\nC --> D", vec![("C", "D")]),
        ("graph TD\nA -->|unclosed B\nC --> D", vec![("C", "D")]),
        ("graph TD\nA - B\nC --> D", vec![("C", "D")]),
        ("graph TD\nsubgraph open\n  A --> B", vec![("A", "B")]),
        ("graph TD\nend\nA --> B\nend", vec![("A", "B")]),
        ("graph TD\nA --> \nC --> D", vec![("C", "D")]),
    ] {
        let f = flow(src);
        assert_eq!(edges(&f), want, "{src:?}");
        let ids: Vec<&str> = f.nodes.iter().map(|n| n.id.as_str()).collect();
        let mut used: Vec<&str> = want.iter().flat_map(|&(a, b)| [a, b]).collect();
        used.dedup();
        if !want.is_empty() {
            assert_eq!(ids, used, "a statement that fails adds no nodes: {src:?}");
        }
    }
}

#[test]
fn going_past_the_bounds_still_rejects() {
    let deep = (0..=crate::MAX_DEPTH).map(|d| format!("subgraph s{d}\nA{d}")).collect::<Vec<_>>().join("\n");
    assert!(crate::parse(&format!("graph TD\n{deep}")).is_none());
    let wide = (0..crate::MAX_ITEMS).map(|i| format!("N{i} --> M{i}")).collect::<Vec<_>>().join("\n");
    assert!(crate::parse(&format!("graph TD\n{wide}")).is_none());
}

#[test]
fn every_prefix_of_a_source_parses_or_falls_back_without_panicking() {
    crate::tests::assert_prefixes_never_panic(
        "flowchart TD\n  A[Start] -->|go| B{Ok?}\n  B -- yes --> C([Done])\n  B -.->|no| A\n  subgraph s [Group]\n    C --> D[(Store)]\n  end",
        false,
    );
}

#[test]
fn boundary_points_sit_on_the_outline() {
    let c = [0.0, 0.0];
    assert_eq!(boundary(NodeShape::Rect, c, [100.0, 40.0], [0.0, 100.0]), [0.0, 20.0]);
    assert_eq!(boundary(NodeShape::Rect, c, [100.0, 40.0], [100.0, 0.0]), [50.0, 0.0]);
    let d = boundary(NodeShape::Diamond, c, [100.0, 40.0], [100.0, 40.0]);
    assert!((d[0].abs() / 50.0 + d[1].abs() / 20.0 - 1.0).abs() < 1e-4);
    let e = boundary(NodeShape::Circle, c, [40.0, 40.0], [30.0, 40.0]);
    assert!((dist(c, e) - 20.0).abs() < 1e-4);
}

fn region_bounds(pts: &[[f32; 2]]) -> [f32; 4] {
    pts.iter().fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, p| {
        [b[0].min(p[0]), b[1].min(p[1]), b[2].max(p[0]), b[3].max(p[1])]
    })
}

#[test]
fn flowchart_geometry_default_matches_baseline_dimensions_radius_and_spacing() {
    let base = DiagramStyle::neutral(false);
    let explicit = base.flowchart_geometry(crate::FlowchartGeometry::default());
    assert_eq!(base, explicit);

    let src = "flowchart TD\n  A[Hi] --> B[Left]\n  C[Hi] --> D[Right]";
    let s0 = crate::scene(src, &base, None).expect("baseline scene");
    let s1 = crate::scene(src, &explicit, None).expect("default FlowchartGeometry scene");
    assert_eq!(s0.size, s1.size);
    assert_eq!(s0.full, s1.full);
    assert_eq!(s0.ops, s1.ops);
    assert_eq!(s0.labels, s1.labels);

    let f = flow(src);
    let hover = Some((Hover::Edges, base.text));
    let c = draw_canvas(&f, &base, hover).expect("baseline canvas");
    let ab = region_bounds(&c.regions[0]);
    let bb = region_bounds(&c.regions[1]);
    let cb = region_bounds(&c.regions[2]);
    // Default min size [60, 36], corner radius 3, node spacing 36, rank spacing 44.
    assert!((ab[2] - ab[0] - 60.0).abs() < 1e-3, "default min width: {ab:?}");
    assert!((ab[3] - ab[1] - 36.0).abs() < 1e-3, "default min height: {ab:?}");
    assert_eq!(c.regions[0].len(), 28, "default rounded rect has 4 * 7 corner samples");
    assert!((ab[2] - c.regions[0][0][0] - 3.0).abs() < 1e-3, "default corner radius 3 pt");
    let (left, right) = if ab[0] <= cb[0] { (ab, cb) } else { (cb, ab) };
    assert!((right[0] - left[2] - 36.0).abs() < 1e-3, "default node spacing 36 pt");
    assert!((bb[1] - ab[3] - 44.0).abs() < 1e-3, "default rank spacing 44 pt");
}

#[test]
fn flowchart_geometry_overrides_rect_size_padding_radius_and_independent_spacing() {
    use crate::FlowchartGeometry;

    let base = DiagramStyle::neutral(false);
    let custom = FlowchartGeometry::default()
        .rect_min_size([120.0, 28.0])
        .rect_padding([12.0, 4.0])
        .rect_radius(6.0);
    let style = base.flowchart_geometry(custom);

    let sizing_src = "flowchart TD\n  A[Hi] --> B[SuperLongUnbrokenNodeLabelIdentifier<br/>Second line]\n  A --> C(Round)\n  A --> D{Decide}";
    let f = flow(sizing_src);
    let hover = Some((Hover::Edges, base.text));
    let c_def = draw_canvas(&f, &base, hover).expect("default canvas");
    let c_custom = draw_canvas(&f, &style, hover).expect("custom canvas");

    let a_box = region_bounds(&c_custom.regions[0]);
    let b_box = region_bounds(&c_custom.regions[1]);
    assert!((a_box[2] - a_box[0] - 120.0).abs() < 1e-3, "short rect honours min width: {a_box:?}");
    assert!((a_box[3] - a_box[1] - 28.0).abs() < 1e-3, "short rect honours min height: {a_box:?}");
    assert!(b_box[2] - b_box[0] > 120.0, "long rect grows past min width: {b_box:?}");
    assert!(b_box[3] - b_box[1] > 28.0, "multiline rect grows past min height: {b_box:?}");
    assert_eq!(c_custom.regions[0].len(), 28);
    assert!((a_box[2] - c_custom.regions[0][0][0] - 6.0).abs() < 1e-3, "custom corner radius 6 pt");
    assert!(c_custom.labels.iter().all(|l| l.font.size == base.font.size), "text font size unchanged");

    // Non-Rect shapes keep their exact dimensions.
    let round_def = region_bounds(&c_def.regions[2]);
    let round_custom = region_bounds(&c_custom.regions[2]);
    assert!(((round_custom[2] - round_custom[0]) - (round_def[2] - round_def[0])).abs() < 1e-3);
    assert!(((round_custom[3] - round_custom[1]) - (round_def[3] - round_def[1])).abs() < 1e-3);
    let diam_def = region_bounds(&c_def.regions[3]);
    let diam_custom = region_bounds(&c_custom.regions[3]);
    assert!(((diam_custom[2] - diam_custom[0]) - (diam_def[2] - diam_def[0])).abs() < 1e-3);
    assert!(((diam_custom[3] - diam_custom[1]) - (diam_def[3] - diam_def[1])).abs() < 1e-3);

    // Sharp corners (radius 0) and oversized radius clamped to min(w, h) / 2.
    let sharp = draw_canvas(&f, &base.flowchart_geometry(custom.rect_radius(0.0)), hover).expect("sharp");
    assert_eq!(sharp.regions[0].len(), 4, "zero radius produces sharp 4-vertex rectangle");
    let pill = draw_canvas(&f, &base.flowchart_geometry(custom.rect_radius(999.0)), hover).expect("pill");
    let p_box = region_bounds(&pill.regions[0]);
    assert!((p_box[2] - pill.regions[0][0][0] - 14.0).abs() < 1e-3, "radius clamped to min(120, 28) / 2");
    // Self-loop anchors sit on the rounded rectangle outline rather than the sharp bounding box.
    let loop_src = "flowchart TD\n  A[Hi] --> A";
    let lf = flow(loop_src);
    let pill_style = base.flowchart_geometry(custom.rect_radius(14.0));
    let lc = draw_canvas(&lf, &pill_style, hover).expect("pill self-loop canvas");
    let lbox = region_bounds(&lc.regions[0]);
    let seg_dist = |p: [f32; 2], a: [f32; 2], b: [f32; 2]| {
        let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
        let len2 = dx * dx + dy * dy;
        let t = if len2 > 1e-9 { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0) } else { 0.0 };
        dist(p, [a[0] + dx * t, a[1] + dy * t])
    };
    let poly_dist = |p: [f32; 2], poly: &[[f32; 2]]| {
        (0..poly.len()).map(|i| seg_dist(p, poly[i], poly[(i + 1) % poly.len()])).fold(f32::MAX, f32::min)
    };
    let start_pt = match &lc.ops[0] {
        crate::canvas::Op::Stroke { points, closed: false, .. } => points[0],
        other => panic!("expected self-loop stroke op, got {other:?}"),
    };
    let end_tip = match &lc.ops[1] {
        crate::canvas::Op::Fill(points, _) => points[0],
        other => panic!("expected self-loop arrowhead fill op, got {other:?}"),
    };
    assert!(start_pt[0] < lbox[2] - 1.5, "self-loop start pulls onto rounded arc: {start_pt:?} vs {lbox:?}");
    assert!(end_tip[0] < lbox[2] - 1.5, "self-loop tip pulls onto rounded arc: {end_tip:?} vs {lbox:?}");
    assert!(poly_dist(start_pt, &lc.regions[0]) < 1e-2, "self-loop start sits on outline");
    assert!(poly_dist(end_tip, &lc.regions[0]) < 1e-2, "self-loop tip sits on outline");

    // Analytic fills also succeed with custom rect radius.
    let analytic = crate::scene(sizing_src, &style.analytic_fills(true), None).expect("analytic scene");
    assert!(!analytic.pieces.is_empty());

    // Independent node_spacing vs rank_spacing on two aligned parallel columns (zero horizontal bend).
    let grid_src = "flowchart TD\n  A[Hi] --> B[Lo]\n  C[Hi] --> D[Lo]";
    let gf = flow(grid_src);
    let measure_gaps = |geom: FlowchartGeometry| -> (f32, f32) {
        let c = draw_canvas(&gf, &base.flowchart_geometry(geom), hover).expect("grid canvas");
        let (ab, bb, cb) = (region_bounds(&c.regions[0]), region_bounds(&c.regions[1]), region_bounds(&c.regions[2]));
        let (left, right) = if ab[0] <= cb[0] { (ab, cb) } else { (cb, ab) };
        (right[0] - left[2], bb[1] - ab[3])
    };
    let (n_wide, r_keep) = measure_gaps(FlowchartGeometry::default().node_spacing(72.0));
    assert!((n_wide - 72.0).abs() < 1e-3 && (r_keep - 44.0).abs() < 1e-3, "node_spacing only: ({n_wide}, {r_keep})");
    let (n_keep, r_tight) = measure_gaps(FlowchartGeometry::default().rank_spacing(20.0));
    assert!((n_keep - 36.0).abs() < 1e-3 && (r_tight - 20.0).abs() < 1e-3, "rank_spacing only: ({n_keep}, {r_tight})");

    // SVG export uses the same geometry and keeps font size unchanged.
    let svg_def = crate::render_svg_bare(grid_src, &base).expect("default svg");
    let svg_custom = crate::render_svg_bare(grid_src, &style).expect("custom svg");
    assert_ne!(svg_def, svg_custom);
    assert!(svg_custom.contains("font-size=\"13\""), "SVG text font size unchanged");

    // Other diagram types are unaffected by FlowchartGeometry.
    for other in ["stateDiagram-v2\n  Idle --> Running", "sequenceDiagram\n  A->>B: ping"] {
        let o0 = crate::scene(other, &base, None).expect("other default");
        let o1 = crate::scene(other, &style, None).expect("other with flowchart override");
        assert_eq!(o0.size, o1.size);
        assert_eq!(o0.ops, o1.ops);
    }
}

#[test]
fn flowchart_geometry_sanitizes_non_finite_and_negative_inputs_and_keys_cache() {
    use std::hash::{Hash, Hasher};
    use crate::FlowchartGeometry;

    let hash_of = |s: &DiagramStyle| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut h);
        h.finish()
    };

    let bad = FlowchartGeometry::default()
        .rect_min_size([f32::NAN, -12.0])
        .rect_padding([f32::INFINITY, f32::NEG_INFINITY])
        .rect_radius(f32::NAN)
        .node_spacing(-5.0)
        .rank_spacing(f32::INFINITY);
    let zero = FlowchartGeometry::default()
        .rect_min_size([0.0, 0.0])
        .rect_padding([-0.0, 0.0])
        .rect_radius(-4.0)
        .node_spacing(-0.0)
        .rank_spacing(0.0);
    assert_eq!(bad, zero);

    let base = DiagramStyle::neutral(false);
    let s_bad = base.flowchart_geometry(bad);
    let s_zero = base.flowchart_geometry(zero);
    assert_eq!(hash_of(&s_bad), hash_of(&s_zero));
    assert_ne!(hash_of(&base), hash_of(&s_zero));

    let src = "flowchart TD\n  A[Alpha] --> B[Beta]";
    let sc = crate::scene(src, &s_bad, None).expect("sanitized geometry still renders");
    assert!(sc.size[0].is_finite() && sc.size[1].is_finite());
    assert!(sc.labels.iter().all(|l| l.at[0].is_finite() && l.at[1].is_finite()));

    let huge = FlowchartGeometry::default()
        .rect_min_size([1.0e30, 1.0e30])
        .rect_padding([1.0e30, 1.0e30])
        .rect_radius(1.0e30)
        .node_spacing(1.0e30)
        .rank_spacing(1.0e30);
    let sc_huge = crate::scene(src, &base.flowchart_geometry(huge), None).expect("clamped huge geometry renders");
    assert!(sc_huge.size[0].is_finite() && sc_huge.size[1].is_finite());

    // Every metric participates in DiagramStyle hashing and scene cache lookup.
    let wide_node = base.flowchart_geometry(FlowchartGeometry::default().rect_min_size([160.0, 36.0]));
    let tall_pad = base.flowchart_geometry(FlowchartGeometry::default().rect_padding([14.0, 20.0]));
    let big_rad = base.flowchart_geometry(FlowchartGeometry::default().rect_radius(10.0));
    let wide_gap = base.flowchart_geometry(FlowchartGeometry::default().node_spacing(60.0));
    let deep_gap = base.flowchart_geometry(FlowchartGeometry::default().rank_spacing(80.0));
    for variant in [&wide_node, &tall_pad, &big_rad, &wide_gap, &deep_gap] {
        assert_ne!(hash_of(&base), hash_of(variant));
    }
    #[cfg(feature = "ui")]
    {
        let b0 = crate::canvas::scenes::built(src, &base, None, None).0.expect("cached base");
        let b1 = crate::canvas::scenes::built(src, &wide_node, None, None).0.expect("cached wide");
        assert!(b1.full[0] > b0.full[0], "scene cache differentiates FlowchartGeometry");
    }
}

#[test]
fn nested_and_mutual_subgraph_placeholders_redirect_only_to_kept_members() {
    let nested = flow(
        "flowchart TD\n\
         Start --> outer\n\
         subgraph outer\n\
           inner\n\
           subgraph inner\n\
             Leaf[Leaf]\n\
           end\n\
         end",
    );
    assert!(!nested.nodes.iter().any(|n| n.id == "outer" || n.id == "inner"));
    assert_eq!(edges(&nested), [("Start", "Leaf")]);
    assert_eq!(nested.edges[0].on_cluster, [None, Some(0)]);
    assert!(draw(&nested, &DiagramStyle::neutral(true), None).is_some());

    let nested_empty = flow(
        "flowchart TD\n\
         Start --> outer\n\
         subgraph outer\n\
           inner\n\
           subgraph inner\n\
           end\n\
         end",
    );
    assert_eq!(nested_empty.nodes.len(), 3);
    assert_eq!(edges(&nested_empty), [("Start", "outer")]);

    let mutual = flow(
        "flowchart TD\n\
         Start --> a\n\
         subgraph a\n\
           b\n\
         end\n\
         subgraph b\n\
           a\n\
         end",
    );
    assert!(mutual.nodes.iter().any(|n| n.id == "a"));
    assert!(mutual.nodes.iter().any(|n| n.id == "b"));
    assert!(mutual.edges.iter().all(|e| e.from < mutual.nodes.len() && e.to < mutual.nodes.len()));
    assert_eq!(edges(&mutual), [("Start", "a")]);
    assert!(draw(&mutual, &DiagramStyle::neutral(false), None).is_some());

    let bare_mutual = flow(
        "flowchart TD\n\
         subgraph a\n\
           b\n\
         end\n\
         subgraph b\n\
           a\n\
         end\n\
         a --> b",
    );
    assert_eq!(edges(&bare_mutual), [("a", "b")]);
    assert!(draw(&bare_mutual, &DiagramStyle::neutral(false), None).is_some());
}

#[test]
fn entity_semicolons_stay_intact_in_pipe_and_inline_edge_labels() {
    let f = flow(
        "flowchart LR\n\
         A -->|read &amp; write #59; sync| B\n\
         B -- &lt;ok&gt; &quot;hi&quot; &apos;x&apos; #apos;y#apos; #quot;z#quot; #35;1 --> C\n\
         A &B; C --> D",
    );
    assert_eq!(edges(&f), [("A", "B"), ("B", "C"), ("C", "D")]);
    assert_eq!(f.edges[0].label.as_deref(), Some("read & write ; sync"));
    assert_eq!(f.edges[1].label.as_deref(), Some("<ok> \"hi\" 'x' 'y' \"z\" #1"));
    assert_eq!(f.edges[2].label.as_deref(), None);
    assert_eq!(crate::statements("A &B; C --> D"), vec!["A &B", "C --> D"]);
    assert_eq!(crate::statements("A -->|&AMP;| B"), vec!["A -->|&AMP;| B"]);
    assert_eq!(
        crate::statements("café; #123456; #1234567; #;"),
        vec!["café", "#123456; #1234567", "#"]
    );
}

#[test]
fn numeric_hex_colours_do_not_swallow_following_statements() {
    fn node_a(f: &Flowchart) -> &Node { f.nodes.iter().find(|n| n.id == "A").unwrap() }
    let hex = |s| Some(rune::color::hex(s).unwrap());

    let short = flow("flowchart LR\n  style A fill:#333; A --> B");
    assert_eq!(edges(&short), [("A", "B")]);
    assert_eq!(node_a(&short).style.fill, hex("#333"));

    let long = flow("flowchart LR\n  style A fill:#123456; A --> B");
    assert_eq!(edges(&long), [("A", "B")]);
    assert_eq!(node_a(&long).style.fill, hex("#123456"));

    let cls = flow("flowchart LR\n  classDef c fill:#000000,stroke:#111; A:::c --> B");
    assert_eq!(edges(&cls), [("A", "B")]);
    assert_eq!(node_a(&cls).style.fill, hex("#000000"));
    assert_eq!(node_a(&cls).style.stroke, hex("#111"));

    let linked = flow("flowchart LR\n  linkStyle 0 stroke:#222; A --> B");
    assert_eq!(edges(&linked), [("A", "B")]);
    assert_eq!(linked.edges[0].style.stroke, hex("#222"));

    let labelled = flow("flowchart LR\n  style\tA fill:#333; A -->|a #59; #35;1 &amp; b| B");
    assert_eq!(edges(&labelled), [("A", "B")]);
    assert_eq!(node_a(&labelled).style.fill, hex("#333"));
    assert_eq!(labelled.edges[0].label.as_deref(), Some("a ; #1 & b"));

    assert_eq!(
        crate::statements("CLASSDEF c fill:#123456; A --> B"),
        vec!["CLASSDEF c fill:#123456", "A --> B"]
    );
    assert_eq!(
        crate::statements("style A fill:#f00; stroke:#333; A --> B"),
        vec!["style A fill:#f00", "stroke:#333", "A --> B"]
    );
    assert_eq!(
        crate::statements("background-color: #1234; A --> B"),
        vec!["background-color: #1234", "A --> B"]
    );
    assert_eq!(
        crate::statements("style A&amp;B fill:#333; A --> B"),
        vec!["style A&amp;B fill:#333", "A --> B"]
    );
    assert_eq!(crate::statements("Idle --> Busy : step #59; 2"), vec!["Idle --> Busy : step #59; 2"]);
    assert_eq!(crate::statements("A -->|color:#59; #35;1| B"), vec!["A -->|color:#59; #35;1| B"]);
    assert_eq!(crate::statements("Busy :#333; ok"), vec!["Busy :#333; ok"]);
    assert_eq!(crate::statements("mycolor:#333; ok"), vec!["mycolor:#333; ok"]);
    assert_eq!(crate::statements("cafécolor:#333; ok"), vec!["cafécolor:#333; ok"]);
}
