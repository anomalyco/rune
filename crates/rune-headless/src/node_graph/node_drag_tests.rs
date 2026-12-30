use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el};

use super::*;

fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
    (a[0] - b[0]).abs() < 1e-2 && (a[1] - b[1]).abs() < 1e-2
}

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_a11y_state(v: &rune::rune_json::Value, state: &str) -> bool {
    v["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

struct PanApp {
    graph: NodeGraphState,
    read_only: bool,
    activated: Vec<GraphNodeId>,
    inner_presses: usize,
}

fn pan_view(s: &PanApp, _: &mut Cx<PanApp>) -> El {
    let g = NodeGraph::new(|a: &mut PanApp| &mut a.graph)
        .key("pan")
        .read_only(s.read_only)
        .node_view(|node, _| {
            let mut body = el().size(node.size[0], node.size[1]);
            if node.id.as_str() == "a" {
                body = body.child(
                    el().key("inner-btn")
                        .absolute(8.0, 8.0)
                        .size(40.0, 24.0)
                        .role("button")
                        .label("Action")
                        .on_press(|a: &mut PanApp| a.inner_presses += 1),
                );
            }
            body
        })
        .on_node_activate(|a, id, _| a.activated.push(id))
        .build(&s.graph, [800.0, 600.0]);
    col().size(800.0, 600.0).child(g)
}

fn make_runtime(read_only: bool, node_draggable: bool) -> Runtime<PanApp> {
    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("a", "Alpha", [-100.0, -50.0])
            .size(200.0, 100.0)
            .draggable(node_draggable),
    );
    graph.add_node(GraphNode::new("b", "Beta", [200.0, -50.0]).size(160.0, 80.0));
    let mut rt = Runtime::new(
        PanApp { graph, read_only, activated: Vec::new(), inner_presses: 0 },
        pan_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn assert_pan_tap_activate_escape_and_child(read_only: bool, node_draggable: bool) {
    let mut rt = make_runtime(read_only, node_draggable);
    let a_id = GraphNodeId::from("a");
    let a_key = node_el_key("pan", &a_id);
    let start_pos = rt.state.graph.node(&a_id).unwrap().position;
    let start_pan = rt.state.graph.camera().resolved().1;

    // 1. Dragging a non-interactive area of node A pans the canvas without selecting or moving A.
    let center = rt.state.graph.world_to_screen([0.0, 0.0]);
    rt.pointer_down(center[0], center[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(center[0] + 60.0, center[1] - 30.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(center[0] + 60.0, center[1] - 30.0);
    rt.frame(1.0 / 60.0);

    let after_pan = rt.state.graph.camera().resolved().1;
    assert!(
        close2(after_pan, [start_pan[0] + 60.0, start_pan[1] - 30.0]),
        "expected pan delta (+60, -30), before={start_pan:?} after={after_pan:?}"
    );
    assert!(close2(rt.state.graph.node(&a_id).unwrap().position, start_pos));
    assert!(!rt.state.graph.is_node_selected(&a_id), "panning must not select the node");
    assert!(rt.state.activated.is_empty(), "panning must not activate the node");
    assert!(matches!(rt.state.graph.phase(), NodeGraphPhase::Idle));

    // 2. Escape cancels an in-progress pan, restores the camera, and does not select on pointer up.
    rt.frame(1.0);
    let before_esc = rt.state.graph.camera().resolved().1;
    let center = rt.state.graph.world_to_screen([0.0, 0.0]);
    rt.pointer_down(center[0], center[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(center[0] - 50.0, center[1] + 25.0);
    rt.frame(1.0 / 60.0);
    assert!(!close2(rt.state.graph.camera().resolved().1, before_esc));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.pointer_up(center[0] - 50.0, center[1] + 25.0);
    rt.frame(1.0 / 60.0);
    assert!(
        close2(rt.state.graph.camera().resolved().1, before_esc),
        "Escape must restore camera pan: got {:?}, expected {before_esc:?}",
        rt.state.graph.camera().resolved().1
    );
    assert!(!rt.state.graph.is_node_selected(&a_id), "cancelled pan must not select the node");
    assert!(matches!(rt.state.graph.phase(), NodeGraphPhase::Idle));

    // 3. Clickable `.on_press` child inside `node_view` receives taps without selecting or panning.
    rt.frame(1.0);
    let before_btn = rt.state.graph.camera().resolved().1;
    let btn_pt = rt.state.graph.world_to_screen([-100.0 + 28.0, -50.0 + 20.0]);
    rt.pointer_down(btn_pt[0], btn_pt[1]);
    rt.pointer_up(btn_pt[0], btn_pt[1]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.inner_presses, 1, "inner button must receive tap");
    assert!(!rt.state.graph.is_node_selected(&a_id), "inner button tap must not select node");
    assert!(close2(rt.state.graph.camera().resolved().1, before_btn));

    // 4. A tap without dragging still selects and focuses the node.
    rt.frame(1.0);
    let before_tap = rt.state.graph.camera().resolved().1;
    let center = rt.state.graph.world_to_screen([0.0, 0.0]);
    rt.pointer_down(center[0], center[1]);
    rt.pointer_up(center[0], center[1]);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&a_id), "tap must select node");
    assert!(close2(rt.state.graph.camera().resolved().1, before_tap));
    let tree = rt.accessibility_json();
    let a_a11y = find_a11y(&tree, &a_key).expect("node A in a11y tree");
    assert!(has_a11y_state(a_a11y, "focused"), "tap must focus node A, got {a_a11y}");
    assert!(rt.state.activated.is_empty());

    // 5. Double-click triggers `on_node_activate` without fitting the graph.
    rt.frame(1.0);
    let before_dbl_scale = rt.state.graph.scale();
    let before_dbl_pan = rt.state.graph.camera().resolved().1;
    let center = rt.state.graph.world_to_screen([0.0, 0.0]);
    rt.pointer_down(center[0], center[1]);
    rt.pointer_up(center[0], center[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(center[0], center[1]);
    rt.pointer_up(center[0], center[1]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.activated, vec![a_id]);
    assert!((rt.state.graph.scale() - before_dbl_scale).abs() < 1e-3);
    assert!(close2(rt.state.graph.camera().resolved().1, before_dbl_pan));
}

#[test]
fn dragging_read_only_node_pans_canvas_and_preserves_tap_activate_escape_and_child() {
    assert_pan_tap_activate_escape_and_child(true, true);
}

#[test]
fn dragging_non_draggable_node_in_editable_graph_pans_canvas() {
    assert_pan_tap_activate_escape_and_child(false, false);
}
