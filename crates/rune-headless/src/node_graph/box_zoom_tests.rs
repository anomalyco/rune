use rune::{Cx, El, Env, Key, KeyEvent, Mods, PhysicalInput, Runtime, Tx, col};

use super::*;

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

fn close2(a: [f32; 2], b: [f32; 2]) -> bool {
    close(a[0], b[0]) && close(a[1], b[1])
}

fn sample_node(id: &str, title: &str, pos: [f32; 2]) -> GraphNode {
    GraphNode::new(id, title, pos).size(160.0, 80.0)
}

#[test]
fn zoom_to_rect_grows_above_one_and_clamps_to_scale_bounds() {
    let mut g = NodeGraphState::new();
    g.add_node(sample_node("a", "A", [0.0, 0.0]));
    g.measure_viewport([800.0, 600.0], 20.0, 0.25, 4.0);
    let mut tx = Tx::default();

    // Padded room is 760 x 560; a 190 x 140 rect fits at exactly 4.0, a 380 x 280 rect at 2.0.
    g.zoom_to_rect([100.0, 50.0, 380.0, 280.0], &mut tx);
    assert!(close(g.scale(), 2.0), "expected scale 2.0, got {}", g.scale());
    assert!(close2(g.world_to_screen([290.0, 190.0]), [400.0, 300.0]));

    // Very small rect clamps to max_scale.
    g.zoom_to_rect([10.0, 20.0, 10.0, 10.0], &mut tx);
    assert!(close(g.scale(), 4.0), "expected max_scale 4.0, got {}", g.scale());
    assert!(close2(g.world_to_screen([15.0, 25.0]), [400.0, 300.0]));

    // Very large rect clamps to min_scale.
    g.zoom_to_rect([-5000.0, -5000.0, 10000.0, 10000.0], &mut tx);
    assert!(close(g.scale(), 0.25), "expected min_scale 0.25, got {}", g.scale());

    // Non-finite and non-positive-area rects are ignored.
    let before = g.viewport_snapshot();
    g.zoom_to_rect([f32::NAN, 0.0, 100.0, 100.0], &mut tx);
    g.zoom_to_rect([0.0, 0.0, 0.0, 100.0], &mut tx);
    g.zoom_to_rect([0.0, 0.0, 100.0, -5.0], &mut tx);
    assert_eq!(g.viewport_snapshot(), before);

    // fit_graph still stays clamped to <= 1.0 because stored geom keeps grows = false.
    g.fit_graph(&mut tx);
    assert!(close(g.scale(), 1.0), "expected fit_graph <= 1.0, got {}", g.scale());
}

struct ZoomApp {
    graph: NodeGraphState,
    action: MarqueeAction,
    read_only: bool,
    changes: Vec<NodeGraphChange>,
}

fn zoom_view(s: &ZoomApp, _: &mut Cx<ZoomApp>) -> El {
    let graph = NodeGraph::new(|a: &mut ZoomApp| &mut a.graph)
        .key("zg")
        .padding(0.0)
        .min_scale(0.25)
        .max_scale(8.0)
        .read_only(s.read_only)
        .marquee_action(s.action)
        .on_change(|a, ch, _| a.changes.push(ch))
        .build(&s.graph, [800.0, 600.0]);
    col().size(800.0, 600.0).child(graph)
}

#[test]
fn shift_drag_with_marquee_action_zoom_zooms_without_selecting() {
    let mut graph = NodeGraphState::new();
    graph.add_node(sample_node("a", "A", [-80.0, -40.0]));
    let mut rt = Runtime::new(
        ZoomApp { graph, action: MarqueeAction::Zoom, read_only: true, changes: Vec::new() },
        zoom_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Drag a 200 x 150 world box around node A starting on background -> scale 4.0.
    let tl = rt.state.graph.world_to_screen([-100.0, -75.0]);
    let br = rt.state.graph.world_to_screen([100.0, 75.0]);
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_down(tl[0], tl[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(br[0], br[1]);
    rt.frame(1.0 / 60.0);
    assert!(matches!(rt.state.graph.phase(), NodeGraphPhase::Marquee { .. }));
    rt.pointer_up(br[0], br[1]);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);

    assert!(close(rt.state.graph.scale(), 4.0), "got {}", rt.state.graph.scale());
    assert!(close2(rt.state.graph.world_to_screen([0.0, 0.0]), [400.0, 300.0]));
    assert!(rt.state.graph.selected_nodes().is_empty());
    assert!(rt.state.changes.is_empty());
}

#[test]
fn box_zoom_mode_is_one_shot_and_exits_on_commit_tiny_drag_and_escape() {
    let mut graph = NodeGraphState::new();
    graph.add_node(sample_node("a", "A", [-80.0, -40.0]));
    graph.select_node(&"a".into(), false);
    let mut rt = Runtime::new(
        ZoomApp { graph, action: MarqueeAction::Select, read_only: true, changes: Vec::new() },
        zoom_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Escape while idle exits box_zoom_mode without clearing selection.
    rt.update(|s, tx| {
        s.graph.set_box_zoom_mode(true);
        tx.focus("zg", false);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.box_zoom_mode());
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.graph.box_zoom_mode());
    assert!(rt.state.graph.is_node_selected(&"a".into()));

    // Tiny (< 8 pt) drag exits box_zoom_mode without changing the camera.
    let before = rt.state.graph.viewport_snapshot();
    rt.update(|s, _| s.graph.set_box_zoom_mode(true));
    rt.frame(1.0 / 60.0);
    rt.pointer_down(100.0, 100.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(105.0, 104.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(105.0, 104.0);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.graph.box_zoom_mode());
    assert_eq!(rt.state.graph.viewport_snapshot(), before);

    // Escape mid-drag cancels the marquee and exits box_zoom_mode without zooming.
    rt.update(|s, _| s.graph.set_box_zoom_mode(true));
    rt.frame(1.0 / 60.0);
    rt.pointer_down(100.0, 100.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(300.0, 250.0);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.graph.box_zoom_mode());
    assert!(matches!(rt.state.graph.phase(), NodeGraphPhase::Idle));
    assert_eq!(rt.state.graph.viewport_snapshot(), before);
    rt.pointer_up(300.0, 250.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.graph.viewport_snapshot(), before);

    // Plain drag starting on a read-only node (even while zoomed out to 0.5) commits box zoom and
    // exits box_zoom_mode without changing selection.
    rt.update(|s, tx| {
        s.graph.clear_selection();
        s.graph.camera_mut().zoom_at(0.5, [400.0, 300.0], tx);
        s.graph.set_box_zoom_mode(true);
    });
    rt.frame(1.0 / 60.0);
    let start = rt.state.graph.world_to_screen([-40.0, -20.0]);
    let end = rt.state.graph.world_to_screen([360.0, 280.0]);
    rt.pointer_down(start[0], start[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(end[0], end[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(end[0], end[1]);
    rt.frame(1.0 / 60.0);

    assert!(!rt.state.graph.box_zoom_mode());
    assert!(close(rt.state.graph.scale(), 2.0), "expected 2.0, got {}", rt.state.graph.scale());
    assert!(
        close2(rt.state.graph.world_to_screen([160.0, 130.0]), [400.0, 300.0]),
        "got {:?}",
        rt.state.graph.world_to_screen([160.0, 130.0])
    );
    assert!(rt.state.graph.selected_nodes().is_empty());
}

#[test]
fn shift_drag_zoom_on_read_only_node_preserves_shift_click_selection() {
    let mut graph = NodeGraphState::new();
    graph.add_node(sample_node("a", "A", [-80.0, -40.0]));
    let mut rt = Runtime::new(
        ZoomApp { graph, action: MarqueeAction::Zoom, read_only: true, changes: Vec::new() },
        zoom_view,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let center = rt.state.graph.world_to_screen([0.0, 0.0]);
    rt.physical_input(PhysicalInput::Modifiers(Mods { shift: true, ..Mods::default() }));
    rt.pointer_down(center[0], center[1]);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(center[0], center[1]);
    rt.physical_input(PhysicalInput::Modifiers(Mods::default()));
    rt.frame(1.0 / 60.0);
    assert!(rt.state.graph.is_node_selected(&"a".into()));
    assert!(close(rt.state.graph.scale(), 1.0));
}
