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
#[test]
fn bfs_order_interleaves_cascaded_left_child_before_pending_right_cousin() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (root, left, right, left_leaf, right_leaf) =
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
        left_leaf, Some(left), Some(ls), leaf_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        right_leaf, Some(right), Some(rrs), leaf_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    eager.insert(left, NodeSpec::new(left_r).parent(root), Mount::Initial);
    eager.insert(right, NodeSpec::new(right_r).parent(root), Mount::Initial);
    eager.insert(left_leaf, NodeSpec::new(leaf_r).parent(left), Mount::Initial);
    eager.insert(right_leaf, NodeSpec::new(leaf_r).parent(right), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    // Move `left` (depth 1, cascades to `left_leaf` at depth 2) and `right_leaf` (depth 2).
    // Strict BFS must emit `[left, left_leaf, right_leaf]`, never `[left, right_leaf, left_leaf]`.
    let left_1 = Rect::new(12.0, 4.0, 180.0, 200.0);
    let right_leaf_1 = Rect::new(24.0, 18.0, 64.0, 24.0);
    lazy.set_frame(left, left_1, LayoutAnim::INSTANT);
    eager.set_frame(left, left_1, LayoutAnim::INSTANT);
    lazy.set_frame(right_leaf, right_leaf_1, LayoutAnim::INSTANT);
    eager.set_frame(right_leaf, right_leaf_1, LayoutAnim::INSTANT);

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);

    assert_eq!(lazy.materialized_len(), 0);
    assert_eq!(lazy.store().track_len(), 0);
    let order: Vec<NodeId> = lazy.changed().iter().map(|p| p.node).collect();
    assert_eq!(order, vec![left, left_leaf, right_leaf]);
    assert_eq!(lazy.changed(), eager.changed());
    assert_eq!(lazy.paint_changed(), eager.paint_changed());
}

#[test]
fn mixed_active_sibling_emits_before_resting_grandchildren_and_size_only_cascade_matches_eager() {
    // 1. Active sibling `b` at depth 1 must emit BEFORE `a`'s promoted resting descendants at
    //    depths 2 and 3.
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (root, a, b, a_child, a_grand) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5));
    let root_r = Rect::new(0.0, 0.0, 500.0, 300.0);
    let a0 = Rect::new(10.0, 10.0, 180.0, 100.0);
    let b0 = Rect::new(220.0, 10.0, 180.0, 100.0);
    let ac0 = Rect::new(8.0, 8.0, 100.0, 40.0);
    let ag0 = Rect::new(4.0, 4.0, 40.0, 16.0);

    lazy.insert(root, NodeSpec::new(root_r), Mount::Initial);
    lazy.insert(a, NodeSpec::new(a0).parent(root), Mount::Initial);
    lazy.insert(b, NodeSpec::new(b0).parent(root), Mount::Initial);
    let ac_slot = lazy.insert_lazy_resting(
        a_child, Some(a), None, ac0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        a_grand, Some(a_child), Some(ac_slot), ag0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);
    eager.insert(a, NodeSpec::new(a0).parent(root), Mount::Initial);
    eager.insert(b, NodeSpec::new(b0).parent(root), Mount::Initial);
    eager.insert(a_child, NodeSpec::new(ac0).parent(a), Mount::Initial);
    eager.insert(a_grand, NodeSpec::new(ag0).parent(a_child), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.resting_len(), 2);

    let a1 = Rect::new(30.0, 10.0, 180.0, 100.0);
    let b1 = Rect::new(240.0, 10.0, 180.0, 100.0);
    lazy.set_frame(a, a1, LayoutAnim::INSTANT);
    eager.set_frame(a, a1, LayoutAnim::INSTANT);
    lazy.set_frame(b, b1, LayoutAnim::INSTANT);
    eager.set_frame(b, b1, LayoutAnim::INSTANT);

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);

    let order: Vec<NodeId> = lazy.changed().iter().map(|p| p.node).collect();
    assert_eq!(order, vec![a, b, a_child, a_grand]);
    assert_eq!(lazy.changed(), eager.changed());
    assert_eq!(lazy.paint_changed(), eager.paint_changed());

    // 2. Size-only resize on an active parent cascades `changed()` to unqueued resting descendants
    //    without promoting them, while omitting unmoved descendants from `paint_changed()`.
    let mut lazy2 = Scene::new();
    let mut eager2 = Scene::new();
    let (r2, c2, d2, c2_leaf) = (NodeId(10), NodeId(11), NodeId(12), NodeId(13));
    lazy2.insert(r2, NodeSpec::new(root_r), Mount::Initial);
    let c2_slot = lazy2.insert_lazy_resting(
        c2, Some(r2), None, a0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy2.insert_lazy_resting(
        d2, Some(r2), None, b0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy2.insert_lazy_resting(
        c2_leaf, Some(c2), Some(c2_slot), ac0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );

    eager2.insert(r2, NodeSpec::new(root_r), Mount::Initial);
    eager2.insert(c2, NodeSpec::new(a0).parent(r2), Mount::Initial);
    eager2.insert(d2, NodeSpec::new(b0).parent(r2), Mount::Initial);
    eager2.insert(c2_leaf, NodeSpec::new(ac0).parent(c2), Mount::Initial);

    lazy2.frame_at(0.0);
    eager2.frame_at(0.0);

    let root_resized = Rect::new(0.0, 0.0, 640.0, 360.0);
    let leaf_moved = Rect::new(20.0, 12.0, 110.0, 40.0);
    lazy2.set_frame(r2, root_resized, LayoutAnim::INSTANT);
    eager2.set_frame(r2, root_resized, LayoutAnim::INSTANT);
    lazy2.set_frame(c2_leaf, leaf_moved, LayoutAnim::INSTANT);
    eager2.set_frame(c2_leaf, leaf_moved, LayoutAnim::INSTANT);

    lazy2.frame_at(1.0 / 60.0);
    eager2.frame_at(1.0 / 60.0);

    assert_eq!(lazy2.materialized_len(), 1, "resting descendants must stay unpromoted");
    assert_eq!(lazy2.resting_len(), 3);
    assert_eq!(lazy2.store().track_len(), 0);
    assert_eq!(lazy2.changed(), eager2.changed(), "size-only active cascade changed() parity");
    assert_eq!(lazy2.paint_changed(), eager2.paint_changed(), "size-only paint_changed() parity");
    assert_eq!(lazy2.paint_changed(), &[r2, c2_leaf]);
}

#[test]
fn store_mut_live_spring_cancelled_by_instant_set_frame_to_current_frame() {
    let r_a = Rect::new(0.0, 0.0, 80.0, 30.0);
    let r_b = Rect::new(20.0, 30.0, 100.0, 40.0);
    let r_c = Rect::new(220.0, 90.0, 160.0, 60.0);

    // Test both active (`NodeId(1)`) and resting (`NodeId(2)`) nodes initially at `r_b`:
    // `store_mut().set(FRAME, r_b)` -> `store_mut().animate(FRAME, r_c, Spring)` ->
    // `set_frame(r_b, LayoutAnim::INSTANT)` must cancel the spring cleanly instead of returning early.
    let mut scene = Scene::new();
    let active_id = NodeId(1);
    let resting_id = NodeId(2);
    scene.insert(active_id, NodeSpec::new(r_b), Mount::Initial);
    scene.insert_lazy_resting(
        resting_id, None, None, r_b, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    scene.frame_at(0.0);

    for id in [active_id, resting_id] {
        scene.store_mut().set(id, prop::FRAME, r_b);
        scene.store_mut().animate(id, prop::FRAME, r_c, Spring::SMOOTH);
        scene.set_frame(id, r_b, LayoutAnim::INSTANT);
    }

    let out = scene.frame_at(0.05);
    assert!(!out.animating, "instant set_frame to B must cancel live store_mut spring toward C");
    for id in [active_id, resting_id] {
        assert_eq!(scene.presented(id).unwrap().rect, r_b);
    }

    // With `keep_flights(true)`, landing on the in-flight target `r_b` preserves the running spring.
    let mut keep_scene = Scene::new();
    let keep_id = NodeId(3);
    keep_scene.insert(keep_id, NodeSpec::new(r_b), Mount::Initial);
    keep_scene.frame_at(0.0);
    keep_scene.keep_flights(true);
    keep_scene.store_mut().set(keep_id, prop::FRAME, r_a);
    keep_scene.store_mut().animate(keep_id, prop::FRAME, r_b, Spring::new(0.4, 0.0));
    keep_scene.set_frame(keep_id, r_b, LayoutAnim::INSTANT);
    assert!(
        keep_scene.frame_at(0.05).animating,
        "keep_flights must keep store_mut spring toward B alive when landing on B",
    );
}

#[test]
fn edge_lane_roundtrip_ulp_parity_at_large_origin_and_fractional_size() {
    let r0 = Rect::new(0.0, 0.0, 40.0, 20.0);
    let r_ulp = Rect::new(1024.0, 1024.0, 20.1, 20.1);
    let expected_edge = Rect::read_lanes(&r_ulp.edges());
    assert_ne!(
        expected_edge.w.to_bits(),
        r_ulp.w.to_bits(),
        "test fixture must exercise non-roundtripping f32 edge reconstruction",
    );

    let child_r = Rect::new(10.0, 10.0, 8.0, 8.0);
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.5);

    let resting_set = NodeId(1);
    let resting_land = NodeId(2);
    let active_instant = NodeId(3);
    let active_child = NodeId(4);
    let store_ref = NodeId(5);
    let store_child = NodeId(6);

    scene.insert_lazy_resting(
        resting_set, None, None, r0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    scene.insert_lazy_resting(
        resting_land, None, None, r0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    scene.insert(active_instant, NodeSpec::new(r0), Mount::Initial);
    scene.insert(active_child, NodeSpec::new(child_r).parent(active_instant), Mount::Initial);
    scene.set_ride_trailing(active_child, true);
    scene.set_ride_vertical(active_child, 1.0);

    scene.insert(store_ref, NodeSpec::new(r0), Mount::Initial);
    scene.insert(store_child, NodeSpec::new(child_r).parent(store_ref), Mount::Initial);
    scene.set_ride_trailing(store_child, true);
    scene.set_ride_vertical(store_child, 1.0);

    scene.frame_at(0.0);

    scene.set_frame(resting_set, r_ulp, LayoutAnim::INSTANT);
    scene.land_frame(resting_land, r_ulp);
    scene.set_frame(active_instant, r_ulp, LayoutAnim::INSTANT);
    // Force the reference node through `AnimationStore` for a true store-track oracle.
    scene.store_mut().set(store_ref, prop::FRAME, r0);
    scene.set_frame(store_ref, r_ulp, LayoutAnim::INSTANT);

    scene.frame_at(1.0 / 60.0);

    assert_eq!(scene.resting_len(), 2, "resting ULP nodes stay resting without track allocation");
    assert_eq!(scene.store().track_len(), 1, "only the store_ref oracle holds a prop::FRAME track");

    let ref_exact = scene.exact_rect(store_ref).unwrap();
    let ref_pres = scene.presented(store_ref).unwrap();
    let ref_world = scene.world(store_ref).unwrap();
    assert_eq!(ref_exact.w.to_bits(), expected_edge.w.to_bits());
    assert_eq!(ref_exact.h.to_bits(), expected_edge.h.to_bits());

    for id in [resting_set, resting_land, active_instant] {
        let ex = scene.exact_rect(id).unwrap();
        let pr = scene.presented(id).unwrap();
        let wd = scene.world(id).unwrap();
        assert_eq!(ex.x.to_bits(), ref_exact.x.to_bits(), "{id:?} exact_rect.x");
        assert_eq!(ex.y.to_bits(), ref_exact.y.to_bits(), "{id:?} exact_rect.y");
        assert_eq!(ex.w.to_bits(), ref_exact.w.to_bits(), "{id:?} exact_rect.w");
        assert_eq!(ex.h.to_bits(), ref_exact.h.to_bits(), "{id:?} exact_rect.h");
        assert_eq!(pr.rect.x.to_bits(), ref_pres.rect.x.to_bits(), "{id:?} presented.rect.x");
        assert_eq!(pr.rect.y.to_bits(), ref_pres.rect.y.to_bits(), "{id:?} presented.rect.y");
        assert_eq!(pr.rect.w.to_bits(), ref_pres.rect.w.to_bits(), "{id:?} presented.rect.w");
        assert_eq!(pr.rect.h.to_bits(), ref_pres.rect.h.to_bits(), "{id:?} presented.rect.h");
        assert_eq!(wd.w.to_bits(), ref_world.w.to_bits(), "{id:?} world.w");
        assert_eq!(wd.h.to_bits(), ref_world.h.to_bits(), "{id:?} world.h");
        assert_eq!(scene.get(id, prop::FRAME), Some(expected_edge));
    }

    // Trailing and vertical edge-riding child compensation matches the store oracle bit-for-bit.
    let ac_ex = scene.exact_rect(active_child).unwrap();
    let sc_ex = scene.exact_rect(store_child).unwrap();
    assert_eq!(ac_ex.x.to_bits(), sc_ex.x.to_bits(), "ride_trailing child exact_rect.x");
    assert_eq!(ac_ex.y.to_bits(), sc_ex.y.to_bits(), "ride_vertical child exact_rect.y");
    assert_eq!(
        scene.exact_x_f64(active_child).map(f64::to_bits),
        scene.exact_x_f64(store_child).map(f64::to_bits),
        "ride_trailing child exact_x_f64",
    );
    assert_eq!(
        scene.exact_y_f64(active_child).map(f64::to_bits),
        scene.exact_y_f64(store_child).map(f64::to_bits),
        "ride_vertical child exact_y_f64",
    );
}

#[test]
fn mid_flight_set_frame_with_identical_target_preserves_completion_and_edges() {
    use crate::{AnimExt, Decay, Easing, Velocity};

    let completed = |s: &Scene| -> Vec<(u64, bool)> {
        s.store()
            .events()
            .iter()
            .filter_map(|e| match *e {
                MotionEvent::Completed { token, finished, .. } => Some((token, finished)),
                _ => None,
            })
            .collect()
    };

    let r0 = Rect::new(0.0, 0.0, 60.0, 40.0);
    // Non-roundtripping 1-ULP edge rect: `Rect::read_lanes(&r_ulp.edges()) != r_ulp`.
    let r_ulp = Rect::new(1024.0, 1024.0, 20.1, 20.1);
    assert_ne!(Rect::read_lanes(&r_ulp.edges()).w.to_bits(), r_ulp.w.to_bits());

    // 1. Mid-flight `set_frame` with identical target (including 1-ULP edge rect) keeps the
    //    running track intact, emits zero premature `finished: false`, and settles once.
    let mut scene = Scene::new();
    let id = NodeId(1);
    scene.insert(id, NodeSpec::new(r0), Mount::Initial);
    scene.frame_at(0.0);
    let anim = Curve::tween(0.12, Easing::LINEAR).completion(22);
    scene.set_frame(id, r_ulp, anim);
    scene.frame_at(0.04);
    assert!(scene.store().is_animating(id, prop::FRAME));
    assert!(completed(&scene).is_empty());

    scene.set_frame(id, r_ulp, anim);
    scene.frame_at(0.08);
    assert!(completed(&scene).is_empty(), "identical target mid-flight must not emit finished: false");
    scene.frame_at(0.14);
    assert_eq!(completed(&scene), [(22, true)]);

    // At rest on a 1-ULP edge rect, re-applying the same target is also a no-op.
    scene.set_frame(id, r_ulp, anim);
    scene.frame_at(0.20);
    assert!(completed(&scene).is_empty());
    assert!(!scene.store().is_animating(id, prop::FRAME));

    // 2. Running `Velocity::Uniform` and `Curve::Decay` tracks survive mid-flight `set_frame`
    //    with an identical target rect (no premature cancellation or decay restart).
    let r2 = Rect::new(40.0, 20.0, 100.0, 50.0);
    let mut vscene = Scene::new();
    let u_id = NodeId(2);
    let d_id = NodeId(3);
    vscene.insert(u_id, NodeSpec::new(r0), Mount::Initial);
    vscene.insert(d_id, NodeSpec::new(r0), Mount::Initial);
    vscene.frame_at(0.0);
    let u_anim = Curve::tween(0.12, Easing::LINEAR).velocity(Velocity::Uniform(40.0)).completion(31);
    let d_anim = Curve::Decay(Decay::IOS_FAST).velocity(Velocity::Uniform(120.0)).completion(32);
    vscene.set_frame(u_id, r2, u_anim);
    vscene.set_frame(d_id, r2, d_anim);
    vscene.frame_at(0.04);
    assert!(vscene.store().is_animating(d_id, prop::FRAME), "decay must be running mid-flight");
    assert!(completed(&vscene).is_empty());

    let decay_pos_before = vscene.store().sample(d_id, prop::FRAME).unwrap();
    vscene.set_frame(u_id, r2, u_anim);
    vscene.set_frame(d_id, r2, d_anim);
    assert_eq!(vscene.store().sample(d_id, prop::FRAME).unwrap(), decay_pos_before);
    let mut all = Vec::new();
    for step in 3..=120 {
        vscene.frame_at(step as f64 * 0.02);
        all.extend(completed(&vscene));
    }
    assert_eq!(all.len(), 2, "each track settles once with no premature cancellation: {all:?}");
    assert!(all.contains(&(31, true)));
    assert!(all.contains(&(32, true)));

    // 3. Preserves #7087 (`store_mut().set` recovery) and `LayoutAnim::INSTANT` mid-flight snap.
    let mut rec = Scene::new();
    let rid = NodeId(4);
    rec.insert(rid, NodeSpec::new(r2), Mount::Initial);
    rec.frame_at(0.0);
    rec.store_mut().set(rid, prop::FRAME, r0);
    rec.set_frame(rid, r2, Curve::tween(0.10, Easing::LINEAR).completion(41));
    rec.frame_at(0.05);
    assert!(rec.store().is_animating(rid, prop::FRAME), "#7087 recovery animates back to r2");
    assert!(completed(&rec).is_empty());
    rec.frame_at(0.12);
    assert_eq!(completed(&rec), [(41, true)]);
    assert_eq!(rec.presented(rid).unwrap().rect, r2);

    rec.set_frame(rid, r0, Curve::tween(0.20, Easing::LINEAR).completion(42));
    rec.frame_at(0.15);
    assert!(rec.store().is_animating(rid, prop::FRAME));
    rec.set_frame(rid, r0, LayoutAnim::INSTANT);
    rec.frame_at(0.16);
    assert!(!rec.store().is_animating(rid, prop::FRAME), "INSTANT snaps mid-flight frame");
    assert_eq!(rec.presented(rid).unwrap().rect, r0);
    assert_eq!(completed(&rec), [(42, false)]);

    // 4. Removing and recycling a cached `prop::FRAME` slot into a 1-lane scalar track via
    //    `store_mut()` must resolve the live track generation safely without panicking.
    let mut stale = Scene::new();
    let sid = NodeId(5);
    let other = NodeId(6);
    stale.insert(sid, NodeSpec::new(r0), Mount::Initial);
    stale.insert(other, NodeSpec::new(r0), Mount::Initial);
    stale.frame_at(0.0);
    stale.set_frame(sid, r2, Anim::from(Curve::tween(0.10, Easing::LINEAR)));
    stale.frame_at(0.02);
    stale.store_mut().remove(sid, prop::FRAME);
    stale.store_mut().set(other, prop::OPACITY, 0.5);
    stale.store_mut().set(sid, prop::FRAME, r0);
    stale.set_frame(sid, r2, Curve::tween(0.10, Easing::LINEAR).completion(43));
    stale.frame_at(0.06);
    assert!(stale.store().is_animating(sid, prop::FRAME));
    stale.frame_at(0.14);
    assert_eq!(completed(&stale), [(43, true)]);
    assert_eq!(stale.presented(sid).unwrap().rect, r2);
}

#[test]
fn match_geometry_completion_fires_once_at_settle_normal_and_reduced_motion() {
    use crate::{AnimExt, Easing};

    let completed = |s: &Scene| -> Vec<(u64, bool)> {
        s.store()
            .events()
            .iter()
            .filter_map(|e| match *e {
                MotionEvent::Completed { token, finished, .. } => Some((token, finished)),
                _ => None,
            })
            .collect()
    };

    // 1. Normal mode: zero frame-0 completions (even with unchanged radius/fill) and once at settle
    //    (even when radius and fill also morph).
    let mut scene = Scene::new();
    let a1 = NodeId(1);
    let b1 = NodeId(2);
    scene.insert(a1, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)).radius(Corners([8.0; 4])).fill(Color::BLACK), Mount::Initial);
    scene.insert(b1, NodeSpec::new(Rect::new(160.0, 0.0, 80.0, 40.0)).radius(Corners([8.0; 4])).fill(Color::BLACK), Mount::Initial);
    scene.frame_at(0.0);
    scene.match_geometry(a1, b1, LayoutAnim::new(Curve::tween(0.12, Easing::LINEAR).completion(77)).screen());
    scene.frame_at(0.0);
    assert!(completed(&scene).is_empty(), "match_geometry must emit zero frame-0 completions");
    scene.frame_at(0.06);
    assert!(completed(&scene).is_empty(), "match_geometry must not complete mid-flight");
    scene.frame_at(0.14);
    assert_eq!(completed(&scene), [(77, true)]);

    let a2 = NodeId(3);
    let b2 = NodeId(4);
    scene.insert(a2, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)).radius(Corners([4.0; 4])).fill(Color::BLACK), Mount::Initial);
    scene.insert(b2, NodeSpec::new(Rect::new(160.0, 0.0, 80.0, 40.0)).radius(Corners([12.0; 4])).fill(Color::WHITE), Mount::Initial);
    scene.frame_at(0.14);
    scene.match_geometry(a2, b2, LayoutAnim::new(Curve::tween(0.12, Easing::LINEAR).completion(78)).screen());
    scene.frame_at(0.14);
    assert!(completed(&scene).is_empty());
    scene.frame_at(0.28);
    assert_eq!(completed(&scene), [(78, true)], "morphing radius/fill must not duplicate completion");

    // 2. Reduce Motion: attaches to FadeIn (zero frame-0, once at fade settle), and preserves any
    //    distinct non-zero entrance token by emitting via instant prop::TRAVEL.
    let mut rm = Scene::new();
    rm.set_reduced_motion(true);
    let r_from = NodeId(10);
    let r_to = NodeId(11);
    rm.insert(r_from, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Initial);
    rm.insert(r_to, NodeSpec::new(Rect::new(160.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Initial);
    rm.frame_at(0.0);
    rm.match_geometry(r_from, r_to, LayoutAnim::new(Curve::tween(0.20, Easing::LINEAR).completion(77)).screen());
    rm.frame_at(0.0);
    assert!(completed(&rm).is_empty(), "Reduce Motion FadeIn emits zero frame-0 completions");
    rm.frame_at(0.08);
    assert!(completed(&rm).is_empty());
    rm.frame_at(0.25);
    assert_eq!(completed(&rm), [(77, true)]);

    let r_from2 = NodeId(12);
    let r_to2 = NodeId(13);
    rm.insert(r_from2, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Initial);
    rm.insert(r_to2, NodeSpec::new(Rect::new(160.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Initial);
    rm.set_transition_motion(r_to2, Curve::tween(0.12, Easing::LINEAR).completion(55), Curve::tween(0.12, Easing::LINEAR));
    rm.frame_at(0.30);
    rm.match_geometry(r_from2, r_to2, LayoutAnim::new(Curve::tween(0.20, Easing::LINEAR).completion(79)).screen());
    rm.frame_at(0.30);
    assert_eq!(completed(&rm), [(79, true)], "distinct entrance token preserved; match token emits instantly");
    rm.frame_at(0.50);
    assert_eq!(completed(&rm), [(55, true)]);

    // 3. Reduce Motion on an already-entering (`Mount::Animated`) node carrying its own entrance
    //    token must not cancel that token via `Land(0.0)`, and delivers both tokens once.
    let m_from = NodeId(14);
    let m_to = NodeId(15);
    rm.insert(m_from, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Initial);
    rm.frame_at(0.60);
    rm.set_transition_motion(m_to, Curve::tween(0.12, Easing::LINEAR).completion(55), Curve::tween(0.12, Easing::LINEAR));
    rm.insert(m_to, NodeSpec::new(Rect::new(160.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Animated);
    rm.match_geometry(m_from, m_to, LayoutAnim::new(Curve::tween(0.20, Easing::LINEAR).completion(79)).screen());
    rm.frame_at(0.60);
    assert_eq!(completed(&rm), [(79, true)], "active Mount::Animated entrance token must not be cancelled");
    rm.frame_at(0.80);
    assert_eq!(completed(&rm), [(55, true)]);

    // 4. Reduce Motion with split presence tracks where spatial `PRESENCE` already owns token 77
    //    and `PRESENCE_OPACITY` is untokened must never duplicate `(77, true)` across both tracks.
    let s_from = NodeId(16);
    let s_to = NodeId(17);
    rm.insert(s_from, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Initial);
    rm.frame_at(0.90);
    rm.set_transition_motion(s_to, Curve::tween(0.12, Easing::LINEAR).completion(77), Curve::tween(0.12, Easing::LINEAR));
    rm.set_transition_opacity_motion(s_to, Curve::tween(0.12, Easing::LINEAR), Curve::tween(0.12, Easing::LINEAR));
    rm.insert(s_to, NodeSpec::new(Rect::new(160.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Animated);
    rm.match_geometry(s_from, s_to, LayoutAnim::new(Curve::tween(0.20, Easing::LINEAR).completion(77)).screen());
    rm.frame_at(0.90);
    assert!(completed(&rm).is_empty());
    rm.frame_at(1.10);
    assert_eq!(completed(&rm), [(77, true)], "same token already on PRESENCE must not attach to PRESENCE_OPACITY");

    // 5. Reduce Motion when BOTH split presence tracks already carry token 77 (both active
    //    `Mount::Animated` and `FadeIn` from `Mount::Initial`) must deduplicate and fire once.
    for (idx, mount) in [Mount::Animated, Mount::Initial].into_iter().enumerate() {
        let base_t = 1.20 + idx as f64 * 0.30;
        let d_from = NodeId(20 + idx as u64 * 2);
        let d_to = NodeId(21 + idx as u64 * 2);
        rm.insert(d_from, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), Mount::Initial);
        rm.frame_at(base_t);
        rm.set_transition_motion(d_to, Curve::tween(0.12, Easing::LINEAR).completion(77), Curve::tween(0.12, Easing::LINEAR));
        rm.set_transition_opacity_motion(d_to, Curve::tween(0.12, Easing::LINEAR).completion(77), Curve::tween(0.12, Easing::LINEAR));
        rm.insert(d_to, NodeSpec::new(Rect::new(160.0, 0.0, 40.0, 40.0)).transition(Transition::opacity()), mount);
        rm.match_geometry(d_from, d_to, LayoutAnim::new(Curve::tween(0.20, Easing::LINEAR).completion(77)).screen());
        rm.frame_at(base_t);
        assert!(completed(&rm).is_empty(), "{mount:?}: zero frame-0 cancellations or completions");
        rm.frame_at(base_t + 0.20);
        assert_eq!(completed(&rm), [(77, true)], "{mount:?}: duplicate token across split tracks must fire once");
    }

    // 6. Reduce Motion with Transition::identity() (instant mount, no insertion effect) skips
    //    FadeIn, keeps full opacity, and emits zero-delay completion immediately.
    for (idx, mount) in [Mount::Animated, Mount::Initial].into_iter().enumerate() {
        let base_t = 1.90 + idx as f64 * 0.30;
        let i_from = NodeId(30 + idx as u64 * 2);
        let i_to = NodeId(31 + idx as u64 * 2);
        rm.insert(i_from, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)).transition(Transition::identity()), Mount::Initial);
        rm.frame_at(base_t);
        rm.insert(i_to, NodeSpec::new(Rect::new(160.0, 0.0, 40.0, 40.0)).transition(Transition::identity()), mount);
        rm.match_geometry(i_from, i_to, LayoutAnim::new(Curve::tween(0.20, Easing::LINEAR).completion(88)).screen());
        let out = rm.frame_at(base_t);
        assert!(!out.animating, "{mount:?}: Transition::identity() under Reduce Motion must not start FadeIn");
        let p = rm.presented(i_to).expect("target presented");
        assert_eq!(p.phase, Phase::Present);
        assert_eq!(p.opacity, 1.0);
        assert_eq!(completed(&rm), [(88, true)], "{mount:?}: zero-delay match completion must fire immediately");
    }
}
