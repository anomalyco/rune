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
        lazy_rt.core().scene_len() >= 2_000,
        "expected >= 2000 logical scene nodes, got {}",
        lazy_rt.core().scene_len(),
    );
    assert_eq!(
        scene.materialized_len(),
        0,
        "static implicit tree must not materialize active Scene::Node slots",
    );
    assert_eq!(
        scene.resting_len(),
        0,
        "static implicit tree must not allocate RestingNode slots",
    );
    assert_eq!(scene.len(), 0);
    assert_eq!(lazy_rt.core().tree.implicit_static_count(), lazy_rt.core().scene_len());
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
    eager_rt.core_mut().set_trace(Some(trace));
    eager_rt.frame(0.0);
    assert_eq!(eager_rt.core().scene.resting_len(), 0);
    assert_eq!(eager_rt.core().scene.materialized_len(), lazy_rt.core().scene_len());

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

    // Unrelated static siblings stay in resting or implicit-static storage.
    assert!(
        rt.core().scene.resting_len() + rt.core().tree.implicit_static_count() > 0,
        "unrelated static siblings stay non-materialized",
    );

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
    eager.core_mut().set_trace(Some(trace));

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
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("panel"))
        .expect("panel node")
        .id;
    let changed = lazy.core().scene.paint_changed();
    let panel_slot = lazy.core().tree.slot_of_id(panel_id).expect("panel slot");
    assert!(
        lazy.core().tree.is_implicit_static(panel_slot) || changed.contains(&panel_id),
        "resized panel must stay implicit static or emit in paint_changed",
    );
    assert!(
        !changed.iter().any(|&id| {
            lazy.core().tree.find_slot(|n| {
                n.id == id && n.key.as_deref().is_some_and(|k| k.starts_with("t1-"))
            }).is_some()
        }),
        "newly mounted resting/implicit rows must not enter paint_changed"
    );
    assert!(lazy.presented("t1-0").is_some());
    assert!(lazy.presented("t1-23").is_some());
    assert_eq!(lazy.core().paint.keep_check_mismatches(), 0);
    assert_instances_bit_eq(lazy.instances(), eager.instances(), "tab-switch-paint");
}

fn rect_bits(r: Option<rune_motion::Rect>) -> Option<[u32; 4]> {
    r.map(|r| [r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits()])
}

fn assert_relayout_parity<S: 'static>(
    fast: &Runtime<S>,
    general: &Runtime<S>,
    label: &str,
) {
    let (fc, gc) = (fast.core(), general.core());
    assert_eq!(fc.tree.live_len(), gc.tree.live_len(), "{label}: node count");
    assert_eq!(fc.tree.nodes_gen(), gc.tree.nodes_gen(), "{label}: nodes_gen");
    assert_eq!(fc.stats.relayouts, gc.stats.relayouts, "{label}: relayouts");
    assert_eq!(fc.scene.materialized_len(), gc.scene.materialized_len(), "{label}: materialized_len");
    assert_eq!(fc.scene.resting_len(), gc.scene.resting_len(), "{label}: resting_len");
    assert_eq!(fc.scene.store().track_len(), gc.scene.store().track_len(), "{label}: track_len");
    assert_eq!(fc.scene.frame_land_gen(), gc.scene.frame_land_gen(), "{label}: frame_land_gen");
    assert_eq!(fc.scene.paint_changed(), gc.scene.paint_changed(), "{label}: paint_changed");
    assert_eq!(fc.paint.keep_check_mismatches(), 0, "{label}: fast paint_keep mismatches");
    assert_eq!(gc.paint.keep_check_mismatches(), 0, "{label}: general paint_keep mismatches");
    for (idx, ((_, fn_), (_, gn_))) in fc.tree.walk_nodes().zip(gc.tree.walk_nodes()).enumerate() {
        assert_eq!(fn_.id, gn_.id, "{label}[{idx}]: id");
        assert_eq!(
            rect_bits(fc.scene_get(fn_.id, rune_motion::prop::FRAME)),
            rect_bits(gc.scene_get(gn_.id, rune_motion::prop::FRAME)),
            "{label}[{idx}]: frame",
        );
        assert_eq!(
            rect_bits(fc.scene_world(fn_.id)),
            rect_bits(gc.scene_world(gn_.id)),
            "{label}[{idx}]: world",
        );
        assert_eq!(
            fc.scene_get(fn_.id, rune_motion::prop::OPACITY).map(f32::to_bits),
            gc.scene_get(gn_.id, rune_motion::prop::OPACITY).map(f32::to_bits),
            "{label}[{idx}]: opacity",
        );
    }
    assert_instances_bit_eq(fast.instances(), general.instances(), label);
}

#[test]
fn pure_static_relayout_fires_and_matches_general_loop_bit_for_bit() {
    use super::relayout_fast::{
        count_pure_static_relayout_fallbacks, count_pure_static_relayouts,
        without_pure_static_relayout,
    };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").w_full().h_full().fill(Color::BLACK).child(
            col().key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col().key("content").w_full().children([
                        // Fixed-size subtree stays stationary across viewport resizes.
                        col().key("fixed").size(120.0, 24.0).child(
                            el().key("fixed-chip").size(80.0, 16.0).fill(Color::WHITE).radius(4.0),
                        ),
                        // Resizing container with wrapping text, border, zero-opacity leaf, and
                        // `Transition::none()` holder matching static document resize trees.
                        col().key("holder")
                            .w_full()
                            .transition(rune_motion::Transition::none())
                            .children((0..12).map(|i| {
                                col().key(format!("row-{i}")).w_full().children([
                                    text(format!(
                                        "Paragraph {i}: amber lantern orchard quiet harbor copper meadow signal drift pebble willow ember."
                                    )),
                                    el().key("rule")
                                        .w_full()
                                        .h(8.0)
                                        .border(1.0, Color::WHITE)
                                        .radius(3.0)
                                        .opacity(if i % 3 == 0 { 0.0 } else { 1.0 }),
                                ])
                            })),
                    ]),
                ),
        )
    }

    let mut fast = Runtime::new((), view, (640.0, 400.0), Env::new(true, 2.0));
    let mut general = Runtime::new((), view, (640.0, 400.0), Env::new(true, 2.0));
    fast.set_paint_keep_strict(true);
    general.set_paint_keep_strict(true);
    fast.frame(0.0);
    without_pure_static_relayout(|| {
        general.frame(0.0);
    });
    assert_eq!(fast.core().scene.materialized_len(), 0);
    assert_eq!(fast.core().scene.store().track_len(), 0);

    for (step, width) in [520.0_f32, 420.0, 580.0].into_iter().enumerate() {
        let (((), hits), fallbacks) = count_pure_static_relayout_fallbacks(|| {
            count_pure_static_relayouts(|| {
                fast.set_viewport((width, 400.0), 2.0);
                fast.frame(1.0 / 60.0);
            })
        });
        assert_eq!(hits, 1, "step {step}: pure static relayout fast path must fire");
        assert_eq!(fallbacks, 0, "step {step}: pure static relayout must not fall back");
        assert_eq!(fast.core().stats.relayouts, (step + 1) as u64);
        assert_eq!(fast.core().stats.rebuilds, 1);
        assert_eq!(fast.core().scene.materialized_len(), 0);
        assert_eq!(fast.core().scene.store().track_len(), 0);

        let ((), general_hits) = count_pure_static_relayouts(|| {
            without_pure_static_relayout(|| {
                general.set_viewport((width, 400.0), 2.0);
                general.frame(1.0 / 60.0);
            });
        });
        assert_eq!(general_hits, 0);
        assert_relayout_parity(&fast, &general, &format!("pure-static-resize-{step}"));
    }
}

#[test]
fn pure_static_relayout_falls_back_cleanly_on_non_static_features() {
    use super::relayout_fast::{
        count_pure_static_relayout_fallbacks, count_pure_static_relayouts,
        without_pure_static_relayout,
    };

    #[derive(Clone, Copy)]
    enum Mode {
        LiveRect,
        ScaleTrack,
        ReflowMotion,
        GroupOpacity,
        ActiveAnim,
        ShapeBuilder,
    }

    struct State {
        mode: Mode,
        rect: crate::Live<[f32; 4]>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let special = match s.mode {
            Mode::LiveRect => el().key("sp").w_full().h(20.0).live_rect(&s.rect).fill(Color::WHITE),
            Mode::ScaleTrack => el().key("sp").w_full().h(20.0).scale(1.25).fill(Color::WHITE),
            Mode::ReflowMotion => el()
                .key("sp")
                .w_full()
                .h(20.0)
                .reflow_motion(rune_motion::Spring::SMOOTH)
                .fill(Color::WHITE),
            Mode::GroupOpacity => col()
                .key("grp")
                .hover_group()
                .w_full()
                .child(el().key("sp").w_full().h(20.0).group_opacity(0.4, 1.0).fill(Color::WHITE)),
            Mode::ActiveAnim => el().key("sp").w_full().h(20.0).fill(Color::WHITE),
            Mode::ShapeBuilder => el().key("sp").w_full().h(20.0).shape_with(|[w, h], _| {
                crate::Shape::new().rect([0.0, 0.0, w, h], Color::WHITE)
            }),
        };
        col().key("root").w_full().h_full().children([
            el().key("fixed").size(80.0, 20.0).fill(Color::BLACK),
            el().key("before").w_full().h(20.0).fill(Color::WHITE),
            special,
            el().key("after").w_full().h(20.0).fill(Color::WHITE),
        ])
    }

    let cases = [
        (Mode::LiveRect, "live_rect", 0usize),
        (Mode::ScaleTrack, "scale_track", 0),
        (Mode::ReflowMotion, "reflow_motion", 0),
        (Mode::GroupOpacity, "group_opacity", 0),
        (Mode::ActiveAnim, "active_anim", 0),
        (Mode::ShapeBuilder, "shape_builder", 1),
    ];

    for (mode, label, expected_fallbacks) in cases {
        let mk = || {
            let mut rt = Runtime::new(
                State { mode, rect: crate::Live::new([8.0, 12.0, 60.0, 24.0]) },
                view,
                (500.0, 300.0),
                Env::new(true, 1.0),
            );
            rt.set_paint_keep_strict(true);
            rt
        };
        let (mut fast, mut general) = (mk(), mk());
        fast.frame(0.0);
        without_pure_static_relayout(|| {
            general.frame(0.0);
        });
        if matches!(mode, Mode::ActiveAnim) {
            for rt in [&mut fast, &mut general] {
                let id = rt
                    .core()
                    .tree
                    .iter_nodes()
                    .find(|n| n.key.as_deref() == Some("sp"))
                    .expect("sp node")
                    .id;
                rt.core_mut().scene_animate(
                    id,
                    rune_motion::prop::OPACITY,
                    0.25,
                    rune_motion::Spring::SMOOTH,
                );
            }
            assert!(fast.core().scene.store().active_len() > 0);
        }

        let (((), hits), fallbacks) = count_pure_static_relayout_fallbacks(|| {
            count_pure_static_relayouts(|| {
                fast.set_viewport((360.0, 300.0), 1.0);
                fast.frame(1.0 / 60.0);
            })
        });
        assert_eq!(hits, 0, "{label}: must fall back to general loop");
        assert_eq!(fallbacks, expected_fallbacks, "{label}: fallback count");

        without_pure_static_relayout(|| {
            general.set_viewport((360.0, 300.0), 1.0);
            general.frame(1.0 / 60.0);
        });
        assert_relayout_parity(&fast, &general, label);
    }
}

/// Regression test for #12995: when an ancestor moves in one commit (recording it in
/// `PaintState::origin_moved`) and an implicit-static descendant is mounted into `Scene` before
/// the next paint (at its already-moved position, so `Scene` does not report it as moved),
/// unchanged children below it — and the newly mounted node itself — must still repaint at their
/// new position rather than copying stale `PaintKeep` records.
#[test]
fn unchanged_children_repaint_when_ancestor_mounts_between_move_and_paint() {
    use crate::Tx;
    use crate::runtime::paint::PaintSlotExt as _;

    #[derive(Clone, Copy)]
    enum MountKind {
        /// Animated commit changes `dock`'s fill (without changing children's `Inh`), mounting
        /// `dock` via `ensure_scene_mounted_in_apply` while leaving `btn_a`/`btn_b` implicit.
        AnimatedFillCommit,
        /// Direct materialization of `dock` with no visual change of its own.
        DirectDockMount,
        /// Materializes the entire tree so `implicit_static_count()` drops to zero before paint.
        MountAllImplicit,
    }

    #[derive(Default)]
    struct State {
        shifted: bool,
        tinted: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let spacer_h = if s.shifted { 40.0 } else { 60.0 };
        let dock_fill = if s.tinted { Color::BLACK } else { Color::WHITE };
        col().key("root").w_full().h_full().children([
            el().key("spacer").w_full().h(spacer_h),
            col().key("wrapper").w_full().h(100.0).child(
                col().key("dock").w_full().h(60.0).fill(dock_fill).children([
                    el().key("btn_a").size(40.0, 20.0).fill(Color::WHITE),
                    el().key("btn_b").size(40.0, 20.0).fill(Color::BLACK),
                ]),
            ),
        ])
    }

    fn id_of(rt: &Runtime<State>, key: &str) -> (usize, rune_motion::NodeId) {
        let n = rt
            .core()
            .tree
            .iter_nodes()
            .find(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node {key}"));
        let id = n.id;
        let slot = rt.core().tree.slot_of_id(id).expect("slot");
        (slot, id)
    }

    for (kind, label) in [
        (MountKind::AnimatedFillCommit, "animated_fill_commit"),
        (MountKind::DirectDockMount, "direct_dock_mount"),
        (MountKind::MountAllImplicit, "mount_all_implicit"),
    ] {
        let mk = || {
            let mut rt = Runtime::new(State::default(), view, (400.0, 300.0), Env::new(true, 2.0));
            rt.set_paint_keep_strict(true);
            rt.frame(0.0);
            rt
        };
        let (mut kept, mut fresh) = (mk(), mk());

        let (wrapper_slot, wrapper_id) = id_of(&kept, "wrapper");
        let (dock_slot, dock_id) = id_of(&kept, "dock");
        let (btn_a_slot, _) = id_of(&kept, "btn_a");
        let (btn_b_slot, _) = id_of(&kept, "btn_b");
        for (slot, name) in [
            (wrapper_slot, "wrapper"),
            (dock_slot, "dock"),
            (btn_a_slot, "btn_a"),
            (btn_b_slot, "btn_b"),
        ] {
            assert!(kept.core().tree.is_implicit_static(slot), "{label}: {name} starts implicit");
        }
        let paints_before = kept.paint_count();

        // Commit 1 (instant, no paint): move `wrapper` up by 20 pt (y: 60 -> 40).
        // `dock`, `btn_a`, and `btn_b` keep their local origins.
        let mut instant_tx = Tx::default();
        instant_tx.instant();
        for rt in [&mut kept, &mut fresh] {
            rt.state.shifted = true;
            rt.commit(&instant_tx);
        }
        assert_eq!(kept.paint_count(), paints_before, "{label}: commit 1 must not paint");
        assert!(
            kept.core().paint.origin_moved.contains(&wrapper_id),
            "{label}: wrapper must be recorded in origin_moved",
        );
        assert!(
            !kept.core().paint.origin_moved.contains(&dock_id),
            "{label}: dock's local origin did not change",
        );

        // Step 2 (still before paint): mount `dock` into `Scene` at its already-moved position.
        match kind {
            MountKind::AnimatedFillCommit => {
                for rt in [&mut kept, &mut fresh] {
                    rt.state.tinted = true;
                    rt.commit(&Tx::default());
                }
            }
            MountKind::DirectDockMount => {
                for rt in [&mut kept, &mut fresh] {
                    let (_, did) = id_of(rt, "dock");
                    rt.core_mut().ensure_scene_mounted_id(did);
                }
            }
            MountKind::MountAllImplicit => {
                for rt in [&mut kept, &mut fresh] {
                    rt.core_mut().ensure_all_implicit_mounted();
                }
                assert_eq!(kept.core().tree.implicit_static_count(), 0, "{label}: all mounted");
            }
        }
        assert!(!kept.core().tree.is_implicit_static(dock_slot), "{label}: dock must be mounted");
        assert_eq!(kept.paint_count(), paints_before, "{label}: step 2 must not paint");

        // Next paint: `kept` uses `PaintKeep` (strict debug verification enabled); `fresh` forces
        // a full repaint with `off_once = true`.
        kept.core_mut().paint.repaint_pending = true;
        fresh.core_mut().paint.repaint_pending = true;
        fresh.core_mut().paint.keep.or_insert().off_once = true;
        kept.frame(1.0 / 60.0);
        fresh.frame(1.0 / 60.0);

        assert!(kept.paint_count() > paints_before, "{label}: frame must paint");
        assert_eq!(kept.core().paint.keep_check_mismatches(), 0, "{label}: keep mismatch");
        assert_instances_bit_eq(kept.instances(), fresh.instances(), label);

        // Sanity-check that the two 40x20 pt buttons (80x40 px at scale 2) are at y = 80 and 120 px,
        // not their old y = 120 and 160 px.
        let mut btn_ys: Vec<f32> = kept
            .instances()
            .iter()
            .filter(|inst| inst.rect[2] == 80.0 && inst.rect[3] == 40.0)
            .map(|inst| inst.rect[1])
            .collect();
        btn_ys.sort_by(f32::total_cmp);
        assert_eq!(btn_ys, vec![80.0, 120.0], "{label}: buttons must paint at new y");
    }
}
