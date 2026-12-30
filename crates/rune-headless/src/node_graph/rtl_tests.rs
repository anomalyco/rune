use rune::{Cx, Direction, El, Env, Runtime, col, el, row};

use super::*;

fn close_rect(a: [f32; 4], b: [f32; 4]) -> bool {
    a.iter().zip(b.iter()).all(|(x, y)| (x - y).abs() < 1e-2)
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

struct RtlApp {
    graph: NodeGraphState,
    dir: Direction,
}

fn rtl_view(s: &RtlApp, _: &mut Cx<RtlApp>) -> El {
    let graph = NodeGraph::new(|a: &mut RtlApp| &mut a.graph)
        .key("rg")
        .focusable_edges(true)
        .node_view(|node, _| {
            let id = node.id.as_str();
            row()
                .w_full()
                .h_full()
                .child(el().key(format!("{id}:first")).size(24.0, 16.0))
                .child(el().key(format!("{id}:second")).size(24.0, 16.0))
        })
        .build(&s.graph, [800.0, 600.0]);
    col().size(800.0, 600.0).dir(s.dir).child(graph)
}

fn make_graph() -> NodeGraphState {
    let mut g = NodeGraphState::new();
    g.add_node(
        GraphNode::new("a", "A", [-260.0, -40.0])
            .size(120.0, 64.0)
            .port(PortSpec::input("in", "In"))
            .port(PortSpec::output("out", "Out")),
    );
    g.add_node(
        GraphNode::new("b", "B", [-40.0, -40.0])
            .size(120.0, 64.0)
            .port(PortSpec::input("in", "In"))
            .port(PortSpec::output("out", "Out")),
    );
    g.add_node(
        GraphNode::new("c", "C", [140.0, 60.0])
            .size(120.0, 64.0)
            .port(PortSpec::input("in", "In")),
    );
    g.add_edge(
        GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
            .label("wire"),
    );
    g.add_edge(GraphEdge::new("e2", PortEndpoint::new("b", "out"), PortEndpoint::new("c", "in")));
    g
}

fn mount(dir: Direction) -> Runtime<RtlApp> {
    let mut rt = Runtime::new(
        RtlApp { graph: make_graph(), dir },
        rtl_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Use an asymmetric pan and non-unit scale so mirroring cannot cancel out by symmetry.
    rt.update(|s, tx| {
        s.graph.camera_mut().pan_by([45.0, -20.0], tx);
        s.graph.camera_mut().zoom_at(1.25, [400.0, 300.0], tx);
    });
    rt.frame(1.0 / 60.0);
    rt
}

#[test]
fn rtl_keeps_layers_nodes_ports_and_edge_overlays_unmirrored_while_content_inherits_rtl() {
    let ltr = mount(Direction::Ltr);
    let mut rtl = mount(Direction::Rtl);

    let keys = [
        "rg:grid".to_string(),
        "rg:edges".to_string(),
        "rg:world".to_string(),
        "rg:overlay".to_string(),
        node_el_key("rg", &"a".into()),
        node_el_key("rg", &"b".into()),
        node_el_key("rg", &"c".into()),
        port_el_key("rg", &"a".into(), &"in".into()),
        port_el_key("rg", &"a".into(), &"out".into()),
        port_el_key("rg", &"b".into(), &"in".into()),
        edge_label_el_key("rg", &"e1".into()),
        edge_el_key("rg", &"e2".into()),
    ];
    for key in &keys {
        let lr = rect_of(&ltr, key);
        let rr = rect_of(&rtl, key);
        assert!(close_rect(lr, rr), "key {key} shifted under RTL: ltr={lr:?} rtl={rr:?}");
    }

    // Node content subtrees still inherit Direction::Rtl.
    let ltr_first = rect_of(&ltr, "a:first");
    let ltr_second = rect_of(&ltr, "a:second");
    assert!(ltr_first[0] < ltr_second[0], "expected LTR row order: {ltr_first:?} {ltr_second:?}");
    let rtl_first = rect_of(&rtl, "a:first");
    let rtl_second = rect_of(&rtl, "a:second");
    assert!(rtl_first[0] > rtl_second[0], "expected RTL row order: {rtl_first:?} {rtl_second:?}");

    // Pointer hit-testing aligns with physical world_to_screen coordinates under RTL.
    let a_center = rtl.state.graph.world_to_screen([-200.0, -8.0]);
    rtl.pointer_down(a_center[0], a_center[1]);
    rtl.frame(1.0 / 60.0);
    rtl.pointer_up(a_center[0], a_center[1]);
    rtl.frame(1.0 / 60.0);
    assert!(rtl.state.graph.is_node_selected(&"a".into()));
}
