use rune::shape::Op;
use rune::{LineCap, Path, Shape, Tx};

use super::geometry::extract_path_subpaths;
use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

fn close_tol(a: f32, b: f32, tol: f32) -> bool {
    (a - b).abs() < tol
}

fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1])
}

fn is_finite2(p: [f32; 2]) -> bool {
    p[0].is_finite() && p[1].is_finite()
}

fn assert_all_ops_finite(shape: &Shape) {
    for op in &shape.ops {
        match op {
            Op::Stroke { points, width, .. } => {
                assert!(width.is_finite());
                assert!(points.iter().copied().all(is_finite2));
            }
            Op::Segment { a, b, width, .. } => {
                assert!(width.is_finite() && is_finite2(*a) && is_finite2(*b));
            }
            Op::StrokeStyled(styled) => {
                assert!(styled.width.is_finite());
                assert!(styled.points.iter().copied().all(is_finite2));
            }
            Op::Fill { points, .. } => {
                assert!(points.iter().copied().all(is_finite2));
            }
            _ => {}
        }
    }
}

fn assert_path_outside_rect(path: &Path, rect: [f32; 4], label: &str) {
    let len = path.length();
    assert!(len.is_finite() && len > 1.0, "{label}: degenerate loop length {len}");
    let [nx, ny, nw, nh] = rect;
    let eps = 1e-3;
    let steps = 80usize;
    for i in 1..steps {
        let d = len * (i as f32 / steps as f32);
        let p = path.sample_at(d).expect("sample_at within path length").point;
        assert!(is_finite2(p), "{label}: non-finite sample {p:?}");
        let strictly_inside =
            p[0] > nx + eps && p[0] < nx + nw - eps && p[1] > ny + eps && p[1] < ny + nh - eps;
        assert!(!strictly_inside, "{label}: sample {p:?} at d={d} entered rect {rect:?}");
    }
}

fn horizontal_pair_graph() -> NodeGraphState {
    let mut g = NodeGraphState::new();
    g.add_node(
        GraphNode::new("a", "A", [0.0, 0.0])
            .size(100.0, 60.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5))
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5))
            .port(PortSpec::input("in_r", "InR").side(PortSide::Right).offset(0.5)),
    );
    g.add_node(
        GraphNode::new("b", "B", [260.0, 0.0])
            .size(100.0, 60.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5))
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5))
            .port(PortSpec::output("out_l", "OutL").side(PortSide::Left).offset(0.5)),
    );
    g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);
    g
}

fn shape_stroke_endpoints(shape: &Shape) -> Vec<([f32; 2], [f32; 2])> {
    let mut out = Vec::new();
    for op in &shape.ops {
        match op {
            Op::Stroke { points, .. } if points.len() >= 2 => {
                out.push((points[0], points[points.len() - 1]));
            }
            Op::Segment { a, b, .. } => out.push((*a, *b)),
            Op::StrokeStyled(styled) if styled.points.len() >= 2 => {
                out.push((styled.points[0], styled.points[styled.points.len() - 1]));
            }
            _ => {}
        }
    }
    out
}

fn open_polyline_points(path: &Path) -> Vec<[f32; 2]> {
    let subs = extract_path_subpaths(path);
    assert_eq!(subs.len(), 1, "expected single subpath");
    assert!(!subs[0].1, "expected open subpath");
    subs[0].0.clone()
}

#[test]
fn self_loop_admission_is_independent_of_allow_cycles() {
    let mut g = NodeGraphState::new();
    assert!(!g.allow_self_loops());
    assert!(!g.connection_rules().allow_cycles);
    assert!(!g.connection_rules().allow_parallel_edges);

    g.add_node(
        GraphNode::new("a", "A", [0.0, 0.0])
            .port(PortSpec::output("out", "Out").data_type("num"))
            .port(PortSpec::input("in", "In").data_type("num"))
            .port(PortSpec::input("in_str", "Str").data_type("str"))
            .port(PortSpec::output("cap_out", "CapOut").max_connections(1))
            .port(PortSpec::input("cap_in", "CapIn").max_connections(1)),
    );
    g.add_node(
        GraphNode::new("b", "B", [240.0, 0.0])
            .port(PortSpec::output("out", "Out").data_type("num"))
            .port(PortSpec::input("in", "In").data_type("num")),
    );

    let a_out = PortEndpoint::new("a", "out");
    let a_in = PortEndpoint::new("a", "in");
    let b_out = PortEndpoint::new("b", "out");
    let b_in = PortEndpoint::new("b", "in");

    // Default rejects self-loops even when allow_cycles is true.
    assert_eq!(g.validate_connection(&a_out, &a_in), Err(ConnectionError::SelfLoop));
    let cyclic_rules = ConnectionRules { allow_cycles: true, allow_parallel_edges: false };
    assert_eq!(
        validate_connection(g.nodes(), g.edges(), &a_out, &a_in, cyclic_rules),
        Err(ConnectionError::SelfLoop)
    );
    assert_eq!(
        validate_connection_with_self_loops(
            g.nodes(),
            g.edges(),
            &a_out,
            &a_in,
            cyclic_rules,
            false
        ),
        Err(ConnectionError::SelfLoop)
    );

    // Enabling allow_self_loops admits self-loops while keeping allow_cycles == false.
    g.set_allow_self_loops(true);
    assert!(g.allow_self_loops());
    let req_rev = g.validate_connection(&a_in, &a_out).expect("reversed self-loop normalized");
    assert_eq!(req_rev, ConnectionRequest { from: a_out.clone(), to: a_in.clone() });

    let loop_edge = g.connect(a_in.clone(), a_out.clone()).expect("connect self-loop");
    assert_eq!(loop_edge.from, a_out);
    assert_eq!(loop_edge.to, a_in);

    // Graph-theoretic cycle helpers still report 1-cycles as cycles.
    assert!(g.would_create_cycle(&"a".into(), &"a".into()));
    assert!(g.has_cycle());

    // Multi-node cycles remain rejected while allow_cycles == false.
    let ab = g.connect(a_out.clone(), b_in).expect("forward edge a -> b");
    assert_eq!(ab.from, a_out);
    assert_eq!(g.validate_connection(&b_out, &a_in), Err(ConnectionError::WouldCreateCycle));

    // All standard guards still apply to self-loops.
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("missing", "out"), &a_in),
        Err(ConnectionError::MissingNode("missing".into()))
    );
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("a", "nope"), &a_in),
        Err(ConnectionError::MissingPort(PortEndpoint::new("a", "nope")))
    );
    assert_eq!(
        g.validate_connection(&a_out, &a_out),
        Err(ConnectionError::SameDirection(PortDirection::Output))
    );
    assert_eq!(
        g.validate_connection(&a_in, &a_in),
        Err(ConnectionError::SameDirection(PortDirection::Input))
    );
    assert_eq!(
        g.validate_connection(&a_out, &PortEndpoint::new("a", "in_str")),
        Err(ConnectionError::TypeMismatch { from: "num".into(), to: "str".into() })
    );
    assert_eq!(g.validate_connection(&a_out, &a_in), Err(ConnectionError::DuplicateEdge));

    // Builder symmetry for allow_self_loops and allow_parallel_edges, plus PortFull check.
    let mut g2 = NodeGraphState::new().with_allow_self_loops(true).with_allow_parallel_edges(true);
    assert!(g2.allow_self_loops());
    assert!(g2.connection_rules().allow_parallel_edges);
    assert!(!g2.connection_rules().allow_cycles);
    g2.add_node(g.node(&"a".into()).expect("node a").clone());
    assert!(g2.connect(a_out.clone(), a_in.clone()).is_ok());
    assert!(g2.connect(a_out, a_in).is_ok());

    let cap_out = PortEndpoint::new("a", "cap_out");
    let cap_in = PortEndpoint::new("a", "cap_in");
    assert!(g2.connect(cap_out.clone(), cap_in.clone()).is_ok());
    assert_eq!(
        g2.validate_connection(&cap_out, &cap_in),
        Err(ConnectionError::PortFull { endpoint: cap_out, limit: 1 })
    );
}

#[test]
fn unordered_node_pair_parallel_and_reciprocal_routing() {
    // EdgeRouting defaults and sanitization.
    let std_r = EdgeRouting::standard();
    assert_eq!(std_r, EdgeRouting::default());
    assert!(!std_r.is_multigraph());
    assert!(!std_r.parallel_separation());
    assert!(!std_r.self_loop_routing());
    assert!(close(std_r.parallel_spacing(), DEFAULT_PARALLEL_EDGE_SPACING));
    assert!(close(std_r.self_loop_radius(), DEFAULT_SELF_LOOP_RADIUS));

    let mg = EdgeRouting::multigraph()
        .with_parallel_spacing(0.0)
        .with_parallel_spacing(-5.0)
        .with_parallel_spacing(f32::NAN)
        .with_parallel_spacing(f32::INFINITY)
        .with_self_loop_radius(0.0)
        .with_self_loop_radius(-1.0)
        .with_self_loop_radius(f32::NAN);
    assert!(mg.is_multigraph());
    assert!(close(mg.parallel_spacing(), DEFAULT_PARALLEL_EDGE_SPACING));
    assert!(close(mg.self_loop_radius(), DEFAULT_SELF_LOOP_RADIUS));
    assert!(EdgeRouting::standard().with_parallel_separation(true).is_multigraph());
    assert!(EdgeRouting::standard().with_self_loop_routing(true).is_multigraph());

    // Solo edge (n == 1) matches standard routing identically.
    let mut g = horizontal_pair_graph();
    let solo = GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Bezier);
    g.add_edge(solo.clone());
    let std_path = g.resolve_edge_path(&solo).expect("std path");
    let std_mid = g.resolve_edge_midpoint(&solo).expect("std mid");
    g.set_edge_routing(EdgeRouting::multigraph());
    assert_eq!(g.resolve_edge_path(&solo).expect("mg solo path"), std_path);
    assert!(close2(g.resolve_edge_midpoint(&solo).expect("mg solo mid"), std_mid));

    // Reciprocal pair (a -> b and b -> a) bows to opposite sides across Bezier, Straight, and Step.
    for style in [EdgeStyle::Bezier, EdgeStyle::Straight, EdgeStyle::Step] {
        let mut rg = horizontal_pair_graph().with_edge_routing(EdgeRouting::multigraph());
        let fwd = GraphEdge::new("fwd", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
            .style(style);
        let rev = GraphEdge::new(
            "rev",
            PortEndpoint::new("b", "out_l"),
            PortEndpoint::new("a", "in_r"),
        )
        .style(style);
        rg.add_edge(fwd.clone());
        rg.add_edge(rev.clone());

        let m_fwd = rg.resolve_edge_midpoint(&fwd).expect("fwd mid");
        let m_rev = rg.resolve_edge_midpoint(&rev).expect("rev mid");
        // Centerline y = 30.0; canonical pair normal is [0, 1], so lanes are 30 - 11 and 30 + 11.
        assert!(
            close_tol(m_fwd[1], 19.0, 0.25) && close_tol(m_rev[1], 41.0, 0.25),
            "{style:?}: expected opposite lanes ~19 and ~41, got fwd={m_fwd:?} rev={m_rev:?}"
        );
        if style == EdgeStyle::Step {
            assert_eq!(open_polyline_points(&rg.resolve_edge_path(&fwd).unwrap()).len(), 6);
            assert_eq!(open_polyline_points(&rg.resolve_edge_path(&rev).unwrap()).len(), 6);
        }
        // Hit testing distinguishes each separated lane.
        assert_eq!(rg.hit_test_edge(m_fwd), Some(fwd.id.clone()));
        assert_eq!(rg.hit_test_edge(m_rev), Some(rev.id.clone()));

        // `resolve_edge_midpoint_with_rects` agrees with `resolve_edge_midpoint`.
        let rects = rg.compute_effective_rects();
        let index = rg.node_index_map();
        assert!(close2(rg.resolve_edge_midpoint_with_rects(&index, &rects, &fwd).unwrap(), m_fwd));
        assert!(close2(rg.resolve_edge_midpoint_with_rects(&index, &rects, &rev).unwrap(), m_rev));

        // Hovering and selecting never swap lanes.
        rg.prepare_build(NodeGraphLook::dark(), GridStyle::None, 120.0);
        let fwd_before = rg.resolve_edge_path(&fwd).unwrap();
        let rev_before = rg.resolve_edge_path(&rev).unwrap();
        let fwd_s = rg.world_to_screen(m_fwd);
        assert!(rg.update_hover_at_screen(fwd_s));
        assert_eq!(rg.resolve_edge_path(&fwd).unwrap(), fwd_before);
        assert_eq!(rg.resolve_edge_path(&rev).unwrap(), rev_before);
        assert!(rg.select_edge(&fwd.id, false));
        assert_eq!(rg.resolve_edge_path(&fwd).unwrap(), fwd_before);
        assert_eq!(rg.resolve_edge_path(&rev).unwrap(), rev_before);
        let sel_shape = rg.edges_shape().get();
        let last_mid_y = sel_shape
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                Op::Stroke { points, .. } => Some(points[points.len() / 2][1]),
                _ => None,
            })
            .expect("selected edge painted last in pass 2");
        assert!(close_tol(last_mid_y, fwd_s[1], 1.0), "{style:?}: selected lane swapped");
        assert!(rg.clear_hover());
    }

    // 3 parallel edges: outer lanes at ±spacing, center lane stays on centerline (y = 30).
    let mut g3 = horizontal_pair_graph().with_edge_routing(EdgeRouting::multigraph());
    let e1 = GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    let e2 = GraphEdge::new("e2", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    let e3 = GraphEdge::new("e3", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    g3.add_edge(e1.clone());
    g3.add_edge(e2.clone());
    g3.add_edge(e3.clone());
    assert!(close_tol(g3.resolve_edge_midpoint(&e1).unwrap()[1], 8.0, 0.25));
    assert!(close_tol(g3.resolve_edge_midpoint(&e2).unwrap()[1], 30.0, 0.25));
    assert!(close_tol(g3.resolve_edge_midpoint(&e3).unwrap()[1], 52.0, 0.25));

    // Backward Step pair (Right -> Left across reversed nodes) uses 6-pt orthogonal bypass.
    let mut bg = horizontal_pair_graph().with_edge_routing(EdgeRouting::multigraph());
    let b1 = GraphEdge::new("b1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Step);
    let b2 = GraphEdge::new("b2", PortEndpoint::new("b", "out"), PortEndpoint::new("a", "in"))
        .style(EdgeStyle::Step);
    bg.add_edge(b1.clone());
    bg.add_edge(b2.clone());
    assert_eq!(open_polyline_points(&bg.resolve_edge_path(&b2).unwrap()).len(), 6);
    assert!(close_tol(bg.resolve_edge_midpoint(&b1).unwrap()[1], 19.0, 0.25));
    assert!(close_tol(bg.resolve_edge_midpoint(&b2).unwrap()[1], 41.0, 0.25));

    // Parented node uses effective world rect (NOT raw local position) for canonical pair normal.
    let mut pg = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
    pg.add_node(GraphNode::new("parent", "P", [0.0, 400.0]).size(200.0, 200.0));
    pg.add_node(
        GraphNode::new("a", "A", [0.0, 0.0])
            .size(100.0, 60.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Bottom).offset(0.5)),
    );
    let mut child_b = GraphNode::new("b", "B", [0.0, 0.0])
        .size(100.0, 60.0)
        .port(PortSpec::input("in", "In").side(PortSide::Top).offset(0.5));
    child_b.parent = Some("parent".into());
    pg.add_node(child_b);
    let pe1 = GraphEdge::new("pe1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    let pe2 = GraphEdge::new("pe2", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    pg.add_edge(pe1.clone());
    pg.add_edge(pe2.clone());
    // Effective centers are [50, 30] and [50, 430] (vertical), so separation is horizontal in X!
    let pm1 = pg.resolve_edge_midpoint(&pe1).unwrap();
    let pm2 = pg.resolve_edge_midpoint(&pe2).unwrap();
    assert!((pm1[0] - pm2[0]).abs() > 20.0, "expected horizontal separation, got {pm1:?} {pm2:?}");

    // Coincident node centers produce finite paths (no NaNs).
    let mut cg = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
    cg.add_node(
        GraphNode::new("a", "A", [10.0, 10.0])
            .size(100.0, 60.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    cg.add_node(
        GraphNode::new("b", "B", [10.0, 10.0])
            .size(100.0, 60.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    let ce1 = GraphEdge::new("ce1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"));
    let ce2 = GraphEdge::new("ce2", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"));
    cg.add_edge(ce1.clone());
    cg.add_edge(ce2.clone());
    assert!(is_finite2(cg.resolve_edge_midpoint(&ce1).unwrap()));
    assert!(is_finite2(cg.resolve_edge_midpoint(&ce2).unwrap()));
}

#[test]
fn self_loop_routing_clears_wide_node_bounds_and_drags_live() {
    let rect = [0.0, 0.0, 600.0, 80.0];
    let mut g = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
    g.add_node(
        GraphNode::new("w", "Wide", [rect[0], rect[1]])
            .size(rect[2], rect[3])
            .port(PortSpec::output("r_mid", "RM").side(PortSide::Right).offset(0.5))
            .port(PortSpec::input("l_mid", "LM").side(PortSide::Left).offset(0.5))
            .port(PortSpec::output("r_low", "RL").side(PortSide::Right).offset(0.85))
            .port(PortSpec::input("l_low", "LL").side(PortSide::Left).offset(0.85))
            .port(PortSpec::input("r_in", "RI").side(PortSide::Right).offset(0.2))
            .port(PortSpec::input("t_in", "TI").side(PortSide::Top).offset(0.25))
            .port(PortSpec::output("r_top", "RT").side(PortSide::Right).offset(0.0))
            .port(PortSpec::output("l_out", "LO").side(PortSide::Left).offset(0.25))
            .port(PortSpec::input("b_in", "BI").side(PortSide::Bottom).offset(0.4)),
    );

    // Opposite-side stadium loops (Bezier, Straight, Step) strictly clear wide rect.
    for style in [EdgeStyle::Bezier, EdgeStyle::Straight, EdgeStyle::Step] {
        let mut sg = g.nodes().to_vec();
        let mut state = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
        state.add_node(sg.remove(0));
        let e = GraphEdge::new("lp", PortEndpoint::new("w", "r_mid"), PortEndpoint::new("w", "l_mid"))
            .style(style);
        state.add_edge(e.clone());
        let path = state.resolve_edge_path(&e).expect("self-loop path");
        assert_path_outside_rect(&path, rect, "opposite-top");
        let mid = state.resolve_edge_midpoint(&e).expect("self-loop mid");
        assert!(close_tol(mid[1], -DEFAULT_SELF_LOOP_RADIUS, 0.25), "{style:?}: mid={mid:?}");
        if style == EdgeStyle::Step {
            assert_eq!(open_polyline_points(&path).len(), 6);
        }
    }

    // Lower-half opposite ports route underneath (ny + nh + reach).
    let e_low =
        GraphEdge::new("low", PortEndpoint::new("w", "r_low"), PortEndpoint::new("w", "l_low"));
    g.add_edge(e_low.clone());
    let low_path = g.resolve_edge_path(&e_low).unwrap();
    assert_path_outside_rect(&low_path, rect, "opposite-bottom");
    assert!(close_tol(
        g.resolve_edge_midpoint(&e_low).unwrap()[1],
        rect[3] + DEFAULT_SELF_LOOP_RADIUS,
        0.25
    ));
    assert!(g.remove_edge(&e_low.id).is_some());

    // Same-side and adjacent-side (including corner port and Step 4-pt / 5-pt) clear wide rect.
    let cases = [
        ("same-bez", "r_mid", "r_in", EdgeStyle::Bezier, None),
        ("same-step", "r_mid", "r_in", EdgeStyle::Step, Some(4)),
        ("adj-rt", "r_mid", "t_in", EdgeStyle::Bezier, None),
        ("adj-corner", "r_top", "t_in", EdgeStyle::Bezier, None),
        ("adj-lb", "l_out", "b_in", EdgeStyle::Bezier, None),
        ("adj-step", "r_mid", "t_in", EdgeStyle::Step, Some(5)),
    ];
    for (name, from_p, to_p, style, expected_pts) in cases {
        let e = GraphEdge::new(name, PortEndpoint::new("w", from_p), PortEndpoint::new("w", to_p))
            .style(style);
        g.add_edge(e.clone());
        let path = g.resolve_edge_path(&e).unwrap();
        assert_path_outside_rect(&path, rect, name);
        if let Some(n) = expected_pts {
            assert_eq!(open_polyline_points(&path).len(), n, "{name}");
        }
        assert!(g.remove_edge(&e.id).is_some());
    }

    // Vertical opposite-side loop on a tall node clears rect strictly.
    let tall_rect = [0.0, 0.0, 80.0, 400.0];
    let mut tg = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
    tg.add_node(
        GraphNode::new("t", "Tall", [0.0, 0.0])
            .size(80.0, 400.0)
            .port(PortSpec::output("b", "B").side(PortSide::Bottom).offset(0.5))
            .port(PortSpec::input("t", "T").side(PortSide::Top).offset(0.5)),
    );
    let te = GraphEdge::new("te", PortEndpoint::new("t", "b"), PortEndpoint::new("t", "t"));
    tg.add_edge(te.clone());
    assert_path_outside_rect(&tg.resolve_edge_path(&te).unwrap(), tall_rect, "tall-vertical");

    // Concentric stacking: second loop expands outward by DEFAULT_PARALLEL_EDGE_SPACING.
    let l1 =
        GraphEdge::new("l1", PortEndpoint::new("w", "r_mid"), PortEndpoint::new("w", "l_mid"));
    let l2 =
        GraphEdge::new("l2", PortEndpoint::new("w", "r_mid"), PortEndpoint::new("w", "l_mid"));
    g.add_edge(l1.clone());
    g.add_edge(l2.clone());
    let m1 = g.resolve_edge_midpoint(&l1).unwrap();
    let m2 = g.resolve_edge_midpoint(&l2).unwrap();
    assert!(close_tol(m1[1], -DEFAULT_SELF_LOOP_RADIUS, 0.25));
    assert!(close_tol(m2[1], -(DEFAULT_SELF_LOOP_RADIUS + DEFAULT_PARALLEL_EDGE_SPACING), 0.25));
    assert_eq!(g.hit_test_edge(m1), Some(l1.id.clone()));
    assert_eq!(g.hit_test_edge(m2), Some(l2.id.clone()));
    assert!(g.remove_edge(&l2.id).is_some());

    // Culling uses routed self-loop path.bounds() (viewport covering only top flank paints it).
    let mut tx = Tx::default();
    g.measure_viewport([200.0, 20.0], 0.0, 0.25, 8.0);
    g.camera_mut().fit_rect([200.0, -46.0, 200.0, 20.0], &mut tx);
    g.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0);
    assert!(!g.edges_shape().get().is_empty());
    g.set_edge_routing(EdgeRouting::standard().with_parallel_separation(true));
    g.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0);
    assert!(g.edges_shape().get().is_empty());
    g.set_edge_routing(EdgeRouting::multigraph());

    // Live drag moves routed loop, midpoint, hit-testing, and edges_shape with effective rect.
    g.measure_viewport([1200.0, 800.0], 0.0, 0.25, 8.0);
    g.camera_mut().fit_rect([-200.0, -200.0, 1200.0, 800.0], &mut tx);
    g.prepare_build(NodeGraphLook::dark(), GridStyle::None, 120.0);
    let origins = g.drag_origins_for(&"w".into());
    assert!(
        g.step_interaction(
            NodeGraphEvent::NodeDown { anchor: "w".into(), origins },
            &mut tx,
            true,
            |_| true,
        )
        .is_empty()
    );
    let delta = [120.0, 50.0];
    let changes = g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: delta, world_delta: delta },
        &mut tx,
        true,
        |_| true,
    );
    assert!(!changes.is_empty());
    let dragged_rect = g.effective_node_rect(&"w".into()).unwrap();
    assert!(close2([dragged_rect[0], dragged_rect[1]], delta));
    let dragged_path = g.resolve_edge_path(&l1).unwrap();
    assert_path_outside_rect(&dragged_path, dragged_rect, "dragged-live");
    let dragged_mid = g.resolve_edge_midpoint(&l1).unwrap();
    assert!(close2(dragged_mid, [m1[0] + delta[0], m1[1] + delta[1]]));
    assert_eq!(g.hit_test_edge(dragged_mid), Some(l1.id.clone()));
    assert_all_ops_finite(&g.edges_shape().get());

    assert!(!g.cancel_interaction(&mut tx).is_empty());
    assert!(close2(g.resolve_edge_midpoint(&l1).unwrap(), m1));
}

#[test]
fn custom_edge_router_precedence_and_fallback() {
    let mut g = horizontal_pair_graph().with_edge_routing(EdgeRouting::multigraph());
    let e1 = GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    let e2 = GraphEdge::new("e2", PortEndpoint::new("b", "out_l"), PortEndpoint::new("a", "in_r"))
        .style(EdgeStyle::Straight);
    let e3 = GraphEdge::new("e3", PortEndpoint::new("a", "out"), PortEndpoint::new("a", "in"))
        .style(EdgeStyle::Bezier);
    g.add_edge(e1.clone());
    g.add_edge(e2.clone());
    g.add_edge(e3.clone());

    let mg_e1_mid = g.resolve_edge_midpoint(&e1).unwrap();
    let mg_e2_mid = g.resolve_edge_midpoint(&e2).unwrap();
    let mg_e3_mid = g.resolve_edge_midpoint(&e3).unwrap();

    // Custom router overrides e1 only; e2 and e3 fall back to built-in multigraph routing.
    g.set_edge_router(|from, _fs, to, _ts, edge| {
        if edge.id.as_str() == "e1" {
            Some(
                Path::new()
                    .move_to(from)
                    .line_to([from[0], -180.0])
                    .line_to([to[0], -180.0])
                    .line_to(to),
            )
        } else {
            None
        }
    });

    let c_mid = g.resolve_edge_midpoint(&e1).unwrap();
    assert!(close(c_mid[1], -180.0), "expected custom detour midpoint, got {c_mid:?}");
    assert!(close2(path_midpoint(&g.resolve_edge_path(&e1).unwrap()).unwrap(), c_mid));
    let rects = g.compute_effective_rects();
    let index = g.node_index_map();
    assert!(close2(g.resolve_edge_midpoint_with_rects(&index, &rects, &e1).unwrap(), c_mid));
    assert_eq!(g.hit_test_edge([180.0, -180.0]), Some(e1.id.clone()));

    // Fallback edges retain their multigraph routes (not collapsed to standard).
    assert!(close2(g.resolve_edge_midpoint(&e2).unwrap(), mg_e2_mid));
    assert!(close2(g.resolve_edge_midpoint(&e3).unwrap(), mg_e3_mid));
    assert_eq!(g.hit_test_edge(mg_e2_mid), Some(e2.id.clone()));
    assert_eq!(g.hit_test_edge(mg_e3_mid), Some(e3.id.clone()));

    // Culling honors custom path bounds at y = -180.
    let mut tx = Tx::default();
    g.measure_viewport([200.0, 20.0], 0.0, 0.25, 8.0);
    g.camera_mut().fit_rect([80.0, -190.0, 200.0, 20.0], &mut tx);
    g.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0);
    assert!(!g.edges_shape().get().is_empty());

    // Clearing the custom router reverts e1 back to its multigraph lane.
    g.clear_edge_router();
    assert!(close2(g.resolve_edge_midpoint(&e1).unwrap(), mg_e1_mid));
}

#[test]
fn directional_markers_tangent_inset_precedence_and_route_isolation() {
    // Builder and sanitization checks.
    let def = EdgeMarker::default();
    assert_eq!(def, EdgeMarker::filled_triangle());
    assert_eq!(def.kind(), EdgeMarkerKind::FilledTriangle);
    assert!(close(def.size(), DEFAULT_EDGE_MARKER_SIZE));
    assert_eq!(def.inset(), None);
    let chev: EdgeMarker = EdgeMarkerKind::Chevron.into();
    assert_eq!(chev, EdgeMarker::chevron());
    let sanitized = chev
        .with_size(0.0)
        .with_size(-2.0)
        .with_size(f32::NAN)
        .with_size(f32::INFINITY)
        .with_inset(-1.0)
        .with_inset(f32::NAN)
        .with_inset(f32::INFINITY);
    assert!(close(sanitized.size(), DEFAULT_EDGE_MARKER_SIZE));
    assert_eq!(sanitized.inset(), None);
    let zero_inset = sanitized.with_inset(0.0);
    assert!(close(zero_inset.inset().expect("zero inset"), 0.0));
    assert_eq!(zero_inset.with_default_inset().inset(), None);

    assert!(EdgeMarkers::none().is_empty());
    assert_eq!(EdgeMarkers::default(), EdgeMarkers::none());
    let bi = EdgeMarkers::bidirectional();
    assert!(bi.start().is_some() && bi.end().is_some() && !bi.is_empty());
    assert!(bi.without_start().start().is_none());
    assert!(bi.without_start().without_end().is_empty());
    assert_eq!(
        EdgeMarkers::none().with_start(EdgeMarkerKind::Chevron).start(),
        Some(EdgeMarker::chevron())
    );

    let mut g = NodeGraphState::new();
    g.add_node(
        GraphNode::new("a", "A", [-200.0, -40.0])
            .size(120.0, 80.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    g.add_node(
        GraphNode::new("b", "B", [80.0, -40.0])
            .size(120.0, 80.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    let e1 = GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    g.add_edge(e1.clone());
    g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);
    let look = NodeGraphLook::dark();

    // Baseline route queries before adding markers.
    let base_path = g.resolve_edge_path(&e1).unwrap();
    let base_mid = g.resolve_edge_midpoint(&e1).unwrap();
    let base_hit = g.hit_test_edge([78.0, 0.0]);
    assert_eq!(base_hit, Some(e1.id.clone()));

    // Default -> per-edge -> suppression -> clear precedence.
    g.set_default_edge_markers(EdgeMarkers::directed());
    assert_eq!(g.default_edge_markers(), EdgeMarkers::directed());
    assert_eq!(g.edge_markers(&e1.id), None);
    assert_eq!(g.resolved_edge_markers(&e1.id), EdgeMarkers::directed());
    g.set_edge_markers("e1", EdgeMarkers::none());
    assert_eq!(g.resolved_edge_markers(&e1.id), EdgeMarkers::none());
    assert_eq!(g.clear_edge_markers(&e1.id), Some(EdgeMarkers::none()));
    assert_eq!(g.resolved_edge_markers(&e1.id), EdgeMarkers::directed());

    // FilledTriangle tip pulls back by look.port_radius (5.0), stroke trims at inset + size (13.0).
    g.prepare_build(look, GridStyle::None, 120.0);
    let shape = g.edges_shape().get();
    let fills: Vec<&Vec<[f32; 2]>> = shape
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Fill { points, .. } => Some(points),
            _ => None,
        })
        .collect();
    assert_eq!(fills.len(), 1);
    assert_eq!(fills[0].len(), 3);
    let expected_tip = g.world_to_screen([80.0 - look.port_radius, 0.0]);
    let expected_base_x = g.world_to_screen([80.0 - look.port_radius - DEFAULT_EDGE_MARKER_SIZE, 0.0])[0];
    assert!(close2(fills[0][1], expected_tip), "tip={:?} expected={expected_tip:?}", fills[0][1]);
    assert!(close(fills[0][0][0], expected_base_x));
    assert!(close(fills[0][2][0], expected_base_x));
    let ends = shape_stroke_endpoints(&shape);
    assert_eq!(ends.len(), 1);
    assert!(close(ends[0].1[0], expected_base_x));

    // Per-port PortStyle::radius overrides look.port_radius; explicit inset overrides both.
    let b_in = PortEndpoint::new("b", "in");
    g.set_port_style(b_in.clone(), PortStyle::new().with_radius(12.0));
    let shape_pr = g.edges_shape().get();
    let tip_pr = shape_pr
        .ops
        .iter()
        .find_map(|op| match op {
            Op::Fill { points, .. } => Some(points[1]),
            _ => None,
        })
        .unwrap();
    assert!(close2(tip_pr, g.world_to_screen([68.0, 0.0])));
    g.set_edge_markers(
        "e1",
        EdgeMarkers::none().with_end(EdgeMarker::filled_triangle().with_inset(0.0).with_size(10.0)),
    );
    let tip_zero = g
        .edges_shape()
        .get()
        .ops
        .iter()
        .find_map(|op| match op {
            Op::Fill { points, .. } => Some(points[1]),
            _ => None,
        })
        .unwrap();
    assert!(close2(tip_zero, g.world_to_screen([80.0, 0.0])));
    assert!(g.clear_port_style(&b_in).is_some());

    // Chevron stays open solid Op::Stroke (never dashed) even on a dashed edge, trimmed at apex.
    g.set_edge_stroke("e1", EdgeStroke::new().with_dash([6.0, 4.0]).with_opacity(0.5));
    g.set_edge_markers(
        "e1",
        EdgeMarkers::none().with_end(EdgeMarker::chevron().with_inset(6.0).with_size(8.0)),
    );
    let chev_shape = g.edges_shape().get();
    let styled_count = chev_shape.ops.iter().filter(|op| matches!(op, Op::StrokeStyled(_))).count();
    let solid_strokes: Vec<_> = chev_shape
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Stroke { points, closed, width, cap, .. } => Some((points, *closed, *width, *cap)),
            _ => None,
        })
        .collect();
    assert_eq!(styled_count, 1);
    assert_eq!(solid_strokes.len(), 1);
    assert!(!solid_strokes[0].1 && solid_strokes[0].0.len() == 3);
    assert!(close(solid_strokes[0].2, look.edge_width));
    assert_eq!(solid_strokes[0].3, LineCap::Round);
    assert!(close2(solid_strokes[0].0[1], g.world_to_screen([74.0, 0.0])));
    let dashed_end_x = chev_shape
        .ops
        .iter()
        .find_map(|op| match op {
            Op::StrokeStyled(s) => Some(s.points[s.points.len() - 1][0]),
            _ => None,
        })
        .unwrap();
    assert!(close(dashed_end_x, g.world_to_screen([74.0, 0.0])[0]));

    // Selected chevron emits halo + core for both stroke and chevron.
    assert!(g.select_edge(&e1.id, false));
    assert_eq!(g.edges_shape().get().ops.len(), 4);

    // Selected FilledTriangle emits stroke halo, triangle halo (closed stroke), stroke core, fill.
    g.set_edge_markers("e1", EdgeMarkers::directed());
    let sel_tri = g.edges_shape().get();
    assert_eq!(sel_tri.ops.len(), 4);
    assert!(sel_tri.ops.iter().any(|op| matches!(op, Op::Stroke { closed: true, .. })));
    assert!(sel_tri.ops.iter().any(|op| matches!(op, Op::Fill { .. })));

    // Bidirectional markers isolate route queries (resolve_edge_path/midpoint/hit_test_edge).
    g.set_edge_markers("e1", EdgeMarkers::bidirectional());
    assert_eq!(g.resolve_edge_path(&e1).unwrap(), base_path);
    assert!(close2(g.resolve_edge_midpoint(&e1).unwrap(), base_mid));
    assert_eq!(g.hit_test_edge([78.0, 0.0]), base_hit);

    // Ultra-short (4 pt) scales safely; collapsed (< 1 pt) skips markers with zero NaNs.
    let mut sg = NodeGraphState::new().with_default_edge_markers(EdgeMarkers::directed());
    sg.add_node(
        GraphNode::new("a", "A", [-120.0, -40.0])
            .size(120.0, 80.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    sg.add_node(
        GraphNode::new("b", "B", [4.0, -40.0])
            .size(120.0, 80.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    sg.add_edge(
        GraphEdge::new("s", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
            .style(EdgeStyle::Straight),
    );
    sg.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);
    sg.prepare_build(look, GridStyle::None, 120.0);
    let short_shape = sg.edges_shape().get();
    assert_all_ops_finite(&short_shape);
    assert!(short_shape.ops.iter().any(|op| matches!(op, Op::Fill { .. })));
    assert!(sg.move_node(&"b".into(), [0.5, -40.0], false).is_some());
    let tiny_shape = sg.edges_shape().get();
    assert_all_ops_finite(&tiny_shape);
    assert!(!tiny_shape.ops.iter().any(|op| matches!(op, Op::Fill { .. })));

    // Large marker expands edge_pad culling.
    let mut cg = NodeGraphState::new();
    cg.add_node(
        GraphNode::new("a", "A", [-200.0, -370.0])
            .size(120.0, 60.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    cg.add_node(
        GraphNode::new("b", "B", [80.0, -370.0])
            .size(120.0, 60.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    let ce = GraphEdge::new("ce", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    cg.add_edge(ce);
    cg.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);
    cg.prepare_build(look, GridStyle::None, 0.0);
    assert!(cg.edges_shape().get().is_empty());
    cg.set_edge_markers(
        "ce",
        EdgeMarkers::none().with_end(EdgeMarker::filled_triangle().with_size(60.0)),
    );
    assert!(!cg.edges_shape().get().is_empty());

    // add_edge_with_markers and cleanup on remove_edge / remove_node.
    let e2 = GraphEdge::new("e2", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"));
    g.add_edge_with_markers(e2.clone(), EdgeMarkers::bidirectional());
    assert_eq!(g.edge_markers(&e2.id), Some(EdgeMarkers::bidirectional()));
    assert!(g.remove_edge(&e2.id).is_some());
    assert_eq!(g.edge_markers(&e2.id), None);
    assert!(g.edge_markers(&e1.id).is_some());
    assert!(g.remove_node(&"a".into()).is_some());
    assert_eq!(g.edge_markers(&e1.id), None);
}

#[test]
fn narrow_step_lanes_coincident_step_loop_builder_inset_and_bend_trim() {
    // 1. Narrow-gap Step pair where x_out + stub == x_in - stub ((100, 30) -> (140, 90))
    //    uses distinct 6-point orthogonal bypasses instead of collapsing onto x = 120.
    let mut ng = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
    ng.add_node(
        GraphNode::new("a", "A", [0.0, 0.0])
            .size(100.0, 60.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    ng.add_node(
        GraphNode::new("b", "B", [140.0, 60.0])
            .size(100.0, 60.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    let n1 = GraphEdge::new("n1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Step);
    let n2 = GraphEdge::new("n2", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Step);
    ng.add_edge(n1.clone());
    ng.add_edge(n2.clone());
    let p1 = open_polyline_points(&ng.resolve_edge_path(&n1).unwrap());
    let p2 = open_polyline_points(&ng.resolve_edge_path(&n2).unwrap());
    assert_eq!(p1.len(), 6);
    assert_eq!(p2.len(), 6);
    assert!((p1[3][0] - p1[2][0]).abs() >= DEFAULT_PARALLEL_EDGE_SPACING - 0.1);
    assert!((p1[2][1] - p2[2][1]).abs() >= DEFAULT_PARALLEL_EDGE_SPACING - 0.1);
    let nm1 = ng.resolve_edge_midpoint(&n1).unwrap();
    let nm2 = ng.resolve_edge_midpoint(&n2).unwrap();
    assert!((nm1[0] - nm2[0]).hypot(nm1[1] - nm2[1]) > 15.0);
    assert_eq!(ng.hit_test_edge([120.0, p1[2][1]]), Some(n1.id));
    assert_eq!(ng.hit_test_edge([120.0, p2[2][1]]), Some(n2.id));

    // Symmetric narrow-gap vertical Step pair ((30, 100) -> (90, 140)).
    let mut vg = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
    vg.add_node(
        GraphNode::new("a", "A", [0.0, 0.0])
            .size(60.0, 100.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Bottom).offset(0.5)),
    );
    vg.add_node(
        GraphNode::new("b", "B", [60.0, 140.0])
            .size(60.0, 100.0)
            .port(PortSpec::input("in", "In").side(PortSide::Top).offset(0.5)),
    );
    let v1 = GraphEdge::new("v1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Step);
    let v2 = GraphEdge::new("v2", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Step);
    vg.add_edge(v1.clone());
    vg.add_edge(v2.clone());
    let vp1 = open_polyline_points(&vg.resolve_edge_path(&v1).unwrap());
    let vp2 = open_polyline_points(&vg.resolve_edge_path(&v2).unwrap());
    assert_eq!(vp1.len(), 6);
    assert_eq!(vp2.len(), 6);
    assert!((vp1[3][1] - vp1[2][1]).abs() >= DEFAULT_PARALLEL_EDGE_SPACING - 0.1);
    assert!((vp1[2][0] - vp2[2][0]).abs() >= DEFAULT_PARALLEL_EDGE_SPACING - 0.1);

    // Wide spacing (80) on (100, 30) -> (180, 150) crosses stubs cleanly instead of meeting at 140.
    let mut wg = NodeGraphState::new()
        .with_edge_routing(EdgeRouting::multigraph().with_parallel_spacing(80.0));
    wg.add_node(GraphNode::new("a", "A", [0.0, 0.0]).size(100.0, 60.0)
        .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)));
    wg.add_node(GraphNode::new("b", "B", [180.0, 120.0]).size(100.0, 60.0)
        .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)));
    let w1 = GraphEdge::new("w1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in")).style(EdgeStyle::Step);
    let w2 = GraphEdge::new("w2", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in")).style(EdgeStyle::Step);
    wg.add_edge(w1.clone());
    wg.add_edge(w2.clone());
    let (wp1, wp2) = (open_polyline_points(&wg.resolve_edge_path(&w1).unwrap()), open_polyline_points(&wg.resolve_edge_path(&w2).unwrap()));
    assert!((wp1[3][0] - wp1[2][0]).abs() >= 79.9 && (wp1[2][1] - wp2[2][1]).abs() >= 79.9);
    let (wm1, wm2) = (wg.resolve_edge_midpoint(&w1).unwrap(), wg.resolve_edge_midpoint(&w2).unwrap());
    assert!((wm1[0] - wm2[0]).hypot(wm1[1] - wm2[1]) > 40.0);

    // 2. Coincident same-side Step self-loops spread tangentially into non-degenerate exterior loops.
    let rect = [0.0, 0.0, 160.0, 80.0];
    let mut lg = NodeGraphState::new().with_edge_routing(EdgeRouting::multigraph());
    lg.add_node(
        GraphNode::new("s", "S", [0.0, 0.0])
            .size(rect[2], rect[3])
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5))
            .port(PortSpec::input("in", "In").side(PortSide::Right).offset(0.5)),
    );
    let sl1 = GraphEdge::new("sl1", PortEndpoint::new("s", "out"), PortEndpoint::new("s", "in"))
        .style(EdgeStyle::Step);
    let sl2 = GraphEdge::new("sl2", PortEndpoint::new("s", "out"), PortEndpoint::new("s", "in"))
        .style(EdgeStyle::Step);
    lg.add_edge(sl1.clone());
    lg.add_edge(sl2.clone());
    let lp1 = lg.resolve_edge_path(&sl1).unwrap();
    let lp2 = lg.resolve_edge_path(&sl2).unwrap();
    assert_path_outside_rect(&lp1, rect, "coincident-step-1");
    assert_path_outside_rect(&lp2, rect, "coincident-step-2");
    let b1 = lp1.bounds().unwrap();
    let b2 = lp2.bounds().unwrap();
    assert!(b1[2] >= DEFAULT_SELF_LOOP_RADIUS - 0.1 && b1[3] >= 16.0 - 0.1, "b1={b1:?}");
    assert!(b2[2] > b1[2] && b2[3] > b1[3], "b1={b1:?} b2={b2:?}");

    // 3. Builder `port_style_for` radius drives automatic marker inset after `state.port_style`.
    struct App {
        graph: NodeGraphState,
    }
    let mut bg = NodeGraphState::new().with_default_edge_markers(EdgeMarkers::directed());
    bg.add_node(
        GraphNode::new("a", "A", [-200.0, -40.0])
            .size(120.0, 80.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    bg.add_node(
        GraphNode::new("b", "B", [80.0, -40.0])
            .size(120.0, 80.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    bg.add_edge(
        GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
            .style(EdgeStyle::Straight),
    );
    let tip_x = |g: &NodeGraphState| -> f32 {
        g.edges_shape().get().ops.iter().find_map(|op| match op {
            Op::Fill { points, .. } => Some(points[1][0]), _ => None,
        }).expect("marker fill")
    };
    drop(
        NodeGraph::new(|a: &mut App| &mut a.graph)
            .port_radius(5.0)
            .port_style_for(|_node, port| {
                if port.id.as_str() == "in" {
                    PortStyle::new().with_radius(15.0)
                } else {
                    PortStyle::new()
                }
            })
            .build(&bg, [800.0, 600.0]),
    );
    assert!(close(tip_x(&bg), bg.world_to_screen([65.0, 0.0])[0]));
    // State mutation sync preserves the cached builder resolver.
    bg.set_edge_markers("e1", EdgeMarkers::directed());
    assert!(close(tip_x(&bg), bg.world_to_screen([65.0, 0.0])[0]));
    // Explicit state override beats builder `port_style_for`; clearing restores it.
    let b_in = PortEndpoint::new("b", "in");
    bg.set_port_style(b_in.clone(), PortStyle::new().with_radius(9.0));
    assert!(close(tip_x(&bg), bg.world_to_screen([71.0, 0.0])[0]));
    assert!(bg.clear_port_style(&b_in).is_some());
    assert!(close(tip_x(&bg), bg.world_to_screen([65.0, 0.0])[0]));
    // Rebuilding without `port_style_for` resets to `look.port_radius` (5.0).
    drop(NodeGraph::new(|a: &mut App| &mut a.graph).port_radius(5.0).build(&bg, [800.0, 600.0]));
    assert!(close(tip_x(&bg), bg.world_to_screen([75.0, 0.0])[0]));

    // 4. FilledTriangle across sharp/curved bends keeps full Euclidean length and trims the
    //    stroke cleanly onto the exact triangle base midpoint (never protruding inside).
    let bends = [
        Path::new().move_to([0.0, 6.0]).line_to([100.0, 6.0]).line_to([100.0, 0.0]),
        Path::new().move_to([-80.0, 40.0]).cubic_to([80.0, 40.0], [80.0, 8.0], [80.0, 0.0]),
    ];
    bg.set_edge_markers(
        "e1",
        EdgeMarkers::none().with_end(EdgeMarker::filled_triangle().with_inset(0.0).with_size(12.0)),
    );
    for bend in bends {
        bg.set_edge_router(move |_, _, _, _, _| Some(bend.clone()));
        let shape = bg.edges_shape().get();
        assert_all_ops_finite(&shape);
        let fill = shape.ops.iter().find_map(|op| match op {
            Op::Fill { points, .. } => Some(points.clone()), _ => None,
        }).expect("triangle fill");
        let (stroke, cap) = shape.ops.iter().find_map(|op| match op {
            Op::Stroke { points, closed: false, cap, .. } => Some((points.clone(), *cap)), _ => None,
        }).expect("trimmed stroke");
        assert_eq!(cap, LineCap::Butt);
        let base_mid = [(fill[0][0] + fill[2][0]) * 0.5, (fill[0][1] + fill[2][1]) * 0.5];
        let tip = fill[1];
        let end_pt = stroke[stroke.len() - 1];
        let tri_len = (tip[0] - base_mid[0]).hypot(tip[1] - base_mid[1]);
        assert!(close_tol(tri_len, 12.0, 0.15), "tri_len={tri_len}");
        assert!(
            (end_pt[0] - base_mid[0]).hypot(end_pt[1] - base_mid[1]) < 0.05,
            "end_pt={end_pt:?} base_mid={base_mid:?}"
        );
        let axis = [tip[0] - base_mid[0], tip[1] - base_mid[1]];
        for p in stroke {
            let proj = ((p[0] - base_mid[0]) * axis[0] + (p[1] - base_mid[1]) * axis[1]) / tri_len;
            assert!(proj <= 0.05, "stroke point {p:?} protruded into triangle (proj={proj})");
        }
    }
    assert!(bg.select_edge(&"e1".into(), false));
    assert!(bg.edges_shape().get().ops.iter().all(|op| match op {
        Op::Stroke { closed: false, cap, .. } => *cap == LineCap::Butt, _ => true,
    }));
}
