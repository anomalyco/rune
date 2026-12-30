use std::rc::Rc;

use rune::a11y::{Live, Role};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::labels::resolve_label;
use super::*;

fn node_with_ports(id: &str, title: &str, pos: [f32; 2]) -> GraphNode {
    GraphNode::new(id, title, pos)
        .size(160.0, 80.0)
        .port(PortSpec::input("in", "In").side(PortSide::Left).data_type("f32"))
        .port(PortSpec::output("out", "Out").side(PortSide::Right).data_type("f32"))
}

fn find_a11y_node<S: 'static>(rt: &Runtime<S>, role: Role, label: &str) -> (Option<String>, Option<String>) {
    let tree = rt.accessibility_tree();
    let (_, node) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.role() == role && n.label() == Some(label))
        .unwrap_or_else(|| panic!("missing {role:?} node labelled {label:?}"));
    (
        node.description().map(str::to_owned),
        node.role_description().map(str::to_owned),
    )
}

fn polite_announcements<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    rt.accessibility_tree()
        .nodes
        .into_iter()
        .filter_map(|(_, n)| {
            (n.live() == Some(Live::Polite))
                .then(|| n.label().map(|s| s.trim_end_matches('\u{200B}').to_owned()))
                .flatten()
        })
        .collect()
}

#[test]
fn default_english_descriptions_reflect_read_only_and_arrow_policy() {
    struct App {
        graph: NodeGraphState,
        read_only: bool,
        arrow_keys: ArrowKeys,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let g = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("ng")
            .read_only(s.read_only)
            .arrow_keys(s.arrow_keys)
            .focusable_edges(true)
            .build(&s.graph, [800.0, 600.0]);
        col().size(800.0, 600.0).child(g)
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(node_with_ports("a", "Alpha", [-200.0, -40.0]));
    graph.add_node(node_with_ports("b", "Beta", [100.0, -40.0]));
    graph.add_edge(GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in")));

    let mut rt = Runtime::new(
        App { graph, read_only: false, arrow_keys: ArrowKeys::Nudge },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (canvas_desc, canvas_role) = find_a11y_node(&rt, Role::Group, "Node graph");
    assert_eq!(canvas_role.as_deref(), Some("node graph"));
    assert!(canvas_desc.as_deref().unwrap().contains("Delete to remove selection."));

    let (node_desc, node_role) = find_a11y_node(&rt, Role::Group, "Alpha");
    assert_eq!(node_role.as_deref(), Some("graph node"));
    assert_eq!(
        node_desc.as_deref(),
        Some("2 ports. Use arrow keys to move, brackets to switch nodes.")
    );

    let (port_desc, port_role) = find_a11y_node(&rt, Role::Button, "Out output port");
    assert_eq!(port_role.as_deref(), Some("connection port"));
    assert_eq!(
        port_desc.as_deref(),
        Some("On node Alpha, type f32. Drag or press Enter to connect.")
    );

    let (edge_desc, edge_role) = find_a11y_node(&rt, Role::Button, "From Alpha to Beta");
    assert_eq!(edge_role.as_deref(), Some("connection"));
    assert_eq!(
        edge_desc.as_deref(),
        Some("Press Enter or Space to select, Delete to remove.")
    );

    // Switch to read-only: no editing hints (move, connect, delete) remain.
    rt.update(|s, _| s.read_only = true);
    rt.frame(1.0 / 60.0);

    let (ro_canvas, _) = find_a11y_node(&rt, Role::Group, "Node graph");
    let ro_canvas = ro_canvas.unwrap();
    assert!(!ro_canvas.contains("Delete"), "unexpected delete hint: {ro_canvas}");
    assert_eq!(
        ro_canvas,
        "2 nodes, 1 edges. Drag to pan, Shift+drag to box select, Ctrl/Cmd+scroll to zoom."
    );

    let (ro_node, _) = find_a11y_node(&rt, Role::Group, "Alpha");
    assert_eq!(ro_node.as_deref(), Some("2 ports. Use brackets to switch nodes."));

    let (ro_edge, _) = find_a11y_node(&rt, Role::Button, "From Alpha to Beta");
    assert_eq!(ro_edge.as_deref(), Some("Press Enter or Space to select."));

    let ro_port = resolve_label(
        None,
        NodeGraphLabel::PortDescription {
            node: "Alpha",
            data_type: Some("f32"),
            keyboard_target: false,
            read_only: true,
        },
    );
    assert_eq!(ro_port, "On node Alpha, type f32.");

    rt.update(|s, _| s.arrow_keys = ArrowKeys::Focus);
    rt.frame(1.0 / 60.0);
    let (ro_focus_node, _) = find_a11y_node(&rt, Role::Group, "Alpha");
    assert_eq!(
        ro_focus_node.as_deref(),
        Some("2 ports. Use arrow keys or brackets to switch nodes.")
    );
}

#[test]
fn custom_labels_localize_tree_and_live_announcements_and_fall_back_on_blank() {
    struct App {
        graph: NodeGraphState,
        labels: NodeGraphLabelsFn,
        explicit_label: Option<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut g = NodeGraph::new(|a: &mut App| &mut a.graph)
            .key("ng")
            .focusable_edges(true)
            .labels_rc(Some(s.labels.clone()));
        if let Some(lbl) = s.explicit_label {
            g = g.label(lbl);
        }
        col().size(800.0, 600.0).child(g.build(&s.graph, [800.0, 600.0]))
    }

    let labels: NodeGraphLabelsFn = Rc::new(|l| match l {
        NodeGraphLabel::Canvas => Some("Graphe".into()),
        NodeGraphLabel::CanvasRole => Some("graphe de nœuds".into()),
        NodeGraphLabel::CanvasDescription { nodes, edges, read_only, .. } => {
            Some(format!("{nodes}N/{edges}E ro={read_only}"))
        }
        NodeGraphLabel::NodeRole => Some("   ".into()), // blank falls back to English
        NodeGraphLabel::NodeDescription { ports, .. } => Some(format!("{ports} connecteurs")),
        NodeGraphLabel::Port { label, direction } => Some(match direction {
            PortDirection::Input => format!("Entrée {label}"),
            PortDirection::Output => format!("Sortie {label}"),
        }),
        NodeGraphLabel::PortDescription { node, .. } => Some(format!("Sur {node}")),
        NodeGraphLabel::Edge { from, to } => Some(format!("De {from} vers {to}")),
        NodeGraphLabel::EdgeRole => Some("lien".into()),
        NodeGraphLabel::EdgeDescription { .. } => Some("Entrée pour choisir".into()),
        NodeGraphLabel::AnnounceEdgeSelected { edge } => Some(format!("Lien choisi: {edge}")),
        NodeGraphLabel::AnnounceNodeFocused { title } => Some(format!("Nœud {title}")),
        NodeGraphLabel::AnnounceSelectionCleared => Some("Sélection effacée".into()),
        NodeGraphLabel::AnnounceSelectedCount { count } => Some(format!("{count} choisis")),
        NodeGraphLabel::AnnounceSelectionDeleted => Some("Supprimé".into()),
        NodeGraphLabel::AnnounceConnectionStarted { port } => Some(format!("Début {port}")),
        NodeGraphLabel::AnnounceConnectionCancelled => Some("Lien annulé".into()),
        NodeGraphLabel::AnnounceConnectionError { error } => {
            matches!(error, ConnectionError::DuplicateEdge).then(|| "Doublon".into())
        }
        NodeGraphLabel::AnnounceConnected => Some("Relié".into()),
        _ => None,
    });

    let mut graph = NodeGraphState::new();
    graph.add_node(node_with_ports("a", "Alpha", [-200.0, -40.0]));
    graph.add_node(node_with_ports("b", "Beta", [100.0, -40.0]));
    graph.add_edge(GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in")));

    let mut rt = Runtime::new(
        App { graph, labels, explicit_label: None },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let (c_desc, c_role) = find_a11y_node(&rt, Role::Group, "Graphe");
    assert_eq!(c_role.as_deref(), Some("graphe de nœuds"));
    assert_eq!(c_desc.as_deref(), Some("2N/1E ro=false"));

    let (n_desc, n_role) = find_a11y_node(&rt, Role::Group, "Alpha");
    assert_eq!(n_role.as_deref(), Some("graph node"), "blank override must fall back to English");
    assert_eq!(n_desc.as_deref(), Some("2 connecteurs"));

    let (p_desc, _) = find_a11y_node(&rt, Role::Button, "Sortie Out");
    assert_eq!(p_desc.as_deref(), Some("Sur Alpha"));

    let (e_desc, e_role) = find_a11y_node(&rt, Role::Button, "De Alpha vers Beta");
    assert_eq!(e_role.as_deref(), Some("lien"));
    assert_eq!(e_desc.as_deref(), Some("Entrée pour choisir"));

    // Explicit `.label(...)` still overrides `NodeGraphLabel::Canvas`.
    rt.update(|s, _| s.explicit_label = Some("Pipeline"));
    rt.frame(1.0 / 60.0);
    let _ = find_a11y_node(&rt, Role::Group, "Pipeline");

    // Keyboard cycle, select-all, escape clear, edge select, and port connection announcements.
    rt.update(|_, tx| tx.focus("ng", true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text("]".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Nœud Alpha"));

    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    let anns = polite_announcements(&rt);
    assert!(anns.iter().any(|m| m == "Sélection effacée"), "got {anns:?}");

    let edge_key = edge_el_key("ng", &"e1".into());
    rt.update(|_, tx| tx.focus(edge_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Lien choisi: De Alpha vers Beta"));

    let out_key = port_el_key("ng", &"a".into(), &"out".into());
    let in_key = port_el_key("ng", &"b".into(), &"in".into());
    rt.update(|_, tx| tx.focus(out_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Début Out"));

    rt.update(|_, tx| tx.focus(in_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Doublon"));

    rt.update(|_, tx| tx.focus(out_key.clone(), true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Lien annulé"));

    rt.update(|_, tx| tx.focus(edge_key, true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Supprimé"));

    // Now reconnecting succeeds with localized announcement.
    rt.update(|_, tx| tx.focus(out_key, true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    rt.update(|_, tx| tx.focus(in_key, true));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(polite_announcements(&rt).iter().any(|m| m == "Relié"));
}
