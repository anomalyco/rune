use super::*;

fn assert_presented_bit_eq(a: Presented, b: Presented, label: &str) {
    assert_eq!(a.node, b.node, "{label}: node");
    assert_eq!(a.parent, b.parent, "{label}: parent");
    assert_eq!(a.rect.x.to_bits(), b.rect.x.to_bits(), "{label}: rect.x");
    assert_eq!(a.rect.y.to_bits(), b.rect.y.to_bits(), "{label}: rect.y");
    assert_eq!(a.rect.w.to_bits(), b.rect.w.to_bits(), "{label}: rect.w");
    assert_eq!(a.rect.h.to_bits(), b.rect.h.to_bits(), "{label}: rect.h");
    assert_eq!(a.opacity.to_bits(), b.opacity.to_bits(), "{label}: opacity");
    assert_eq!(a.anchor.x.to_bits(), b.anchor.x.to_bits(), "{label}: anchor.x");
    assert_eq!(a.anchor.y.to_bits(), b.anchor.y.to_bits(), "{label}: anchor.y");
    assert_eq!(a.phase, b.phase, "{label}: phase");
    assert_eq!(a.in_flow, b.in_flow, "{label}: in_flow");
    assert_eq!(a.flags, b.flags, "{label}: flags");
}

#[test]
fn instant_frame_updates_1000_resting_nodes_in_place_with_zero_tracks_and_bit_identical_poses() {
    const COUNT: usize = 1_000;
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    lazy.set_pixel_scale(1.5);
    eager.set_pixel_scale(1.5);

    let root = NodeId(1);
    let root_r = Rect::new(0.25, 0.5, 800.0, 24_000.0);
    let root_slot = lazy.insert_lazy_resting(
        root,
        None,
        None,
        root_r,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);

    for k in 0..COUNT {
        let id = NodeId(100 + k as u64);
        let r0 = Rect::new(8.25, (k as f32) * 20.5, 240.0, 18.0);
        lazy.insert_lazy_resting(
            id,
            Some(root),
            Some(root_slot),
            r0,
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        eager.insert(id, NodeSpec::new(r0).parent(root), Mount::Initial);
    }

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.resting_len(), COUNT + 1);
    assert_eq!(lazy.store().track_len(), 0);
    assert_eq!(eager.store().track_len(), 0);

    // Move all 1,000 resting nodes via `LayoutAnim::INSTANT` after Frame 0 presentation.
    for k in 0..COUNT {
        let id = NodeId(100 + k as u64);
        let r1 = Rect::new(24.75, (k as f32) * 24.25 + 3.0, 320.5, 20.0);
        lazy.set_frame(id, r1, LayoutAnim::INSTANT);
        eager.set_frame(id, r1, LayoutAnim::INSTANT);
    }

    // Pre-present queries still report the Frame 0 pose, while `get`/`is_resting_at` see r1.
    let sample = NodeId(100 + 42);
    let sample_r1 = Rect::new(24.75, 42.0 * 24.25 + 3.0, 320.5, 20.0);
    assert_presented_bit_eq(
        lazy.presented(sample).unwrap(),
        eager.presented(sample).unwrap(),
        "pre-present sample",
    );
    assert_eq!(lazy.exact_y_f64(sample), eager.exact_y_f64(sample));
    assert_eq!(lazy.get(sample, prop::FRAME), Some(sample_r1));
    assert!(lazy.is_resting_at(sample, sample_r1));
    assert_eq!(lazy.materialized_len(), 0, "queued instant frames must not promote resting nodes");
    assert_eq!(lazy.store().track_len(), 0, "queued instant frames must not allocate store tracks");

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);

    assert_eq!(lazy.materialized_len(), 0, "all 1,000 moved nodes remain resting");
    assert_eq!(lazy.resting_len(), COUNT + 1);
    assert_eq!(lazy.store().track_len(), 0, "resting instant moves allocate zero tracks");
    assert_eq!(eager.store().track_len(), 0, "active instant moves allocate zero tracks");
    assert_eq!(lazy.changed().len(), COUNT);
    assert_eq!(lazy.changed(), eager.changed(), "changed parity across 1,000 nodes");
    assert_eq!(lazy.paint_changed(), eager.paint_changed(), "paint_changed parity");

    for k in 0..COUNT {
        let id = NodeId(100 + k as u64);
        assert_presented_bit_eq(
            lazy.presented(id).unwrap(),
            eager.presented(id).unwrap(),
            "post-frame-1",
        );
        assert_eq!(lazy.exact_rect(id), eager.exact_rect(id));
        assert_eq!(lazy.exact_x_f64(id).map(f64::to_bits), eager.exact_x_f64(id).map(f64::to_bits));
        assert_eq!(lazy.exact_y_f64(id).map(f64::to_bits), eager.exact_y_f64(id).map(f64::to_bits));
        assert_eq!(lazy.exact_scroll_pose(id), eager.exact_scroll_pose(id));
        assert_eq!(lazy.world(id), eager.world(id));
    }

    // Second pass via `land_frame` + `present()` also stays in place with zero tracks.
    for k in 0..COUNT {
        let id = NodeId(100 + k as u64);
        let r2 = Rect::new(40.0, (k as f32) * 26.0, 360.0, 22.0);
        lazy.land_frame(id, r2);
        eager.land_frame(id, r2);
    }
    lazy.present();
    eager.present();
    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.store().track_len(), 0);
    assert_eq!(eager.store().track_len(), 0);
    assert_eq!(lazy.changed(), eager.changed());
    assert_eq!(lazy.paint_changed(), eager.paint_changed());

    lazy.shrink_to_live();
    assert_eq!(lazy.resting.pending_frames.capacity(), 0, "shrink_to_live releases pending_frames");
}

#[test]
fn resting_instant_move_then_spring_animates_smoothly_from_new_frame() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (a, b) = (NodeId(1), NodeId(2));
    let r0 = Rect::new(0.0, 0.0, 80.0, 30.0);
    let r1 = Rect::new(100.0, 0.0, 80.0, 30.0);
    let r2 = Rect::new(200.0, 0.0, 80.0, 30.0);

    for id in [a, b] {
        lazy.insert_lazy_resting(
            id,
            None,
            None,
            r0,
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        eager.insert(id, NodeSpec::new(r0), Mount::Initial);
    }
    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    // Node `a`: Frame 1 instant `0 -> 100`, then Frame 2 spring `100 -> 200`.
    lazy.set_frame(a, r1, LayoutAnim::INSTANT);
    eager.set_frame(a, r1, LayoutAnim::INSTANT);
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.store().track_len(), 0);
    assert_eq!(lazy.presented(a).unwrap().rect, r1);

    lazy.set_frame(a, r2, Spring::SMOOTH);
    eager.set_frame(a, r2, Spring::SMOOTH);

    // Node `b`: Same-commit instant `0 -> 100` immediately followed by spring `100 -> 200`.
    lazy.set_frame(b, r1, LayoutAnim::INSTANT);
    eager.set_frame(b, r1, LayoutAnim::INSTANT);
    lazy.set_frame(b, r2, Spring::SMOOTH);
    eager.set_frame(b, r2, Spring::SMOOTH);

    for step in 2..=20 {
        let t = (step as f64) / 60.0;
        let lo = lazy.frame_at(t);
        let eo = eager.frame_at(t);
        assert_eq!(lo.animating, eo.animating, "step {step}: animating");
        for id in [a, b] {
            let lp = lazy.presented(id).unwrap();
            let ep = eager.presented(id).unwrap();
            assert_presented_bit_eq(lp, ep, "spring-after-instant");
            if step == 4 {
                assert!(
                    lp.rect.x > 100.0 && lp.rect.x < 200.0,
                    "node {id:?} must spring smoothly from 100 -> 200, got x={}",
                    lp.rect.x,
                );
            }
        }
    }

    lazy.frame_at(3.0);
    eager.frame_at(3.0);
    for id in [a, b] {
        assert_eq!(lazy.presented(id).unwrap().rect, r2);
        assert_eq!(eager.presented(id).unwrap().rect, r2);
    }
}

#[test]
fn instant_frame_cancels_active_spring_immediately() {
    let mut scene = Scene::new();
    let id = NodeId(1);
    let r0 = Rect::new(0.0, 0.0, 100.0, 40.0);
    let r_target = Rect::new(200.0, 40.0, 140.0, 60.0);
    let r_snap = Rect::new(150.0, 20.0, 120.0, 50.0);

    scene.insert(id, NodeSpec::new(r0), Mount::Initial);
    scene.frame_at(0.0);

    // Start a live spring and verify mid-flight animation.
    scene.set_frame(id, r_target, Spring::new(0.4, 0.0));
    let mid = scene.frame_at(0.06);
    assert!(mid.animating, "spring must be animating mid-flight");
    let mid_x = scene.presented(id).unwrap().rect.x;
    assert!(mid_x > 0.0 && mid_x < 200.0, "expected mid-flight x, got {mid_x}");

    // Snapping to a new frame via `LayoutAnim::INSTANT` cancels the spring at once.
    scene.set_frame(id, r_snap, LayoutAnim::INSTANT);
    let landed = scene.frame_at(0.06);
    assert!(!landed.animating, "instant frame must cancel active spring");
    assert_eq!(scene.presented(id).unwrap().rect, r_snap);

    // Restart spring and verify snapping to the SAME target also cancels when `keep_flights` is off.
    scene.set_frame(id, r_target, Spring::new(0.4, 0.0));
    assert!(scene.frame_at(0.12).animating);
    scene.set_frame(id, r_target, LayoutAnim::INSTANT);
    assert!(!scene.frame_at(0.12).animating, "instant frame cancels spring to same target");
    assert_eq!(scene.presented(id).unwrap().rect, r_target);

    // With `keep_flights(true)`, `LayoutAnim::INSTANT` to the same target keeps the spring running.
    scene.keep_flights(true);
    scene.set_frame(id, r0, Spring::new(0.4, 0.0));
    assert!(scene.frame_at(0.18).animating);
    scene.set_frame(id, r0, LayoutAnim::INSTANT);
    assert!(scene.frame_at(0.20).animating, "keep_flights preserves spring to same target");
}

#[test]
fn active_non_animating_node_instant_frame_keeps_zero_tracks() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    let child = NodeId(2);
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 400.0, 300.0)), Mount::Initial);
    scene.insert(child, NodeSpec::new(Rect::new(10.0, 10.0, 80.0, 30.0)).parent(root), Mount::Initial);
    scene.frame_at(0.0);
    assert_eq!(scene.store().track_len(), 0);

    let c1 = Rect::new(50.0, 40.0, 120.0, 36.0);
    scene.set_frame(child, c1, LayoutAnim::INSTANT);
    let out = scene.frame_at(1.0 / 60.0);
    assert!(!out.animating);
    assert_eq!(scene.store().track_len(), 0, "active instant set_frame must not allocate a track");
    assert_eq!(scene.presented(child).unwrap().rect, c1);
    assert_eq!(scene.paint_changed(), &[child]);

    let c2 = Rect::new(90.0, 60.0, 140.0, 40.0);
    scene.land_frame(child, c2);
    scene.present();
    assert_eq!(scene.store().track_len(), 0, "active land_frame must not allocate a track");
    assert_eq!(scene.presented(child).unwrap().rect, c2);
}

#[test]
fn resting_parent_size_only_resize_and_move_preserve_paint_changed_parity() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (parent, child, grand) = (NodeId(1), NodeId(2), NodeId(3));
    let p0 = Rect::new(10.0, 20.0, 200.0, 100.0);
    let c0 = Rect::new(5.0, 8.0, 80.0, 30.0);
    let g0 = Rect::new(2.0, 4.0, 30.0, 12.0);

    let ps = lazy.insert_lazy_resting(
        parent, None, None, p0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    let cs = lazy.insert_lazy_resting(
        child, Some(parent), Some(ps), c0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        grand, Some(child), Some(cs), g0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager.insert(parent, NodeSpec::new(p0), Mount::Initial);
    eager.insert(child, NodeSpec::new(c0).parent(parent), Mount::Initial);
    eager.insert(grand, NodeSpec::new(g0).parent(child), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    // 1. Size-only resize on resting parent: descendants appear in `changed` but NOT `paint_changed`.
    let p1 = Rect::new(10.0, 20.0, 320.0, 160.0);
    lazy.set_frame(parent, p1, LayoutAnim::INSTANT);
    eager.set_frame(parent, p1, LayoutAnim::INSTANT);
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);

    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.store().track_len(), 0);
    assert_eq!(lazy.changed(), eager.changed(), "size-only changed parity");
    assert_eq!(lazy.paint_changed(), eager.paint_changed(), "size-only paint_changed parity");
    assert_eq!(lazy.paint_changed(), &[parent]);

    // 2. Origin shift on resting parent: parent, child, and grandchild all appear in `paint_changed`.
    let p2 = Rect::new(40.0, 50.0, 320.0, 160.0);
    lazy.set_frame(parent, p2, LayoutAnim::INSTANT);
    eager.set_frame(parent, p2, LayoutAnim::INSTANT);
    lazy.frame_at(2.0 / 60.0);
    eager.frame_at(2.0 / 60.0);

    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.store().track_len(), 0);
    assert_eq!(lazy.changed(), eager.changed(), "origin-shift changed parity");
    assert_eq!(lazy.paint_changed(), eager.paint_changed(), "origin-shift paint_changed parity");
    assert_eq!(lazy.paint_changed(), &[parent, child, grand]);
}

#[test]
fn scattered_resting_updates_and_scale_change_match_eager_bfs_order() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (root, left, right, l_leaf, r_leaf) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5));
    let root_r = Rect::new(0.0, 0.0, 400.0, 300.0);
    let left_r = Rect::new(0.0, 0.0, 180.0, 200.0);
    let right_r = Rect::new(200.0, 0.0, 180.0, 200.0);
    let leaf_r = Rect::new(10.0, 10.0, 60.0, 24.0);

    let rs = lazy.insert_lazy_resting(
        root, None, None, root_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    let ls = lazy.insert_lazy_resting(
        left, Some(root), Some(rs), left_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    let rrs = lazy.insert_lazy_resting(
        right, Some(root), Some(rs), right_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        l_leaf, Some(left), Some(ls), leaf_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        r_leaf, Some(right), Some(rrs), leaf_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    eager.insert(left, NodeSpec::new(left_r).parent(root), Mount::Initial);
    eager.insert(right, NodeSpec::new(right_r).parent(root), Mount::Initial);
    eager.insert(l_leaf, NodeSpec::new(leaf_r).parent(left), Mount::Initial);
    eager.insert(r_leaf, NodeSpec::new(leaf_r).parent(right), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    // Mutate scattered leaves in reverse tree order (`r_leaf` before `l_leaf`).
    let r_leaf_1 = Rect::new(22.0, 18.0, 70.0, 24.0);
    let l_leaf_1 = Rect::new(14.0, 26.0, 64.0, 24.0);
    lazy.set_frame(r_leaf, r_leaf_1, LayoutAnim::INSTANT);
    eager.set_frame(r_leaf, r_leaf_1, LayoutAnim::INSTANT);
    lazy.land_frame(l_leaf, l_leaf_1);
    eager.land_frame(l_leaf, l_leaf_1);

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.store().track_len(), 0);
    assert_eq!(lazy.changed(), eager.changed(), "scattered reverse-order BFS parity");
    assert_eq!(lazy.paint_changed(), eager.paint_changed());

    // Simultaneous scale change + instant frame update on a resting node emits each node once.
    let left_r1 = Rect::new(4.3, 2.7, 190.0, 200.0);
    lazy.set_pixel_scale(1.25);
    eager.set_pixel_scale(1.25);
    lazy.set_frame(left, left_r1, LayoutAnim::INSTANT);
    eager.set_frame(left, left_r1, LayoutAnim::INSTANT);
    lazy.frame_at(2.0 / 60.0);
    eager.frame_at(2.0 / 60.0);

    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.store().track_len(), 0);
    assert_eq!(lazy.changed(), eager.changed(), "scale + pending resting frame parity");
    assert_eq!(lazy.paint_changed(), eager.paint_changed());
}