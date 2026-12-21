use rune::{Cx, El, Env, Key, KeyEvent, MagnifyEvent, Mods, Path, Runtime, Tx, WheelEvent, col};

use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1])
}

fn close4(a: [f32; 4], b: [f32; 4]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1]) && close(a[2], b[2]) && close(a[3], b[3])
}

fn step_node(id: &str, title: &str, pos: [f32; 2]) -> GraphNode {
    GraphNode::new(id, title, pos)
        .size(120.0, 60.0)
        .port(PortSpec::input("in", "In"))
        .port(PortSpec::output("out", "Out"))
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

#[test]
fn node_graph_wheel_mode_zoom_and_pan_modifiers() {
    struct App {
        graph: NodeGraphState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("ng-wheel")
                .wheel_mode(WheelMode::Zoom)
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(step_node("a", "A", [0.0, 0.0]));
    let mut rt = Runtime::new(App { graph }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Plain mouse wheel zooms anchored at pointer.
    let anchor = [260.0, 190.0];
    let world_before = rt.state.graph.screen_to_world(anchor);
    rt.wheel_event(WheelEvent::new(0.0, 24.0).at(anchor[0], anchor[1]));
    rt.frame(1.0 / 60.0);
    let zoomed = rt.state.graph.scale();
    assert!(zoomed > 1.0);
    assert!(close2(world_before, rt.state.graph.screen_to_world(anchor)));

    // Shift+wheel, Ctrl+wheel, Cmd+wheel, Ctrl+Option+wheel, and touch wheel all pan.
    for (mods, touch, delta) in [
        (Mods { shift: true, ..Mods::default() }, false, [20.0, -10.0]),
        (Mods { ctrl: true, ..Mods::default() }, false, [-12.0, 14.0]),
        (Mods { cmd: true, ..Mods::default() }, false, [8.0, 6.0]),
        (Mods { ctrl: true, alt: true, ..Mods::default() }, false, [16.0, -8.0]),
        (Mods::default(), true, [-18.0, 12.0]),
    ] {
        let pan_before = rt.state.graph.camera().resolved().1;
        rt.wheel_event(
            WheelEvent::new(delta[0], delta[1])
                .at(400.0, 300.0)
                .mods(mods)
                .touch(touch),
        );
        rt.frame(1.0 / 60.0);
        assert!(close(rt.state.graph.scale(), zoomed));
        assert!(close2(
            rt.state.graph.camera().resolved().1,
            [pan_before[0] + delta[0], pan_before[1] + delta[1]]
        ));
    }

    // Synthetic Ctrl+wheel magnification (Windows/Linux/Web) pans instead of zooming in Zoom mode,
    // while native trackpad pinch (wheel == false) still zooms.
    let pan_mag_before = rt.state.graph.camera().resolved().1;
    rt.magnify_event(MagnifyEvent::new(0.2).at(400.0, 300.0).wheel(true));
    rt.frame(1.0 / 60.0);
    assert!(close(rt.state.graph.scale(), zoomed));
    assert!(close(rt.state.graph.camera().resolved().1[1], pan_mag_before[1] + 40.0));

    rt.magnify_event(MagnifyEvent::new(0.2).at(400.0, 300.0).wheel(false));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.scale() > zoomed);
}

#[test]
fn auto_sized_groups_derive_bounds_bottom_up_and_preserve_member_world_positions() {
    let pad_inner = GroupPadding::new(30.0, 10.0, 12.0, 14.0);
    let pad_outer = GroupPadding::new(40.0, 20.0, 20.0, 20.0);

    // Verify GraphNode struct-literal source compatibility (all 10 original pub fields intact).
    let _literal = GraphNode {
        id: "lit".into(),
        title: "Lit".into(),
        subtitle: None,
        position: [0.0, 0.0],
        size: DEFAULT_NODE_SIZE,
        parent: None,
        ports: Vec::new(),
        draggable: true,
        selectable: true,
        tone: PortTone::Neutral,
    };

    let mut g = NodeGraphState::new();
    g.add_group_with_padding(
        GraphNode::group("outer", "Outer", [0.0, 0.0]).size(260.0, 160.0),
        pad_outer,
    );
    g.add_group_with_padding(
        GraphNode::group("inner", "Inner", [10.0, 10.0]).size(180.0, 100.0).parent("outer"),
        pad_inner,
    );
    g.add_node(step_node("a", "A", [100.0, 100.0]));
    g.add_node(step_node("b", "B", [300.0, 140.0]));
    g.reparent_nodes(&["a".into(), "b".into()], Some("inner".into()));

    // Members keep exact world positions after refit.
    let wa = g.world_position(&"a".into()).unwrap();
    let wb = g.world_position(&"b".into()).unwrap();
    assert!(close2(wa, [100.0, 100.0]));
    assert!(close2(wb, [300.0, 140.0]));

    // Inner wraps union([100..220, 100..160], [300..420, 140..200]) = [100..420, 100..200].
    // With pad_inner (top=30, right=10, bottom=12, left=14) => [86, 70, 344, 142].
    let inner_rect = g.effective_node_rect(&"inner".into()).unwrap();
    assert!(close4(inner_rect, [86.0, 70.0, 344.0, 142.0]));

    // Outer wraps inner + pad_outer (top=40, right=20, bottom=20, left=20) => [66, 30, 384, 202].
    let outer_rect = g.effective_node_rect(&"outer".into()).unwrap();
    assert!(close4(outer_rect, [66.0, 30.0, 384.0, 202.0]));

    // Moving `a` left and up shifts `inner` & `outer`, while `b` stays at [300, 140] in world space!
    let a_local = g.node(&"a".into()).unwrap().position;
    g.move_node(&"a".into(), [a_local[0] - 50.0, a_local[1] - 40.0], false);
    assert!(close2(g.world_position(&"a".into()).unwrap(), [50.0, 60.0]));
    assert!(close2(g.world_position(&"b".into()).unwrap(), [300.0, 140.0]));
    let inner_after = g.effective_node_rect(&"inner".into()).unwrap();
    assert!(close4(inner_after, [36.0, 30.0, 394.0, 182.0]));

    // Removing all members from `inner` restores its fallback size cleanly.
    g.remove_node(&"a".into());
    g.remove_node(&"b".into());
    let inner_empty = g.effective_node_rect(&"inner".into()).unwrap();
    assert!(close2([inner_empty[2], inner_empty[3]], [180.0, 100.0]));
}

#[test]
fn cyclic_groups_never_drift_or_double_coordinates_on_refit() {
    let mut g = NodeGraphState::new();
    g.add_group(GraphNode::group("self_g", "Self", [10.0, 20.0]).parent("self_g"));
    g.add_group(GraphNode::group("cyc_a", "A", [30.0, 40.0]).parent("cyc_b"));
    g.add_group(GraphNode::group("cyc_b", "B", [50.0, 60.0]).parent("cyc_a"));
    g.add_group_with_padding(
        GraphNode::group("good", "Good", [0.0, 0.0]),
        GroupPadding::uniform(10.0),
    );
    g.add_node(step_node("leaf", "Leaf", [200.0, 200.0]));
    g.reparent_node(&"leaf".into(), Some("good".into()));

    for _ in 0..5 {
        g.refit_groups();
    }

    // Cyclic groups keep their exact original coordinates without drift or doubling.
    assert_eq!(g.node(&"self_g".into()).unwrap().position, [10.0, 20.0]);
    assert_eq!(g.node(&"cyc_a".into()).unwrap().position, [30.0, 40.0]);
    assert_eq!(g.node(&"cyc_b".into()).unwrap().position, [50.0, 60.0]);
    // Acyclic group in the same graph still refits cleanly around `leaf`.
    assert!(close4(
        g.effective_node_rect(&"good".into()).unwrap(),
        [190.0, 190.0, 140.0, 80.0]
    ));
}

#[test]
fn drag_member_detaches_visually_refits_group_and_reparents_with_validator() {
    let pad = GroupPadding::new(30.0, 10.0, 10.0, 10.0);
    let mut g = NodeGraphState::new();
    g.add_group_with_padding(
        GraphNode::group("g1", "Group 1", [0.0, 0.0]).size(200.0, 120.0),
        pad,
    );
    g.add_group_with_padding(
        GraphNode::group("g2", "Group 2", [600.0, 0.0]).size(220.0, 140.0),
        pad,
    );
    g.add_node(step_node("a", "A", [100.0, 100.0]));
    g.add_node(step_node("b", "B", [300.0, 100.0]));
    g.reparent_nodes(&["a".into(), "b".into()], Some("g1".into()));

    let b_world_initial = g.world_position(&"b".into()).unwrap();
    let mut tx = Tx::default();

    // Start dragging `a` (not `g1`).
    let origins = g.drag_origins_for(&"a".into());
    g.step_interaction(
        NodeGraphEvent::NodeDown { anchor: "a".into(), origins },
        &mut tx,
        false,
        |_| true,
    );
    g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [20.0, 0.0], world_delta: [20.0, 0.0] },
        &mut tx,
        false,
        |_| true,
    );

    // Visual detach: `g1` immediately shrinks around remaining member `b` only, keeping `b` fixed!
    assert!(close2(g.effective_world_position(&"b".into()).unwrap(), b_world_initial));
    let g1_live = g.effective_node_rect(&"g1".into()).unwrap();
    assert!(close4(g1_live, [290.0, 70.0, 140.0, 100.0]));

    // Cancel drag restores `g1` around both `a` and `b`.
    g.step_interaction(NodeGraphEvent::NodeCancel, &mut tx, false, |_| true);
    let g1_restored = g.effective_node_rect(&"g1".into()).unwrap();
    assert!(close4(g1_restored, [90.0, 70.0, 340.0, 100.0]));

    // Drag `a` over `g2` with validator refusing `g2`: stays in `g1`, no Reparent emitted.
    let origins = g.drag_origins_for(&"a".into());
    g.step_interaction(
        NodeGraphEvent::NodeDown { anchor: "a".into(), origins },
        &mut tx,
        false,
        |_| true,
    );
    g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [550.0, -50.0], world_delta: [550.0, -50.0] },
        &mut tx,
        false,
        |_| true,
    );
    let refused = g.finish_node_drag_at(
        Some([650.0, 50.0]),
        |_node, cand| cand.map(|id| id.as_str()) != Some("g2"),
        &mut tx,
    );
    assert!(!refused.iter().any(|c| matches!(c, NodeGraphChange::Reparent { .. })));
    assert_eq!(g.node(&"a".into()).unwrap().parent, Some(GraphNodeId::from("g1")));

    // Now drag `a` into `g2` with validator accepting: eagerly reparents + emits Reparent!
    let origins = g.drag_origins_for(&"a".into());
    g.step_interaction(
        NodeGraphEvent::NodeDown { anchor: "a".into(), origins },
        &mut tx,
        false,
        |_| true,
    );
    g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [10.0, 0.0], world_delta: [10.0, 0.0] },
        &mut tx,
        false,
        |_| true,
    );
    let accepted = g.finish_node_drag_at(Some([650.0, 50.0]), |_, _| true, &mut tx);
    assert!(accepted.iter().any(|c| matches!(
        c,
        NodeGraphChange::Reparent { nodes, parent }
            if nodes == &[GraphNodeId::from("a")] && parent == &Some(GraphNodeId::from("g2"))
    )));
    assert_eq!(g.node(&"a".into()).unwrap().parent, Some(GraphNodeId::from("g2")));
    // `b` in `g1` never moved in world space!
    assert!(close2(g.world_position(&"b".into()).unwrap(), b_world_initial));
    assert!(close4(g.effective_node_rect(&"g1".into()).unwrap(), [290.0, 70.0, 140.0, 100.0]));

    // Dragging the sole member `a` out of `g2` onto root keeps `g2` stationary (no jump!).
    let g2_before = g.world_position(&"g2".into()).unwrap();
    let origins = g.drag_origins_for(&"a".into());
    g.step_interaction(
        NodeGraphEvent::NodeDown { anchor: "a".into(), origins },
        &mut tx,
        false,
        |_| true,
    );
    g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [0.0, 300.0], world_delta: [0.0, 300.0] },
        &mut tx,
        false,
        |_| true,
    );
    let detached = g.finish_node_drag_at(Some([650.0, 400.0]), |_, _| true, &mut tx);
    assert!(detached.iter().any(|c| matches!(
        c,
        NodeGraphChange::Reparent { nodes, parent: None } if nodes == &[GraphNodeId::from("a")]
    )));
    assert_eq!(g.node(&"a".into()).unwrap().parent, None);
    assert!(close2(g.world_position(&"g2".into()).unwrap(), g2_before));
    assert!(close2(g.node(&"g2".into()).unwrap().size, [220.0, 140.0]));

    // apply_change replays Reparent deterministically.
    g.apply_change(&NodeGraphChange::Reparent {
        nodes: vec!["a".into()],
        parent: Some("g2".into()),
    });
    assert_eq!(g.node(&"a".into()).unwrap().parent, Some(GraphNodeId::from("g2")));
}

#[test]
fn drag_child_of_non_auto_sized_parent_preserves_parent_when_dropped_outside_groups() {
    let mut g = NodeGraphState::new();
    g.add_node(GraphNode::new("plain", "Plain Parent", [0.0, 0.0]).size(320.0, 220.0));
    g.add_node(step_node("child", "Child", [20.0, 40.0]).parent("plain"));
    g.add_group(GraphNode::group("grp", "Auto Group", [500.0, 0.0]).size(240.0, 160.0));

    let mut tx = Tx::default();
    let origins = g.drag_origins_for(&"child".into());
    g.step_interaction(
        NodeGraphEvent::NodeDown { anchor: "child".into(), origins },
        &mut tx,
        false,
        |_| true,
    );
    g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [30.0, 20.0], world_delta: [30.0, 20.0] },
        &mut tx,
        false,
        |_| true,
    );
    // Dropping inside `plain` (not an auto-sized group) preserves `parent == Some("plain")`.
    let ch = g.finish_node_drag_at(Some([90.0, 80.0]), |_, _| true, &mut tx);
    assert!(!ch.iter().any(|c| matches!(c, NodeGraphChange::Reparent { .. })));
    assert_eq!(g.node(&"child".into()).unwrap().parent, Some(GraphNodeId::from("plain")));

    // Dropping explicitly onto an auto-sized group `grp` reparents into `grp`.
    let origins = g.drag_origins_for(&"child".into());
    g.step_interaction(
        NodeGraphEvent::NodeDown { anchor: "child".into(), origins },
        &mut tx,
        false,
        |_| true,
    );
    g.step_interaction(
        NodeGraphEvent::NodeMove { travel_px: [520.0, 0.0], world_delta: [520.0, 0.0] },
        &mut tx,
        false,
        |_| true,
    );
    let ch2 = g.finish_node_drag_at(Some([560.0, 60.0]), |_, _| true, &mut tx);
    assert!(ch2.iter().any(|c| matches!(
        c,
        NodeGraphChange::Reparent { nodes, parent }
            if nodes == &[GraphNodeId::from("child")] && parent == &Some(GraphNodeId::from("grp"))
    )));
    assert_eq!(g.node(&"child".into()).unwrap().parent, Some(GraphNodeId::from("grp")));
}

#[test]
fn drag_to_reparent_innermost_group_and_runtime_live_highlight() {
    struct App {
        graph: NodeGraphState,
        changes: Vec<NodeGraphChange>,
        allow_drop: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("reparent")
                .reparent_validator(|a, node, parent| {
                    a.allow_drop || parent.is_none() || node.as_str() != "n1"
                })
                .on_change(|a, ch, _| a.changes.push(ch))
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_group(GraphNode::group("outer", "Outer", [0.0, 0.0]).size(320.0, 220.0));
    graph.add_group(
        GraphNode::group("inner", "Inner", [40.0, 50.0]).size(180.0, 120.0).parent("outer"),
    );
    graph.add_node(step_node("n1", "N1", [-240.0, 40.0]));

    // Verify innermost group wins over outer, and excluded group/descendants are skipped.
    let inner_r = graph.effective_node_rect(&"inner".into()).unwrap();
    let inside_inner = [inner_r[0] + 40.0, inner_r[1] + 40.0];
    assert_eq!(graph.hit_test_group(inside_inner, &[]), Some(GraphNodeId::from("inner")));
    assert_eq!(
        graph.hit_test_group(inside_inner, &["inner".into()]),
        Some(GraphNodeId::from("outer"))
    );
    assert_eq!(graph.hit_test_group(inside_inner, &["outer".into()]), None);

    let mut rt = Runtime::new(
        App { graph, changes: Vec::new(), allow_drop: true },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Drag `n1` into `inner` via live Runtime pointer events.
    let start_s = rt.state.graph.world_to_screen([-180.0, 70.0]);
    let target_s = rt.state.graph.world_to_screen(inside_inner);
    rt.pointer_down(start_s[0], start_s[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(target_s[0], target_s[1]);
    rt.frame(1.0 / 60.0);

    // Live drop highlight targets `inner` while hovering over it!
    assert_eq!(rt.state.graph.phase().drop_target(), Some(&GraphNodeId::from("inner")));
    assert!(!rt.state.graph.overlay_shape().get().is_empty());

    rt.pointer_up(target_s[0], target_s[1]);
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.graph.node(&"n1".into()).unwrap().parent, Some(GraphNodeId::from("inner")));
    assert!(rt.state.changes.iter().any(|c| matches!(
        c,
        NodeGraphChange::Reparent { nodes, parent }
            if nodes == &[GraphNodeId::from("n1")] && parent == &Some(GraphNodeId::from("inner"))
    )));
}

#[test]
fn independent_xy_snap_and_two_axis_grid() {
    assert_eq!(snap_point_xy([17.0, 19.0], Some([32.0, 12.0])), [32.0, 24.0]);
    assert_eq!(snap_point_xy([17.0, 19.0], Some([20.0, 0.0])), [20.0, 19.0]);
    assert_eq!(snap_point_xy([17.0, 19.0], None), [17.0, 19.0]);
    assert_eq!(snap_point([17.0, 19.0], Some(16.0)), [16.0, 16.0]);

    let mut g = NodeGraphState::new().with_snap_grid_xy([40.0, 12.0]);
    assert_eq!(g.snap_grid_xy(), Some([40.0, 12.0]));
    assert_eq!(g.snap_grid(), None);
    g.add_node(step_node("a", "A", [0.0, 0.0]));
    let mv = g.move_node(&"a".into(), [23.0, 19.0], true).expect("moved");
    assert_eq!(mv.to, [40.0, 24.0]);

    // Uniform scalar API still works identically.
    g.set_snap_grid(Some(16.0));
    assert_eq!(g.snap_grid(), Some(16.0));
    assert_eq!(g.snap_grid_xy(), Some([16.0, 16.0]));

    // Two-axis GridStyle produces non-empty shapes for both dots and lines (and single-axis lines).
    g.measure_viewport([400.0, 300.0], 0.0, 0.25, 8.0);
    for grid in [
        GridStyle::dots_xy([48.0, 18.0]),
        GridStyle::lines_xy([64.0, 20.0]),
        GridStyle::lines_xy([40.0, 0.0]),
    ] {
        g.prepare_build(NodeGraphLook::dark(), grid, 120.0);
        assert!(!g.grid_shape().get().is_empty(), "grid {grid:?} should emit primitives");
    }
    assert_eq!(GridStyle::dots_xy([48.0, 18.0]).spacing_xy(), Some([48.0, 18.0]));
    assert_eq!(GridStyle::None.spacing_xy(), None);

    // Arrow-key nudge uses independent X and Y snap steps.
    struct App {
        graph: NodeGraphState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(400.0, 300.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("xy-nudge")
                .grid(GridStyle::dots_xy([40.0, 12.0]))
                .build(&s.graph, [400.0, 300.0]),
        )
    }
    let mut ng = NodeGraphState::new().with_snap_grid_xy([40.0, 12.0]);
    ng.add_node(step_node("n", "N", [0.0, 0.0]));
    ng.select_node(&"n".into(), false);
    let mut rt = Runtime::new(App { graph: ng }, view, (400.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("xy-nudge", true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(close2(rt.state.graph.node(&"n".into()).unwrap().position, [40.0, 12.0]));
}

#[test]
fn custom_edge_router_drives_draw_hit_test_culling_and_midpoint() {
    let mut g = NodeGraphState::new().with_allow_cycles(true);
    g.add_node(step_node("left", "Left", [0.0, 0.0]));
    g.add_node(step_node("right", "Right", [300.0, 0.0]));
    // Forward edge (`left.out -> right.in`) and back-edge (`right.out -> left.in`).
    let fwd = g
        .connect(PortEndpoint::new("left", "out"), PortEndpoint::new("right", "in"))
        .unwrap();
    let back = g
        .connect(PortEndpoint::new("right", "out"), PortEndpoint::new("left", "in"))
        .unwrap();

    // Custom router overrides only back-edges (to.x < from.x), detouring along y = -120.
    g.set_edge_router(|from, _from_side, to, _to_side, _edge| {
        if to[0] < from[0] {
            Some(
                Path::new()
                    .move_to(from)
                    .line_to([from[0] + 20.0, from[1]])
                    .line_to([from[0] + 20.0, -120.0])
                    .line_to([to[0] - 20.0, -120.0])
                    .line_to([to[0] - 20.0, to[1]])
                    .line_to(to),
            )
        } else {
            None
        }
    });

    // Hit testing finds back-edge along its custom y = -120 segment.
    assert_eq!(g.hit_test_edge([210.0, -120.0]), Some(back.id.clone()));
    // Forward edge falls back to default Bézier and hits along y = ~30.
    let fwd_mid = g.resolve_edge_midpoint(&fwd).unwrap();
    assert_eq!(g.hit_test_edge(fwd_mid), Some(fwd.id.clone()));

    // Back-edge midpoint lies on the custom y = -120 top run!
    let back_mid = g.resolve_edge_midpoint(&back).unwrap();
    assert!(close(back_mid[1], -120.0), "expected midpoint on y=-120 detour, got {back_mid:?}");

    // Culling uses custom path bounds: viewport centered around y=-120 still paints the back-edge!
    g.measure_viewport([200.0, 100.0], 0.0, 0.25, 8.0);
    let mut tx = Tx::default();
    g.camera_mut().fit_rect([120.0, -150.0, 160.0, 60.0], &mut tx);
    g.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0);
    assert!(!g.edges_shape().get().is_empty());

    // Clearing the router restores built-in hit testing (y = -120 no longer hits).
    g.clear_edge_router();
    assert_eq!(g.hit_test_edge([210.0, -120.0]), None);
}

#[test]
fn clickable_edge_labels_are_focusable_buttons_supporting_pointer_and_keyboard() {
    struct App {
        graph: NodeGraphState,
        clickable: bool,
        pressed: Vec<GraphEdgeId>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut builder = NodeGraph::new(|a: &mut App| &mut a.graph).key("lbl");
        if s.clickable {
            builder = builder.on_edge_label_press(|a, edge_id, _| {
                a.pressed.push(edge_id.clone());
                if let Some(edge) = a.graph.edge_mut(&edge_id) {
                    edge.label = Some(if edge.label.as_deref() == Some("AND") {
                        "OR".into()
                    } else {
                        "AND".into()
                    });
                }
            });
        }
        col().size(800.0, 600.0).child(builder.build(&s.graph, [800.0, 600.0]))
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(step_node("a", "A", [-220.0, -30.0]));
    graph.add_node(step_node("b", "B", [100.0, -30.0]));
    let edge = GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .label("AND");
    graph.add_edge(edge.clone());

    // When `on_edge_label_press` is unset, label pill stays a11y_hidden.
    let mut rt = Runtime::new(
        App { graph, clickable: false, pressed: Vec::new() },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let key = edge_label_el_key("lbl", &edge.id);
    assert!(find_a11y(&rt.accessibility_json(), &key).is_none());

    // Enabling `on_edge_label_press` exposes a focusable button with accessible name "AND".
    rt.update(|s, _| s.clickable = true);
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    let pill = find_a11y(&tree, &key).expect("clickable edge label in a11y tree");
    assert_eq!(pill["role"], "button");
    assert_eq!(pill["name"], "AND");

    // Clicking the edge label toggles "AND" -> "OR".
    let mid_w = rt.state.graph.resolve_edge_midpoint(&edge).unwrap();
    let mid_s = rt.state.graph.world_to_screen(mid_w);
    rt.pointer_down(mid_s[0], mid_s[1]);
    rt.pointer_up(mid_s[0], mid_s[1]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.pressed, vec![GraphEdgeId::from("e1")]);
    assert_eq!(rt.state.graph.edge(&"e1".into()).unwrap().label.as_deref(), Some("OR"));

    // Keyboard activation via Enter and Space on the focused label button toggles back and forth.
    rt.update(|_, tx| tx.focus(key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.edge(&"e1".into()).unwrap().label.as_deref(), Some("AND"));
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.edge(&"e1".into()).unwrap().label.as_deref(), Some("OR"));
    assert_eq!(rt.state.pressed.len(), 3);
}

#[test]
fn enlarged_port_keeps_off_edge_node_mounted_with_zero_overscan() {
    struct App {
        graph: NodeGraphState,
        port_radius: f32,
        port_hit_size: f32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("port-cull")
                .overscan(0.0)
                .port_radius(s.port_radius)
                .port_hit_size(s.port_hit_size)
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    // At 800x600 scale 1.0, visible_world spans roughly x in [-399.5, 400.5].
    // Placing `off` at x = 416.0 puts its left-side port anchor 15.5 world pts past the edge.
    let mut graph = NodeGraphState::new();
    graph.add_node(step_node("off", "Off-edge", [416.0, -30.0]));

    let mut rt = Runtime::new(
        App { graph, port_radius: DEFAULT_PORT_RADIUS, port_hit_size: DEFAULT_PORT_HIT_SIZE },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let node_key = node_el_key("port-cull", &"off".into());
    let port_key = port_el_key("port-cull", &"off".into(), &"in".into());
    assert!(rt.state.graph.visible_node_ids([800.0, 600.0], 0.0).is_empty());

    // Default port radius (5.0 => active 6.0) and hit size (18.0 => half 9.0) do not reach 15.5.
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some(node_key.as_str())));

    // Enlarged hit target (40.0 => half 20.0 > 15.5) keeps the node and port mounted.
    rt.update(|s, _| s.port_hit_size = 40.0);
    rt.frame(1.0 / 60.0);
    let elems = rt.elements();
    assert!(elems.iter().any(|e| e.key.as_deref() == Some(node_key.as_str())));
    assert!(elems.iter().any(|e| e.key.as_deref() == Some(port_key.as_str())));

    // Enlarged port radius (16.0 => active dot extent 19.2 > 15.5) also keeps it mounted.
    rt.update(|s, _| {
        s.port_hit_size = DEFAULT_PORT_HIT_SIZE;
        s.port_radius = 16.0;
    });
    rt.frame(1.0 / 60.0);
    let elems = rt.elements();
    assert!(elems.iter().any(|e| e.key.as_deref() == Some(node_key.as_str())));
    assert!(elems.iter().any(|e| e.key.as_deref() == Some(port_key.as_str())));
}

#[test]
fn thick_edge_outside_viewport_centerline_is_not_culled_when_stroke_or_glow_intersects() {
    let mut g = NodeGraphState::new();
    // At 800x600 scale 1.0, visible_world spans y in [-299.5, 300.5].
    // Straight edge centerline at y = -332.0 sits 32.5 world pts above the top edge (> 24.0).
    g.add_node(
        GraphNode::new("a", "A", [-200.0, -362.0])
            .size(120.0, 60.0)
            .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5)),
    );
    g.add_node(
        GraphNode::new("b", "B", [80.0, -362.0])
            .size(120.0, 60.0)
            .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5)),
    );
    let edge = GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .style(EdgeStyle::Straight);
    g.add_edge(edge.clone());
    g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);

    // Default edge_width (1.75 => pad 24.0 < 32.5) stays culled.
    g.prepare_build(NodeGraphLook::dark(), GridStyle::None, 0.0);
    assert!(g.edges_shape().get().is_empty());

    // Thick edge (80.0 => half-stroke 40.0 > 32.5) intersects the viewport and is NOT culled.
    let mut thick = NodeGraphLook::dark();
    thick.edge_width = 80.0;
    g.prepare_build(thick, GridStyle::None, 0.0);
    assert!(!g.edges_shape().get().is_empty());

    // Custom-routed thick path also uses the expanded stroke margin.
    g.set_edge_router(|from, _fs, to, _ts, _edge| Some(Path::new().move_to(from).line_to(to)));
    g.prepare_build(thick, GridStyle::None, 0.0);
    assert!(!g.edges_shape().get().is_empty());
    g.clear_edge_router();

    // Selection extra + glow halo (60.0 + 4.0 + 3.0 = 67.0 => half 33.5 > 32.5) keeps selected
    // edge painted while unselected resting edge (60.0 => half 30.0 < 32.5) stays culled.
    let mut glow_look = NodeGraphLook::dark();
    glow_look.edge_width = 60.0;
    glow_look.edge_selected_extra = 4.0;
    g.prepare_build(glow_look, GridStyle::None, 0.0);
    assert!(g.edges_shape().get().is_empty());
    g.select_edge(&edge.id, false);
    g.prepare_build(glow_look, GridStyle::None, 0.0);
    assert!(!g.edges_shape().get().is_empty());
}

#[test]
fn edge_accessible_name_uses_first_match_for_duplicate_node_ids() {
    struct App {
        graph: NodeGraphState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("dup-edge")
                .focusable_edges(true)
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(step_node("a", "First A", [-240.0, 0.0]));
    graph.add_node(step_node("a_dup", "Second A", [-240.0, 120.0]));
    graph.add_node(step_node("b", "First B", [80.0, 0.0]));
    graph.add_node(step_node("b_dup", "Second B", [80.0, 120.0]));
    graph.node_mut(&"a_dup".into()).expect("a_dup").id = GraphNodeId::from("a");
    graph.node_mut(&"b_dup".into()).expect("b_dup").id = GraphNodeId::from("b");
    graph.add_edge(GraphEdge::new(
        "e_dup",
        PortEndpoint::new("a", "out"),
        PortEndpoint::new("b", "in"),
    ));

    let mut rt = Runtime::new(App { graph }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let key = edge_el_key("dup-edge", &"e_dup".into());
    let tree = rt.accessibility_json();
    let edge_a11y = find_a11y(&tree, &key).expect("focusable edge stop");
    assert_eq!(edge_a11y["name"], "From First A to First B");
}

#[test]
fn reparent_unparent_preserves_child_to_root_f32_addition_order() {
    let mut g = NodeGraphState::new();
    g.add_node(GraphNode::new("root", "Root", [16_777_216.0, 0.0]));
    g.add_node(GraphNode::new("parent", "Parent", [1.0, 0.0]).parent("root"));
    g.add_node(GraphNode::new("child", "Child", [-16_777_216.0, 0.0]).parent("parent"));

    let changed = g.reparent_nodes(&["child".into()], None);
    assert_eq!(changed, vec![GraphNodeId::from("child")]);
    let child = g.node(&"child".into()).expect("child");
    assert_eq!(child.parent, None);
    // Child-to-root: (-16_777_216.0 + 1.0) + 16_777_216.0 = 1.0; top-down rounds to 0.0.
    assert_eq!(child.position, [1.0, 0.0]);
}