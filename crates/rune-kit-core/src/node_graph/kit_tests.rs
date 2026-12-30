use std::any::TypeId;

use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, text};

use super::*;
use crate::Kit;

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

#[test]
fn canonical_type_ids_match_rune_headless() {
    assert_eq!(TypeId::of::<crate::NodeGraphState>(), TypeId::of::<rune_headless::NodeGraphState>());
    assert_eq!(TypeId::of::<crate::GraphNode>(), TypeId::of::<rune_headless::GraphNode>());
    assert_eq!(TypeId::of::<crate::GraphEdge>(), TypeId::of::<rune_headless::GraphEdge>());
    assert_eq!(TypeId::of::<crate::PortSpec>(), TypeId::of::<rune_headless::PortSpec>());
    assert_eq!(TypeId::of::<crate::NodeRenderCtx>(), TypeId::of::<rune_headless::NodeRenderCtx>());
    assert_eq!(TypeId::of::<crate::NodeGraphLabel<'static>>(), TypeId::of::<rune_headless::NodeGraphLabel<'static>>());
    assert_eq!(TypeId::of::<crate::NodeGraphLabelsFn>(), TypeId::of::<rune_headless::NodeGraphLabelsFn>());
    assert_eq!(TypeId::of::<crate::NodeGraphLook>(), TypeId::of::<rune_headless::NodeGraphLook>());
    assert_eq!(TypeId::of::<crate::ArrowKeys>(), TypeId::of::<rune_headless::ArrowKeys>());
    assert_eq!(TypeId::of::<crate::MarqueeAction>(), TypeId::of::<rune_headless::MarqueeAction>());
    assert_eq!(TypeId::of::<crate::NodeGraphChange>(), TypeId::of::<rune_headless::NodeGraphChange>());
    assert_eq!(TypeId::of::<crate::NodeGraphPhase>(), TypeId::of::<rune_headless::NodeGraphPhase>());
    assert_eq!(TypeId::of::<crate::HitSpace>(), TypeId::of::<rune_headless::HitSpace>());
    assert_eq!(TypeId::of::<crate::EdgeStroke>(), TypeId::of::<rune_headless::EdgeStroke>());
    assert_eq!(TypeId::of::<crate::PortShape>(), TypeId::of::<rune_headless::PortShape>());
    assert_eq!(TypeId::of::<crate::PortStyle>(), TypeId::of::<rune_headless::PortStyle>());
    assert_eq!(TypeId::of::<crate::PortRenderCtx>(), TypeId::of::<rune_headless::PortRenderCtx>());
    assert_eq!(
        TypeId::of::<crate::HeadlessNodeGraph<()>>(),
        TypeId::of::<rune_headless::NodeGraph<()>>()
    );
    assert_eq!(crate::DEFAULT_EDGE_WIDTH, rune_headless::node_graph::DEFAULT_EDGE_WIDTH);
    assert_eq!(crate::DEFAULT_PORT_HIT_SIZE, rune_headless::DEFAULT_PORT_HIT_SIZE);
}

#[test]
fn backwards_compatible_struct_literals_compile() {
    let port = PortSpec {
        id: "out".into(),
        label: "Out".into(),
        direction: PortDirection::Output,
        side: PortSide::Right,
        data_type: Some("f32".into()),
        max_connections: Some(2),
        offset: Some(0.5),
        tone: PortTone::Accent,
    };
    let node = GraphNode {
        id: "n".into(),
        title: "Node".into(),
        subtitle: Some("Sub".into()),
        position: [10.0, 20.0],
        size: DEFAULT_NODE_SIZE,
        parent: None,
        ports: vec![port],
        draggable: true,
        selectable: true,
        tone: PortTone::Neutral,
    };
    let edge = GraphEdge {
        id: "e".into(),
        from: PortEndpoint::new("n", "out"),
        to: PortEndpoint::new("m", "in"),
        style: EdgeStyle::Bezier,
        label: Some("wire".into()),
        tone: PortTone::Info,
        color: None,
        selectable: true,
    };
    let ctx = NodeRenderCtx { selected: true, dragging: false, read_only: false, scale: 1.0 };
    let base_look = NodeGraphLook::dark();
    let look = NodeGraphLook {
        pane_fill: base_look.pane_fill,
        grid: base_look.grid,
        edge: base_look.edge,
        edge_hover: base_look.edge_hover,
        edge_selected: base_look.edge_selected,
        accent: base_look.accent,
        success: base_look.success,
        warning: base_look.warning,
        danger: base_look.danger,
        info: base_look.info,
        port_neutral: base_look.port_neutral,
        port_ring: base_look.port_ring,
        port_active_ring: base_look.port_active_ring,
        marquee_fill: base_look.marquee_fill,
        marquee_border: base_look.marquee_border,
        focus_ring: base_look.focus_ring,
        focus_ring_width: base_look.focus_ring_width,
        edge_width: base_look.edge_width,
        edge_hover_extra: base_look.edge_hover_extra,
        edge_selected_extra: base_look.edge_selected_extra,
        port_radius: base_look.port_radius,
        port_hit_size: base_look.port_hit_size,
    };
    assert_eq!(look, base_look);

    assert_eq!(node.ports.len(), 1);
    assert_eq!(edge.style, EdgeStyle::Bezier);
    assert!(ctx.selected && !ctx.dragging && !ctx.read_only && close(ctx.scale, 1.0));
}

#[test]
fn look_from_kit_maps_semantic_tokens_and_with_look_applies_after() {
    for dark in [true, false] {
        let kit = Kit::neutral(dark);
        let look = look_from_kit(&kit);
        assert_eq!(look.pane_fill, kit.c.bg_base);
        assert_eq!(look.grid, kit.alpha(kit.c.border_muted, 0.75));
        assert_eq!(look.edge, kit.c.border_strong);
        assert_eq!(look.edge_hover, kit.c.text_muted);
        assert_eq!(look.edge_selected, kit.c.border_focus);
        assert_eq!(look.accent, kit.c.icon_accent);
        assert_eq!(look.success, kit.c.success.icon);
        assert_eq!(look.warning, kit.c.warning.icon);
        assert_eq!(look.danger, kit.c.danger.icon);
        assert_eq!(look.info, kit.c.info.icon);
        assert_eq!(look.port_neutral, kit.c.icon_muted);
        assert_eq!(look.port_ring, kit.c.layer_01);
        assert_eq!(look.port_active_ring, kit.c.bg_base);
        assert_eq!(look.marquee_fill, kit.alpha(kit.c.border_focus, 0.14));
        assert_eq!(look.marquee_border, kit.c.border_focus);
        assert_eq!(look.focus_ring, kit.c.border_focus);
        assert_eq!(look.focus_ring_width, 2.0);
        assert_eq!(look.edge_width, DEFAULT_EDGE_WIDTH);
        assert_eq!(look.port_radius, DEFAULT_PORT_RADIUS);
        assert_eq!(look.port_hit_size, DEFAULT_PORT_HIT_SIZE);
    }

    // `.with_look`, `.port_radius`, and `.port_hit_size` apply AFTER `look_from_kit(&kit)`.
    struct App {
        graph: NodeGraphState,
        override_pane: Color,
        override_port: Color,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        let override_pane = s.override_pane;
        let override_port = s.override_port;
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("kit-ovr")
                .with_look(move |l| {
                    l.pane_fill = override_pane;
                    l.port_neutral = override_port;
                })
                .edge_width(3.5)
                .port_radius(7.0)
                .port_hit_size(26.0)
                .build(&s.graph, [800.0, 600.0], &kit),
        )
    }
    let override_pane = Color::srgb(0x182230);
    let override_port = Color::srgb(0xec4899);
    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("a", "Alpha", [-100.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::input("in", "In").tone(PortTone::Neutral)),
    );
    let mut rt = Runtime::new(
        App { graph, override_pane, override_port },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let elems = rt.elements();
    let pane = elems.iter().find(|e| e.key.as_deref() == Some("kit-ovr")).expect("pane");
    assert_eq!(pane.fill, override_pane);

    let pkey = port_el_key("kit-ovr", &"a".into(), &"in".into());
    let idx = elems
        .iter()
        .position(|e| e.key.as_deref() == Some(pkey.as_str()))
        .expect("port handle");
    let handle = &elems[idx];
    assert!(close2([handle.rect[2], handle.rect[3]], [26.0, 26.0]));
    let dot = &elems[idx + 1];
    assert!(dot.path.starts_with(&handle.path) && dot.path.len() > handle.path.len());
    assert!(close2([dot.rect[2], dot.rect[3]], [14.0, 14.0]));
    assert_eq!(dot.fill, override_port);
}

#[test]
fn themed_node_graph_build_parity_with_default_group_custom_cards_and_edge_labels() {
    struct App {
        graph: NodeGraphState,
        custom: bool,
        label_clicks: Vec<GraphEdgeId>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        let mut builder = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("kit-ng")
            .label("Themed flow")
            .on_edge_label_press(|a, id, _| a.label_clicks.push(id));
        if s.custom {
            builder = builder.node_view(|node, ctx, k| {
                el().fill(if ctx.selected { k.c.layer_03 } else { k.c.layer_01 })
                    .radius(k.radius.sm)
                    .child(text(node.title.clone()).font(k.ty.small).color(k.c.text_base))
            });
        }
        col().size(800.0, 600.0).child(builder.build(&s.graph, [800.0, 600.0], &kit))
    }

    let mut graph = NodeGraphState::new();
    graph.add_group(GraphNode::group("grp", "Stage", [-240.0, -90.0]).size(240.0, 150.0));
    graph.add_node(
        GraphNode::new("src", "Source", [-200.0, -40.0])
            .subtitle("Generator")
            .size(160.0, 80.0)
            .port(PortSpec::output("out", "Out").data_type("f32")),
    );
    graph.reparent_node(&"src".into(), Some("grp".into()));
    graph.add_node(
        GraphNode::new("dst", "Sink", [100.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::input("in", "In").data_type("f32")),
    );
    graph.add_edge(
        GraphEdge::new("e1", PortEndpoint::new("src", "out"), PortEndpoint::new("dst", "in"))
            .label("signal"),
    );

    let mut rt = Runtime::new(
        App { graph, custom: false, label_clicks: Vec::new() },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Default themed pane fill matches `Kit::neutral(true).c.bg_base` and exposes full a11y tree.
    let expected_bg = Kit::neutral(true).c.bg_base;
    let elems = rt.elements();
    let pane = elems.iter().find(|e| e.key.as_deref() == Some("kit-ng")).expect("pane");
    assert_eq!(pane.fill, expected_bg);

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "kit-ng").unwrap()["name"], "Themed flow");
    assert_eq!(
        find_a11y(&tree, &node_el_key("kit-ng", &"grp".into())).unwrap()["name"],
        "Stage"
    );
    assert_eq!(
        find_a11y(&tree, &edge_label_el_key("kit-ng", &"e1".into())).unwrap()["role"],
        "button"
    );

    // Clicking the themed edge label pill triggers `on_edge_label_press`.
    let mid_w = rt.state.graph.resolve_edge_midpoint(&rt.state.graph.edges()[0]).unwrap();
    let mid_s = rt.state.graph.world_to_screen(mid_w);
    rt.pointer_down(mid_s[0], mid_s[1]);
    rt.pointer_up(mid_s[0], mid_s[1]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.label_clicks, vec![GraphEdgeId::from("e1")]);

    // Switching to custom `.node_view(|node, ctx, kit| ...)` and nudging via keyboard works cleanly.
    rt.update(|s, _| {
        s.custom = true;
        s.graph.select_node(&"dst".into(), false);
    });
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.focus("kit-ng", true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(close2(
        rt.state.graph.node(&"dst".into()).unwrap().position,
        [100.0 + DEFAULT_NUDGE_STEP, -40.0]
    ));
}

#[test]
fn themed_port_shape_port_style_for_and_kit_aware_port_view() {
    struct App {
        graph: NodeGraphState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("kit-pv")
                .port_shape(PortShape::Diamond)
                .port_style_for(|_node, port| {
                    if port.id.as_str() == "in" {
                        PortStyle::new().with_shape(PortShape::Triangle).with_hit_size(26.0)
                    } else {
                        PortStyle::new().with_hit_size(22.0)
                    }
                })
                .port_view(|_port, ctx, k| {
                    let fill = match ctx.shape {
                        PortShape::Triangle => k.c.success.icon,
                        PortShape::Diamond => k.c.icon_accent,
                        _ => k.c.icon_muted,
                    };
                    let size = if ctx.connecting_source { ctx.radius * 2.4 } else { ctx.radius * 2.0 };
                    el().size(size, size).fill(fill)
                })
                .build(&s.graph, [800.0, 600.0], &kit),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("a", "Source", [-220.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::output("out", "Emit")),
    );
    graph.add_node(
        GraphNode::new("b", "Sink", [80.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::input("in", "Take")),
    );

    let mut rt = Runtime::new(App { graph }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let kit = Kit::neutral(true);
    let elems = rt.elements();
    let out_key = port_el_key("kit-pv", &"a".into(), &"out".into());
    let in_key = port_el_key("kit-pv", &"b".into(), &"in".into());
    let out_idx = elems
        .iter()
        .position(|e| e.key.as_deref() == Some(out_key.as_str()))
        .expect("out handle");
    let in_idx = elems
        .iter()
        .position(|e| e.key.as_deref() == Some(in_key.as_str()))
        .expect("in handle");
    assert!(close2([elems[out_idx].rect[2], elems[out_idx].rect[3]], [22.0, 22.0]));
    assert!(close2([elems[in_idx].rect[2], elems[in_idx].rect[3]], [26.0, 26.0]));
    assert_eq!(elems[out_idx + 1].fill, kit.c.icon_accent);
    assert_eq!(elems[in_idx + 1].fill, kit.c.success.icon);

    let a11y = rt.accessibility_json();
    assert_eq!(find_a11y(&a11y, &out_key).unwrap()["name"], "Emit output port");
    assert_eq!(find_a11y(&a11y, &in_key).unwrap()["name"], "Take input port");

    // Drag connect works through themed `port_view` handle.
    let p_from = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("a", "out")).unwrap());
    let p_to = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("b", "in")).unwrap());
    rt.pointer_down(p_from[0], p_from[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p_to[0], p_to[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(p_to[0], p_to[1]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.edges().len(), 1);
}

#[test]
fn kit_node_graph_forwards_activate_follow_focus_arrow_keys_and_focusable_edges() {
    struct App {
        graph: NodeGraphState,
        activated: Vec<GraphNodeId>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let kit = Kit::neutral(true);
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("kit-kbd")
                .follow_focus(true)
                .arrow_keys(ArrowKeys::Focus)
                .focusable_edges(true)
                .on_node_activate(|a, id, _| a.activated.push(id))
                .build(&s.graph, [800.0, 600.0], &kit),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("a", "Start", [-160.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::output("out", "Out")),
    );
    graph.add_node(
        GraphNode::new("b", "Finish", [2800.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::input("in", "In")),
    );
    graph.add_edge(GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in")));

    let mut rt = Runtime::new(
        App { graph, activated: Vec::new() },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Spatial Right arrow moves focus to off-screen `b` and `follow_focus(true)` pans it on-screen.
    let a_key = node_el_key("kit-kbd", &"a".into());
    rt.update(|s, tx| {
        s.graph.select_node(&"a".into(), false);
        tx.focus(a_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"b".into()));
    let b_br = rt.state.graph.world_to_screen([2960.0, 40.0]);
    assert!(b_br[0] <= 800.0 - DEFAULT_REVEAL_MARGIN + 0.1);

    // Enter activates focused node `b` via forwarded `on_node_activate`.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.activated, vec![GraphNodeId::from("b")]);

    // Off-screen focusable edge `e1` is immediately reachable in `accessibility_json` without
    // manually panning to its midpoint first.
    let edge_key = edge_el_key("kit-kbd", &"e1".into());
    let tree = rt.accessibility_json();
    let edge_a11y = find_a11y(&tree, &edge_key).expect("themed off-screen focusable edge stop");
    assert_eq!(edge_a11y["role"], "button");
    assert_eq!(edge_a11y["name"], "From Start to Finish");

    rt.update(|_, tx| tx.focus(edge_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_edge_selected(&"e1".into()));
    rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.edges().is_empty());
}

#[test]
fn kit_reexports_and_struct_literal_locks() {
    assert_eq!(TypeId::of::<crate::EdgeMarker>(), TypeId::of::<rune_headless::EdgeMarker>());
    assert_eq!(
        TypeId::of::<crate::EdgeMarker>(),
        TypeId::of::<rune_headless::node_graph::EdgeMarker>()
    );
    assert_eq!(
        TypeId::of::<crate::EdgeMarkerKind>(),
        TypeId::of::<rune_headless::EdgeMarkerKind>()
    );
    assert_eq!(TypeId::of::<crate::EdgeMarkers>(), TypeId::of::<rune_headless::EdgeMarkers>());
    assert_eq!(TypeId::of::<crate::EdgeRouting>(), TypeId::of::<rune_headless::EdgeRouting>());
    assert_eq!(
        crate::DEFAULT_EDGE_MARKER_SIZE.to_bits(),
        rune_headless::DEFAULT_EDGE_MARKER_SIZE.to_bits()
    );
    assert_eq!(
        crate::DEFAULT_PARALLEL_EDGE_SPACING.to_bits(),
        rune_headless::DEFAULT_PARALLEL_EDGE_SPACING.to_bits()
    );
    assert_eq!(
        crate::DEFAULT_SELF_LOOP_RADIUS.to_bits(),
        rune_headless::DEFAULT_SELF_LOOP_RADIUS.to_bits()
    );

    // Exhaustive struct literals guarantee no fields were added to GraphEdge, ConnectionRules, or NodeGraphLook.
    let rules = ConnectionRules { allow_cycles: false, allow_parallel_edges: false };
    let edge = GraphEdge {
        id: "mg-e".into(),
        from: PortEndpoint::new("n", "out"),
        to: PortEndpoint::new("n", "in"),
        style: EdgeStyle::Bezier,
        label: None,
        tone: PortTone::Accent,
        color: None,
        selectable: true,
    };
    let base = NodeGraphLook::light();
    let look = NodeGraphLook {
        pane_fill: base.pane_fill,
        grid: base.grid,
        edge: base.edge,
        edge_hover: base.edge_hover,
        edge_selected: base.edge_selected,
        accent: base.accent,
        success: base.success,
        warning: base.warning,
        danger: base.danger,
        info: base.info,
        port_neutral: base.port_neutral,
        port_ring: base.port_ring,
        port_active_ring: base.port_active_ring,
        marquee_fill: base.marquee_fill,
        marquee_border: base.marquee_border,
        focus_ring: base.focus_ring,
        focus_ring_width: base.focus_ring_width,
        edge_width: base.edge_width,
        edge_hover_extra: base.edge_hover_extra,
        edge_selected_extra: base.edge_selected_extra,
        port_radius: base.port_radius,
        port_hit_size: base.port_hit_size,
    };
    assert_eq!(look, base);
    assert_eq!(edge.from.node, edge.to.node);

    let mut graph = NodeGraphState::new()
        .with_allow_self_loops(true)
        .with_allow_parallel_edges(true)
        .with_edge_routing(EdgeRouting::multigraph())
        .with_default_edge_markers(EdgeMarkers::directed());
    graph.add_node(
        GraphNode::new("n", "Node", [0.0, 0.0])
            .size(160.0, 80.0)
            .port(PortSpec::output("out", "Out"))
            .port(PortSpec::input("in", "In")),
    );
    assert!(
        crate::validate_connection_with_self_loops(
            graph.nodes(),
            graph.edges(),
            &edge.from,
            &edge.to,
            rules,
            true,
        )
        .is_ok()
    );
    assert!(
        crate::node_graph::validate_connection_with_self_loops(
            graph.nodes(),
            graph.edges(),
            &edge.from,
            &edge.to,
            rules,
            true,
        )
        .is_ok()
    );
    assert!(graph.connect(edge.from, edge.to).is_ok());
    assert!(graph.edge_routing().is_multigraph());
    assert!(!graph.default_edge_markers().is_empty());
}

#[test]
fn kit_node_graph_forwards_marquee_action_zoom() {
    struct App {
        graph: NodeGraphState,
        kit: Kit,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("kg")
                .marquee_action(MarqueeAction::Zoom)
                .build(&s.graph, [800.0, 600.0], &s.kit),
        )
    }
    let mut rt = Runtime::new(
        App { graph: NodeGraphState::new(), kit: Kit::neutral(true) },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let root = find_a11y(&tree, "kg").expect("graph a11y node");
    let desc = root["description"].as_str().unwrap_or_default();
    assert!(desc.contains("Shift+drag to box zoom"), "unexpected description: {desc}");
}

#[test]
fn kit_node_graph_forwards_labels_and_labels_rc() {
    struct App {
        graph: NodeGraphState,
        kit: Kit,
        use_rc: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let base = NodeGraph::new(|a: &mut App| &mut a.graph).key("kit-lbl");
        let built = if s.use_rc {
            let f: NodeGraphLabelsFn = std::rc::Rc::new(|l| {
                matches!(l, NodeGraphLabel::Canvas).then(|| "Graphe RC".into())
            });
            base.labels_rc(Some(f))
        } else {
            base.labels(|l| matches!(l, NodeGraphLabel::Canvas).then(|| "Graphe".into()))
        };
        col().size(400.0, 300.0).child(built.build(&s.graph, [400.0, 300.0], &s.kit))
    }

    let mut rt = Runtime::new(
        App { graph: NodeGraphState::new(), kit: Kit::neutral(true), use_rc: false },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "kit-lbl").unwrap()["name"], "Graphe");

    rt.update(|s, _| s.use_rc = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "kit-lbl").unwrap()["name"], "Graphe RC");
}

#[test]
fn kit_node_graph_forwards_show_ports() {
    struct App {
        graph: NodeGraphState,
        kit: Kit,
        show_ports: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let g = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("kit-sp")
            .show_ports(s.show_ports)
            .build(&s.graph, [400.0, 300.0], &s.kit);
        col().size(400.0, 300.0).child(g)
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("a", "Alpha", [-80.0, -40.0])
            .port(PortSpec::output("out", "Out")),
    );
    let mut rt = Runtime::new(
        App { graph, kit: Kit::neutral(true), show_ports: false },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let out_key = port_el_key("kit-sp", &"a".into(), &"out".into());
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some(out_key.as_str())));

    rt.update(|s, _| s.show_ports = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some(out_key.as_str())));
}
