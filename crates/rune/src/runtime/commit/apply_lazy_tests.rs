//! End-to-end runtime tests for lazy resting nodes in `rune_motion::Scene`:
//! - 2,000-node static tree keeps `Scene::materialized_len() == 0` and paints bit-identically
//!   to an eagerly materialized scene;
//! - frame-1 resting node gaining a layout/opacity transition on frame 2 materializes lazily from
//!   its exact frame-1 resting pose and animates smoothly without jumping;
//! - presence exit, matched-geometry, scroll viewports, and nested animated children inside static
//!   parents preserve 100% behavior parity.

use crate::{Color, Cx, El, Env, Runtime, ScrollSpec, col, el, text};

fn assert_instances_bit_eq(
    a: &[crate::render::Instance],
    b: &[crate::render::Instance],
    label: &str,
) {
    assert_eq!(a.len(), b.len(), "{label}: instance count mismatch");
    for (idx, (ia, ib)) in a.iter().zip(b).enumerate() {
        assert_eq!(ia.rect.map(f32::to_bits), ib.rect.map(f32::to_bits), "{label}[{idx}].rect");
        assert_eq!(ia.radii.map(f32::to_bits), ib.radii.map(f32::to_bits), "{label}[{idx}].radii");
        assert_eq!(ia.fill.map(f32::to_bits), ib.fill.map(f32::to_bits), "{label}[{idx}].fill");
        assert_eq!(ia.border.map(f32::to_bits), ib.border.map(f32::to_bits), "{label}[{idx}].border");
        assert_eq!(ia.params.map(f32::to_bits), ib.params.map(f32::to_bits), "{label}[{idx}].params");
        assert_eq!(ia.uv.map(f32::to_bits), ib.uv.map(f32::to_bits), "{label}[{idx}].uv");
        assert_eq!(ia.clip.map(f32::to_bits), ib.clip.map(f32::to_bits), "{label}[{idx}].clip");
        assert_eq!(ia.fade, ib.fade, "{label}[{idx}].fade");
    }
}

#[test]
fn static_tree_2000_nodes_stays_lazy_and_paints_identically_to_materialized() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().w_full().h_full().children((0..1_000).map(|i| {
            col().key(format!("row-{i}")).size(300.0, 20.0).children([
                el().key("bg")
                    .size(300.0, 18.0)
                    .fill(if i % 2 == 0 { Color::WHITE } else { Color::BLACK })
                    .radius(4.0),
            ])
        }))
    }

    let mut lazy_rt = Runtime::new((), view, (400.0, 600.0), Env::new(true, 1.5));
    lazy_rt.frame(0.0);

    let scene = &lazy_rt.core().scene;
    assert!(
        scene.len() >= 2_000,
        "expected >= 2000 scene nodes, got {}",
        scene.len(),
    );
    assert_eq!(
        scene.materialized_len(),
        0,
        "static resting tree must not materialize active Scene::Node slots",
    );
    assert_eq!(scene.resting_len(), scene.len());
    let lazy_insts = lazy_rt.instances().to_vec();

    // Force full materialization via a second runtime with tracing enabled and verify identical
    // GPU instances.
    let mut eager_rt = Runtime::new((), view, (400.0, 600.0), Env::new(true, 1.5));
    let (trace, _buf) = rune_motion::MotionTrace::in_memory(&rune_motion::TraceHeader {
        launch: "parity".to_owned(),
        width: 400.0,
        height: 600.0,
        hz: 60.0,
        scale: 1.5,
    });
    eager_rt.core_mut().scene.set_trace(Some(trace));
    eager_rt.frame(0.0);
    assert_eq!(eager_rt.core().scene.resting_len(), 0);
    assert_eq!(eager_rt.core().scene.materialized_len(), lazy_rt.core().scene.len());

    assert_instances_bit_eq(&lazy_insts, eager_rt.instances(), "static-2000-paint");
}

#[test]
fn resting_node_transitions_smoothly_from_frame_1_pose_when_animated_on_frame_2() {
    #[derive(Clone)]
    struct State {
        shifted: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut box_el = el()
            .key("mover")
            .size(80.0, 40.0)
            .fill(Color::WHITE)
            .opacity(if s.shifted { 0.4 } else { 1.0 });
        if s.shifted {
            box_el = box_el.ml(120.0);
        }
        col().key("root").size(400.0, 200.0).child(box_el)
    }

    let mut rt = Runtime::new(State { shifted: false }, view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(rt.core().scene.materialized_len(), 0);
    let (r0, op0) = rt.presented("mover").expect("mover presented on frame 1");
    assert!((r0[0] - 0.0).abs() < 1e-3);
    assert!((op0 - 1.0).abs() < 1e-3);

    rt.update(|s, _| s.shifted = true);
    rt.frame(1.0 / 60.0);
    assert!(
        rt.core().scene.materialized_len() >= 2,
        "mover and its parent materialize lazily once animated",
    );
    let (r1, op1) = rt.presented("mover").expect("mover mid-flight");
    assert!(
        r1[0] > 0.0 && r1[0] < 120.0,
        "layout must spring smoothly from x=0 toward x=120 without jumping: x={}",
        r1[0],
    );
    assert!(
        op1 < 1.0 && op1 > 0.4,
        "opacity must spring smoothly from 1.0 toward 0.4 without jumping: op={op1}",
    );

    rt.frame(2.0);
    let (r_end, op_end) = rt.presented("mover").expect("mover settled");
    assert!((r_end[0] - 120.0).abs() < 0.5);
    assert!((op_end - 0.4).abs() < 1e-2);
}

#[test]
fn resting_parent_supports_presence_exit_matched_geometry_scroll_and_animated_child() {
    #[derive(Clone)]
    struct State {
        show_badge: bool,
        slot_b: bool,
        child_offset: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut content = col().key("content").size(300.0, 600.0);
        content = content.child(text("static-header").key("header"));
        if s.show_badge {
            content = content.child(
                el().key("badge")
                    .size(60.0, 24.0)
                    .fill(Color::WHITE)
                    .transition(rune_motion::Transition::opacity()),
            );
        }
        content = content.child(
            col().key("slot-a").size(100.0, 40.0).children(
                (!s.slot_b).then(|| {
                    el().key("pill-a")
                        .matched("pill")
                        .size(50.0, 24.0)
                        .fill(Color::WHITE)
                }),
            ),
        );
        content = content.child(
            col().key("slot-b").size(100.0, 40.0).ml(140.0).children(
                s.slot_b.then(|| {
                    el().key("pill-b")
                        .matched("pill")
                        .size(70.0, 24.0)
                        .fill(Color::WHITE)
                }),
            ),
        );
        content = content.child(
            col().key("static-wrap").size(200.0, 40.0).child(
                el().key("inner-mover")
                    .size(40.0, 20.0)
                    .fill(Color::WHITE)
                    .offset(s.child_offset, 0.0),
            ),
        );
        content = content.child(text("static-footer").key("footer"));
        col().key("root")
            .size(320.0, 240.0)
            .child(col().key("scroller").size(300.0, 200.0).scroll(ScrollSpec::default()).child(content))
    }

    let mut rt = Runtime::new(
        State { show_badge: true, slot_b: false, child_offset: 0.0 },
        view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.core().scene.materialized_len(), 0);
    assert!(!rt.core().scroll.scrolls.is_empty(), "scroll viewport registered on resting node");

    // Trigger presence exit, matched-geometry flight, and nested animated child simultaneously.
    rt.update(|s, _| {
        s.show_badge = false;
        s.slot_b = true;
        s.child_offset = 60.0;
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().scene.exiting().len(), 1, "resting badge starts presence exit");
    let (pill_mid, _) = rt.presented("pill-b").expect("matched pill in flight");
    assert!(
        pill_mid[0] > 0.0 && pill_mid[0] < 140.0,
        "matched pill travels smoothly from slot-a to slot-b: x={}",
        pill_mid[0],
    );
    let (mover_mid, _) = rt.presented("inner-mover").expect("nested animated child presented");
    assert!(
        mover_mid[0] > 0.0 && mover_mid[0] < 60.0,
        "nested child under static parent springs smoothly: x={}",
        mover_mid[0],
    );

    // Unrelated static sibling stays in resting storage.
    assert!(rt.core().scene.resting_len() > 0, "unrelated static siblings stay resting");

    rt.frame(3.0);
    assert!(rt.core().scene.exiting().is_empty(), "presence exit settled and retired");
    assert!(!rt.core().scroll.scrolls.is_empty(), "scroll viewport preserved across prune");
}

#[test]
fn tab_switch_under_resized_resting_parent_skips_new_paint_changed_and_paints_identically() {
    #[derive(Clone)]
    struct State {
        tab: u8,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut panel = col().key("panel").w_full();
        if s.tab == 0 {
            panel = panel.child(el().key("t0").size(200.0, 40.0).fill(Color::WHITE));
        } else {
            panel = panel.children(
                (0..24).map(|i| el().key(format!("t1-{i}")).size(200.0, 20.0).fill(Color::WHITE)),
            );
        }
        col().key("root").size(240.0, 600.0).child(panel)
    }

    let mut lazy = Runtime::new(State { tab: 0 }, view, (240.0, 600.0), Env::new(true, 1.0));
    #[cfg(debug_assertions)]
    lazy.set_paint_keep_strict(true);
    let mut eager = Runtime::new(State { tab: 0 }, view, (240.0, 600.0), Env::new(true, 1.0));
    let (trace, _buf) = rune_motion::MotionTrace::in_memory(&rune_motion::TraceHeader {
        launch: "tab-switch".to_owned(),
        width: 240.0,
        height: 600.0,
        hz: 60.0,
        scale: 1.0,
    });
    eager.core_mut().scene.set_trace(Some(trace));

    lazy.frame(0.0);
    eager.frame(0.0);
    assert_eq!(lazy.core().scene.materialized_len(), 0);

    for rt in [&mut lazy, &mut eager] {
        rt.update(|s, tx| {
            tx.instant();
            s.tab = 1;
        });
        rt.frame(1.0 / 60.0);
    }

    assert_eq!(lazy.core().scene.materialized_len(), 0);
    let panel_id = lazy
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("panel"))
        .expect("panel node")
        .id;
    let changed = lazy.core().scene.paint_changed();
    assert!(changed.contains(&panel_id), "resized resting panel must emit in paint_changed");
    assert!(
        !changed.iter().any(|&id| {
            lazy.core().tree.nodes.iter().any(|n| {
                n.id == id && n.key.as_deref().is_some_and(|k| k.starts_with("t1-"))
            })
        }),
        "newly mounted resting rows must not enter paint_changed"
    );
    assert!(lazy.presented("t1-0").is_some());
    assert!(lazy.presented("t1-23").is_some());
    assert_eq!(lazy.core().paint.keep_check_mismatches(), 0);
    assert_instances_bit_eq(lazy.instances(), eager.instances(), "tab-switch-paint");
}