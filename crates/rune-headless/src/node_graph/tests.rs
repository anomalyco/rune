use rune::{Color, Cx, El, Env, Key, KeyEvent, LineCap, Mods, Runtime, Shape, Tx, WheelEvent, col, el, text};

use super::*;
use crate::zoom_pan::ZoomPanKeyAction;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1])
}

fn sample_node(id: &str, title: &str, pos: [f32; 2]) -> GraphNode {
    GraphNode::new(id, title, pos)
        .size(160.0, 80.0)
        .port(PortSpec::input("in", "In").data_type("f32"))
        .port(PortSpec::output("out", "Out").data_type("f32"))
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn state_crud_upserts_and_preserves_child_world_position_on_parent_removal() {
    let mut g = NodeGraphState::new();
    g.add_node(GraphNode::new("group", "Group", [100.0, 50.0]).size(300.0, 200.0));
    g.add_node(sample_node("child", "Child", [25.0, 40.0]).parent("group"));
    g.add_node(sample_node("sink", "Sink", [420.0, 90.0]));

    assert_eq!(g.world_position(&"child".into()), Some([125.0, 90.0]));

    // Upsert replaces in place without creating duplicates.
    g.add_node(sample_node("sink", "Sink Renamed", [440.0, 90.0]));
    assert_eq!(g.nodes().len(), 3);
    assert_eq!(g.node(&"sink".into()).unwrap().title, "Sink Renamed");

    let edge = g
        .connect(PortEndpoint::new("child", "out"), PortEndpoint::new("sink", "in"))
        .expect("valid edge");
    assert_eq!(g.edges().len(), 1);

    // Removing the parent keeps the child at its resolved world coordinate.
    let (_, removed_edges) = g.remove_node(&"group".into()).expect("group removed");
    assert!(removed_edges.is_empty());
    let child = g.node(&"child".into()).expect("child stays");
    assert_eq!(child.parent, None);
    assert_eq!(child.position, [125.0, 90.0]);

    // Removing the child cascades its incident edge cleanly.
    let (_, cascaded) = g.remove_node(&"child".into()).expect("child removed");
    assert_eq!(cascaded, vec![edge.id]);
    assert!(g.edges().is_empty());
}

#[test]
fn malformed_cyclic_parent_links_terminate_safely() {
    let mut g = NodeGraphState::new();
    g.add_node(GraphNode::new("a", "A", [10.0, 20.0]).parent("b"));
    g.add_node(GraphNode::new("b", "B", [30.0, 40.0]).parent("a"));
    let pos = g.world_position(&"a".into()).expect("terminates");
    assert!(pos[0].is_finite() && pos[1].is_finite());
}

#[test]
fn unbounded_pan_zoom_roundtrip_fit_and_viewport_snapshot() {
    let mut g = NodeGraphState::new();
    g.add_node(sample_node("a", "A", [-200.0, -100.0]));
    g.add_node(sample_node("b", "B", [600.0, 300.0]));
    g.measure_viewport([800.0, 600.0], 20.0, 0.25, 8.0);

    let mut tx = Tx::default();
    let initial = g.viewport_snapshot();

    // Unbounded free pan accepts arbitrary coordinates.
    assert!(g.camera_mut().pan_by([2400.0, -1800.0], &mut tx));
    let anchor = [310.0, 220.0];
    let world_before = g.screen_to_world(anchor);
    g.camera_mut().zoom_at(2.25, anchor, &mut tx);
    let world_after = g.screen_to_world(anchor);
    assert!(close2(world_before, world_after));
    assert!(close2(g.world_to_screen(world_after), anchor));

    // Fit graph centres the entire bounding box within padded room.
    g.fit_graph(&mut tx);
    let bounds = g.graph_bounds().expect("bounds");
    assert_eq!(bounds, [-200.0, -100.0, 960.0, 480.0]);
    let center_s = g.world_to_screen([bounds[0] + bounds[2] * 0.5, bounds[1] + bounds[3] * 0.5]);
    assert!(close2(center_s, [400.0, 300.0]));

    // Snapshot restore returns exact prior camera state.
    g.restore_viewport(initial, &mut tx);
    assert_eq!(g.viewport_snapshot(), initial);
}

#[test]
fn viewport_culling_respects_overscan() {
    let mut g = NodeGraphState::new();
    g.add_node(sample_node("near", "Near", [-50.0, -20.0]));
    g.add_node(sample_node("edge", "Edge", [430.0, 0.0]));
    g.add_node(sample_node("far", "Far", [2000.0, 2000.0]));
    g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);

    // At scale 1.0, pan [0, 0], viewport spans roughly [-399.5, 400.5].
    let tight = g.visible_node_ids([800.0, 600.0], 0.0);
    assert_eq!(tight, vec![GraphNodeId::from("near")]);

    let padded = g.visible_node_ids([800.0, 600.0], 80.0);
    assert_eq!(padded, vec![GraphNodeId::from("near"), GraphNodeId::from("edge")]);
}

#[test]
fn geometry_bezier_step_and_edge_hit_testing() {
    let node = GraphNode::new("n", "N", [0.0, 0.0])
        .size(200.0, 100.0)
        .port(PortSpec::input("i1", "I1"))
        .port(PortSpec::input("i2", "I2"))
        .port(PortSpec::output("top", "Top").side(PortSide::Top).offset(0.25));
    let a1 = port_local_anchor(&node, &"i1".into()).unwrap();
    let a2 = port_local_anchor(&node, &"i2".into()).unwrap();
    assert!(close(a1[0], 0.0) && close(a2[0], 0.0) && a1[1] < a2[1]);
    assert!(close2(port_local_anchor(&node, &"top".into()).unwrap(), [50.0, 0.0]));

    let from = [0.0, 0.0];
    let to = [240.0, 120.0];
    let (c1, c2) = cubic_bezier_controls(from, PortSide::Right, to, PortSide::Left);
    assert!(c1[0] > from[0] && c2[0] < to[0]);
    assert!(close2(eval_cubic(from, c1, c2, to, 0.0), from));
    assert!(close2(eval_cubic(from, c1, c2, to, 1.0), to));

    let mid = edge_midpoint(EdgeStyle::Bezier, from, PortSide::Right, to, PortSide::Left);
    assert!(distance_to_edge(mid, EdgeStyle::Bezier, from, PortSide::Right, to, PortSide::Left) < 1.0);
    assert!(distance_to_edge([120.0, -200.0], EdgeStyle::Bezier, from, PortSide::Right, to, PortSide::Left) > 100.0);

    // Step edge produces valid polyline for both forward and backward horizontal routing.
    let fwd = step_edge_points([0.0, 0.0], PortSide::Right, [200.0, 80.0], PortSide::Left);
    assert_eq!(fwd.len(), 4);
    let back = step_edge_points([200.0, 0.0], PortSide::Right, [0.0, 80.0], PortSide::Left);
    assert_eq!(back.len(), 6);
    assert!(distance_to_edge([100.0, 40.0], EdgeStyle::Step, [0.0, 0.0], PortSide::Right, [200.0, 80.0], PortSide::Left) < 1.0);
    let bezier = edge_path(EdgeStyle::Bezier, from, PortSide::Right, to, PortSide::Left);
    assert!(!Shape::new().stroke_path(&bezier, 2.0, LineCap::Round, Color::WHITE).is_empty());

    assert_eq!(snap_point([13.0, -11.0], Some(16.0)), [16.0, -16.0]);
    assert_eq!(snap_point([13.0, -11.0], None), [13.0, -11.0]);
}

#[test]
fn port_wiring_validation_and_cycle_rejection() {
    let mut g = NodeGraphState::new();
    g.add_node(
        GraphNode::new("a", "A", [0.0, 0.0])
            .port(PortSpec::input("in", "In").data_type("number"))
            .port(PortSpec::output("out", "Out").data_type("number").max_connections(2))
            .port(PortSpec::output("str_out", "Text").data_type("string")),
    );
    g.add_node(
        GraphNode::new("b", "B", [200.0, 0.0])
            .port(PortSpec::input("in", "In").data_type("number").max_connections(1))
            .port(PortSpec::output("out", "Out").data_type("number")),
    );
    g.add_node(
        GraphNode::new("c", "C", [400.0, 0.0])
            .port(PortSpec::input("in", "In").data_type("number"))
            .port(PortSpec::input("any_in", "Any"))
            .port(PortSpec::output("out", "Out").data_type("number")),
    );

    // Missing node / port.
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("missing", "out"), &PortEndpoint::new("b", "in")),
        Err(ConnectionError::MissingNode("missing".into()))
    );
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("a", "nope"), &PortEndpoint::new("b", "in")),
        Err(ConnectionError::MissingPort(PortEndpoint::new("a", "nope")))
    );

    // Self-loop and same direction.
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("a", "out"), &PortEndpoint::new("a", "in")),
        Err(ConnectionError::SelfLoop)
    );
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("a", "out"), &PortEndpoint::new("b", "out")),
        Err(ConnectionError::SameDirection(PortDirection::Output))
    );
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("a", "in"), &PortEndpoint::new("b", "in")),
        Err(ConnectionError::SameDirection(PortDirection::Input))
    );

    // Type mismatch vs untyped wildcard.
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("a", "str_out"), &PortEndpoint::new("b", "in")),
        Err(ConnectionError::TypeMismatch { from: "string".into(), to: "number".into() })
    );
    assert!(
        g.validate_connection(&PortEndpoint::new("a", "str_out"), &PortEndpoint::new("c", "any_in"))
            .is_ok()
    );

    // Reversed input -> output normalizes to output -> input on connect.
    let e1 = g
        .connect(PortEndpoint::new("b", "in"), PortEndpoint::new("a", "out"))
        .expect("normalized connect");
    assert_eq!(e1.from, PortEndpoint::new("a", "out"));
    assert_eq!(e1.to, PortEndpoint::new("b", "in"));

    // Duplicate edge rejected by default.
    assert_eq!(
        g.connect(PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in")),
        Err(ConnectionError::DuplicateEdge)
    );

    // Capacity limit enforced on b.in (max 1) even from c.out.
    assert_eq!(
        g.connect(PortEndpoint::new("c", "out"), PortEndpoint::new("b", "in")),
        Err(ConnectionError::PortFull { endpoint: PortEndpoint::new("b", "in"), limit: 1 })
    );

    // Diamond DAG (a -> b -> c and a -> c) is allowed and has no cycle.
    g.connect(PortEndpoint::new("b", "out"), PortEndpoint::new("c", "in")).expect("b -> c");
    g.connect(PortEndpoint::new("a", "out"), PortEndpoint::new("c", "in")).expect("a -> c");
    assert!(!g.has_cycle());

    // Output capacity on a.out (max 2) is now full.
    assert_eq!(
        g.validate_connection(&PortEndpoint::new("a", "out"), &PortEndpoint::new("c", "any_in")),
        Err(ConnectionError::PortFull { endpoint: PortEndpoint::new("a", "out"), limit: 2 })
    );

    // Transitive cycle c -> a rejected while allow_cycles == false.
    assert!(g.would_create_cycle(&"c".into(), &"a".into()));
    assert_eq!(
        g.connect(PortEndpoint::new("c", "out"), PortEndpoint::new("a", "in")),
        Err(ConnectionError::WouldCreateCycle)
    );

    // Direct 2-node cycle b -> a rejected as well.
    assert_eq!(
        g.connect(PortEndpoint::new("b", "out"), PortEndpoint::new("a", "in")),
        Err(ConnectionError::WouldCreateCycle)
    );

    // Allowing cycles permits c -> a and `has_cycle()` detects it.
    g.set_allow_cycles(true);
    g.connect(PortEndpoint::new("c", "out"), PortEndpoint::new("a", "in")).expect("cycle allowed");
    assert!(g.has_cycle());
}

#[test]
fn drag_lifecycle_begin_update_commit_cancel_and_nested_dedup() {
    let mut g = NodeGraphState::new().with_snap_grid(16.0);
    g.add_node(GraphNode::new("parent", "Parent", [16.0, 32.0]).size(240.0, 160.0));
    g.add_node(sample_node("child", "Child", [10.0, 20.0]).parent("parent"));
    g.add_node(sample_node("peer", "Peer", [320.0, 32.0]));
    g.select_all();

    // When parent and child are both selected, only root-most nodes (`parent`, `peer`) move.
    let origins = g.drag_origins_for(&"parent".into());
    assert_eq!(origins.len(), 2);
    assert!(origins.iter().all(|(id, _)| id.as_str() != "child"));

    let mut tx = Tx::default();
    assert!(
        g.step_interaction(
            NodeGraphEvent::NodeDown { anchor: "parent".into(), origins: origins.clone() },
            &mut tx,
            true,
            |_| true,
        )
        .is_empty()
    );
    // Below drag threshold does not emit Begin.
    assert!(
        g.step_interaction(
            NodeGraphEvent::NodeMove { travel_px: [1.0, 1.0], world_delta: [0.0, 0.0] },
            &mut tx,
            true,
            |_| true,
        )
        .is_empty()
    );

    let d1 = g.compute_drag_delta(&origins, [14.0, 30.0]);
    assert_eq!(d1, [16.0, 32.0]);
    let ch_begin = g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [14.0, 30.0], world_delta: d1 },
        &mut tx,
        true,
        |_| true,
    );
    assert!(matches!(ch_begin.as_slice(), [NodeGraphChange::MoveNodes { phase: ChangePhase::Begin, .. }]));
    // Effective world position moves child exactly once via its parent.
    assert_eq!(g.effective_world_position(&"child".into()), Some([42.0, 84.0]));

    // Cancel restores committed position untouched.
    let ch_cancel = g.step_interaction(NodeGraphEvent::NodeCancel, &mut tx, true, |_| true);
    assert!(matches!(ch_cancel.as_slice(), [NodeGraphChange::MoveNodes { phase: ChangePhase::Cancel, .. }]));
    assert_eq!(g.node(&"parent".into()).unwrap().position, [16.0, 32.0]);
    assert_eq!(g.phase(), &NodeGraphPhase::Idle);

    // Full Begin -> Update -> Commit cycle persists single undoable delta.
    g.step_interaction(
        NodeGraphEvent::NodeDown { anchor: "parent".into(), origins: origins.clone() },
        &mut tx,
        false,
        |_| true,
    );
    g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [16.0, 0.0], world_delta: [16.0, 0.0] },
        &mut tx,
        false,
        |_| true,
    );
    let ch_update = g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [32.0, 16.0], world_delta: [32.0, 16.0] },
        &mut tx,
        false,
        |_| true,
    );
    assert!(matches!(ch_update.as_slice(), [NodeGraphChange::MoveNodes { phase: ChangePhase::Update, .. }]));
    let ch_commit = g.step_interaction(NodeGraphEvent::NodeUp, &mut tx, false, |_| true);
    assert_eq!(
        ch_commit,
        vec![NodeGraphChange::MoveNodes {
            phase: ChangePhase::Commit,
            moves: vec![
                NodeMove { id: "parent".into(), from: [16.0, 32.0], to: [48.0, 48.0] },
                NodeMove { id: "peer".into(), from: [320.0, 32.0], to: [352.0, 48.0] },
            ],
        }]
    );
    assert_eq!(g.node(&"parent".into()).unwrap().position, [48.0, 48.0]);
    assert_eq!(g.node(&"child".into()).unwrap().position, [10.0, 20.0]);
    assert_eq!(g.world_position(&"child".into()), Some([58.0, 68.0]));
}

#[test]
fn selection_marquee_edge_picking_deletion_and_change_replay() {
    let mut g = NodeGraphState::new();
    g.add_node(sample_node("a", "A", [0.0, 0.0]));
    g.add_node(sample_node("b", "B", [300.0, 0.0]));
    g.add_node(sample_node("c", "C", [600.0, 0.0]));
    let e_ab = g
        .connect(PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .unwrap();
    let e_bc = g
        .connect(PortEndpoint::new("b", "out"), PortEndpoint::new("c", "in"))
        .unwrap();

    // Hit-test midpoint of edge a -> b.
    let from_w = g.port_world_position(&e_ab.from).unwrap();
    let to_w = g.port_world_position(&e_ab.to).unwrap();
    let mid = edge_midpoint(EdgeStyle::Bezier, from_w, PortSide::Right, to_w, PortSide::Left);
    assert_eq!(g.hit_test_edge(mid), Some(e_ab.id.clone()));

    // Marquee selects a and b; additive keeps both and adds c.
    assert!(g.select_in_rect([-10.0, -10.0, 340.0, 100.0], false));
    assert_eq!(g.selected_nodes().len(), 2);
    assert!(g.select_in_rect([590.0, -10.0, 50.0, 50.0], true));
    assert_eq!(g.selected_nodes().len(), 3);

    // Selecting b and e_ab together then deleting removes b, e_ab, and e_bc cleanly without dupes.
    g.select_node(&"b".into(), false);
    g.select_edge(&e_ab.id, true);
    let changes = g.delete_selection();
    assert_eq!(g.nodes().len(), 2);
    assert!(g.edges().is_empty());
    assert!(changes.iter().any(|c| matches!(
        c,
        NodeGraphChange::RemoveNodes { ids, removed_edges }
            if ids == &[GraphNodeId::from("b")] && removed_edges.len() == 2
    )));
    assert!(!changes.iter().any(|c| matches!(c, NodeGraphChange::RemoveEdges { .. })));

    // Replaying Connect & MoveNodes::Cancel restores edge and position deterministically.
    let replayed = GraphEdge::new("re", PortEndpoint::new("a", "out"), PortEndpoint::new("c", "in"));
    g.apply_change(&NodeGraphChange::Connect { edge: replayed });
    assert_eq!(g.edges().len(), 1);
    g.apply_change(&NodeGraphChange::MoveNodes {
        phase: ChangePhase::Commit,
        moves: vec![NodeMove { id: "a".into(), from: [0.0, 0.0], to: [80.0, 40.0] }],
    });
    assert_eq!(g.node(&"a".into()).unwrap().position, [80.0, 40.0]);
    g.apply_change(&NodeGraphChange::MoveNodes {
        phase: ChangePhase::Cancel,
        moves: vec![NodeMove { id: "a".into(), from: [0.0, 0.0], to: [80.0, 40.0] }],
    });
    assert_eq!(g.node(&"a".into()).unwrap().position, [0.0, 0.0]);
    assert_eq!(e_bc.id.as_str(), "e-2");
}

#[test]
fn keyboard_decoder_covers_zoom_delete_select_all_nudge_and_cycle() {
    let plain = Mods::default();
    let shift = Mods { shift: true, ..plain };
    let cmd = Mods { cmd: true, ..plain };
    let alt = Mods { alt: true, ..plain };

    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Text("+".into()), mods: plain }),
        Some(NodeGraphKeyAction::Zoom(ZoomPanKeyAction::ZoomIn))
    );
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Text("0".into()), mods: plain }),
        Some(NodeGraphKeyAction::Zoom(ZoomPanKeyAction::Fit))
    );
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Delete, mods: plain }),
        Some(NodeGraphKeyAction::DeleteSelection)
    );
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Backspace, mods: plain }),
        Some(NodeGraphKeyAction::DeleteSelection)
    );
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Command('a'), mods: cmd }),
        Some(NodeGraphKeyAction::SelectAll)
    );
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Escape, mods: plain }),
        Some(NodeGraphKeyAction::Escape)
    );
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Right, mods: shift }),
        Some(NodeGraphKeyAction::Nudge { dx: 1, dy: 0, coarse: true })
    );
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Text("]".into()), mods: plain }),
        Some(NodeGraphKeyAction::CycleNode { forward: true })
    );
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Text("[".into()), mods: plain }),
        Some(NodeGraphKeyAction::CycleNode { forward: false })
    );
    assert_eq!(decode_node_graph_key(&KeyEvent { key: Key::Left, mods: alt }), None);
}

#[test]
fn runtime_end_to_end_drag_wire_nudge_delete_and_a11y() {
    struct App {
        graph: NodeGraphState,
        changes: Vec<NodeGraphChange>,
        custom: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut builder = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("wf")
            .label("Pipeline graph")
            .grid(GridStyle::Lines { spacing: 32.0 })
            .on_change(|a, ch, _| a.changes.push(ch));
        if s.custom {
            builder = builder.node_view(|node, ctx| {
                el().fill(if ctx.selected { Color::srgb(0x334155) } else { Color::srgb(0x1e293b) })
                    .radius(4.0)
                    .child(text(node.title.clone()).color(Color::WHITE))
            });
        }
        col().size(800.0, 600.0).child(builder.build(&s.graph, [800.0, 600.0]))
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(sample_node("src", "Source", [-180.0, -40.0]).subtitle("Generator"));
    graph.add_node(sample_node("dst", "Target", [80.0, -40.0]));

    let mut rt = Runtime::new(
        App { graph, changes: Vec::new(), custom: false },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Accessibility tree exposes the graph region, nodes, and typed port buttons.
    let tree = rt.accessibility_json();
    let root_a11y = find_a11y(&tree, "wf").expect("graph a11y node");
    assert_eq!(root_a11y["role"], "group");
    assert_eq!(root_a11y["name"], "Pipeline graph");
    let src_a11y = find_a11y(&tree, &node_el_key("wf", &"src".into())).expect("src node");
    assert_eq!(src_a11y["name"], "Source");
    let port_a11y =
        find_a11y(&tree, &port_el_key("wf", &"src".into(), &"out".into())).expect("src out port");
    assert_eq!(port_a11y["role"], "button");

    // Drag `src` right by 40 pt and down by 20 pt.
    let src_center = rt.state.graph.world_to_screen([-100.0, 0.0]);
    rt.pointer_down(src_center[0], src_center[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(src_center[0] + 40.0, src_center[1] + 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(src_center[0] + 40.0, src_center[1] + 20.0);
    rt.frame(1.0 / 60.0);
    assert!(close2(rt.state.graph.node(&"src".into()).unwrap().position, [-140.0, -20.0]));
    assert!(rt.state.graph.is_node_selected(&"src".into()));

    // Arrow key nudges focused selected node right by DEFAULT_NUDGE_STEP.
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(close2(
        rt.state.graph.node(&"src".into()).unwrap().position,
        [-140.0 + DEFAULT_NUDGE_STEP, -20.0]
    ));

    // Drag a connection wire from `src.out` to `dst.in`.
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
    assert!(!rt.state.graph.edges_shape().get().is_empty());

    // Ctrl+wheel zooms in and keeps grid/edges synced.
    rt.wheel_event(
        WheelEvent::new(0.0, 20.0)
            .at(400.0, 300.0)
            .mods(Mods { ctrl: true, ..Mods::default() }),
    );
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.scale() > 1.0);

    // Custom node view renders without issue.
    rt.state.custom = true;
    rt.frame(1.0 / 60.0);

    // Delete removes the selected `src` node and its incident edge.
    rt.state.graph.select_node(&"src".into(), false);
    rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.nodes().len(), 1);
    assert!(rt.state.graph.edges().is_empty());
}

#[test]
fn bounds_of_skips_non_finite_rects_and_returns_none_when_all_non_finite() {
    let mut g = NodeGraphState::new();
    let mut nan_node = GraphNode::new("nan", "NaN", [0.0, 10.0]).size(100.0, 50.0);
    nan_node.position = [f32::NAN, 10.0];
    let mut inf_node = GraphNode::new("inf", "Inf", [0.0, 0.0]).size(100.0, 50.0);
    inf_node.position = [0.0, f32::INFINITY];
    g.add_node(nan_node);
    g.add_node(inf_node);
    assert_eq!(g.graph_bounds(), None);

    g.select_node(&"nan".into(), false);
    assert_eq!(g.selection_bounds(), None);

    // Adding a finite node yields its exact bounds while skipping the non-finite nodes.
    g.add_node(GraphNode::new("ok", "Ok", [20.0, 30.0]).size(160.0, 80.0));
    assert_eq!(g.graph_bounds(), Some([20.0, 30.0, 160.0, 80.0]));

    // Auto-sized group with only non-finite members falls back to finite fallback_size.
    g.add_node(GraphNode::new("grp", "Group", [5.0, 15.0]));
    g.set_group_layout(&"grp".into(), Some(GroupLayout::default()));
    let mut bad_child = GraphNode::new("bad_child", "Bad", [0.0, 0.0]).parent("grp");
    bad_child.position = [f32::NAN, 0.0];
    g.add_node(bad_child);
    let grp_rect = g.effective_node_rect(&"grp".into()).expect("group rect");
    assert!(grp_rect.iter().all(|v| v.is_finite()), "group rect must stay finite: {grp_rect:?}");
}
