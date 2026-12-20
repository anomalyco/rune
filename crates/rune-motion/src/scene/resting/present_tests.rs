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
