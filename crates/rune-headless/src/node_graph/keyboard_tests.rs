use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, el};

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

fn count_a11y_buttons_with_name(v: &rune::rune_json::Value, name: &str) -> usize {
    let here = usize::from(v["role"] == "button" && v["name"] == name);
    let kids = v["children"]
        .as_array()
        .map(|arr| arr.iter().map(|c| count_a11y_buttons_with_name(c, name)).sum())
        .unwrap_or(0);
    here + kids
}

fn basic_node(id: &str, title: &str, pos: [f32; 2]) -> GraphNode {
    GraphNode::new(id, title, pos)
        .size(160.0, 80.0)
        .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5))
        .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5))
}

fn click_at<S: 'static>(rt: &mut Runtime<S>, pt: [f32; 2]) {
    rt.pointer_down(pt[0], pt[1]);
    rt.pointer_up(pt[0], pt[1]);
    rt.frame(1.0 / 60.0);
}

#[test]
fn decode_node_graph_key_covers_activate_and_arrow_policies() {
    let plain = Mods::default();
    let shift = Mods { shift: true, ..Mods::default() };
    let alt = Mods { alt: true, ..Mods::default() };
    let alt_shift = Mods { alt: true, shift: true, ..Mods::default() };
    let ctrl = Mods { ctrl: true, ..Mods::default() };

    // #7012: Plain Enter decodes to ActivateNode; modified Enter does not.
    assert_eq!(
        decode_node_graph_key(&KeyEvent { key: Key::Enter, mods: plain }),
        Some(NodeGraphKeyAction::ActivateNode)
    );
    assert_eq!(decode_node_graph_key(&KeyEvent { key: Key::Enter, mods: shift }), None);
    assert_eq!(decode_node_graph_key(&KeyEvent { key: Key::Enter, mods: alt }), None);
    assert_eq!(decode_node_graph_key(&KeyEvent { key: Key::Enter, mods: ctrl }), None);

    // #7014: ArrowKeys::Nudge (default) keeps plain arrows as Nudge and ignores Alt+Arrow.
    assert_eq!(
        decode_node_graph_key_with(&KeyEvent { key: Key::Right, mods: plain }, ArrowKeys::Nudge),
        Some(NodeGraphKeyAction::Nudge { dx: 1, dy: 0, coarse: false })
    );
    assert_eq!(
        decode_node_graph_key_with(&KeyEvent { key: Key::Right, mods: alt }, ArrowKeys::Nudge),
        None
    );

    // #7014: ArrowKeys::Focus maps plain arrows to FocusNode and Alt/Alt+Shift+Arrow to Nudge.
    assert_eq!(
        decode_node_graph_key_with(&KeyEvent { key: Key::Left, mods: plain }, ArrowKeys::Focus),
        Some(NodeGraphKeyAction::FocusNode { dx: -1, dy: 0 })
    );
    assert_eq!(
        decode_node_graph_key_with(&KeyEvent { key: Key::Down, mods: plain }, ArrowKeys::Focus),
        Some(NodeGraphKeyAction::FocusNode { dx: 0, dy: 1 })
    );
    assert_eq!(
        decode_node_graph_key_with(&KeyEvent { key: Key::Up, mods: shift }, ArrowKeys::Focus),
        None
    );
    assert_eq!(
        decode_node_graph_key_with(&KeyEvent { key: Key::Right, mods: alt }, ArrowKeys::Focus),
        Some(NodeGraphKeyAction::Nudge { dx: 1, dy: 0, coarse: false })
    );
    assert_eq!(
        decode_node_graph_key_with(&KeyEvent { key: Key::Left, mods: alt_shift }, ArrowKeys::Focus),
        Some(NodeGraphKeyAction::Nudge { dx: -1, dy: 0, coarse: true })
    );
    assert_eq!(
        decode_node_graph_key_with(&KeyEvent { key: Key::Text("]".into()), mods: plain }, ArrowKeys::Focus),
        Some(NodeGraphKeyAction::CycleNode { forward: true })
    );
}

#[test]
fn node_activate_fires_on_enter_and_double_click_never_on_drag_port_or_edge_label() {
    struct App {
        graph: NodeGraphState,
        activated: Vec<GraphNodeId>,
        label_presses: Vec<GraphEdgeId>,
        with_handler: bool,
        read_only: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut builder = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("act")
            .read_only(s.read_only)
            .node_view(|node, _| {
                let mut body = el().size(node.size[0], node.size[1]);
                if node.id.as_str() == "a" {
                    body = body.child(
                        el().key("inner-ctrl")
                            .size(40.0, 20.0)
                            .role("button")
                            .label("Inner")
                            .focusable(true),
                    );
                }
                body
            })
            .on_edge_label_press(|a, id, _| a.label_presses.push(id));
        if s.with_handler {
            builder = builder.on_node_activate(|a, id, _| a.activated.push(id));
        }
        col().size(800.0, 600.0).child(builder.build(&s.graph, [800.0, 600.0]))
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(basic_node("a", "Alpha", [-220.0, -40.0]));
    graph.add_node(basic_node("b", "Beta", [80.0, -40.0]));
    let edge = GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .label("Flow");
    graph.add_edge(edge.clone());

    let mut rt = Runtime::new(
        App {
            graph,
            activated: Vec::new(),
            label_presses: Vec::new(),
            with_handler: false,
            read_only: false,
        },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // When `on_node_activate` is unset, Enter and double-click are no-ops.
    let a_key = node_el_key("act", &"a".into());
    rt.update(|_, tx| tx.focus(a_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let a_center = rt.state.graph.world_to_screen([-140.0, 0.0]);
    click_at(&mut rt, a_center);
    click_at(&mut rt, a_center);
    assert!(rt.state.activated.is_empty());

    // Enable activation handler; wait past double-click window.
    rt.update(|s, _| s.with_handler = true);
    rt.frame(1.0);

    // 1. Pressing Enter on a focused node activates it with its exact GraphNodeId.
    rt.update(|_, tx| tx.focus(a_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.activated, vec![GraphNodeId::from("a")]);

    // 2. Double-clicking a node body activates it.
    let b_center = rt.state.graph.world_to_screen([160.0, 0.0]);
    click_at(&mut rt, b_center);
    assert_eq!(rt.state.activated.len(), 1, "single click must not activate");
    click_at(&mut rt, b_center);
    assert_eq!(rt.state.activated, vec![GraphNodeId::from("a"), GraphNodeId::from("b")]);

    // 3. Dragging a node (including on a second rapid press) must NOT activate.
    rt.frame(1.0);
    let a_center = rt.state.graph.world_to_screen([-140.0, 0.0]);
    click_at(&mut rt, a_center);
    rt.pointer_down(a_center[0], a_center[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(a_center[0] + 24.0, a_center[1] + 12.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(a_center[0] + 24.0, a_center[1] + 12.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.activated.len(), 2, "drag must not fire on_node_activate");

    // 4. Double-clicking a port or pressing Enter on a port (even in read_only mode) must NOT
    // fire `on_node_activate`.
    rt.frame(1.0);
    let port_pt = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("a", "out")).unwrap());
    click_at(&mut rt, port_pt);
    click_at(&mut rt, port_pt);
    assert_eq!(rt.state.activated.len(), 2, "double-clicking a port must not activate node");

    let port_key = port_el_key("act", &"a".into(), &"out".into());
    rt.update(|s, tx| {
        s.read_only = true;
        tx.focus(port_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.activated.len(), 2, "Enter on a read-only port must not bubble to activate");

    // 4b. Unhandled Enter on a focusable nested child inside `node_view` must NOT bubble to activate.
    rt.update(|s, tx| {
        s.read_only = false;
        tx.focus("inner-ctrl", true);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.activated.len(), 2, "Enter on nested child must not bubble to activate");

    // 5. Double-clicking an edge label triggers label press, NOT node activation.
    rt.frame(1.0);
    let mid_w = rt.state.graph.resolve_edge_midpoint(&edge).unwrap();
    let mid_s = rt.state.graph.world_to_screen(mid_w);
    click_at(&mut rt, mid_s);
    click_at(&mut rt, mid_s);
    assert_eq!(rt.state.activated.len(), 2, "edge label click must not activate node");
    assert_eq!(rt.state.label_presses.len(), 2);
}

#[test]
fn reveal_rect_and_reveal_node_pan_minimum_delta_without_changing_zoom() {
    let mut g = NodeGraphState::new();
    g.add_node(basic_node("near", "Near", [-80.0, -40.0]));
    g.add_node(basic_node("far", "Far", [3000.0, 2000.0]));
    g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);

    let mut tx = Tx::default();
    // Already-visible node is a no-op.
    let pan_before = g.camera().resolved().1;
    assert!(!g.reveal_node(&"near".into(), &mut tx));
    assert!(close2(g.camera().resolved().1, pan_before));
    assert!(close(g.scale(), 1.0));

    // Off-screen node at [3000, 2000] pans by exact minimum delta so its right/bottom edges land
    // at `viewport - DEFAULT_REVEAL_MARGIN`, leaving zoom untouched.
    assert!(g.reveal_node(&"far".into(), &mut tx));
    assert!(close(g.scale(), 1.0));
    let far_rect = g.effective_node_rect(&"far".into()).unwrap();
    let tl = g.world_to_screen([far_rect[0], far_rect[1]]);
    let br = g.world_to_screen([far_rect[0] + far_rect[2], far_rect[1] + far_rect[3]]);
    assert!(tl[0] >= DEFAULT_REVEAL_MARGIN - 0.1);
    assert!(tl[1] >= DEFAULT_REVEAL_MARGIN - 0.1);
    assert!(close(br[0], 800.0 - DEFAULT_REVEAL_MARGIN));
    assert!(close(br[1], 600.0 - DEFAULT_REVEAL_MARGIN));

    // Calling `reveal_node` a second time is a no-op.
    let pan_after = g.camera().resolved().1;
    assert!(!g.reveal_node(&"far".into(), &mut tx));
    assert!(close2(g.camera().resolved().1, pan_after));

    // Preserves non-unit zoom scale when revealing a rect to the top-left.
    g.camera_mut().zoom_at(2.0, [400.0, 300.0], &mut tx);
    assert!(close(g.scale(), 2.0));
    assert!(g.reveal_rect([-500.0, -400.0, 100.0, 60.0], &mut tx));
    assert!(close(g.scale(), 2.0));
    let r_tl = g.world_to_screen([-500.0, -400.0]);
    assert!(close(r_tl[0], DEFAULT_REVEAL_MARGIN));
    assert!(close(r_tl[1], DEFAULT_REVEAL_MARGIN));

    // Unknown node returns false.
    assert!(!g.reveal_node(&"missing".into(), &mut tx));
}

#[test]
fn follow_focus_reveals_offscreen_nodes_on_cycle_and_programmatic_focus() {
    struct App {
        graph: NodeGraphState,
        follow: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("ff")
                .follow_focus(s.follow)
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    // 1. With `follow_focus(false)`, pressing `]` selects/focuses the off-screen node without
    // moving the camera.
    let mut graph = NodeGraphState::new();
    graph.add_node(basic_node("near", "Near", [-80.0, -40.0]));
    graph.add_node(basic_node("far", "Far", [3000.0, 2000.0]));
    let mut rt = Runtime::new(App { graph, follow: false }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let near_key = node_el_key("ff", &"near".into());
    rt.update(|_, tx| tx.focus(near_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text("]".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"far".into()));
    assert!(close2(rt.state.graph.camera().resolved().1, [0.0, 0.0]));
    let far_screen = rt.state.graph.world_to_screen([3000.0, 2000.0]);
    assert!(far_screen[0] > 800.0 && far_screen[1] > 600.0);

    // 2. Enabling `follow_focus(true)` and focusing an UNSELECTED, culled off-screen `far` node
    // programmatically via `tx.focus(..., true)` mounts it, lands focus, and pans it into view
    // without changing zoom.
    let far_key = node_el_key("ff", &"far".into());
    rt.update(|s, tx| {
        s.follow = true;
        s.graph.clear_selection();
        tx.focus(near_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.graph.is_node_selected(&"far".into()));
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some(far_key.as_str())));

    rt.update(|_, tx| tx.focus(far_key.clone(), true));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.presented_focus_key(), Some(far_key.as_str()));
    assert!(close(rt.state.graph.scale(), 1.0));
    let tl = rt.state.graph.world_to_screen([3000.0, 2000.0]);
    let br = rt.state.graph.world_to_screen([3160.0, 2080.0]);
    assert!(tl[0] >= DEFAULT_REVEAL_MARGIN - 0.1 && br[0] <= 800.0 - DEFAULT_REVEAL_MARGIN + 0.1);
    assert!(tl[1] >= DEFAULT_REVEAL_MARGIN - 0.1 && br[1] <= 600.0 - DEFAULT_REVEAL_MARGIN + 0.1);

    // 3. Pressing `]` again cycles back to `near` (now off-screen to the top-left) and reveals it!
    rt.key(KeyEvent { key: Key::Text("]".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"near".into()));
    let n_tl = rt.state.graph.world_to_screen([-80.0, -40.0]);
    let n_br = rt.state.graph.world_to_screen([80.0, 40.0]);
    assert!(n_tl[0] >= DEFAULT_REVEAL_MARGIN - 0.1 && n_br[0] <= 800.0 - DEFAULT_REVEAL_MARGIN + 0.1);
    assert!(n_tl[1] >= DEFAULT_REVEAL_MARGIN - 0.1 && n_br[1] <= 600.0 - DEFAULT_REVEAL_MARGIN + 0.1);
}

#[test]
fn spatial_arrow_keys_navigate_nearest_node_and_alt_arrow_nudges() {
    // Pure spatial search checks: non-selectable nodes are skipped, aligned node beats steep
    // diagonal, boundary returns None, and symmetric ties break by insertion order.
    let mut pure = NodeGraphState::new();
    pure.add_node(basic_node("origin", "Origin", [0.0, 0.0]));
    let mut locked = basic_node("locked", "Locked", [110.0, 0.0]);
    locked.selectable = false;
    pure.add_node(locked);
    pure.add_node(basic_node("diag", "Diag", [50.0, 220.0]));
    pure.add_node(basic_node("right", "Right", [220.0, 0.0]));
    pure.add_node(basic_node("tie_a", "Tie A", [-200.0, -80.0]));
    pure.add_node(basic_node("tie_b", "Tie B", [-200.0, 80.0]));
    assert_eq!(pure.nearest_node_in_direction(&"origin".into(), 1, 0), Some("right".into()));
    assert_eq!(pure.nearest_node_in_direction(&"right".into(), 1, 0), None);
    assert_eq!(pure.nearest_node_in_direction(&"origin".into(), -1, 0), Some("tie_a".into()));

    struct App {
        graph: NodeGraphState,
        policy: ArrowKeys,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("sp")
                .arrow_keys(s.policy)
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    // 2x2 grid: tl (-220, -120), tr (60, -120), bl (-220, 40), br (60, 40)
    let mut graph = NodeGraphState::new();
    graph.add_node(basic_node("tl", "Top Left", [-220.0, -120.0]));
    graph.add_node(basic_node("tr", "Top Right", [60.0, -120.0]));
    graph.add_node(basic_node("bl", "Bottom Left", [-220.0, 40.0]));
    graph.add_node(basic_node("br", "Bottom Right", [60.0, 40.0]));

    let mut rt = Runtime::new(
        App { graph, policy: ArrowKeys::Focus },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tl_key = node_el_key("sp", &"tl".into());
    rt.update(|s, tx| {
        s.graph.select_node(&"tl".into(), false);
        tx.focus(tl_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);

    // Right -> tr, Down -> br, Left -> bl, Up -> tl.
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"tr".into()));

    // Pressing Right again at boundary consumes the key and does NOT bubble to the canvas to
    // retry from a different selected anchor (`tl`).
    let tr_key = node_el_key("sp", &"tr".into());
    rt.update(|s, tx| {
        s.graph.select_node(&"tl".into(), false);
        tx.focus(tr_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"tl".into()));
    assert!(!rt.state.graph.is_node_selected(&"tr".into()));

    // Restore selection to `tr` before walking Down -> br -> Left -> bl -> Up -> tl.
    rt.update(|s, _| {
        s.graph.select_node(&"tr".into(), false);
    });
    rt.frame(1.0 / 60.0);

    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"br".into()));

    rt.key(KeyEvent { key: Key::Left, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"bl".into()));

    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"tl".into()));

    // Alt+Right nudges by DEFAULT_NUDGE_STEP; Alt+Shift+Down nudges by coarse step.
    rt.key(KeyEvent { key: Key::Right, mods: Mods { alt: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert!(close2(
        rt.state.graph.node(&"tl".into()).unwrap().position,
        [-220.0 + DEFAULT_NUDGE_STEP, -120.0]
    ));
    rt.key(KeyEvent { key: Key::Down, mods: Mods { alt: true, shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert!(close2(
        rt.state.graph.node(&"tl".into()).unwrap().position,
        [-220.0 + DEFAULT_NUDGE_STEP, -120.0 + DEFAULT_NUDGE_STEP * COARSE_NUDGE_MULTIPLIER]
    ));

    // Switching back to ArrowKeys::Nudge keeps plain arrow nudging unchanged.
    rt.update(|s, _| s.policy = ArrowKeys::Nudge);
    rt.frame(1.0 / 60.0);
    let before = rt.state.graph.node(&"tl".into()).unwrap().position;
    rt.key(KeyEvent { key: Key::Right, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(close2(
        rt.state.graph.node(&"tl".into()).unwrap().position,
        [before[0] + DEFAULT_NUDGE_STEP, before[1]]
    ));
}

#[test]
fn focusable_edges_exposes_accessible_stops_selects_deletes_and_deduplicates_label_press() {
    struct App {
        graph: NodeGraphState,
        focusable: bool,
        with_label_press: bool,
        label_presses: Vec<GraphEdgeId>,
        changes: Vec<NodeGraphChange>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut builder = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("fe")
            .focusable_edges(s.focusable)
            .on_change(|a, ch, _| a.changes.push(ch));
        if s.with_label_press {
            builder = builder.on_edge_label_press(|a, id, _| a.label_presses.push(id));
        }
        col().size(800.0, 600.0).child(builder.build(&s.graph, [800.0, 600.0]))
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(basic_node("a", "Alpha", [-240.0, -80.0]));
    graph.add_node(basic_node("b", "Beta", [80.0, -80.0]));
    graph.add_node(basic_node("c", "Gamma", [80.0, 80.0]));
    graph.add_edge(GraphEdge::new(
        "e_unlabeled",
        PortEndpoint::new("a", "out"),
        PortEndpoint::new("b", "in"),
    ));
    graph.add_edge(
        GraphEdge::new("e_labeled", PortEndpoint::new("a", "out"), PortEndpoint::new("c", "in"))
            .label("Routes"),
    );
    let mut non_sel = GraphEdge::new(
        "e_locked",
        PortEndpoint::new("b", "out"),
        PortEndpoint::new("c", "in"),
    );
    non_sel.selectable = false;
    graph.add_edge(non_sel);
    let mut non_sel_labeled = GraphEdge::new(
        "e_locked_lbl",
        PortEndpoint::new("c", "out"),
        PortEndpoint::new("b", "in"),
    )
    .label("Pinned");
    non_sel_labeled.selectable = false;
    graph.add_edge(non_sel_labeled);

    let mut rt = Runtime::new(
        App {
            graph,
            focusable: false,
            with_label_press: false,
            label_presses: Vec::new(),
            changes: Vec::new(),
        },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Default `focusable_edges(false)` adds zero focus stops for unlabeled or display-only edges.
    let e_unlabeled_key = edge_el_key("fe", &"e_unlabeled".into());
    let e_labeled_key = edge_label_el_key("fe", &"e_labeled".into());
    let e_locked_key = edge_el_key("fe", &"e_locked".into());
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, &e_unlabeled_key).is_none());
    assert!(find_a11y(&tree, &e_labeled_key).is_none());
    assert!(find_a11y(&tree, &e_locked_key).is_none());

    // Enabling `focusable_edges(true)` exposes every selectable edge as a `button` with its label
    // or `"From {source} to {target}"`, and omits non-selectable edges.
    rt.update(|s, _| s.focusable = true);
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    let unlabeled_a11y = find_a11y(&tree, &e_unlabeled_key).expect("unlabeled edge focus stop");
    assert_eq!(unlabeled_a11y["role"], "button");
    assert_eq!(unlabeled_a11y["name"], "From Alpha to Beta");
    let labeled_a11y = find_a11y(&tree, &e_labeled_key).expect("labeled edge focus stop");
    assert_eq!(labeled_a11y["role"], "button");
    assert_eq!(labeled_a11y["name"], "Routes");
    assert_eq!(count_a11y_buttons_with_name(&tree, "Routes"), 1, "no duplicate stop");
    assert!(find_a11y(&tree, &e_locked_key).is_none(), "non-selectable edge stays unfocusable");

    // When `on_edge_label_press` is ALSO set, labeled edge keeps a single stop firing label press.
    rt.update(|s, _| s.with_label_press = true);
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    assert_eq!(count_a11y_buttons_with_name(&tree, "Routes"), 1, "no duplicate with label press");
    assert!(find_a11y(&tree, &e_unlabeled_key).is_some());
    rt.update(|_, tx| tx.focus(e_labeled_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.label_presses, vec![GraphEdgeId::from("e_labeled")]);
    assert!(rt.state.graph.is_edge_selected(&"e_labeled".into()));

    // Pressing Delete on a focused non-selectable interactive edge label must consume the key
    // without bubbling to the canvas to delete an unrelated selected node.
    let locked_lbl_key = edge_label_el_key("fe", &"e_locked_lbl".into());
    rt.update(|s, tx| {
        s.graph.select_node(&"a".into(), false);
        tx.focus(locked_lbl_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.node(&"a".into()).is_some(), "selected node must survive locked edge Delete");
    assert!(rt.state.graph.edge(&"e_locked_lbl".into()).is_some(), "locked edge must survive Delete");

    // Turn off `on_edge_label_press`; Enter selects unlabeled edge and Delete removes it.
    rt.update(|s, tx| {
        s.with_label_press = false;
        tx.focus(e_unlabeled_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_edge_selected(&"e_unlabeled".into()));

    rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.edge(&"e_unlabeled".into()).is_none());
    assert!(rt.state.changes.iter().any(|c| matches!(
        c,
        NodeGraphChange::RemoveEdges { ids } if ids == &vec![GraphEdgeId::from("e_unlabeled")]
    )));

    // Space selects labeled edge and Backspace removes it.
    rt.update(|_, tx| tx.focus(e_labeled_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text(" ".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_edge_selected(&"e_labeled".into()));

    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.edge(&"e_labeled".into()).is_none());
}

#[test]
fn focusable_edges_stay_reachable_offscreen_and_delete_never_removes_unrelated_nodes() {
    struct App {
        graph: NodeGraphState,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(800.0, 600.0).child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("feo")
                .focusable_edges(true)
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(basic_node("near_a", "Near A", [-220.0, -40.0]));
    graph.add_node(basic_node("near_b", "Near B", [80.0, -40.0]));
    graph.add_edge(GraphEdge::new(
        "e_near",
        PortEndpoint::new("near_a", "out"),
        PortEndpoint::new("near_b", "in"),
    ));
    // Distant off-screen nodes and edge well beyond viewport overscan.
    graph.add_node(basic_node("far_a", "Far A", [2600.0, 2000.0]));
    graph.add_node(basic_node("far_b", "Far B", [3000.0, 2000.0]));
    graph.add_edge(GraphEdge::new(
        "e_far",
        PortEndpoint::new("far_a", "out"),
        PortEndpoint::new("far_b", "in"),
    ));

    let mut rt = Runtime::new(App { graph }, view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Off-screen selectable edge is reachable in `accessibility_json` without panning first.
    let far_edge_key = edge_el_key("feo", &"e_far".into());
    let tree = rt.accessibility_json();
    let far_a11y = find_a11y(&tree, &far_edge_key).expect("off-screen focusable edge stop");
    assert_eq!(far_a11y["role"], "button");
    assert_eq!(far_a11y["name"], "From Far A to Far B");

    // 2. Select `near_a`, focus unselected `e_near`, press Delete: removes ONLY `e_near` and
    // NEVER deletes the unrelated selected node `near_a`!
    let near_edge_key = edge_el_key("feo", &"e_near".into());
    rt.update(|s, tx| {
        s.graph.select_node(&"near_a".into(), false);
        tx.focus(near_edge_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"near_a".into()));
    assert!(!rt.state.graph.is_edge_selected(&"e_near".into()));

    rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.edge(&"e_near".into()).is_none(), "focused edge should be deleted");
    assert!(
        rt.state.graph.node(&"near_a".into()).is_some(),
        "unrelated selected node must NOT be deleted when pressing Delete on a focused edge"
    );

    // 3. Focusing off-screen `e_far` reveals it, Enter selects it, and Delete removes it.
    rt.update(|_, tx| tx.focus(far_edge_key.clone(), true));
    rt.frame(1.0 / 60.0);
    let mid_w = rt
        .state
        .graph
        .resolve_edge_midpoint(rt.state.graph.edge(&"e_far".into()).unwrap())
        .unwrap();
    let mid_s = rt.state.graph.world_to_screen(mid_w);
    assert!(mid_s[0] >= 0.0 && mid_s[0] <= 800.0 && mid_s[1] >= 0.0 && mid_s[1] <= 600.0);

    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_edge_selected(&"e_far".into()));

    rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.edge(&"e_far".into()).is_none());
}
