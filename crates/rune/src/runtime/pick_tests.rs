use std::rc::Rc;

use crate::{Color, Cx, El, Env, Live, Runtime, ScrollSpec, col, el, row};

fn recomputes<S>(rt: &Runtime<S>) -> usize {
    rt.core().pointer.hover_cache.borrow().recomputes
}

#[test]
fn hover_snapshot_caches_across_non_geometry_repaints_and_invalidates_on_hit_changes() {
    struct S {
        fill: Live<Color>,
        target_opacity: Live<f32>,
        target_offset: Live<[f32; 2]>,
        badge_opacity: Live<f32>,
        badge_offset: Live<[f32; 2]>,
        spinner_angle: Live<f32>,
        swap_order: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let (ord_a, ord_b) = if s.swap_order { (2, 1) } else { (1, 2) };
        let target = el()
            .key("target")
            .absolute(10.0, 10.0)
            .size(100.0, 40.0)
            .paint_order(ord_a)
            .live_fill(&s.fill)
            .live_opacity(&s.target_opacity)
            .live_offset(&s.target_offset)
            .on_press(|_: &mut S| {})
            .child(
                el().key("badge")
                    .absolute(0.0, 0.0)
                    .size(40.0, 40.0)
                    .live_opacity(&s.badge_opacity)
                    .live_offset(&s.badge_offset),
            );
        let below = el()
            .key("below")
            .absolute(10.0, 10.0)
            .size(100.0, 40.0)
            .paint_order(ord_b)
            .on_press(|_: &mut S| {});
        // Unkeyed, non-hit rotating spinner must not invalidate hover geometry.
        let spinner = el()
            .absolute(150.0, 10.0)
            .size(20.0, 20.0)
            .fill(Color::WHITE)
            .live_rotation(&s.spinner_angle);
        col().size(240.0, 200.0).child(below).child(target).child(spinner)
    }

    let state = S {
        fill: Live::new(Color::WHITE),
        target_opacity: Live::new(0.5),
        target_offset: Live::new([0.0, 0.0]),
        badge_opacity: Live::new(0.6),
        badge_offset: Live::new([0.0, 0.0]),
        spinner_angle: Live::new(0.0),
        swap_order: false,
    };
    let mut rt = Runtime::new(state, view, (240.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // With swap_order=false, below has paint_order 2 (top) and target has paint_order 1; flip so target is on top.
    rt.update(|s, tx| {
        s.swap_order = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.pointer_move(25.0, 25.0);
    rt.frame(0.0);

    let snap0 = rt.core().hover_snapshot().expect("hovering badge inside target");
    assert_eq!(snap0.key.as_deref(), Some("badge"));
    let count0 = recomputes(&rt);
    let build0 = rt.core().tree.build_gen;
    let geom0 = rt.core().tree.hit_geom_gen;

    // Pure non-geometry repaint: fill color, opacity staying > 0.001, and unkeyed non-hit rotation.
    rt.state.fill.set(Color::BLACK);
    rt.state.target_opacity.set(0.9);
    rt.state.badge_opacity.set(0.85);
    rt.state.spinner_angle.set(1.25);
    rt.frame(1.0 / 60.0);
    assert!(rt.core().tree.build_gen > build0, "paint frame ran");
    assert_eq!(rt.core().tree.hit_geom_gen, geom0, "non-geometry repaint kept hit_geom_gen");
    let snap1 = rt.core().hover_snapshot().expect("cached hover snapshot");
    assert_eq!(recomputes(&rt), count0, "hover_snapshot hit cache");
    assert!(Rc::ptr_eq(&snap0, &snap1), "returned identical Rc snapshot");

    // Keyed passive descendant fades below 0.001 threshold without a commit -> immediate invalidation.
    rt.state.badge_opacity.set(0.0);
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.core().tree.hit_geom_gen, geom0, "badge crossing 0.001 bumps hit_geom_gen");
    let snap2 = rt.core().hover_snapshot().expect("falls back to target");
    assert_eq!(snap2.key.as_deref(), Some("target"));
    assert!(recomputes(&rt) > count0);

    // Keyed passive descendant reappears and then moves off the pointer.
    rt.state.badge_opacity.set(0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("badge"));
    rt.state.badge_offset.set([60.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("target"));

    // Hit target fades below 0.001 without a commit -> reveals underlying hit target immediately.
    rt.state.target_opacity.set(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("below"));

    // Hit target reappears above 0.001 -> takes hover back.
    rt.state.target_opacity.set(0.75);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("target"));

    // Hit target moves off pointer via live_offset without a commit -> reveals underlying hit target.
    rt.state.target_offset.set([120.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("below"));

    // Move back and reorder via paint_order commit -> underlying element becomes topmost.
    rt.state.target_offset.set([0.0, 0.0]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("target"));
    rt.update(|s, tx| {
        s.swap_order = false;
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("below"));
}

#[test]
fn hover_snapshot_invalidates_on_scroll_and_drag_hit_gen_ignores_below_titlebar_scroll() {
    struct S {
        spinner_opacity: Live<f32>,
        bar_offset: Live<[f32; 2]>,
        btn_offset: Live<[f32; 2]>,
        overlay_offset: Live<[f32; 2]>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let bar = row()
            .key("bar")
            .size(300.0, 36.0)
            .live_offset(&s.bar_offset)
            .window_drag()
            .child(
                el().key("bar-btn")
                    .size(40.0, 36.0)
                    .live_offset(&s.btn_offset)
                    .on_press(|_: &mut S| {}),
            );
        let spinner = el()
            .key("spinner")
            .size(16.0, 16.0)
            .fill(Color::WHITE)
            .live_opacity(&s.spinner_opacity);
        let rows = (0..12).map(|k| {
            el().key(format!("row-{k}"))
                .size(300.0, 40.0)
                .on_press(|_: &mut S| {})
        });
        let list = col()
            .key("list")
            .size(300.0, 160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children(rows);
        let overlay = el()
            .key("overlay")
            .absolute(100.0, 50.0)
            .size(40.0, 20.0)
            .live_offset(&s.overlay_offset)
            .on_press(|_: &mut S| {});
        col().size(300.0, 240.0).child(bar).child(spinner).child(list).child(overlay)
    }

    let state = S {
        spinner_opacity: Live::new(0.4),
        bar_offset: Live::new([0.0, 0.0]),
        btn_offset: Live::new([0.0, 0.0]),
        overlay_offset: Live::new([0.0, 0.0]),
    };
    let mut rt = Runtime::new(state, view, (300.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Hover inside row-0 (list starts at y = 36 + 16 = 52; pick x = 20 to avoid overlay at x = 100..140).
    rt.pointer_move(20.0, 70.0);
    rt.frame(0.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("row-0"));

    // Pure spinner opacity repaint with a warm hover_cache leaves both gens untouched.
    let hit0 = rt.core().tree.hit_geom_gen;
    let drag0 = rt.core().tree.drag_hit_gen;
    rt.state.spinner_opacity.set(0.9);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().tree.hit_geom_gen, hit0);
    assert_eq!(rt.core().tree.drag_hit_gen, drag0);

    // Clearing hover_cache short-circuits hit_geom_gen (O(1) bump) while drag_hit_gen stays flat.
    rt.core().pointer.clear_hover_cache();
    rt.state.spinner_opacity.set(0.7);
    rt.frame(1.0 / 60.0);
    assert_ne!(rt.core().tree.hit_geom_gen, hit0, "uncached hover short-circuits with O(1) hit_geom_gen bump");
    let hit0 = rt.core().tree.hit_geom_gen;
    assert_eq!(rt.core().tree.drag_hit_gen, drag0, "drag_hit_gen ignores uncached hover short-circuit");
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("row-0"));

    // Scrolling the list below the titlebar invalidates hover_snapshot but keeps drag_hit_gen steady.
    rt.wheel(20.0, 100.0, -160.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    assert_ne!(rt.core().tree.hit_geom_gen, hit0, "scroll must bump hit_geom_gen");
    assert_ne!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("row-0"), "scroll must update hovered row");
    assert_eq!(rt.core().tree.drag_hit_gen, drag0, "scroll below titlebar must not bump drag_hit_gen");

    // Moving the titlebar drag bar itself bumps drag_hit_gen immediately.
    rt.state.bar_offset.set([24.0, 0.0]);
    rt.frame(1.0 / 60.0);
    let drag1 = rt.core().tree.drag_hit_gen;
    assert_ne!(drag1, drag0, "titlebar drag motion bumps drag_hit_gen");

    // Moving an interactive button overlapping the titlebar bumps drag_hit_gen immediately.
    rt.state.btn_offset.set([16.0, 0.0]);
    rt.frame(1.0 / 60.0);
    let drag2 = rt.core().tree.drag_hit_gen;
    assert_ne!(drag2, drag1, "overlapping button motion bumps drag_hit_gen");

    // Sliding an overlay from below the titlebar up into the titlebar bumps drag_hit_gen immediately.
    rt.state.overlay_offset.set([0.0, -30.0]);
    rt.frame(1.0 / 60.0);
    let drag3 = rt.core().tree.drag_hit_gen;
    assert_ne!(drag3, drag2, "overlay entering titlebar bounds bumps drag_hit_gen");
}

#[test]
fn collect_keyed_descendants_reuses_rank_scratch_and_picks_topmost_painted() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        el().key("host")
            .size(120.0, 80.0)
            .on_press(|_: &mut ()| {})
            .child(el().key("front").absolute(0.0, 0.0).size(100.0, 60.0).paint_order(5))
            .child(el().key("back").absolute(0.0, 0.0).size(100.0, 60.0).paint_order(1))
    }

    let mut rt = Runtime::new((), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(!rt.core().paint.layer_paint_order().is_empty(), "paint_order populates layer_paint_order");

    rt.pointer_move(20.0, 20.0);
    rt.frame(0.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("front"));
    let cap = rt.core().pointer.hover_cache.borrow().rank_scratch.capacity();
    assert!(cap >= rt.core().tree.live_len(), "rank_scratch populated");

    for x in [25.0, 30.0, 35.0, 40.0] {
        rt.pointer_move(x, 20.0);
        let snap = rt.core().hover_snapshot().expect("hover front");
        assert_eq!(snap.key.as_deref(), Some("front"));
        assert_eq!(rt.core().pointer.hover_cache.borrow().rank_scratch.capacity(), cap, "rank_scratch reused without realloc");
    }
}

#[test]
fn hover_snapshot_indexed_subtree_matches_reference_with_raise_portal_and_capture() {
    const OVERLAY: crate::OverlayTarget = crate::OverlayTarget::new("pick-test-overlay");

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut spacers = col().size(1.0, 1.0);
        for i in 0..80 {
            spacers = spacers.child(if i % 4 == 0 {
                el().key(format!("sp-{i}")).size(1.0, 1.0)
            } else {
                el().size(1.0, 1.0)
            });
        }
        let portal_card = el()
            .key("portal-card")
            .absolute(140.0, 10.0)
            .size(60.0, 40.0)
            .fill(Color::WHITE);
        let host = el()
            .key("host")
            .absolute(10.0, 10.0)
            .size(120.0, 80.0)
            .on_press(|_: &mut ()| {})
            .child(el().key("lifted").absolute(0.0, 0.0).size(40.0, 40.0).raise())
            .child(el().key("front").absolute(0.0, 0.0).size(80.0, 40.0).paint_order(5))
            .child(el().key("back").absolute(0.0, 0.0).size(80.0, 40.0).paint_order(1))
            .child(el().key("portal-owner").size(10.0, 10.0).portal(OVERLAY, portal_card));
        el().key("root")
            .size(240.0, 180.0)
            .child(spacers)
            .child(host)
            .child(el().key("leaf-btn").absolute(10.0, 110.0).size(60.0, 30.0).on_press(|_: &mut ()| {}))
            .child(el().key("bg-panel").absolute(140.0, 110.0).size(60.0, 30.0))
            .child(el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).overlay_target(OVERLAY))
    }

    let mut rt = Runtime::new((), view, (240.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().tree.live_len() > 80, "exercises indexed hover subtree path");

    rt.pointer_move(25.0, 25.0);
    rt.frame(0.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("lifted"));

    let host_idx = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("host")).expect("host");
    let mut paths = Vec::new();
    rt.core().collect_keyed_descendants(host_idx, 25.0, 25.0, &mut paths);
    let expected: Vec<String> = ["lifted", "front", "back"]
        .into_iter()
        .map(|k| rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(k)).unwrap().path.to_string())
        .collect();
    assert_eq!(paths, expected);

    rt.pointer_move(60.0, 25.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("front"));

    rt.pointer_move(160.0, 25.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("portal-card"));

    rt.pointer_move(30.0, 125.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("leaf-btn"));

    rt.pointer_move(160.0, 125.0);
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("bg-panel"));

    // Captured pointer: cache hit must not allocate a captured `String` or recompute.
    rt.pointer_move(60.0, 25.0);
    rt.pointer_down(60.0, 25.0);
    rt.frame(0.0);
    assert!(rt.core().pointer.captured_path().is_some(), "press holds pointer capture");
    let cap_snap0 = rt.core().hover_snapshot().expect("captured hover");
    assert_eq!(cap_snap0.key.as_deref(), Some("front"));
    let count0 = recomputes(&rt);
    let allocs0 = crate::tooling::test_alloc::allocs();
    let cap_snap1 = rt.core().hover_snapshot().expect("cached captured hover");
    let allocs1 = crate::tooling::test_alloc::allocs();
    assert_eq!(recomputes(&rt), count0, "captured hover_snapshot must hit cache");
    assert_eq!(allocs1, allocs0, "captured hover_snapshot cache hit must not allocate");
    assert!(Rc::ptr_eq(&cap_snap0, &cap_snap1));

    // Clearing hover_cache invalidates rank_scratch and recomputes identical paint order.
    rt.pointer_up(60.0, 25.0);
    rt.frame(0.0);
    rt.pointer_move(25.0, 25.0);
    rt.core().pointer.clear_hover_cache();
    assert_eq!(rt.core().hover_snapshot().as_deref().and_then(|s| s.key.as_deref()), Some("lifted"));
}

#[test]
fn collect_keyed_descendants_large_bfs_falls_back_cleanly() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut root = el().key("root").size(120.0, 80.0)
            .child(el().key("branch").absolute(0.0, 0.0).size(100.0, 60.0)
                .child(el().key("leaf").size(80.0, 40.0)))
            .child(el().key("sibling").absolute(0.0, 0.0).size(100.0, 60.0));
        for i in 0..70 {
            root = root.child(el().key(format!("s-{i}")).absolute(110.0, 70.0).size(1.0, 1.0));
        }
        root
    }
    let mut rt = Runtime::new((), view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().tree.live_len() > 64);
    let branch = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("branch")).unwrap();
    let leaf = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("leaf")).unwrap();
    let sibling = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("sibling")).unwrap();
    assert_eq!((branch, leaf, sibling), (1, 2, 3));
    let leaf_path = rt.core().tree.node(leaf).path.to_string();
    let core = rt.core_mut();
    core.tree.swap_slots_for_test(leaf, sibling);
    core.tree.node_mut(leaf).set_parent(Some(0));
    core.tree.node_mut(sibling).set_parent(Some(branch));
    core.paint.drawn.swap(leaf, sibling);
    core.paint.inh_scratch.swap(leaf, sibling);
    if core.paint.drawn_scale.len() > sibling {
        core.paint.drawn_scale.swap(leaf, sibling);
    }
    let mut paths = Vec::new();
    rt.core().collect_keyed_descendants(branch, 20.0, 20.0, &mut paths);
    assert_eq!(paths, vec![leaf_path]);
}

#[test]
fn collect_keyed_descendants_large_sparse_late_child_uses_dfs_fallback() {
    fn view(show_leaf: &bool, _: &mut Cx<bool>) -> El {
        let mut branch = el().key("branch").absolute(0.0, 0.0).size(100.0, 60.0);
        if *show_leaf {
            branch = branch.child(el().key("leaf").size(80.0, 40.0));
        }
        let mut root = el()
            .key("root")
            .size(120.0, 80.0)
            .child(branch)
            .child(el().key("sibling").absolute(0.0, 0.0).size(100.0, 60.0));
        for i in 0..70 {
            root = root.child(el().key(format!("s-{i}")).absolute(110.0, 70.0).size(1.0, 1.0));
        }
        root
    }

    let mut rt = Runtime::new(false, view, (120.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|show, tx| {
        tx.instant();
        *show = true;
    });
    rt.frame(0.0);

    assert!(rt.core().tree.live_len() > 64);
    assert!(rt.core().tree.topo_is_synced());
    let branch = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("branch")).unwrap();
    let leaf = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("leaf")).unwrap();
    let sibling = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("sibling")).unwrap();
    assert!(leaf > sibling, "late-mounted leaf ({leaf}) should sit past sibling ({sibling})");
    let leaf_path = rt.core().tree.node(leaf).path.to_string();

    let mut paths = Vec::new();
    rt.core().collect_keyed_descendants(branch, 20.0, 20.0, &mut paths);
    assert_eq!(paths, vec![leaf_path]);
}
