use rune::shape::Op;
use rune::{
    Color, Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime, el, col, text,
};

use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1])
}

fn sample_node(id: &str, title: &str, pos: [f32; 2]) -> GraphNode {
    GraphNode::new(id, title, pos)
        .size(160.0, 80.0)
        .port(PortSpec::input("in", "In").tone(PortTone::Neutral))
        .port(PortSpec::output("out", "Out").tone(PortTone::Accent))
}

fn stroke_widths_and_colors(shape: &rune::Shape) -> Vec<(f32, Color)> {
    shape
        .ops
        .iter()
        .filter_map(|op| match op {
            Op::Stroke { width, color, .. } | Op::Segment { width, color, .. } => {
                Some((*width, *color))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn look_constructors_defaults_and_tone_mappings() {
    let dark = NodeGraphLook::dark();
    let light = NodeGraphLook::light();
    assert_eq!(NodeGraphLook::default(), dark);
    assert_ne!(dark.pane_fill, light.pane_fill);
    assert_ne!(dark.edge, light.edge);
    assert_eq!(dark.edge_width, DEFAULT_EDGE_WIDTH);
    assert_eq!(dark.port_radius, DEFAULT_PORT_RADIUS);
    assert_eq!(dark.port_hit_size, DEFAULT_PORT_HIT_SIZE);
    assert_eq!(light.edge_width, DEFAULT_EDGE_WIDTH);
    assert_eq!(light.port_radius, DEFAULT_PORT_RADIUS);
    assert_eq!(light.port_hit_size, DEFAULT_PORT_HIT_SIZE);

    for look in [dark, light] {
        assert_eq!(look.edge_tone(PortTone::Neutral), look.edge);
        assert_eq!(look.port_tone(PortTone::Neutral), look.port_neutral);
        for (tone, expected) in [
            (PortTone::Accent, look.accent),
            (PortTone::Success, look.success),
            (PortTone::Warning, look.warning),
            (PortTone::Danger, look.danger),
            (PortTone::Info, look.info),
        ] {
            assert_eq!(look.edge_tone(tone), expected);
            assert_eq!(look.port_tone(tone), expected);
        }
    }
}

#[test]
fn edge_width_scaling_preserves_default_clamp_and_honors_thin_and_thick_overrides() {
    let mut g = NodeGraphState::new();
    g.add_node(sample_node("a", "A", [-200.0, -40.0]));
    g.add_node(sample_node("b", "B", [120.0, -40.0]));
    let edge = GraphEdge::new("e1", PortEndpoint::new("a", "out"), PortEndpoint::new("b", "in"))
        .tone(PortTone::Neutral);
    g.add_edge(edge.clone());
    g.measure_viewport([800.0, 600.0], 0.0, 0.25, 8.0);

    // Default edge_width (1.75) at scale 1.0 paints resting width 1.75 with look.edge color.
    let default_look = NodeGraphLook::dark();
    g.prepare_build(default_look, GridStyle::None, 120.0);
    let strokes = stroke_widths_and_colors(&g.edges_shape().get());
    assert_eq!(strokes.len(), 1);
    assert!(close(strokes[0].0, 1.75));
    assert_eq!(strokes[0].1, default_look.edge);

    // Thin override (< 1.25) is honored instead of being clamped up to 1.25.
    let mut thin_look = NodeGraphLook::dark();
    thin_look.edge_width = 0.75;
    thin_look.edge = Color::srgb(0x11aaee);
    g.prepare_build(thin_look, GridStyle::None, 120.0);
    let thin = stroke_widths_and_colors(&g.edges_shape().get());
    assert_eq!(thin.len(), 1);
    assert!(close(thin[0].0, 0.75));
    assert_eq!(thin[0].1, Color::srgb(0x11aaee));

    // Thick override (> 4.0) is honored instead of being clamped down to 4.0.
    let mut thick_look = NodeGraphLook::dark();
    thick_look.edge_width = 6.0;
    thick_look.edge_selected_extra = 2.5;
    thick_look.edge_selected = Color::srgb(0xff6633);
    g.select_edge(&edge.id, false);
    g.prepare_build(thick_look, GridStyle::None, 120.0);
    let thick = stroke_widths_and_colors(&g.edges_shape().get());
    // Selected edge emits glow (width + 3.0) + core stroke (width).
    assert_eq!(thick.len(), 2);
    assert!(close(thick[1].0, 8.5));
    assert_eq!(thick[1].1, Color::srgb(0xff6633));
}

#[test]
fn pure_headless_runtime_pan_drag_connect_marquee_keyboard_and_look_geometry() {
    struct App {
        graph: NodeGraphState,
        changes: Vec<NodeGraphChange>,
        pane_fill: Color,
        port_color: Color,
        edge_color: Color,
        edge_width: f32,
        port_radius: f32,
        port_hit_size: f32,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let pane_fill = s.pane_fill;
        let port_color = s.port_color;
        let edge_color = s.edge_color;
        col().size(800.0, 600.0).child(
            HeadlessNodeGraph::new(|a: &mut App| &mut a.graph)
                .key("hl")
                .label("Headless flow")
                .look(NodeGraphLook::light())
                .with_look(move |l| {
                    l.pane_fill = pane_fill;
                    l.port_neutral = port_color;
                    l.edge = edge_color;
                })
                .edge_width(s.edge_width)
                .port_radius(s.port_radius)
                .port_hit_size(s.port_hit_size)
                .node_view(|node, ctx| {
                    el().fill(if ctx.selected {
                        Color::srgb(0x334155)
                    } else {
                        Color::srgb(0x1e293b)
                    })
                    .child(text(node.title.clone()).color(Color::WHITE))
                })
                .edge_label_view(|edge, _ctx| {
                    el().center()
                        .fill(Color::srgb(0x0f172a))
                        .child(text(edge.label.clone().unwrap_or_default()).color(Color::WHITE))
                })
                .on_change(|a, ch, _| a.changes.push(ch))
                .build(&s.graph, [800.0, 600.0]),
        )
    }

    let custom_pane = Color::srgb(0x101820);
    let custom_port = Color::srgb(0x22c55e);
    let custom_edge = Color::srgb(0xf59e0b);

    let mut graph = NodeGraphState::new();
    graph.add_node(sample_node("n1", "One", [-220.0, -40.0]));
    graph.add_node(sample_node("n2", "Two", [80.0, -40.0]));

    let mut rt = Runtime::new(
        App {
            graph,
            changes: Vec::new(),
            pane_fill: custom_pane,
            port_color: custom_port,
            edge_color: custom_edge,
            edge_width: 5.0,
            port_radius: 8.0,
            port_hit_size: 28.0,
        },
        view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Verify custom pane_fill, port_hit_size, and port_radius directly on runtime elements!
    let elems = rt.elements();
    let pane = elems.iter().find(|e| e.key.as_deref() == Some("hl")).expect("pane element");
    assert_eq!(pane.fill, custom_pane);

    let in_key = port_el_key("hl", &"n1".into(), &"in".into());
    let handle_idx = elems
        .iter()
        .position(|e| e.key.as_deref() == Some(in_key.as_str()))
        .expect("n1 input port element");
    let handle = &elems[handle_idx];
    assert!(close2([handle.rect[2], handle.rect[3]], [28.0, 28.0]));
    let dot = &elems[handle_idx + 1];
    assert!(dot.path.starts_with(&handle.path) && dot.path.len() > handle.path.len());
    assert!(close2([dot.rect[2], dot.rect[3]], [16.0, 16.0]));
    assert_eq!(dot.fill, custom_port);

    // 1. Background drag pans the camera.
    let pan_before = rt.state.graph.camera().resolved().1;
    rt.pointer_down(20.0, 20.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(60.0, 45.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(60.0, 45.0);
    rt.frame(1.0 / 60.0);
    let pan_after = rt.state.graph.camera().resolved().1;
    assert!(close2(pan_after, [pan_before[0] + 40.0, pan_before[1] + 25.0]));

    // 2. Drag node `n1` right by 30 pt.
    let n1_pos_before = rt.state.graph.node(&"n1".into()).unwrap().position;
    let n1_center = rt.state.graph.world_to_screen([n1_pos_before[0] + 80.0, n1_pos_before[1] + 40.0]);
    rt.pointer_down(n1_center[0], n1_center[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(n1_center[0] + 30.0, n1_center[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(n1_center[0] + 30.0, n1_center[1]);
    rt.frame(1.0 / 60.0);
    assert!(close2(
        rt.state.graph.node(&"n1".into()).unwrap().position,
        [n1_pos_before[0] + 30.0, n1_pos_before[1]]
    ));

    // 3. Connect `n1.out` -> `n2.in` via port drag and verify custom edge_width (5.0).
    let p_from = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("n1", "out")).unwrap());
    let p_to = rt
        .state
        .graph
        .world_to_screen(rt.state.graph.port_world_position(&PortEndpoint::new("n2", "in")).unwrap());
    rt.pointer_down(p_from[0], p_from[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(p_to[0], p_to[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(p_to[0], p_to[1]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.edges().len(), 1);
    let edge_id = rt.state.graph.edges()[0].id.clone();
    rt.update(|s, _| {
        if let Some(edge) = s.graph.edge_mut(&edge_id) {
            edge.tone = PortTone::Neutral;
            edge.label = Some("flow".into());
        }
        s.graph.sync_live_shapes();
    });
    rt.frame(1.0 / 60.0);
    let strokes = stroke_widths_and_colors(&rt.state.graph.edges_shape().get());
    assert_eq!(strokes.len(), 1);
    assert!(close(strokes[0].0, 5.0));
    assert_eq!(strokes[0].1, custom_edge);
    let lbl_key = edge_label_el_key("hl", &edge_id);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some(lbl_key.as_str())));

    // 4. Shift+drag marquee box selects both nodes.
    rt.update(|s, _| {
        s.graph.clear_selection();
    });
    rt.frame(1.0 / 60.0);
    let tl = rt.state.graph.world_to_screen([-260.0, -80.0]);
    let br = rt.state.graph.world_to_screen([280.0, 80.0]);
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_down(tl[0], tl[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(br[0], br[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(br[0], br[1]);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.selected_nodes().len(), 2);

    // 5. Keyboard cycle (`]`), arrow nudge, and Delete work end-to-end headless.
    rt.key(KeyEvent { key: Key::Text("]".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.selected_nodes().len(), 1);
    let active_id = rt.state.graph.selected_nodes().iter().next().unwrap().clone();
    let before_nudge = rt.state.graph.node(&active_id).unwrap().position;
    rt.key(KeyEvent { key: Key::Down, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(close2(
        rt.state.graph.node(&active_id).unwrap().position,
        [before_nudge[0], before_nudge[1] + DEFAULT_NUDGE_STEP]
    ));
    rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.nodes().len(), 1);
    assert!(rt.state.graph.edges().is_empty());
}