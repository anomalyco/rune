//! Unit and runtime tests for [`ErasedNodeGraph`] and [`NodeGraph::into_erased`].

use std::any::TypeId;
use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, StateAccess, StateRef, Tx, col, el, text};

use super::*;
use crate::{Lens, pin_lens};

fn sample_node(id: &str, title: &str, pos: [f32; 2]) -> GraphNode {
    GraphNode::new(id, title, pos)
        .size(160.0, 80.0)
        .port(PortSpec::input("in", "In").data_type("f32"))
        .port(PortSpec::output("out", "Out").data_type("f32"))
}

struct ErasedHandlers {
    lens: Lens<NodeGraphState>,
    on_change: NodeGraphChangeHandler,
    on_activate: NodeGraphNodeActivateHandler,
    on_edge_label: NodeGraphEdgeLabelPressHandler,
    can_connect: NodeGraphConnectionValidator,
    can_reparent: NodeGraphReparentValidator,
}

/// Strictly non-generic helper wrapping [`ErasedNodeGraph`] with zero `<S: 'static>` parameter.
fn build_erased_graph(key: &str, state: &NodeGraphState, h: &ErasedHandlers) -> El {
    ErasedNodeGraph::new(Rc::clone(&h.lens))
        .key(key)
        .label("Erased workflow")
        .on_change_handler(Rc::clone(&h.on_change))
        .on_node_activate_handler(Rc::clone(&h.on_activate))
        .on_edge_label_press_handler(Rc::clone(&h.on_edge_label))
        .connection_validator_handler(Rc::clone(&h.can_connect))
        .reparent_validator_handler(Rc::clone(&h.can_reparent))
        .build(state, [800.0, 600.0])
}

struct AppA {
    graph: NodeGraphState,
    allow_connect: bool,
    allow_reparent: bool,
    changes: Vec<NodeGraphChange>,
    activated: Vec<GraphNodeId>,
    label_presses: Vec<GraphEdgeId>,
}

struct AppB {
    nested_graph: NodeGraphState,
    activated: Vec<GraphNodeId>,
}

fn handlers_for_a() -> ErasedHandlers {
    ErasedHandlers {
        lens: Rc::new(pin_lens(|s| &mut s.downcast::<AppA>().graph)),
        on_change: Rc::new(|s: StateAccess<'_>, ch, _: &mut Tx| {
            s.downcast::<AppA>().changes.push(ch);
        }),
        on_activate: Rc::new(|s: StateAccess<'_>, id, _: &mut Tx| {
            s.downcast::<AppA>().activated.push(id);
        }),
        on_edge_label: Rc::new(|s: StateAccess<'_>, id, _: &mut Tx| {
            s.downcast::<AppA>().label_presses.push(id);
        }),
        can_connect: Rc::new(|s: StateRef<'_>, _req| s.downcast::<AppA>().allow_connect),
        can_reparent: Rc::new(|s: StateRef<'_>, _node, _parent| {
            s.downcast::<AppA>().allow_reparent
        }),
    }
}

fn handlers_for_b() -> ErasedHandlers {
    ErasedHandlers {
        lens: Rc::new(pin_lens(|s| &mut s.downcast::<AppB>().nested_graph)),
        on_change: Rc::new(|_: StateAccess<'_>, _, _: &mut Tx| {}),
        on_activate: Rc::new(|s: StateAccess<'_>, id, _: &mut Tx| {
            s.downcast::<AppB>().activated.push(id);
        }),
        on_edge_label: Rc::new(|_: StateAccess<'_>, _, _: &mut Tx| {}),
        can_connect: Rc::new(|_: StateRef<'_>, _| true),
        can_reparent: Rc::new(|_: StateRef<'_>, _, _| true),
    }
}

fn enter<S: 'static>(rt: &mut Runtime<S>) {
    rt.key(KeyEvent {
        key: Key::Enter,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
}

#[test]
fn erased_node_graph_mounts_under_two_unrelated_states_and_routes_all_five_handlers() {
    assert_eq!(
        TypeId::of::<HeadlessNodeGraph<AppA>>(),
        TypeId::of::<NodeGraph<AppA>>()
    );

    let mut graph = NodeGraphState::new();
    graph.add_group(GraphNode::group("grp", "Group", [140.0, 80.0]).size(220.0, 160.0));
    graph.add_node(sample_node("a", "Alpha", [-220.0, -40.0]));
    graph.add_node(sample_node("b", "Beta", [20.0, -40.0]));
    let edge = GraphEdge::new(
        "e1",
        PortEndpoint::new("a", "out"),
        PortEndpoint::new("b", "in"),
    )
    .label("Flow");
    graph.add_edge(edge.clone());

    fn view_a(s: &AppA, _: &mut Cx<AppA>) -> El {
        let h = handlers_for_a();
        col()
            .size(800.0, 600.0)
            .child(build_erased_graph("ga", &s.graph, &h))
    }

    let mut rt_a = Runtime::new(
        AppA {
            graph,
            allow_connect: false,
            allow_reparent: false,
            changes: Vec::new(),
            activated: Vec::new(),
            label_presses: Vec::new(),
        },
        view_a,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_a.frame(0.0);

    // 1. `on_node_activate_handler` fires on Enter for focused node `a`.
    let a_key = node_el_key("ga", &"a".into());
    rt_a.update(|_, tx| tx.focus(a_key.clone(), true));
    rt_a.frame(1.0 / 60.0);
    enter(&mut rt_a);
    assert_eq!(rt_a.state.activated, vec![GraphNodeId::from("a")]);

    // 2. `on_edge_label_press_handler` fires when pressing the edge label pill.
    let lbl_key = edge_label_el_key("ga", &edge.id);
    rt_a.update(|_, tx| tx.focus(lbl_key.clone(), true));
    rt_a.frame(1.0 / 60.0);
    enter(&mut rt_a);
    assert_eq!(rt_a.state.label_presses, vec![GraphEdgeId::from("e1")]);

    // 3. `connection_validator_handler` reads `StateRef<'_>` to reject then allow `b:out -> a:in`.
    rt_a.update(|s, _| s.graph.set_allow_cycles(true));
    rt_a.frame(1.0 / 60.0);
    let b_out = port_el_key("ga", &"b".into(), &"out".into());
    let a_in = port_el_key("ga", &"a".into(), &"in".into());
    rt_a.update(|_, tx| tx.focus(b_out.clone(), true));
    rt_a.frame(1.0 / 60.0);
    enter(&mut rt_a);
    rt_a.update(|_, tx| tx.focus(a_in.clone(), true));
    rt_a.frame(1.0 / 60.0);
    enter(&mut rt_a);
    assert_eq!(
        rt_a.state.graph.edges().len(),
        1,
        "validator rejected connection"
    );

    rt_a.update(|s, _| s.allow_connect = true);
    rt_a.frame(1.0 / 60.0);
    enter(&mut rt_a);
    assert_eq!(
        rt_a.state.graph.edges().len(),
        2,
        "validator allowed connection"
    );
    assert!(
        rt_a.state
            .changes
            .iter()
            .any(|c| matches!(c, NodeGraphChange::Connect { .. }))
    );

    // 4. `reparent_validator_handler` reads `StateRef<'_>` to block then allow dragging `b` into `grp`.
    let grp_r = rt_a.state.graph.effective_node_rect(&"grp".into()).unwrap();
    let inside_grp = [grp_r[0] + 60.0, grp_r[1] + 60.0];
    let b_start = rt_a.state.graph.world_to_screen([100.0, 0.0]);
    let target_s = rt_a.state.graph.world_to_screen(inside_grp);
    rt_a.pointer_down(b_start[0], b_start[1]);
    rt_a.frame(1.0 / 60.0);
    rt_a.pointer_move(target_s[0], target_s[1]);
    rt_a.frame(1.0 / 60.0);
    assert_eq!(rt_a.state.graph.phase().drop_target(), None);
    rt_a.pointer_up(target_s[0], target_s[1]);
    rt_a.frame(1.0 / 60.0);
    assert_eq!(rt_a.state.graph.node(&"b".into()).unwrap().parent, None);

    rt_a.update(|s, _| {
        s.allow_reparent = true;
        s.graph.add_node(sample_node("b", "Beta", [20.0, -40.0]));
    });
    rt_a.frame(1.0 / 60.0);
    let b_start2 = rt_a.state.graph.world_to_screen([100.0, 0.0]);
    rt_a.pointer_down(b_start2[0], b_start2[1]);
    rt_a.frame(1.0 / 60.0);
    rt_a.pointer_move(target_s[0], target_s[1]);
    rt_a.frame(1.0 / 60.0);
    assert_eq!(
        rt_a.state.graph.phase().drop_target(),
        Some(&GraphNodeId::from("grp"))
    );
    rt_a.pointer_up(target_s[0], target_s[1]);
    rt_a.frame(1.0 / 60.0);
    assert_eq!(
        rt_a.state.graph.node(&"b".into()).unwrap().parent,
        Some(GraphNodeId::from("grp"))
    );

    // 5. Same non-generic `build_erased_graph` mounts cleanly under unrelated `AppB`.
    let mut graph_b = NodeGraphState::new();
    graph_b.add_node(sample_node("x", "X", [-80.0, -40.0]));

    fn view_b(s: &AppB, _: &mut Cx<AppB>) -> El {
        let h = handlers_for_b();
        col()
            .size(800.0, 600.0)
            .child(build_erased_graph("gb", &s.nested_graph, &h))
    }

    let mut rt_b = Runtime::new(
        AppB {
            nested_graph: graph_b,
            activated: Vec::new(),
        },
        view_b,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt_b.frame(0.0);
    let x_key = node_el_key("gb", &"x".into());
    rt_b.update(|_, tx| tx.focus(x_key.clone(), true));
    rt_b.frame(1.0 / 60.0);
    enter(&mut rt_b);
    assert_eq!(rt_b.state.activated, vec![GraphNodeId::from("x")]);
}

#[test]
fn node_graph_into_erased_preserves_handlers_and_supports_build_with_ports() {
    fn view(s: &AppA, _: &mut Cx<AppA>) -> El {
        let erased: ErasedNodeGraph = NodeGraph::new(|a: &mut AppA| &mut a.graph)
            .key("ie")
            .on_change(|a, ch, _| a.changes.push(ch))
            .into_erased()
            .on_node_activate_handler(Rc::new(|st: StateAccess<'_>, id, _: &mut Tx| {
                st.downcast::<AppA>().activated.push(id);
            }));
        col().size(800.0, 600.0).child(erased.build_with_ports(
            &s.graph,
            [800.0, 600.0],
            |node, _, _, _| {
                el().size(node.size[0], node.size[1])
                    .child(text(node.title.clone()))
            },
            |edge, _| el().child(text(edge.label.clone().unwrap_or_default())),
            |_, _| el().size(8.0, 8.0),
        ))
    }

    let mut graph = NodeGraphState::new();
    graph.add_node(sample_node("n", "Node", [-80.0, -40.0]));
    let mut rt = Runtime::new(
        AppA {
            graph,
            allow_connect: true,
            allow_reparent: true,
            changes: Vec::new(),
            activated: Vec::new(),
            label_presses: Vec::new(),
        },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let n_key = node_el_key("ie", &"n".into());
    rt.update(|_, tx| tx.focus(n_key.clone(), true));
    rt.frame(1.0 / 60.0);
    enter(&mut rt);
    assert_eq!(rt.state.activated, vec![GraphNodeId::from("n")]);

    rt.key(KeyEvent {
        key: Key::Right,
        mods: Mods::default(),
    });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.changes.is_empty());
}
