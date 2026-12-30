//! Tests for [`NodeGraphLabel`], [`NodeGraphLabelsFn`], read-only ARIA descriptions, and
//! localized live-region announcements.

use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, el};

use super::{
    ArrowKeys, ConnectionError, ErasedNodeGraph, GraphEdge, GraphNode, NodeGraph, NodeGraphLabel,
    NodeGraphLabelsFn, NodeGraphState, PortDirection, PortEndpoint, PortSpec, WheelMode,
    default_node_graph_label, edge_el_key, edge_label_el_key, node_el_key, port_el_key,
    resolve_node_graph_label,
};
use crate::pin_lens;

fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(rune::a11y::Live::Polite))
                .then(|| n.label().map(|s| s.trim_end_matches('\u{200b}').to_owned()))
                .flatten()
        })
        .collect()
}

fn key_ev(key: Key, mods: Mods) -> KeyEvent {
    KeyEvent { key, mods }
}

#[test]
fn default_labels_cover_editable_read_only_and_blank_fallback() {
    assert_eq!(default_node_graph_label(NodeGraphLabel::CanvasRoleDescription), "node graph");
    assert_eq!(default_node_graph_label(NodeGraphLabel::CanvasLabel), "Node graph");
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::CanvasDescription {
            nodes: 2,
            edges: 1,
            wheel_mode: WheelMode::Pan,
            read_only: false,
        }),
        "2 nodes, 1 edges. Drag to pan, Shift+drag to box select, Ctrl/Cmd+scroll to zoom, Delete to remove selection."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::CanvasDescription {
            nodes: 2,
            edges: 1,
            wheel_mode: WheelMode::Pan,
            read_only: true,
        }),
        "2 nodes, 1 edges. Drag to pan, Shift+drag to box select, Ctrl/Cmd+scroll to zoom."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::CanvasDescription {
            nodes: 3,
            edges: 4,
            wheel_mode: WheelMode::Zoom,
            read_only: false,
        }),
        "3 nodes, 4 edges. Drag to pan, Shift+drag to box select, Scroll to zoom, Shift/Ctrl/Cmd+scroll to pan, Delete to remove selection."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::CanvasDescription {
            nodes: 3,
            edges: 4,
            wheel_mode: WheelMode::Zoom,
            read_only: true,
        }),
        "3 nodes, 4 edges. Drag to pan, Shift+drag to box select, Scroll to zoom, Shift/Ctrl/Cmd+scroll to pan."
    );

    assert_eq!(default_node_graph_label(NodeGraphLabel::NodeRoleDescription), "graph node");
    assert_eq!(default_node_graph_label(NodeGraphLabel::GroupRoleDescription), "node group");
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::NodeDescription {
            ports: 2,
            selected: false,
            arrow_keys: ArrowKeys::Nudge,
            read_only: false,
        }),
        "2 ports. Use arrow keys to move, brackets to switch nodes."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::NodeDescription {
            ports: 2,
            selected: true,
            arrow_keys: ArrowKeys::Focus,
            read_only: false,
        }),
        "2 ports, selected. Use arrow keys or brackets to switch nodes, Alt+arrow keys to move."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::NodeDescription {
            ports: 2,
            selected: false,
            arrow_keys: ArrowKeys::Nudge,
            read_only: true,
        }),
        "2 ports. Use brackets to switch nodes."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::NodeDescription {
            ports: 2,
            selected: true,
            arrow_keys: ArrowKeys::Focus,
            read_only: true,
        }),
        "2 ports, selected. Use arrow keys or brackets to switch nodes."
    );

    assert_eq!(default_node_graph_label(NodeGraphLabel::PortRoleDescription), "connection port");
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::PortLabel {
            label: "Signal",
            direction: PortDirection::Output,
        }),
        "Signal output port"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::PortLabel {
            label: "Value",
            direction: PortDirection::Input,
        }),
        "Value input port"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::PortDescription {
            node_title: "Source",
            data_type: Some("f32"),
            keyboard_target: false,
            read_only: false,
        }),
        "On node Source, type f32. Drag or press Enter to connect."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::PortDescription {
            node_title: "Sink",
            data_type: None,
            keyboard_target: true,
            read_only: false,
        }),
        "On node Sink. Press Enter or Space to complete connection."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::PortDescription {
            node_title: "Source",
            data_type: Some("f32"),
            keyboard_target: true,
            read_only: true,
        }),
        "On node Source, type f32."
    );

    assert_eq!(default_node_graph_label(NodeGraphLabel::EdgeRoleDescription), "connection");
    assert_eq!(default_node_graph_label(NodeGraphLabel::EdgeLabelRoleDescription), "edge label");
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::EdgeLabel { from: "A", to: "B" }),
        "From A to B"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::EdgeDescription { read_only: false }),
        "Press Enter or Space to select, Delete to remove."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::EdgeDescription { read_only: true }),
        "Press Enter or Space to select."
    );

    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceNodeFocused { title: "Source" }),
        "Node Source"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceEdgeSelected { label: "From A to B" }),
        "Selected From A to B"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceSelectedAll { count: 4 }),
        "Selected 4 items"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceSelectionCleared),
        "Cleared selection"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceSelectionDeleted),
        "Deleted selection"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceInteractionCancelled),
        "Cancelled graph interaction"
    );
    assert_eq!(default_node_graph_label(NodeGraphLabel::AnnounceConnectedPorts), "Connected ports");
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceConnectionStarted { port_label: "Out" }),
        "Started connection from Out. Focus a target port and press Enter, or Escape to cancel."
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceConnectionCancelled),
        "Cancelled connection"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceConnectionRejected),
        "Connection rejected"
    );
    assert_eq!(
        default_node_graph_label(NodeGraphLabel::AnnounceConnectionError {
            error: &ConnectionError::SelfLoop,
        }),
        "Cannot connect: cannot connect a node to itself"
    );

    let custom: NodeGraphLabelsFn = Rc::new(|l| match l {
        NodeGraphLabel::CanvasLabel => Some("Graphe".into()),
        NodeGraphLabel::NodeRoleDescription => Some("   ".into()),
        NodeGraphLabel::PortRoleDescription => Some(String::new()),
        _ => None,
    });
    assert_eq!(resolve_node_graph_label(Some(&custom), NodeGraphLabel::CanvasLabel), "Graphe");
    assert_eq!(
        resolve_node_graph_label(Some(&custom), NodeGraphLabel::NodeRoleDescription),
        "graph node"
    );
    assert_eq!(
        resolve_node_graph_label(Some(&custom), NodeGraphLabel::PortRoleDescription),
        "connection port"
    );
}

#[test]
fn read_only_mode_omits_editing_hints_from_default_a11y_descriptions() {
    struct App {
        graph: NodeGraphState,
        read_only: bool,
        arrow_keys: ArrowKeys,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        el().w_full().h_full().child(
            NodeGraph::new(|a: &mut App| &mut a.graph)
                .key("ro")
                .read_only(s.read_only)
                .arrow_keys(s.arrow_keys)
                .focusable_edges(true)
                .build(&s.graph, [800.0, 500.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("a", "Alpha", [-160.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::output("out", "Out").data_type("f32")),
    );
    graph.add_node(
        GraphNode::new("b", "Beta", [120.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::input("in", "In").data_type("f32")),
    );
    graph.add_edge(GraphEdge::new(
        "e1",
        PortEndpoint::new("a", "out"),
        PortEndpoint::new("b", "in"),
    ));

    let mut rt = Runtime::new(
        App { graph, read_only: false, arrow_keys: ArrowKeys::Nudge },
        view,
        (800.0, 500.0),
        Env::default(),
    );
    rt.frame(0.0);

    // Editable mode preserves existing default descriptions.
    let tree = rt.accessibility_json();
    let canvas_desc = find_a11y(&tree, "ro").unwrap()["description"].as_str().unwrap();
    assert!(canvas_desc.contains("Delete to remove selection."), "got: {canvas_desc}");
    let node_desc =
        find_a11y(&tree, &node_el_key("ro", &"a".into())).unwrap()["description"].as_str().unwrap();
    assert!(node_desc.contains("Use arrow keys to move"), "got: {node_desc}");
    let port_desc = find_a11y(&tree, &port_el_key("ro", &"a".into(), &"out".into())).unwrap()
        ["description"]
        .as_str()
        .unwrap();
    assert!(port_desc.contains("Drag or press Enter to connect."), "got: {port_desc}");
    let edge_desc =
        find_a11y(&tree, &edge_el_key("ro", &"e1".into())).unwrap()["description"].as_str().unwrap();
    assert_eq!(edge_desc, "Press Enter or Space to select, Delete to remove.");

    // Read-only mode omits moving, connecting, and deleting hints.
    rt.update(|s, _| s.read_only = true);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let canvas_desc = find_a11y(&tree, "ro").unwrap()["description"].as_str().unwrap();
    assert!(!canvas_desc.contains("Delete"), "got: {canvas_desc}");
    assert!(canvas_desc.ends_with("Ctrl/Cmd+scroll to zoom."), "got: {canvas_desc}");
    let node_desc =
        find_a11y(&tree, &node_el_key("ro", &"a".into())).unwrap()["description"].as_str().unwrap();
    assert!(!node_desc.contains("move"), "got: {node_desc}");
    assert_eq!(node_desc, "1 ports. Use brackets to switch nodes.");
    let port_desc = find_a11y(&tree, &port_el_key("ro", &"a".into(), &"out".into())).unwrap()
        ["description"]
        .as_str()
        .unwrap();
    assert!(!port_desc.contains("connect"), "got: {port_desc}");
    assert_eq!(port_desc, "On node Alpha, type f32.");
    let edge_desc =
        find_a11y(&tree, &edge_el_key("ro", &"e1".into())).unwrap()["description"].as_str().unwrap();
    assert!(!edge_desc.contains("Delete"), "got: {edge_desc}");
    assert_eq!(edge_desc, "Press Enter or Space to select.");

    // Read-only + ArrowKeys::Focus keeps arrow-key node switching but omits Alt+arrow moving.
    rt.update(|s, _| s.arrow_keys = ArrowKeys::Focus);
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    let node_desc =
        find_a11y(&tree, &node_el_key("ro", &"a".into())).unwrap()["description"].as_str().unwrap();
    assert_eq!(node_desc, "1 ports. Use arrow keys or brackets to switch nodes.");
}

fn fr_labels() -> NodeGraphLabelsFn {
    Rc::new(|label: NodeGraphLabel<'_>| match label {
        NodeGraphLabel::CanvasRoleDescription => Some("graphe".into()),
        NodeGraphLabel::CanvasLabel => Some("Graphe de nœuds".into()),
        NodeGraphLabel::CanvasDescription { nodes, edges, read_only, .. } => Some(format!(
            "FR:{nodes}n/{edges}e:ro={read_only}"
        )),
        NodeGraphLabel::NodeRoleDescription => Some("nœud".into()),
        NodeGraphLabel::GroupRoleDescription => Some("groupe".into()),
        NodeGraphLabel::NodeDescription { ports, selected, read_only, .. } => Some(format!(
            "FR:ports={ports}:sel={selected}:ro={read_only}"
        )),
        NodeGraphLabel::PortRoleDescription => Some("port".into()),
        NodeGraphLabel::PortLabel { label, direction } => Some(format!("FR:{label}:{direction:?}")),
        NodeGraphLabel::PortDescription { node_title, data_type, keyboard_target, read_only } => {
            Some(format!(
                "FR:on={node_title}:t={}:kbd={keyboard_target}:ro={read_only}",
                data_type.unwrap_or("-")
            ))
        }
        NodeGraphLabel::EdgeRoleDescription => Some("lien".into()),
        NodeGraphLabel::EdgeLabelRoleDescription => Some("etiquette".into()),
        NodeGraphLabel::EdgeLabel { from, to } => Some(format!("FR:{from}->{to}")),
        NodeGraphLabel::EdgeDescription { read_only } => Some(format!("FR:edge:ro={read_only}")),
        NodeGraphLabel::AnnounceNodeFocused { title } => Some(format!("FR:focus:{title}")),
        NodeGraphLabel::AnnounceEdgeSelected { label } => Some(format!("FR:edge-sel:{label}")),
        NodeGraphLabel::AnnounceSelectedAll { count } => Some(format!("FR:all:{count}")),
        NodeGraphLabel::AnnounceSelectionCleared => Some("FR:cleared".into()),
        NodeGraphLabel::AnnounceSelectionDeleted => Some("FR:deleted".into()),
        NodeGraphLabel::AnnounceInteractionCancelled => Some("FR:cancelled-op".into()),
        NodeGraphLabel::AnnounceConnectedPorts => Some("FR:connected".into()),
        NodeGraphLabel::AnnounceConnectionStarted { port_label } => {
            Some(format!("FR:start:{port_label}"))
        }
        NodeGraphLabel::AnnounceConnectionCancelled => Some("FR:cancel-conn".into()),
        NodeGraphLabel::AnnounceConnectionRejected => Some("FR:rejected".into()),
        NodeGraphLabel::AnnounceConnectionError { error } => Some(format!("FR:err:{error:?}")),
    })
}

#[test]
fn custom_labels_localize_all_a11y_attributes_and_live_announcements() {
    struct App {
        graph: NodeGraphState,
        reject_connections: bool,
        explicit_label: Option<&'static str>,
        labels: Option<NodeGraphLabelsFn>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut g = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("loc")
            .focusable_edges(true)
            .labels_rc(s.labels.clone())
            .connection_validator(|a, _| !a.reject_connections);
        if let Some(l) = s.explicit_label {
            g = g.label(l);
        }
        el().w_full().h_full().child(g.build(&s.graph, [800.0, 500.0]))
    }

    let mut graph = NodeGraphState::new();
    graph.add_group(GraphNode::group("grp", "Stage", [-220.0, -90.0]).size(240.0, 150.0));
    graph.add_node(
        GraphNode::new("a", "Alpha", [-180.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::output("out", "Out").data_type("f32"))
            .port(PortSpec::input("in", "InA").data_type("f32")),
    );
    graph.reparent_node(&"a".into(), Some("grp".into()));
    graph.add_node(
        GraphNode::new("b", "Beta", [120.0, -40.0])
            .size(160.0, 80.0)
            .port(PortSpec::input("in", "InB").data_type("f32"))
            .port(PortSpec::output("out2", "OutB").data_type("f32")),
    );
    graph.add_edge(GraphEdge::new(
        "e1",
        PortEndpoint::new("a", "out"),
        PortEndpoint::new("b", "in"),
    ));

    let mut rt = Runtime::new(
        App {
            graph,
            reject_connections: false,
            explicit_label: None,
            labels: Some(fr_labels()),
        },
        view,
        (800.0, 500.0),
        Env::default(),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let canvas = find_a11y(&tree, "loc").expect("canvas");
    assert_eq!(canvas["name"], "Graphe de nœuds");
    assert_eq!(canvas["roleDescription"], "graphe");
    assert_eq!(canvas["description"], "FR:3n/1e:ro=false");

    let grp = find_a11y(&tree, &node_el_key("loc", &"grp".into())).expect("group");
    assert_eq!(grp["roleDescription"], "groupe");

    let node_a = find_a11y(&tree, &node_el_key("loc", &"a".into())).expect("node a");
    assert_eq!(node_a["roleDescription"], "nœud");
    assert_eq!(node_a["description"], "FR:ports=2:sel=false:ro=false");

    let port_out =
        find_a11y(&tree, &port_el_key("loc", &"a".into(), &"out".into())).expect("port out");
    assert_eq!(port_out["roleDescription"], "port");
    assert_eq!(port_out["name"], "FR:Out:Output");
    assert_eq!(port_out["description"], "FR:on=Alpha:t=f32:kbd=false:ro=false");

    let edge_e1 = find_a11y(&tree, &edge_el_key("loc", &"e1".into())).expect("edge e1");
    assert_eq!(edge_e1["roleDescription"], "lien");
    assert_eq!(edge_e1["name"], "FR:Alpha->Beta");
    assert_eq!(edge_e1["description"], "FR:edge:ro=false");

    // Explicit `.label(...)` takes precedence over `NodeGraphLabel::CanvasLabel`.
    rt.update(|s, _| s.explicit_label = Some("Workflow"));
    rt.frame(0.0);
    assert_eq!(find_a11y(&rt.accessibility_json(), "loc").unwrap()["name"], "Workflow");

    // 1. Cycle node (`]`) -> AnnounceNodeFocused.
    rt.update(|_, tx| tx.focus("loc", true));
    rt.frame(0.0);
    rt.key(key_ev(Key::Text("]".into()), Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:focus:Stage"));

    // 2. Select all (`Command('a')`) -> AnnounceSelectedAll.
    rt.key(key_ev(Key::Command('a'), Mods::default()));
    rt.frame(0.0);
    let msgs = polite_announcements(&rt);
    assert!(msgs.iter().any(|m| m == "FR:all:4"), "got {msgs:?}");

    // 3. Escape while idle -> AnnounceSelectionCleared.
    rt.key(key_ev(Key::Escape, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:cleared"));

    // 4. Press focusable edge stop -> AnnounceEdgeSelected.
    let e1_key = edge_el_key("loc", &"e1".into());
    rt.update(|_, tx| tx.focus(e1_key.clone(), true));
    rt.frame(0.0);
    rt.key(key_ev(Key::Enter, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:edge-sel:FR:Alpha->Beta"));

    // 5. Delete focused edge -> AnnounceSelectionDeleted.
    rt.key(key_ev(Key::Delete, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:deleted"));

    // 6. Keyboard port connect: start -> cancel on same port.
    let out_key = port_el_key("loc", &"a".into(), &"out".into());
    rt.update(|_, tx| tx.focus(out_key.clone(), true));
    rt.frame(0.0);
    rt.key(key_ev(Key::Enter, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:start:Out"));
    rt.key(key_ev(Key::Enter, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:cancel-conn"));

    // 7. Start connection and cancel via Escape -> AnnounceInteractionCancelled.
    rt.key(key_ev(Key::Enter, Mods::default()));
    rt.frame(0.0);
    rt.key(key_ev(Key::Escape, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:cancelled-op"));

    // 8. Validation error (self-loop on node `a`) -> AnnounceConnectionError with typed error.
    rt.key(key_ev(Key::Enter, Mods::default()));
    rt.frame(0.0);
    let a_in_key = port_el_key("loc", &"a".into(), &"in".into());
    rt.update(|_, tx| tx.focus(a_in_key.clone(), true));
    rt.frame(0.0);
    rt.key(key_ev(Key::Enter, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:err:SelfLoop"));

    // 9. Custom validator rejection -> AnnounceConnectionRejected.
    rt.update(|s, _| s.reject_connections = true);
    let b_in_key = port_el_key("loc", &"b".into(), &"in".into());
    rt.update(|_, tx| tx.focus(b_in_key.clone(), true));
    rt.frame(0.0);
    rt.key(key_ev(Key::Enter, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:rejected"));

    // 10. Valid keyboard connection -> AnnounceConnectedPorts.
    rt.update(|s, _| s.reject_connections = false);
    rt.frame(0.0);
    rt.key(key_ev(Key::Enter, Mods::default()));
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:connected"));

    // 11. Pointer drag connection -> AnnounceConnectedPorts.
    let from_pos = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("b", "out2")).unwrap());
    let to_pos = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("a", "in")).unwrap());
    // Allow cycles so b:out2 -> a:in succeeds when dragging.
    rt.update(|s, _| s.graph.set_allow_cycles(true));
    rt.frame(0.0);
    rt.pointer_down(from_pos[0], from_pos[1]);
    rt.pointer_move(to_pos[0], to_pos[1]);
    rt.pointer_up(to_pos[0], to_pos[1]);
    rt.frame(0.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "FR:connected"));
}

#[test]
fn erased_node_graph_labels_and_edge_label_role_description() {
    struct App {
        graph: NodeGraphState,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let lens = Rc::new(pin_lens(|state| &mut state.downcast::<App>().graph));
        el().w_full().h_full().child(
            ErasedNodeGraph::new(lens)
                .key("er")
                .on_edge_label_press_handler(Rc::new(|_, _, _| {}))
                .labels(|l| match l {
                    NodeGraphLabel::CanvasLabel => Some("ER:Canvas".into()),
                    NodeGraphLabel::EdgeLabelRoleDescription => Some("ER:EdgePill".into()),
                    _ => None,
                })
                .build(&s.graph, [600.0, 400.0]),
        )
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(
        GraphNode::new("a", "A", [-120.0, -40.0])
            .size(120.0, 60.0)
            .port(PortSpec::output("out", "Out")),
    );
    graph.add_node(
        GraphNode::new("b", "B", [120.0, -40.0])
            .size(120.0, 60.0)
            .port(PortSpec::input("in", "In")),
    );
    graph.add_edge(
        GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
            .label("Wire"),
    );

    let mut rt = Runtime::new(App { graph }, view, (600.0, 400.0), Env::default());
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "er").unwrap()["name"], "ER:Canvas");
    let pill = find_a11y(&tree, &edge_label_el_key("er", &"e1".into())).expect("edge label pill");
    assert_eq!(pill["name"], "Wire");
    assert_eq!(pill["roleDescription"], "ER:EdgePill");
}
