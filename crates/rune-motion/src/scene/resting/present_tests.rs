use super::*;

fn assert_presented_bits_eq(a: &Presented, b: &Presented, label: &str) {
    assert_eq!(a.node, b.node, "{label}: node");
    assert_eq!(a.parent, b.parent, "{label}: parent");
    assert_eq!(
        a.rect.edges().map(f32::to_bits),
        b.rect.edges().map(f32::to_bits),
        "{label}: rect"
    );
    assert_eq!(a.opacity.to_bits(), b.opacity.to_bits(), "{label}: opacity");
    assert_eq!(
        a.transform.translate.x.to_bits(),
        b.transform.translate.x.to_bits(),
        "{label}: tx"
    );
    assert_eq!(
        a.transform.translate.y.to_bits(),
        b.transform.translate.y.to_bits(),
        "{label}: ty"
    );
    assert_eq!(
        a.transform.scale.x.to_bits(),
        b.transform.scale.x.to_bits(),
        "{label}: sx"
    );
    assert_eq!(
        a.transform.scale.y.to_bits(),
        b.transform.scale.y.to_bits(),
        "{label}: sy"
    );
    assert_eq!(
        a.transform.rotate.to_bits(),
        b.transform.rotate.to_bits(),
        "{label}: rot"
    );
    assert_eq!(a.anchor.x.to_bits(), b.anchor.x.to_bits(), "{label}: ax");
    assert_eq!(a.anchor.y.to_bits(), b.anchor.y.to_bits(), "{label}: ay");
    assert_eq!(a.blur.to_bits(), b.blur.to_bits(), "{label}: blur");
    assert_eq!(
        a.radius.0.map(f32::to_bits),
        b.radius.0.map(f32::to_bits),
        "{label}: radius"
    );
    assert_eq!(
        [a.fill.r, a.fill.g, a.fill.b, a.fill.a].map(f32::to_bits),
        [b.fill.r, b.fill.g, b.fill.b, b.fill.a].map(f32::to_bits),
        "{label}: fill"
    );
    assert_eq!(a.mask, b.mask, "{label}: mask");
    assert_eq!(a.phase, b.phase, "{label}: phase");
    assert_eq!(a.in_flow, b.in_flow, "{label}: in_flow");
    assert_eq!(a.flags, b.flags, "{label}: flags");
    assert_eq!(a.draw.to_bits(), b.draw.to_bits(), "{label}: draw");
}

#[test]
fn newly_mounted_resting_subtree_under_pending_parent_skips_emit_and_matches_pose() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    lazy.set_pixel_scale(1.5);
    eager.set_pixel_scale(1.5);

    let (root, existing, pre_branch, new_branch) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    let root_r0 = Rect::new(0.0, 0.0, 400.0, 200.0);
    let existing_r = Rect::new(8.0, 12.0, 120.0, 24.0);
    let root_slot = lazy.insert_lazy_resting(
        root,
        None,
        None,
        root_r0,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    lazy.insert_lazy_resting(
        existing,
        Some(root),
        Some(root_slot),
        existing_r,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(root, NodeSpec::new(root_r0), Mount::Initial);
    eager.insert(existing, NodeSpec::new(existing_r).parent(root), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);

    // Mount one resting child before `set_frame(root, ...)` and a 32-leaf subtree after it so
    // both call orders skip cascade emission while still receiving `REST_ANCESTOR_PRESENTED`.
    let pre_r = Rect::new(8.0, 44.0, 100.0, 20.0);
    lazy.insert_lazy_resting(
        pre_branch,
        Some(root),
        Some(root_slot),
        pre_r,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(pre_branch, NodeSpec::new(pre_r).parent(root), Mount::Initial);

    let root_r1 = Rect::new(24.0, 16.0, 400.0, 640.0);
    lazy.set_frame(root, root_r1, LayoutAnim::INSTANT);
    eager.set_frame(root, root_r1, LayoutAnim::INSTANT);

    let branch_r = Rect::new(10.0, 80.0, 360.0, 520.0);
    let branch_slot = lazy.insert_lazy_resting(
        new_branch,
        Some(root),
        Some(root_slot),
        branch_r,
        1.0,
        Corners::all(4.0),
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(new_branch, NodeSpec::new(branch_r).parent(root).radius(4.0), Mount::Initial);
    let mut leaves = Vec::with_capacity(32);
    for k in 0..32u64 {
        let id = NodeId(100 + k);
        let r = Rect::new(4.0, (k as f32) * 16.0, 320.0, 14.0);
        lazy.insert_lazy_resting(
            id,
            Some(new_branch),
            Some(branch_slot),
            r,
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        eager.insert(id, NodeSpec::new(r).parent(new_branch), Mount::Initial);
        leaves.push(id);
    }

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);

    assert_eq!(lazy.materialized_len(), 0);
    let changed_ids: Vec<NodeId> = lazy.changed().iter().map(|p| p.node).collect();
    assert_eq!(changed_ids, vec![root, existing]);
    assert_eq!(lazy.paint_changed(), &[root, existing]);
    assert!(
        lazy.resting.bfs_queue.capacity() < 32,
        "skipped unpresented subtree must not grow bfs_queue: cap={}",
        lazy.resting.bfs_queue.capacity()
    );
    for id in [root, existing, pre_branch, new_branch].into_iter().chain(leaves.iter().copied()) {
        assert_presented_bits_eq(
            &lazy.presented(id).expect("lazy presented"),
            &eager.presented(id).expect("eager presented"),
            &format!("frame1 node {}", id.0),
        );
    }
    assert_ne!(lazy.presented(pre_branch).unwrap().flags & flags::ANCESTOR_ANIMATED, 0);
    assert_ne!(lazy.presented(new_branch).unwrap().flags & flags::ANCESTOR_ANIMATED, 0);

    // Once presented, a subsequent parent move emits the now-established subtree identically.
    let root_r2 = Rect::new(48.0, 16.0, 400.0, 640.0);
    lazy.set_frame(root, root_r2, LayoutAnim::INSTANT);
    eager.set_frame(root, root_r2, LayoutAnim::INSTANT);
    lazy.frame_at(2.0 / 60.0);
    eager.frame_at(2.0 / 60.0);

    assert_eq!(lazy.changed().len(), eager.changed().len());
    for (lp, ep) in lazy.changed().iter().zip(eager.changed()) {
        assert_presented_bits_eq(lp, ep, "frame2");
    }
    assert_eq!(lazy.paint_changed(), eager.paint_changed());
}

#[test]
fn active_size_only_cascade_skips_new_resting_while_emitting_enter_and_animated_layout() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();

    let (root, existing, mover, new_branch, entering) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5));
    let root_r0 = Rect::new(12.0, 16.0, 400.0, 200.0);
    let existing_r = Rect::new(8.0, 8.0, 80.0, 20.0);
    let mover_r0 = Rect::new(8.0, 36.0, 80.0, 20.0);

    for scene in [&mut lazy, &mut eager] {
        scene.insert(root, NodeSpec::new(root_r0), Mount::Initial);
    }
    lazy.insert_lazy_resting(
        existing,
        Some(root),
        None,
        existing_r,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    lazy.insert_lazy_resting(
        mover,
        Some(root),
        None,
        mover_r0,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(existing, NodeSpec::new(existing_r).parent(root), Mount::Initial);
    eager.insert(mover, NodeSpec::new(mover_r0).parent(root), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    let root_r1 = Rect::new(12.0, 16.0, 560.0, 320.0);
    let mover_r1 = Rect::new(140.0, 36.0, 80.0, 20.0);
    let branch_r = Rect::new(8.0, 72.0, 200.0, 100.0);
    let enter_r = Rect::new(220.0, 72.0, 80.0, 24.0);

    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(root, root_r1, LayoutAnim::INSTANT);
        scene.set_frame(mover, mover_r1, Spring::SMOOTH);
        scene.insert(
            entering,
            NodeSpec::new(enter_r).parent(root).transition(Transition::opacity()),
            Mount::Animated,
        );
    }
    let branch_slot = lazy.insert_lazy_resting(
        new_branch,
        Some(root),
        None,
        branch_r,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    eager.insert(new_branch, NodeSpec::new(branch_r).parent(root), Mount::Initial);
    let mut leaves = Vec::with_capacity(8);
    for k in 0..8u64 {
        let id = NodeId(200 + k);
        let r = Rect::new(2.0, (k as f32) * 12.0, 120.0, 10.0);
        lazy.insert_lazy_resting(
            id,
            Some(new_branch),
            Some(branch_slot),
            r,
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        eager.insert(id, NodeSpec::new(r).parent(new_branch), Mount::Initial);
        leaves.push(id);
    }

    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);

    assert!(lazy.is_resting(new_branch));
    assert!(!lazy.changed().iter().any(|p| p.node == new_branch));
    assert!(!lazy.paint_changed().contains(&new_branch));
    for &leaf in &leaves {
        assert!(lazy.is_resting(leaf));
        assert!(!lazy.changed().iter().any(|p| p.node == leaf));
        assert!(!lazy.paint_changed().contains(&leaf));
    }
    for required in [root, mover, entering] {
        assert!(
            lazy.changed().iter().any(|p| p.node == required),
            "node {} must still emit in changed()",
            required.0
        );
        assert!(
            lazy.paint_changed().contains(&required),
            "node {} must still emit in paint_changed()",
            required.0
        );
    }
    for id in [root, existing, mover, new_branch, entering].into_iter().chain(leaves) {
        assert_presented_bits_eq(
            &lazy.presented(id).expect("lazy presented"),
            &eager.presented(id).expect("eager presented"),
            &format!("mixed node {}", id.0),
        );
    }
}

#[test]
fn active_parent_instant_shift_keeps_resting_descendants_unpromoted_with_eager_parity() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    for s in [&mut lazy, &mut eager] {
        s.set_pixel_scale(1.5);
    }

    let (root, a, b, a_c1, a_c2, a_g1) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6));
    let ids = [root, a, b, a_c1, a_c2, a_g1];
    let root_r = Rect::new(0.0, 0.0, 500.0, 300.0);
    let a0 = Rect::new(10.0, 10.0, 160.0, 80.0);
    let b0 = Rect::new(200.0, 10.0, 160.0, 80.0);
    let c1_0 = Rect::new(8.0, 8.0, 80.0, 20.0);
    let c2_0 = Rect::new(8.0, 36.0, 80.0, 20.0);
    let g1_0 = Rect::new(4.0, 4.0, 24.0, 12.0);

    for s in [&mut lazy, &mut eager] {
        s.insert(root, NodeSpec::new(root_r), Mount::Initial);
        s.insert(a, NodeSpec::new(a0).parent(root), Mount::Initial);
        s.insert(b, NodeSpec::new(b0).parent(root), Mount::Initial);
    }
    let c1_slot = lazy.insert_lazy_resting(
        a_c1, Some(a), None, c1_0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        a_c2, Some(a), None, c2_0, 1.0, Corners::all(2.0), Color::TRANSPARENT, None, false, 0.0,
    );
    lazy.insert_lazy_resting(
        a_g1, Some(a_c1), Some(c1_slot), g1_0, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    eager.insert(a_c1, NodeSpec::new(c1_0).parent(a), Mount::Initial);
    eager.insert(a_c2, NodeSpec::new(c2_0).parent(a).radius(2.0), Mount::Initial);
    eager.insert(a_g1, NodeSpec::new(g1_0).parent(a_c1), Mount::Initial);

    let assert_parity = |lazy: &Scene, eager: &Scene, label: &str| {
        assert_eq!(lazy.changed().len(), eager.changed().len(), "{label}: changed len");
        for (lp, ep) in lazy.changed().iter().zip(eager.changed()) {
            assert_presented_bits_eq(lp, ep, label);
        }
        assert_eq!(lazy.paint_changed(), eager.paint_changed(), "{label}: paint_changed");
        for &id in &ids {
            assert_presented_bits_eq(
                &lazy.presented(id).expect("lazy presented"),
                &eager.presented(id).expect("eager presented"),
                &format!("{label}: node {}", id.0),
            );
            assert_eq!(lazy.exact_rect(id), eager.exact_rect(id), "{label}: exact_rect {}", id.0);
            assert_eq!(
                lazy.exact_x_f64(id).map(f64::to_bits),
                eager.exact_x_f64(id).map(f64::to_bits),
                "{label}: exact_x_f64 {}",
                id.0
            );
            assert_eq!(
                lazy.exact_y_f64(id).map(f64::to_bits),
                eager.exact_y_f64(id).map(f64::to_bits),
                "{label}: exact_y_f64 {}",
                id.0
            );
            assert_eq!(lazy.rest(id), eager.rest(id), "{label}: rest {}", id.0);
            assert_eq!(lazy.exact_rest(id), eager.exact_rest(id), "{label}: exact_rest {}", id.0);
        }
    };

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (3, 3));

    // 1. Instant `land_frame` origin shift keeps all resting descendants unpromoted in BFS order.
    let a1 = Rect::new(42.25, 10.0, 160.0, 80.0);
    let b1 = Rect::new(230.0, 10.0, 160.0, 80.0);
    for s in [&mut lazy, &mut eager] {
        s.land_frame(a, a1);
        s.land_frame(b, b1);
        s.frame_at(1.0 / 60.0);
    }
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (3, 3));
    let order: Vec<NodeId> = lazy.changed().iter().map(|p| p.node).collect();
    assert_eq!(order, vec![a, b, a_c1, a_c2, a_g1]);
    assert_eq!(lazy.paint_changed(), &[a, b, a_c1, a_c2, a_g1]);
    assert_parity(&lazy, &eager, "land-frame-shift");

    // 2. Counter-sliding active parent (+10) and resting child (-10) omits stationary grandchild.
    for s in [&mut lazy, &mut eager] {
        s.set_frame(a, Rect::new(52.25, 10.0, 160.0, 80.0), LayoutAnim::INSTANT);
        s.set_frame(a_c1, Rect::new(-2.0, 8.0, 80.0, 20.0), LayoutAnim::INSTANT);
        s.frame_at(2.0 / 60.0);
    }
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (3, 3));
    assert!(!lazy.paint_changed().contains(&a_g1));
    assert_eq!(lazy.paint_changed(), &[a, a_c1, a_c2]);
    assert_parity(&lazy, &eager, "counter-slide");

    // 3. Post-frame `land_frame` + `present()` preserves `ANCESTOR_ANIMATED` and opacity intent.
    for s in [&mut lazy, &mut eager] {
        s.animate(a, prop::OPACITY, 0.5, Spring::SMOOTH);
        s.frame_at(3.0 / 60.0);
        s.land_frame(a, Rect::new(60.0, 12.0, 160.0, 80.0));
        s.present();
    }
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (3, 3));
    let c1_flags = lazy.presented(a_c1).unwrap().flags;
    assert_ne!(c1_flags & flags::ANCESTOR_ANIMATED, 0);
    assert_ne!((c1_flags >> 16) & Intent::OPACITY, 0);
    assert_parity(&lazy, &eager, "post-frame-present");

    // 4. Child later starts an animated layout spring and promotes cleanly with its grandchild.
    for s in [&mut lazy, &mut eager] {
        s.set_frame(a_c1, Rect::new(30.0, 8.0, 80.0, 20.0), Spring::SMOOTH);
        s.frame_at(4.0 / 60.0);
    }
    assert!(!lazy.is_resting(a_c1) && !lazy.is_resting(a_g1) && lazy.is_resting(a_c2));
    assert_parity(&lazy, &eager, "child-spring-after-shift");

    // 5. An `origin_moving` spring on the active parent still promotes its remaining resting child.
    for s in [&mut lazy, &mut eager] {
        s.set_frame(a, Rect::new(100.0, 10.0, 160.0, 80.0), Spring::SMOOTH);
        s.frame_at(5.0 / 60.0);
    }
    assert!(!lazy.is_resting(a_c2));
    assert_parity(&lazy, &eager, "parent-origin-spring");
}

#[test]
fn parent_batched_resting_bfs_matches_eager_deep_leaves_pending_and_reordered() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    for s in [&mut lazy, &mut eager] {
        s.set_pixel_scale(1.5);
    }

    let root = NodeId(1);
    let root_r = Rect::new(0.0, 0.0, 800.0, 600.0);
    let root_slot = lazy.insert_lazy_resting(
        root, None, None, root_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    eager.insert(root, NodeSpec::new(root_r), Mount::Initial);

    let mut all_ids = vec![root];
    let mut containers = Vec::new();
    let mut first_leaves = Vec::new();
    let mut next_id = 2u64;
    for c in 0..4usize {
        let cid = NodeId(next_id);
        next_id += 1;
        let cr = Rect::new(8.0 + (c as f32) * 190.0, 12.0, 180.0, 400.0);
        let cslot = lazy.insert_lazy_resting(
            cid, Some(root), Some(root_slot), cr, 1.0, Corners::all(2.0), Color::TRANSPARENT, None,
            false, 0.0,
        );
        eager.insert(cid, NodeSpec::new(cr).parent(root).radius(2.0), Mount::Initial);
        all_ids.push(cid);
        containers.push(cid);

        for l in 0..8usize {
            let lid = NodeId(next_id);
            next_id += 1;
            let lr = Rect::new(4.0, (l as f32) * 28.0, 160.0, 22.0);
            let lslot = lazy.insert_lazy_resting(
                lid, Some(cid), Some(cslot), lr, 1.0, Corners::ZERO, Color::TRANSPARENT, None,
                false, 0.0,
            );
            eager.insert(lid, NodeSpec::new(lr).parent(cid), Mount::Initial);
            all_ids.push(lid);
            if l == 0 {
                first_leaves.push(lid);
            }
            if l < 2 {
                let gid = NodeId(next_id);
                next_id += 1;
                let gr = Rect::new(2.0, 2.0, 40.0, 14.0);
                lazy.insert_lazy_resting(
                    gid, Some(lid), Some(lslot), gr, 0.8, Corners::ZERO, Color::TRANSPARENT, None,
                    false, 0.0,
                );
                eager.insert(gid, NodeSpec::new(gr).parent(lid).opacity(0.8), Mount::Initial);
                all_ids.push(gid);
            }
        }
    }

    let assert_exact = |lazy: &Scene, eager: &Scene, ids: &[NodeId], label: &str| {
        assert!(lazy.changed_ids().is_empty(), "{label}: unbounded changed_ids stays empty");
        assert!(!lazy.changed_snapshots_truncated(), "{label}: unbounded never truncates");
        assert_eq!(lazy.changed().len(), eager.changed().len(), "{label}: changed len");
        for (lp, ep) in lazy.changed().iter().zip(eager.changed()) {
            assert_presented_bits_eq(lp, ep, label);
        }
        assert_eq!(lazy.paint_changed(), eager.paint_changed(), "{label}: paint_changed");
        for &id in ids {
            assert_presented_bits_eq(
                &lazy.presented(id).unwrap(),
                &eager.presented(id).unwrap(),
                &format!("{label}: presented({})", id.0),
            );
        }
    };

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!(lazy.materialized_len(), 0);

    // 1. Fast path 1 (single pending root) with size-only root, shifted container, and
    //    non-roundtripping edge frame on a leaf.
    let edge_rect = Rect::new(1000.1, 0.0, 0.0001, 20.0);
    for s in [&mut lazy, &mut eager] {
        s.set_frame(root, Rect::new(0.0, 0.0, 840.0, 600.0), LayoutAnim::INSTANT);
        s.set_frame(containers[1], Rect::new(210.0, 12.0, 180.0, 400.0), LayoutAnim::INSTANT);
        s.set_frame(first_leaves[2], edge_rect, LayoutAnim::INSTANT);
        s.frame_at(1.0 / 60.0);
    }
    assert_eq!(lazy.resting.bfs_queue.capacity(), 0, "fast path 1 skips per-child bfs_queue");
    assert!(lazy.resting.batch_queue.is_empty());
    assert!(lazy.resting.batch_queue.capacity() >= 1);
    assert_exact(&lazy, &eager, &all_ids, "fast-path-1");

    // 2. Fast path 2 (multiple sibling roots sharing one parent, monotonic slots).
    for s in [&mut lazy, &mut eager] {
        s.set_frame(containers[3], Rect::new(590.0, 20.0, 180.0, 400.0), LayoutAnim::INSTANT);
        s.set_frame(containers[0], Rect::new(16.0, 12.0, 180.0, 400.0), LayoutAnim::INSTANT);
        s.frame_at(2.0 / 60.0);
    }
    assert!(!lazy.resting.slots_reordered);
    assert_eq!(lazy.resting.bfs_queue.capacity(), 0, "fast path 2 skips per-child bfs_queue");
    assert_exact(&lazy, &eager, &all_ids, "fast-path-2-monotonic");

    // 3. Fast path 2 with `slots_reordered == true` (recycle container 0's slot at tail).
    let removed = containers[0];
    let removed_set: Vec<NodeId> = all_ids
        .iter()
        .copied()
        .filter(|&id| id.0 >= removed.0 && id.0 < containers[1].0)
        .collect();
    for s in [&mut lazy, &mut eager] {
        s.unmount(removed);
    }
    all_ids.retain(|id| !removed_set.contains(id));
    let tail_id = NodeId(next_id);
    next_id += 1;
    let tail_r = Rect::new(780.0, 12.0, 120.0, 200.0);
    lazy.insert_lazy_resting(
        tail_id, Some(root), None, tail_r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
    );
    eager.insert(tail_id, NodeSpec::new(tail_r).parent(root), Mount::Initial);
    all_ids.push(tail_id);
    let _ = next_id;
    assert!(lazy.resting.slots_reordered, "recycled slot appended at tail sets slots_reordered");
    lazy.frame_at(3.0 / 60.0);
    eager.frame_at(3.0 / 60.0);

    for s in [&mut lazy, &mut eager] {
        s.set_frame(tail_id, Rect::new(790.0, 16.0, 120.0, 200.0), LayoutAnim::INSTANT);
        s.set_frame(containers[2], Rect::new(400.0, 24.0, 180.0, 400.0), LayoutAnim::INSTANT);
        s.frame_at(4.0 / 60.0);
    }
    assert_eq!(lazy.resting.bfs_queue.capacity(), 0);
    assert_exact(&lazy, &eager, &all_ids, "fast-path-2-reordered");

    lazy.shrink_to_live();
    assert_eq!(lazy.resting.batch_queue.capacity(), 0);
    assert_eq!(lazy.resting.pending_frames.capacity(), 0);
}

#[test]
fn changed_snapshot_limit_bounds_out_preserves_ids_poses_and_trace_override() {
    let build_resting_1001 = |limit: Option<usize>| -> (Scene, Vec<NodeId>, NodeId, Vec<NodeId>) {
        let mut s = Scene::new();
        s.set_pixel_scale(1.5);
        s.set_changed_snapshot_limit(limit);
        let root = NodeId(1);
        let rs = s.insert_lazy_resting(
            root, None, None, Rect::new(0.0, 0.0, 1000.0, 800.0), 1.0, Corners::ZERO,
            Color::TRANSPARENT, None, false, 0.0,
        );
        let mut ids = vec![root];
        let mut containers = Vec::with_capacity(10);
        let mut nid = 2u64;
        for c in 0..10usize {
            let cid = NodeId(nid);
            nid += 1;
            let cr = Rect::new((c as f32) * 100.0, 0.0, 96.0, 760.0);
            let cs = s.insert_lazy_resting(
                cid, Some(root), Some(rs), cr, 1.0, Corners::all(1.0), Color::TRANSPARENT, None,
                false, 0.0,
            );
            ids.push(cid);
            containers.push(cid);
            for l in 0..99usize {
                let lid = NodeId(nid);
                nid += 1;
                let lr = Rect::new(2.0, (l as f32) * 7.0, 90.0, 6.0);
                s.insert_lazy_resting(
                    lid, Some(cid), Some(cs), lr, 1.0, Corners::ZERO, Color::TRANSPARENT, None,
                    false, 0.0,
                );
                ids.push(lid);
            }
        }
        s.frame_at(0.0);
        (s, ids, root, containers)
    };

    let (mut unbounded, ids, root, containers) = build_resting_1001(None);
    let (mut capped4, _, _, _) = build_resting_1001(Some(4));
    let (mut capped0, _, _, _) = build_resting_1001(Some(0));
    assert_eq!(ids.len(), 1001);

    // 1. Resting fast path 1 with 1,001 emitted nodes: cap=4 and cap=0 match unbounded IDs/poses.
    for s in [&mut unbounded, &mut capped4, &mut capped0] {
        s.set_frame(root, Rect::new(12.0, 8.0, 1020.0, 800.0), LayoutAnim::INSTANT);
        for &cid in containers.iter().step_by(3) {
            s.set_frame(cid, Rect::new(1000.1, 4.0, 0.0001, 760.0), LayoutAnim::INSTANT);
        }
        s.frame_at(1.0 / 60.0);
    }
    let expected_ids: Vec<NodeId> = unbounded.changed().iter().map(|p| p.node).collect();
    assert_eq!(expected_ids.len(), 1001);
    assert_eq!(capped4.changed().len(), 4);
    assert!(capped4.out.capacity() <= 4, "cap4 out capacity={}", capped4.out.capacity());
    assert!(capped4.changed_snapshots_truncated());
    for (a, b) in capped4.changed().iter().zip(&unbounded.changed()[..4]) {
        assert_presented_bits_eq(a, b, "cap4-prefix");
    }
    assert_eq!(capped4.changed_ids(), expected_ids.as_slice());
    assert_eq!(capped4.paint_changed(), unbounded.paint_changed());

    assert!(capped0.changed().is_empty());
    assert_eq!(capped0.out.capacity(), 0);
    assert!(capped0.changed_snapshots_truncated());
    assert_eq!(capped0.changed_ids(), expected_ids.as_slice());
    assert_eq!(capped0.paint_changed(), unbounded.paint_changed());

    for &id in &ids {
        let ep = unbounded.presented(id).unwrap();
        assert_presented_bits_eq(&capped4.presented(id).unwrap(), &ep, "cap4-pose");
        assert_presented_bits_eq(&capped0.presented(id).unwrap(), &ep, "cap0-pose");
    }

    // 2. Post-frame `present()` while already truncated keeps `out` capped and appends IDs.
    for s in [&mut unbounded, &mut capped4] {
        s.land_frame(containers[0], Rect::new(20.0, 0.0, 96.0, 760.0));
        s.present();
    }
    let expected_ids_after: Vec<NodeId> = unbounded.changed().iter().map(|p| p.node).collect();
    assert_eq!(capped4.changed().len(), 4);
    assert!(capped4.changed_snapshots_truncated());
    assert_eq!(capped4.changed_ids(), expected_ids_after.as_slice());
    assert_eq!(capped4.paint_changed(), unbounded.paint_changed());

    // 3. `Some(256)` below limit (10 changing leaf nodes) does not truncate.
    let (mut small_u, _, _, _) = build_resting_1001(None);
    let (mut small_c, _, _, _) = build_resting_1001(Some(256));
    for s in [&mut small_u, &mut small_c] {
        for k in 0..10u64 {
            s.set_frame(NodeId(3 + k), Rect::new(6.0, (k as f32) * 7.0, 90.0, 6.0), LayoutAnim::INSTANT);
        }
        s.frame_at(1.0 / 60.0);
    }
    assert_eq!(small_c.changed().len(), 10);
    assert!(!small_c.changed_snapshots_truncated());
    assert_eq!(small_c.changed_ids().len(), 10);
    for (a, b) in small_c.changed().iter().zip(small_u.changed()) {
        assert_presented_bits_eq(a, b, "cap256-10");
    }

    // 4. Scale change on capped resting tree stays bounded and preserves IDs/poses.
    for s in [&mut unbounded, &mut capped4] {
        s.set_pixel_scale(2.0);
        s.frame_at(2.0 / 60.0);
    }
    let expected_scale_ids: Vec<NodeId> = unbounded.changed().iter().map(|p| p.node).collect();
    assert_eq!(capped4.changed().len(), 4);
    assert!(capped4.out.capacity() <= 4);
    assert!(capped4.changed_snapshots_truncated());
    assert_eq!(capped4.changed_ids(), expected_scale_ids.as_slice());
    assert_eq!(capped4.paint_changed(), unbounded.paint_changed());
    for &id in &ids {
        assert_presented_bits_eq(&capped4.presented(id).unwrap(), &unbounded.presented(id).unwrap(), "cap4-scale");
    }

    // 5. Mixed active (plain + animated opacity/spring) + resting cascade with `Some(4)` matches
    //    unbounded (including counter-slide omission from `paint_changed` and `Intent::OPACITY`).
    let build_mixed = |limit: Option<usize>| -> (Scene, Vec<NodeId>) {
        let mut s = Scene::new();
        s.set_pixel_scale(1.5);
        s.set_changed_snapshot_limit(limit);
        let r = NodeId(1);
        let a = NodeId(2);
        s.insert(r, NodeSpec::new(Rect::new(0.0, 0.0, 400.0, 300.0)), Mount::Initial);
        s.insert(a, NodeSpec::new(Rect::new(10.0, 10.0, 200.0, 200.0)).parent(r), Mount::Initial);
        let mut mids = vec![r, a];
        for k in 0..10u64 {
            let pid = NodeId(10 + k);
            s.insert(pid, NodeSpec::new(Rect::new(4.0, (k as f32) * 18.0, 80.0, 14.0)).parent(a), Mount::Initial);
            mids.push(pid);
        }
        for k in 0..10u64 {
            let rid = NodeId(30 + k);
            s.insert_lazy_resting(
                rid, Some(a), None, Rect::new(100.0, (k as f32) * 18.0, 80.0, 14.0), 1.0,
                Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
            );
            mids.push(rid);
        }
        s.frame_at(0.0);
        (s, mids)
    };
    let (mut mix_u, mids) = build_mixed(None);
    let (mut mix_c, _) = build_mixed(Some(4));
    for s in [&mut mix_u, &mut mix_c] {
        s.animate(NodeId(2), prop::OPACITY, 0.5, Spring::SMOOTH);
        s.land_frame(NodeId(2), Rect::new(20.0, 10.0, 200.0, 200.0));
        // Counter-slide one plain active child and one resting child so their world origin stays.
        s.land_frame(NodeId(10), Rect::new(-6.0, 0.0, 80.0, 14.0));
        s.land_frame(NodeId(30), Rect::new(90.0, 0.0, 80.0, 14.0));
        s.frame_at(1.0 / 60.0);
    }
    assert_eq!(mix_c.changed().len(), 4);
    assert!(mix_c.out.capacity() <= 4);
    assert!(mix_c.changed_snapshots_truncated());
    assert_eq!(mix_c.changed_ids(), mix_u.changed().iter().map(|p| p.node).collect::<Vec<_>>().as_slice());
    assert_eq!(mix_c.paint_changed(), mix_u.paint_changed());
    assert_ne!((mix_c.presented(NodeId(31)).unwrap().flags >> 16) & Intent::OPACITY, 0);
    for &id in &mids {
        assert_presented_bits_eq(&mix_c.presented(id).unwrap(), &mix_u.presented(id).unwrap(), "mixed-cap4");
    }
    // Size-only frame on the same active parent exercises `same_paint_pose_plain == true`.
    for s in [&mut mix_u, &mut mix_c] {
        s.land_frame(NodeId(2), Rect::new(20.0, 10.0, 220.0, 200.0));
        s.frame_at(2.0 / 60.0);
    }
    assert_eq!(mix_c.changed().len(), 4);
    assert!(mix_c.changed_snapshots_truncated());
    assert_eq!(mix_c.changed_ids(), mix_u.changed().iter().map(|p| p.node).collect::<Vec<_>>().as_slice());
    assert_eq!(mix_c.paint_changed(), mix_u.paint_changed());

    // 6. Tracing overrides the snapshot cap while still recording `changed_ids`, and draining
    //    `late` after `take_trace()` respects the cap again.
    let (trace, _buf) = crate::MotionTrace::in_memory(&crate::TraceHeader {
        launch: "cap-override".to_owned(),
        width: 1020.0,
        height: 800.0,
        hz: 60.0,
        scale: 2.0,
    });
    capped4.set_trace(Some(trace));
    capped4.frame_at(3.0 / 60.0);
    assert_eq!(capped4.changed().len(), 1001);
    assert!(!capped4.changed_snapshots_truncated());
    assert_eq!(capped4.changed_ids().len(), 1001);

    capped4.land_frame(root, Rect::new(16.0, 8.0, 1020.0, 800.0));
    capped4.present();
    assert_eq!(capped4.late.len(), 1001);
    drop(capped4.take_trace());
    capped4.frame_at(4.0 / 60.0);
    assert_eq!(capped4.changed().len(), 4);
    assert!(capped4.changed_snapshots_truncated());
    assert_eq!(capped4.changed_ids().len(), 1001);

    // 7. `shrink_to_live` preserves unread outputs, trims idle buffers to `<= 256`, is idempotent.
    let unread_ids = capped4.changed_ids().to_vec();
    capped4.shrink_to_live();
    assert_eq!(capped4.changed_ids(), unread_ids.as_slice());
    capped4.frame_at(5.0 / 60.0);
    assert!(capped4.changed().is_empty() && capped4.changed_ids().is_empty());
    capped4.shrink_to_live();
    assert!(capped4.out.capacity() <= 256);
    assert!(capped4.changed_ids.capacity() <= 256);
    assert!(capped4.paint_changed.capacity() <= 256);
    let after = capped4.estimated_bytes();
    capped4.shrink_to_live();
    assert_eq!(capped4.estimated_bytes(), after, "shrink_to_live idempotent");
}

#[test]
fn set_changed_snapshot_limit_toggle_clears_or_keeps_changed_ids() {
    let mut s = Scene::new();
    for k in 1..=6u64 {
        s.insert(NodeId(k), NodeSpec::new(Rect::new(0.0, (k as f32) * 10.0, 20.0, 8.0)), Mount::Initial);
    }
    s.set_changed_snapshot_limit(Some(2));
    s.frame_at(0.0);
    s.land_frame(NodeId(1), Rect::new(1.0, 10.0, 20.0, 8.0));
    s.frame_at(1.0 / 60.0);
    assert!(!s.changed_snapshots_truncated());
    assert_eq!(s.changed_ids(), &[NodeId(1)]);
    s.set_changed_snapshot_limit(None);
    assert!(s.changed_ids().is_empty());

    s.set_changed_snapshot_limit(Some(2));
    for k in 1..=5u64 {
        s.land_frame(NodeId(k), Rect::new(4.0, (k as f32) * 10.0, 20.0, 8.0));
    }
    s.frame_at(2.0 / 60.0);
    assert!(s.changed_snapshots_truncated() && s.changed().len() == 2 && s.changed_ids().len() == 5);
    s.set_changed_snapshot_limit(None);
    s.land_frame(NodeId(6), Rect::new(4.0, 60.0, 20.0, 8.0));
    s.present();
    s.set_changed_snapshot_limit(Some(2));
    assert_eq!(s.changed_ids(), &[NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);
}

#[test]
fn present_mixed_sparse_tail_batching_matches_eager_and_capped_bfs() {
    // Deep resting forest under two active parents (`a1` with `Intent::OPACITY`, `a2` with no
    // intent) plus a third resting branch with pending frames and newly mounted children, plus a
    // clean active root so `present_mixed_sparse` (`!dirty_all`) drains into `drain_mixed_resting_tail`.
    let build = |eager: bool, limit: Option<usize>| -> (Scene, Vec<NodeId>, u32) {
        let mut s = Scene::new();
        s.set_pixel_scale(1.052_083_4);
        s.set_changed_snapshot_limit(limit);
        let (r, a1, a2) = (NodeId(1), NodeId(2), NodeId(3));
        s.insert(r, NodeSpec::new(Rect::new(0.0, 0.0, 800.0, 600.0)), Mount::Initial);
        s.insert(a1, NodeSpec::new(Rect::new(10.0, 10.0, 300.0, 500.0)).parent(r), Mount::Initial);
        s.insert(a2, NodeSpec::new(Rect::new(320.0, 10.0, 300.0, 500.0)).parent(r), Mount::Initial);
        let mut ids = vec![r, a1, a2];
        let mut add = |s: &mut Scene, id: NodeId, parent: NodeId, pslot: Option<u32>, frame: Rect| -> Option<u32> {
            ids.push(id);
            if eager {
                s.insert(id, NodeSpec::new(frame).parent(parent), Mount::Initial);
                None
            } else {
                Some(s.insert_lazy_resting(
                    id, Some(parent), pslot, frame, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
                ))
            }
        };
        let mut a1_first_slot = 0u32;
        let mut next_id = 10u64;
        for parent in [a1, a2] {
            for b in 0..4u64 {
                let bid = NodeId(next_id);
                next_id += 1;
                let bs = add(&mut s, bid, parent, None, Rect::new(4.0, (b as f32) * 30.0, 200.0, 24.0));
                if parent == a1 && b == 0 {
                    a1_first_slot = bs.unwrap_or(0);
                }
                for c in 0..3u64 {
                    let cid = NodeId(next_id);
                    next_id += 1;
                    let cs = add(&mut s, cid, bid, bs, Rect::new((c as f32) * 20.0, 2.0, 18.0, 16.0));
                    for g in 0..2u64 {
                        let gid = NodeId(next_id);
                        next_id += 1;
                        let _ = add(&mut s, gid, cid, cs, Rect::new((g as f32) * 6.0, 1.0, 5.0, 10.0));
                    }
                }
            }
        }
        s.frame_at(0.0);
        (s, ids, a1_first_slot)
    };

    let (mut eager, ids, _) = build(true, None);
    let (mut mix_u, _, b0_u) = build(false, None);
    let (mut mix_c, _, b0_c) = build(false, Some(4));

    // Mount a fresh unpresented resting child beneath `NodeId(10)` (first child of `a1`),
    // animate `a1` opacity (cascades `Intent::OPACITY`), move `a1`, and counter-slide `NodeId(10)`.
    let new_id = NodeId(999);
    eager.insert(new_id, NodeSpec::new(Rect::new(1.0, 2.0, 10.0, 10.0)).parent(NodeId(10)), Mount::Initial);
    for (s, b0) in [(&mut mix_u, b0_u), (&mut mix_c, b0_c)] {
        s.insert_lazy_resting(
            new_id, Some(NodeId(10)), Some(b0), Rect::new(1.0, 2.0, 10.0, 10.0),
            1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0,
        );
    }
    for s in [&mut eager, &mut mix_u, &mut mix_c] {
        s.animate(NodeId(2), prop::OPACITY, 0.4, Spring::SMOOTH);
        s.land_frame(NodeId(2), Rect::new(22.0, 10.0, 300.0, 500.0));
        s.land_frame(NodeId(10), Rect::new(-8.0, 0.0, 200.0, 24.0)); // counter-slides +12 -> -12
        s.land_frame(NodeId(12), Rect::new(3.0, 1.0, 5.0, 10.0)); // deep pending frame in tail
        s.land_frame(NodeId(3), Rect::new(330.0, 10.0, 300.0, 500.0));
        s.frame_at(1.0 / 60.0);
    }
    assert!(mix_u.is_resting(NodeId(10)) && mix_u.is_resting(NodeId(12)) && mix_u.is_resting(new_id));
    assert!(mix_u.resting.batch_queue.capacity() > 0, "expected mixed tail batch handoff");
    // `insert_lazy_resting` skips emitting newly mounted (unpresented) nodes on their first frame,
    // adopting them in O(1) via `mark_all_presented` (whereas `eager.insert` emits `new_id`).
    assert!(!mix_u.changed().iter().any(|p| p.node == new_id));
    assert!(!mix_u.paint_changed().contains(&new_id));
    let exp_changed: Vec<&Presented> = eager.changed().iter().filter(|p| p.node != new_id).collect();
    let exp_paint: Vec<NodeId> = eager.paint_changed().iter().copied().filter(|&id| id != new_id).collect();
    assert_eq!((eager.changed().len(), exp_changed.len(), mix_u.changed().len()), (83, 82, 82));
    for (lp, &ep) in mix_u.changed().iter().zip(&exp_changed) {
        assert_presented_bits_eq(lp, ep, "mixed-tail-unbounded");
    }
    assert_eq!(mix_u.paint_changed(), exp_paint.as_slice());
    // Deep grandchild under `a1` must retain `Intent::OPACITY`; grandchild under `a2` must not.
    let a1_deep = mix_u.changed().iter().find(|p| p.node == NodeId(12)).expect("a1 deep");
    assert_ne!((a1_deep.flags >> 16) & Intent::OPACITY, 0);
    let a2_deep = mix_u.changed().iter().find(|p| p.node == NodeId(52)).expect("a2 deep");
    assert_eq!((a2_deep.flags >> 16) & Intent::OPACITY, 0);

    // Truncated (`Some(4)`) matches exact `changed_ids`, `paint_changed`, and first 4 snapshots.
    assert_eq!(mix_c.changed().len(), 4);
    assert!(mix_c.changed_snapshots_truncated());
    for (cp, &ep) in mix_c.changed().iter().zip(exp_changed.iter().take(4)) {
        assert_presented_bits_eq(cp, ep, "mixed-tail-cap4");
    }
    let exp_ids: Vec<NodeId> = exp_changed.iter().map(|p| p.node).collect();
    assert_eq!(mix_c.changed_ids(), exp_ids.as_slice());
    assert_eq!(mix_c.paint_changed(), exp_paint.as_slice());

    // Newly mounted child is adopted on the frame and matches eager pose (including intent).
    for &id in ids.iter().chain(core::iter::once(&new_id)) {
        assert_presented_bits_eq(&mix_u.presented(id).unwrap(), &eager.presented(id).unwrap(), "pose-u");
        assert_presented_bits_eq(&mix_c.presented(id).unwrap(), &eager.presented(id).unwrap(), "pose-c");
    }

    // Second frame: size-only change on `a1` keeps `paint_changed` free of unmoved descendants.
    for s in [&mut eager, &mut mix_u, &mut mix_c] {
        s.land_frame(NodeId(2), Rect::new(22.0, 10.0, 310.0, 500.0));
        s.frame_at(2.0 / 60.0);
    }
    assert_eq!(mix_u.changed().len(), eager.changed().len());
    assert_eq!(mix_u.paint_changed(), eager.paint_changed());
    assert_eq!(mix_c.changed_ids(), eager.changed().iter().map(|p| p.node).collect::<Vec<_>>().as_slice());
    assert_eq!(mix_c.paint_changed(), eager.paint_changed());
}
