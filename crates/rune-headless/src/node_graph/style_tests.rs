use std::cell::RefCell;
use std::rc::Rc;

use rune::shape::Op;
use rune::{
    Color, Cx, El, Env, Key, KeyEvent, LineCap, LineJoin, Mods, Path, Runtime, Tx, col, el, text,
};

use super::ports::{port_flow_direction, port_shape_polygon};
use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1])
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn straight_edge_graph() -> NodeGraphState {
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
    g.add_edge(
        GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
            .style(EdgeStyle::Straight)
            .tone(PortTone::Neutral),
    );
    g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);
    g
}

#[test]
fn hit_space_screen_vs_world_scales_edge_hit_hover_click_and_port_snap() {
    let mut g = straight_edge_graph();
    // Add an unconnected compatible target node `c` with input port at [80.0, 160.0] so
    // `nearest_port_target` validates cleanly without colliding with already-wired `b.in`.
    g.add_node(
        GraphNode::new("c", "C", [80.0, 120.0])
            .size(120.0, 80.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    let mut tx = Tx::default();
    let edge_id = GraphEdgeId::from("e1");
    let from_ep = PortEndpoint::new("a", "out");
    let snap_ep = PortEndpoint::new("c", "in");
    // Straight edge lies along y = 0.0 from x = -80.0 to x = 80.0; snap target `c.in` sits at [80.0, 160.0].

    assert_eq!(g.edge_hit_tolerance_space(), HitSpace::World);
    assert_eq!(g.port_snap_radius_space(), HitSpace::World);

    // World space keeps exact world thresholds regardless of zoom scale.
    g.set_edge_hit_tolerance_in(HitSpace::World, 8.0);
    g.set_port_snap_radius_in(HitSpace::World, 16.0);
    for scale in [0.25_f32, 1.0, 4.0] {
        g.camera_mut().zoom_at(scale, [400.0, 300.0], &mut tx);
        assert!(close(g.scale(), scale));
        assert!(close(g.effective_edge_hit_tolerance(), 8.0));
        assert!(close(g.effective_port_snap_radius(), 16.0));
        assert_eq!(g.hit_test_edge([0.0, 7.5]), Some(edge_id.clone()));
        assert_eq!(g.hit_test_edge([0.0, 8.5]), None);
        assert_eq!(
            g.nearest_port_target(&from_ep, [80.0, 160.0 + 15.5], |_| true),
            Some((snap_ep.clone(), true))
        );
        assert_eq!(g.nearest_port_target(&from_ep, [80.0, 160.0 + 16.5], |_| true), None);
    }

    // Screen space keeps constant viewport-pixel thresholds across 0.25x, 1.0x, and 4.0x zoom.
    g = g
        .with_edge_hit_tolerance_in(HitSpace::Screen, 8.0)
        .with_port_snap_radius_in(HitSpace::Screen, 16.0);
    assert_eq!(g.edge_hit_tolerance_space(), HitSpace::Screen);
    assert_eq!(g.port_snap_radius_space(), HitSpace::Screen);

    for scale in [0.25_f32, 1.0, 4.0] {
        g.camera_mut().zoom_at(scale, [400.0, 300.0], &mut tx);
        let expected_edge_world = 8.0 / scale;
        let expected_port_world = 16.0 / scale;
        assert!(close(g.effective_edge_hit_tolerance(), expected_edge_world));
        assert!(close(g.effective_port_snap_radius(), expected_port_world));

        // Just inside vs just outside 8 screen px of the edge centerline.
        assert_eq!(
            g.hit_test_edge([0.0, expected_edge_world * 0.9]),
            Some(edge_id.clone())
        );
        assert_eq!(g.hit_test_edge([0.0, expected_edge_world * 1.1]), None);

        // Screen-space hover uses the same effective tolerance.
        let mid_s = g.world_to_screen([0.0, 0.0]);
        g.clear_hover();
        assert!(g.update_hover_at_screen([mid_s[0], mid_s[1] + 7.0]));
        assert_eq!(g.hovered_edge(), Some(&edge_id));
        assert!(g.update_hover_at_screen([mid_s[0], mid_s[1] + 9.0]));
        assert_eq!(g.hovered_edge(), None);

        // Background click edge selection uses the same effective tolerance.
        g.clear_selection();
        let near_w = g.screen_to_world([mid_s[0], mid_s[1] + 7.0]);
        let _ = g.step_interaction(
            NodeGraphEvent::BgDown {
                view: g.camera().view(),
                world: near_w,
                marquee: false,
                additive: false,
            },
            &mut tx,
            true,
            |_| true,
        );
        let _ = g.step_interaction(NodeGraphEvent::BgUp { clicks: 1 }, &mut tx, true, |_| true);
        assert!(g.is_edge_selected(&edge_id));

        // Nearest port target snaps within 16 screen px (`16.0 / scale` world pts).
        assert_eq!(
            g.nearest_port_target(&from_ep, [80.0, 160.0 + expected_port_world * 0.9], |_| true),
            Some((snap_ep.clone(), true))
        );
        assert_eq!(
            g.nearest_port_target(&from_ep, [80.0, 160.0 + expected_port_world * 1.1], |_| true),
            None
        );
    }

    // Existing world-space setters restore `HitSpace::World` and ignore invalid inputs.
    g.set_edge_hit_tolerance(12.0);
    g.set_port_snap_radius(24.0);
    assert_eq!(g.edge_hit_tolerance_space(), HitSpace::World);
    assert_eq!(g.port_snap_radius_space(), HitSpace::World);
    g.set_edge_hit_tolerance_in(HitSpace::Screen, -5.0);
    g.set_port_snap_radius_in(HitSpace::Screen, f32::NAN);
    assert_eq!(g.edge_hit_tolerance_space(), HitSpace::World);
    assert_eq!(g.port_snap_radius_space(), HitSpace::World);
    assert!(close(g.edge_hit_tolerance(), 12.0));
    assert!(close(g.port_snap_radius(), 24.0));
}

#[test]
fn edge_stroke_builders_dashed_vs_solid_fast_path_opacity_width_culling_and_cleanup() {
    // Sanitization rules on `EdgeStroke`.
    let default_s = EdgeStroke::default();
    assert_eq!(default_s, EdgeStroke::new());
    assert!(default_s.dash().is_empty());
    assert!(!default_s.is_dashed());
    assert!(close(default_s.opacity(), 1.0));
    assert_eq!(default_s.width(), None);

    let bad_dash = EdgeStroke::new().with_dash([6.0, 0.0]);
    assert!(bad_dash.dash().is_empty());
    let neg_dash = EdgeStroke::new().with_dash([6.0, -2.0]);
    assert!(neg_dash.dash().is_empty());
    let empty_dash = EdgeStroke::new().with_dash(std::iter::empty::<f32>());
    assert!(empty_dash.dash().is_empty());

    let clamped = EdgeStroke::new()
        .with_dash([8.0, 4.0])
        .with_opacity(1.8)
        .with_width(5.5);
    assert_eq!(clamped.dash(), &[8.0, 4.0]);
    assert!(clamped.is_dashed());
    assert!(close(clamped.opacity(), 1.0));
    assert_eq!(clamped.width(), Some(5.5));
    assert!(close(EdgeStroke::new().with_opacity(-0.5).opacity(), 0.0));
    assert!(close(EdgeStroke::new().with_opacity(0.4).with_opacity(f32::NAN).opacity(), 0.4));
    assert_eq!(EdgeStroke::new().with_width(-1.0).width(), None);
    assert_eq!(EdgeStroke::new().with_width(f32::NAN).width(), None);

    let mut g = straight_edge_graph();
    let mut tx = Tx::default();
    let e1 = GraphEdgeId::from("e1");
    let look = NodeGraphLook::dark();

    // 1. Solid edge keeps fast `Op::Stroke`/`Op::Segment` path (zero `Op::StrokeStyled`).
    g.prepare_build(look, GridStyle::None, 120.0);
    let solid_shape = g.edges_shape().get();
    assert_eq!(solid_shape.ops.len(), 1);
    assert!(matches!(solid_shape.ops[0], Op::Stroke { .. } | Op::Segment { .. }));

    // 2. Dashed edge emits `Op::StrokeStyled` with scaled dash array, round cap/join, and width/opacity.
    g.set_edge_stroke(
        "e1",
        EdgeStroke::new().with_dash([6.0, 4.0]).with_opacity(0.5).with_width(4.0),
    );
    g.camera_mut().zoom_at(2.0, [400.0, 300.0], &mut tx);
    g.prepare_build(look, GridStyle::None, 120.0);
    let dashed_shape = g.edges_shape().get();
    assert_eq!(dashed_shape.ops.len(), 1);
    match &dashed_shape.ops[0] {
        Op::StrokeStyled(op) => {
            assert_eq!(op.style.cap(), LineCap::Round);
            assert_eq!(op.style.join(), LineJoin::Round);
            assert_eq!(op.style.dash_array(), &[12.0, 8.0]);
            assert!(close(op.width, 8.0));
            assert!(close(op.color.a, look.edge.a * 0.5));
        }
        other => panic!("expected Op::StrokeStyled for dashed edge, got {other:?}"),
    }

    // 3. Selected dashed edge multiplies both halo (`0.22 * opacity`) and core stroke alpha.
    g.select_edge(&e1, false);
    g.prepare_build(look, GridStyle::None, 120.0);
    let sel_shape = g.edges_shape().get();
    assert_eq!(sel_shape.ops.len(), 2);
    match (&sel_shape.ops[0], &sel_shape.ops[1]) {
        (Op::StrokeStyled(halo), Op::StrokeStyled(core)) => {
            assert!(close(halo.width, core.width + 3.0));
            assert!(close(halo.color.a, look.edge_selected.a * 0.22 * 0.5));
            assert!(close(core.color.a, look.edge_selected.a * 0.5));
        }
        other => panic!("expected two Op::StrokeStyled ops for selected dashed edge, got {other:?}"),
    }

    // 4. Custom-routed dashed edge also emits `Op::StrokeStyled` and falls back to solid when
    //    scaled dash period < 1.0 px.
    g.set_edge_router(|from, _fs, to, _ts, _edge| Some(Path::new().move_to(from).line_to(to)));
    g.prepare_build(look, GridStyle::None, 120.0);
    assert!(g.edges_shape().get().ops.iter().all(|op| matches!(op, Op::StrokeStyled(_))));

    g.set_edge_stroke("e1", EdgeStroke::new().with_dash([1.0, 1.0]).with_opacity(0.6));
    g.camera_mut().zoom_at(0.25, [400.0, 300.0], &mut tx);
    // Scaled period = (1.0 + 1.0) * 0.25 = 0.5 px < 1.0 px -> solid fast path!
    g.prepare_build(look, GridStyle::None, 120.0);
    let fallback_shape = g.edges_shape().get();
    assert_eq!(fallback_shape.ops.len(), 2);
    for op in &fallback_shape.ops {
        assert!(matches!(op, Op::Stroke { .. } | Op::Segment { .. }));
    }
    g.clear_edge_router();

    // 5. Per-edge width override expands edge culling padding so thick edge outside viewport
    //    centerline stays painted while sibling default edge stays culled.
    let mut cull_g = NodeGraphState::new();
    cull_g.add_node(
        GraphNode::new("a", "A", [-200.0, -362.0])
            .size(120.0, 60.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    cull_g.add_node(
        GraphNode::new("b", "B", [80.0, -362.0])
            .size(120.0, 60.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    let thick_edge =
        GraphEdge::new("e-thick", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
            .style(EdgeStyle::Straight);
    cull_g.add_edge_with_stroke(thick_edge.clone(), EdgeStroke::new().with_width(80.0));
    cull_g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);
    cull_g.prepare_build(look, GridStyle::None, 0.0);
    assert!(!cull_g.edges_shape().get().is_empty());
    assert!(cull_g.clear_edge_stroke(&thick_edge.id).is_some());
    cull_g.prepare_build(look, GridStyle::None, 0.0);
    assert!(cull_g.edges_shape().get().is_empty());

    // 6. Auto-cleanup on `remove_edge` and `remove_node`.
    let e2 = GraphEdge::new("e2", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"));
    g.add_edge_with_stroke(e2.clone(), EdgeStroke::new().with_dash([4.0, 4.0]));
    assert!(g.edge_stroke(&e2.id).is_some());
    assert!(g.remove_edge(&e2.id).is_some());
    assert!(g.edge_stroke(&e2.id).is_none());

    assert!(g.edge_stroke(&e1).is_some());
    assert!(g.remove_node(&GraphNodeId::from("a")).is_some());
    assert!(g.edge_stroke(&e1).is_none());
}

#[test]
fn port_shape_orientations_source_enlargement_and_style_precedence() {
    assert_eq!(PortShape::default(), PortShape::Circle);
    assert_eq!(PortStyle::from(PortShape::Diamond).shape(), Some(PortShape::Diamond));

    // Verify triangle signal-flow direction & apex orientation across all 8 (PortSide x PortDirection).
    let expected_dirs = [
        (PortSide::Left, PortDirection::Input, [1.0_f32, 0.0]),
        (PortSide::Right, PortDirection::Output, [1.0, 0.0]),
        (PortSide::Right, PortDirection::Input, [-1.0, 0.0]),
        (PortSide::Left, PortDirection::Output, [-1.0, 0.0]),
        (PortSide::Top, PortDirection::Input, [0.0, 1.0]),
        (PortSide::Bottom, PortDirection::Output, [0.0, 1.0]),
        (PortSide::Bottom, PortDirection::Input, [0.0, -1.0]),
        (PortSide::Top, PortDirection::Output, [0.0, -1.0]),
    ];
    for (side, dir, expected) in expected_dirs {
        assert_eq!(port_flow_direction(side, dir), expected);
        let tri = port_shape_polygon(PortShape::Triangle, 12.0, side, dir).expect("triangle pts");
        assert_eq!(tri.len(), 3);
        let apex = tri[0];
        let base_mid = [(tri[1][0] + tri[2][0]) * 0.5, (tri[1][1] + tri[2][1]) * 0.5];
        let dot = (apex[0] - base_mid[0]) * expected[0] + (apex[1] - base_mid[1]) * expected[1];
        assert!(dot > 0.0, "triangle for ({side:?}, {dir:?}) must point along {expected:?}");
    }

    // Diamond produces 4 symmetric vertices around center.
    let diamond =
        port_shape_polygon(PortShape::Diamond, 12.0, PortSide::Left, PortDirection::Input)
            .expect("diamond pts");
    assert_eq!(diamond.len(), 4);
    assert!(close2(diamond[0], [6.0, 0.75]));
    assert!(close2(diamond[1], [11.25, 6.0]));
    assert!(close2(diamond[2], [6.0, 11.25]));
    assert!(close2(diamond[3], [0.75, 6.0]));

    // Precedence (`state.port_style` > `port_style_for` > `look`) + connecting_source enlargement
    // (`2.0 * radius` at rest vs `2.4 * radius` while connecting) + `set_port_shape` preservation.
    struct App {
        graph: NodeGraphState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("ps")
                .port_shape(PortShape::Circle)
                .port_radius(5.0)
                .port_hit_size(18.0)
                .port_style_for(|_node, port| match port.id.as_str() {
                    "sq" => PortStyle::new().with_shape(PortShape::Square).with_radius(7.0),
                    "tri" => PortStyle::new().with_shape(PortShape::Triangle).with_hit_size(24.0),
                    "ovr" => PortStyle::new()
                        .with_shape(PortShape::Square)
                        .with_radius(6.0)
                        .with_hit_size(22.0),
                    _ => PortStyle::new(),
                })
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("n", "Node", [-80.0, -40.0])
            .size(160.0, 100.0)
            .port(PortSpec::input("def", "Def"))
            .port(PortSpec::input("sq", "Sq"))
            .port(PortSpec::output("tri", "Tri"))
            .port(PortSpec::output("ovr", "Ovr")),
    );
    let ovr_ep = PortEndpoint::new("n", "ovr");
    graph.set_port_style(ovr_ep.clone(), PortStyle::new().with_radius(8.0).with_hit_size(30.0));
    // `set_port_shape` preserves existing radius/hit_size overrides.
    graph.set_port_shape(ovr_ep.clone(), PortShape::Diamond);
    assert_eq!(
        graph.port_style(&ovr_ep),
        Some(PortStyle::new().with_shape(PortShape::Diamond).with_radius(8.0).with_hit_size(30.0))
    );

    let mut rt = Runtime::new(App { graph }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let elems = rt.elements();
    let check_port = |port_id: &str, exp_hit: f32, exp_dot: f32| -> (f32, f32) {
        let key = port_el_key("ps", &"n".into(), &port_id.into());
        let idx = elems
            .iter()
            .position(|e| e.key.as_deref() == Some(key.as_str()))
            .expect("port handle");
        let handle = &elems[idx];
        let dot = &elems[idx + 1];
        assert!(close2([handle.rect[2], handle.rect[3]], [exp_hit, exp_hit]));
        assert!(close2([dot.rect[2], dot.rect[3]], [exp_dot, exp_dot]));
        (dot.radius, dot.rect[2])
    };

    // Circle inherits look (5.0 -> 10.0, radius 5.0); Square comes from `port_style_for` (7.0 -> 14.0, radius <= 2.0).
    let (circle_r, _) = check_port("def", 18.0, 10.0);
    let (square_r, _) = check_port("sq", 18.0, 14.0);
    assert!(close(circle_r, 5.0));
    assert!(square_r <= 2.0 && square_r < circle_r);
    // Triangle inherits radius 5.0 -> 10.0, hit_size 24.0 from `port_style_for`.
    let _ = check_port("tri", 24.0, 10.0);
    // State override wins over `port_style_for` for `ovr`: radius 8.0 -> 16.0, hit_size 30.0.
    let _ = check_port("ovr", 30.0, 16.0);

    // Starting keyboard connection from `ovr` enlarges built-in Diamond visual to `2.4 * 8.0 = 19.2`.
    let ovr_key = port_el_key("ps", &"n".into(), &"ovr".into());
    rt.update(|_, tx| tx.focus(ovr_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let elems = rt.elements();
    let idx = elems
        .iter()
        .position(|e| e.key.as_deref() == Some(ovr_key.as_str()))
        .expect("ovr port handle");
    let active_dot = &elems[idx + 1];
    assert!(close2([active_dot.rect[2], active_dot.rect[3]], [19.2, 19.2]));

    // Removing the node cleans up `port_styles`.
    rt.update(|s, _| {
        s.graph.remove_node(&"n".into());
    });
    assert_eq!(rt.state.graph.port_style(&ovr_ep), None);
}

#[test]
fn per_port_style_expands_node_culling_bounds() {
    struct App {
        graph: NodeGraphState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("pcull")
                .overscan(0.0)
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    // Viewport visible_world X spans [-399.5, 400.5]; node right edge at -415.0 sits 15.5 pts outside.
    graph.add_node(
        GraphNode::new("off", "Off", [-515.0, -40.0])
            .size(100.0, 80.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    let mut rt = Runtime::new(App { graph }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let nkey = node_el_key("pcull", &"off".into());
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some(nkey.as_str())));

    // Per-port `hit_size = 40.0` (half 20.0 > 15.5) keeps the node mounted.
    let ep = PortEndpoint::new("off", "out");
    rt.update(|s, _| s.graph.set_port_style(ep.clone(), PortStyle::new().with_hit_size(40.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some(nkey.as_str())));

    // Per-port `radius = 16.0` (active extent 19.2 > 15.5) also keeps the node mounted.
    rt.update(|s, _| s.graph.set_port_style(ep.clone(), PortStyle::new().with_radius(16.0)));
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some(nkey.as_str())));

    rt.update(|s, _| {
        s.graph.clear_port_style(&ep);
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some(nkey.as_str())));
}

#[test]
fn custom_port_view_preserves_hit_box_aria_and_drag_and_keyboard_connect() {
    struct App {
        graph: NodeGraphState,
        seen: Rc<RefCell<Vec<(String, PortRenderCtx)>>>,
        stolen_presses: usize,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let seen = s.seen.clone();
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("pv")
                .port_shape(PortShape::Triangle)
                .port_radius(6.0)
                .port_hit_size(24.0)
                .port_view(move |port, ctx| {
                    seen.borrow_mut().push((port.id.as_str().to_owned(), ctx));
                    let fill = if ctx.connecting_source {
                        Color::srgb(0xf97316)
                    } else if ctx.keyboard_target {
                        Color::srgb(0x22c55e)
                    } else if ctx.node_selected {
                        Color::srgb(0x38bdf8)
                    } else {
                        Color::srgb(0xa855f7)
                    };
                    el().size(14.0, 14.0)
                        .fill(fill)
                        .focusable(true)
                        .on_press(|a: &mut App| a.stolen_presses += 1)
                        .child(text("x"))
                })
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("src", "Source", [-220.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::output("out", "Signal")),
    );
    graph.add_node(
        GraphNode::new("dst", "Sink", [80.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::input("in", "Recv")),
    );
    graph.select_node(&"src".into(), false);

    let seen = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App { graph, seen: seen.clone(), stolen_presses: 0 },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Verify `PortRenderCtx` received accurate fields.
    {
        let log = seen.borrow();
        let src_ctx = log.iter().find(|(id, _)| id == "out").expect("out ctx").1;
        assert!(src_ctx.node_selected);
        assert!(!src_ctx.connecting_source);
        assert!(!src_ctx.keyboard_target);
        assert!(!src_ctx.read_only);
        assert!(close(src_ctx.scale, 1.0));
        assert_eq!(src_ctx.shape, PortShape::Triangle);
        assert!(close(src_ctx.radius, 6.0));
        assert!(close(src_ctx.hit_size, 24.0));
    }

    // Port handle retains 24x24 hit box and full ARIA button label, while custom child is a11y_hidden.
    let out_key = port_el_key("pv", &"src".into(), &"out".into());
    let in_key = port_el_key("pv", &"dst".into(), &"in".into());
    let elems = rt.elements();
    let idx = elems
        .iter()
        .position(|e| e.key.as_deref() == Some(out_key.as_str()))
        .expect("out handle");
    assert!(close2([elems[idx].rect[2], elems[idx].rect[3]], [24.0, 24.0]));
    assert_eq!(elems[idx + 1].fill, Color::srgb(0x38bdf8));

    let a11y = rt.accessibility_json();
    let out_a11y = find_a11y(&a11y, &out_key).expect("out a11y");
    assert_eq!(out_a11y["role"], "button");
    assert_eq!(out_a11y["name"], "Signal output port");
    // Custom child's `text("x")` is hidden from accessibility because port visual is `a11y_hidden`.
    assert!(out_a11y["children"].as_array().is_none_or(|c| c.is_empty()));

    // 1. Keyboard connect works end-to-end with custom `port_view` and updates `connecting_source` / `keyboard_target`.
    seen.borrow_mut().clear();
    rt.update(|_, tx| tx.focus(out_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    {
        let log = seen.borrow();
        let src_ctx = log.iter().rev().find(|(id, _)| id == "out").unwrap().1;
        let dst_ctx = log.iter().rev().find(|(id, _)| id == "in").unwrap().1;
        assert!(src_ctx.connecting_source);
        assert!(dst_ctx.keyboard_target);
    }
    rt.update(|_, tx| tx.focus(in_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.edges().len(), 1);

    // 2. Pointer drag connect also works end-to-end with custom `port_view`.
    let existing = rt.state.graph.edges()[0].id.clone();
    rt.update(|s, _| {
        s.graph.remove_edge(&existing);
    });
    rt.frame(1.0 / 60.0);
    let p_from = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("src", "out")).unwrap());
    let p_to = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("dst", "in")).unwrap());
    rt.pointer_down(p_from[0], p_from[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p_to[0], p_to[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(p_to[0], p_to[1]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.edges().len(), 1);
    assert_eq!(rt.state.stolen_presses, 0);
}

#[test]
fn grid_and_overscan_guard_non_finite_and_extreme_bounds() {
    use super::layers::build_grid_shape;

    let empty = |grid, viewport, scale, origin| {
        build_grid_shape(rune::Shape::new(), grid, viewport, scale, origin, Color::WHITE)
            .is_empty()
    };
    let dots = GridStyle::Dots { spacing: 20.0 };
    let lines = GridStyle::Lines { spacing: 20.0 };

    // Non-finite viewport, origin, scale, or spacing return an empty shape.
    assert!(empty(dots, [f32::NAN, 400.0], 1.0, [0.0, 0.0]));
    assert!(empty(dots, [400.0, f32::INFINITY], 1.0, [0.0, 0.0]));
    assert!(empty(lines, [400.0, 400.0], 1.0, [f32::NAN, 0.0]));
    assert!(empty(lines, [400.0, 400.0], 1.0, [0.0, f32::NEG_INFINITY]));
    assert!(empty(dots, [400.0, 400.0], f32::INFINITY, [0.0, 0.0]));
    assert!(empty(GridStyle::Dots { spacing: f32::NAN }, [400.0, 400.0], 1.0, [0.0, 0.0]));
    assert!(empty(GridStyle::Lines { spacing: f32::INFINITY }, [400.0, 400.0], 1.0, [0.0, 0.0]));

    // Overflowing or underflowing `spacing * scale` returns an empty shape.
    assert!(empty(GridStyle::Dots { spacing: f32::MAX }, [400.0, 400.0], 4.0, [0.0, 0.0]));
    assert!(empty(GridStyle::Lines { spacing: f32::MAX }, [400.0, 400.0], 4.0, [0.0, 0.0]));
    assert!(empty(
        GridStyle::Dots { spacing: f32::MIN_POSITIVE },
        [400.0, 400.0],
        1e-10,
        [0.0, 0.0],
    ));
    assert!(empty(
        GridStyle::Lines { spacing: f32::MIN_POSITIVE },
        [400.0, 400.0],
        1e-10,
        [0.0, 0.0],
    ));

    // Non-finite `(extent - start) / step` and over-cap dot grids bail out without overflowing.
    assert!(empty(
        GridStyle::Dots { spacing: f32::MIN_POSITIVE },
        [f32::MAX, f32::MAX],
        1.0,
        [0.0, 0.0],
    ));
    assert!(empty(
        GridStyle::Lines { spacing: f32::MIN_POSITIVE },
        [f32::MAX, f32::MAX],
        1.0,
        [0.0, 0.0],
    ));
    assert!(empty(GridStyle::Dots { spacing: 10.0 }, [1_000_000.0, 100.0], 1.0, [0.0, 0.0]));

    // Large finite line grids remain bounded to at most 512 lines per axis.
    let wide = build_grid_shape(
        rune::Shape::new(),
        GridStyle::Lines { spacing: 12.0 },
        [100_000.0, 100_000.0],
        1.0,
        [0.0, 0.0],
        Color::WHITE,
    );
    assert!(!wide.is_empty() && wide.ops.len() <= 1024);

    // `prepare_build` clamps negative and non-finite overscan to 0.0.
    let g = NodeGraphState::new();
    let look = NodeGraphLook::dark();
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -24.0] {
        g.prepare_build(look, GridStyle::None, bad);
        assert_eq!(g.cached_overscan.get(), 0.0);
    }
    g.prepare_build(look, GridStyle::None, 36.0);
    assert_eq!(g.cached_overscan.get(), 36.0);
}

#[test]
fn geometry_guards_non_finite_anchors_bezier_and_large_segments() {
    let mut nan_port = PortSpec::input("nan", "NaN").side(PortSide::Top);
    nan_port.offset = Some(f32::NAN);
    let mut inf_port = PortSpec::input("inf", "Inf").side(PortSide::Top);
    inf_port.offset = Some(f32::INFINITY);
    let node = GraphNode::new("n", "N", [0.0, 0.0])
        .size(300.0, 100.0)
        .port(nan_port)
        .port(inf_port);
    // Non-finite explicit offsets fall back to auto-placement (1/3 and 2/3 along width 300).
    let a_nan = port_local_anchor(&node, &"nan".into()).expect("nan port anchor");
    let a_inf = port_local_anchor(&node, &"inf".into()).expect("inf port anchor");
    assert!(close2(a_nan, [100.0, 0.0]));
    assert!(close2(a_inf, [200.0, 0.0]));

    // Non-finite endpoints sanitize to 0.0 and non-finite endpoint distance falls back to 32.0.
    let (c1, c2) =
        cubic_bezier_controls([f32::NAN, 0.0], PortSide::Right, [100.0, 50.0], PortSide::Left);
    assert!(c1[0].is_finite() && c1[1].is_finite() && c2[0].is_finite() && c2[1].is_finite());
    assert!(close(c1[1], 0.0) && close(c2[1], 50.0));
    let (c1_inf, c2_inf) = cubic_bezier_controls(
        [f32::INFINITY, f32::NEG_INFINITY],
        PortSide::Right,
        [f32::NAN, 10.0],
        PortSide::Left,
    );
    assert!(close2(c1_inf, [32.0, 0.0]));
    assert!(close2(c2_inf, [-32.0, 10.0]));
    let (c1_far, c2_far) = cubic_bezier_controls(
        [-f32::MAX, 0.0],
        PortSide::Bottom,
        [f32::MAX, 0.0],
        PortSide::Top,
    );
    assert!(
        c1_far[0].is_finite()
            && c1_far[1].is_finite()
            && c2_far[0].is_finite()
            && c2_far[1].is_finite()
    );
    assert!(close(c1_far[1], 32.0));
    assert!(close(c2_far[1], -32.0));

    // `distance_to_segment` computes in f64 without overflow or underflow and rejects non-finite inputs.
    assert_eq!(distance_to_segment([f32::NAN, 0.0], [0.0, 0.0], [10.0, 0.0]), f32::INFINITY);
    assert_eq!(distance_to_segment([0.0, 0.0], [f32::INFINITY, 0.0], [10.0, 0.0]), f32::INFINITY);
    assert_eq!(distance_to_segment([0.0, 0.0], [0.0, 0.0], [0.0, f32::NEG_INFINITY]), f32::INFINITY);
    assert!(close(distance_to_segment([6.0, 8.0], [3.0, 4.0], [3.0, 4.0]), 5.0));
    assert!(close(distance_to_segment([0.0, 5.0], [-1e20, 0.0], [1e20, 0.0]), 5.0));
    assert!(distance_to_segment([5e-5, 0.0], [0.0, 0.0], [1e-4, 0.0]) < 1e-10);
}