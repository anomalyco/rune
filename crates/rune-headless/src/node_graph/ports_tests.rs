use rune::shape::Op;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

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

fn has_element<S: 'static>(rt: &Runtime<S>, key: &str) -> bool {
    rt.elements().iter().any(|e| e.key.as_deref() == Some(key))
}

fn has_a11y_state(v: &rune::rune_json::Value, state: &str) -> bool {
    v["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn basic_node(id: &str, title: &str, pos: [f32; 2]) -> GraphNode {
    GraphNode::new(id, title, pos)
        .size(160.0, 80.0)
        .port(PortSpec::input("in", "In").side(PortSide::Left).offset(0.5))
        .port(PortSpec::output("out", "Out").side(PortSide::Right).offset(0.5))
}

fn marker_tip(graph: &NodeGraphState) -> [f32; 2] {
    graph
        .edges_shape()
        .get()
        .ops
        .iter()
        .find_map(|op| match op {
            Op::Fill { points, .. } if points.len() == 3 => Some(points[1]),
            _ => None,
        })
        .expect("expected filled triangle edge marker")
}

#[test]
fn read_only_ports_are_passive_and_hidden_from_a11y_and_tab_order() {
    struct App {
        graph: NodeGraphState,
        read_only: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let g = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("ro")
            .read_only(s.read_only)
            .build(&s.graph, [800.0, 600.0]);
        col().size(800.0, 600.0).child(g)
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(basic_node("a", "Alpha", [-240.0, -40.0]));
    graph.add_node(basic_node("b", "Beta", [80.0, -40.0]));

    let mut rt = Runtime::new(
        App { graph, read_only: false },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let a_key = node_el_key("ro", &"a".into());
    let b_key = node_el_key("ro", &"b".into());
    let a_in = port_el_key("ro", &"a".into(), &"in".into());
    let a_out = port_el_key("ro", &"a".into(), &"out".into());

    // Editable: ports are mounted, exposed as buttons, and in the Tab order.
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, &a_in).unwrap()["role"], "button");
    assert_eq!(find_a11y(&tree, &a_out).unwrap()["role"], "button");

    // Read-only: port visuals remain mounted, but are inert and omitted from a11y and Tab order.
    rt.update(|s, tx| {
        s.read_only = true;
        tx.focus(a_key.clone(), true);
    });
    rt.frame(1.0 / 60.0);

    assert!(has_element(&rt, &a_in), "read-only port visual stays mounted");
    assert!(has_element(&rt, &a_out), "read-only port visual stays mounted");
    let ro_tree = rt.accessibility_json();
    assert!(find_a11y(&ro_tree, &a_in).is_none(), "read-only port must be a11y_hidden");
    assert!(find_a11y(&ro_tree, &a_out).is_none(), "read-only port must be a11y_hidden");

    // Pressing Tab from node A skips its ports and moves straight to node B.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let after_tab = rt.accessibility_json();
    let b_a11y = find_a11y(&after_tab, &b_key).expect("node B in a11y tree");
    assert!(has_a11y_state(b_a11y, "focused"), "expected Tab to focus node B, got {b_a11y}");

    // Dragging on a read-only port must not start a connection.
    let port_pt = rt.state.graph.world_to_screen(
        rt.state.graph.port_world_position(&PortEndpoint::new("a", "out")).unwrap(),
    );
    rt.pointer_down(port_pt[0], port_pt[1]);
    rt.pointer_move(port_pt[0] + 40.0, port_pt[1]);
    rt.frame(1.0 / 60.0);
    assert!(!matches!(rt.state.graph.phase(), NodeGraphPhase::Connecting { .. }));
    rt.pointer_up(port_pt[0] + 40.0, port_pt[1]);
}

#[test]
fn show_ports_false_hides_port_elements_and_trims_edge_markers_flush() {
    struct App {
        graph: NodeGraphState,
        show_ports: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let g = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("sp")
            .port_radius(8.0)
            .show_ports(s.show_ports)
            .build(&s.graph, [800.0, 600.0]);
        col().size(800.0, 600.0).child(g)
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(basic_node("a", "Alpha", [-240.0, -40.0]));
    graph.add_node(basic_node("b", "Beta", [80.0, -40.0]));
    graph.add_edge(
        GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
            .style(EdgeStyle::Straight),
    );
    graph.set_default_edge_markers(EdgeMarkers::directed());

    let mut rt = Runtime::new(
        App { graph, show_ports: true },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let a_out = port_el_key("sp", &"a".into(), &"out".into());
    let b_in = port_el_key("sp", &"b".into(), &"in".into());
    assert!(has_element(&rt, &a_out));
    assert!(has_element(&rt, &b_in));
    let expected_inset = rt.state.graph.world_to_screen([80.0 - 8.0, 0.0]);
    assert!(close2(marker_tip(&rt.state.graph), expected_inset));

    // Hiding ports removes port elements and trims the marker tip flush at x = 80.0.
    rt.update(|s, _| s.show_ports = false);
    rt.frame(1.0 / 60.0);
    assert!(!has_element(&rt, &a_out));
    assert!(!has_element(&rt, &b_in));
    assert!(find_a11y(&rt.accessibility_json(), &a_out).is_none());
    let expected_flush = rt.state.graph.world_to_screen([80.0, 0.0]);
    assert!(
        close2(marker_tip(&rt.state.graph), expected_flush),
        "tip={:?} expected={expected_flush:?}",
        marker_tip(&rt.state.graph)
    );

    // Explicit marker inset still overrides the 0.0 default when ports are hidden.
    rt.update(|s, _| {
        s.graph.set_edge_markers(
            "e1",
            EdgeMarkers::none().with_end(EdgeMarker::filled_triangle().with_inset(4.0)),
        );
    });
    rt.frame(1.0 / 60.0);
    let expected_explicit = rt.state.graph.world_to_screen([76.0, 0.0]);
    assert!(close2(marker_tip(&rt.state.graph), expected_explicit));

    // Toggling back restores port elements and port_radius trimming.
    rt.update(|s, _| {
        s.graph.clear_edge_markers(&"e1".into());
        s.show_ports = true;
    });
    rt.frame(1.0 / 60.0);
    assert!(has_element(&rt, &a_out));
    assert!(close2(marker_tip(&rt.state.graph), expected_inset));
}
