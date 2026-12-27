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
    assert_eq!(a.phase, b.phase, "{label}: phase");
    assert_eq!(a.in_flow, b.in_flow, "{label}: in_flow");
    assert_eq!(a.flags, b.flags, "{label}: flags");
    assert_eq!(a.draw.to_bits(), b.draw.to_bits(), "{label}: draw");
}

#[test]
fn presented_resting_with_parent_origin_matches_presented_bit_for_bit() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.5);

    let frames = [
        Rect::new(0.3, 0.7, 800.0, 600.0),
        Rect::new(12.15, 24.35, 320.25, 240.75),
        Rect::new(3.333_333_3, 7.666_666_5, 180.5, 90.25),
        Rect::new(0.125, 19.875, 120.0, 40.0),
        Rect::new(4.1, 2.9, 64.0, 20.0),
    ];
    let mut prev_slot = None;
    for (idx, &frame) in frames.iter().enumerate() {
        let id = NodeId(idx as u64 + 1);
        let parent_id = (idx > 0).then_some(NodeId(idx as u64));
        let slot = scene.insert_lazy_resting(
            id,
            parent_id,
            prev_slot,
            frame,
            if idx == 3 { 0.65 } else { 1.0 },
            Corners([idx as f32 * 2.0; 4]),
            Color { r: 0.1 * idx as f32, g: 0.2, b: 0.3, a: 1.0 },
            None,
            false,
            0.0,
        );
        prev_slot = Some(slot);
    }

    // Before `frame_at`, resting nodes are unpresented -> both return None.
    for idx in 0..frames.len() {
        let id = NodeId(idx as u64 + 1);
        assert!(scene.presented(id).is_none());
        assert!(scene.presented_resting_with_parent_origin(id, [0.0, 0.0]).is_none());
    }

    scene.frame_at(0.0);
    assert!(scene.is_all_resting(), "lazy resting mount stays entirely in resting tier");

    let mut parent_origin = [0.0_f64; 2];
    for idx in 0..frames.len() {
        let id = NodeId(idx as u64 + 1);
        assert!(scene.is_resting(id));
        let expected = scene.presented(id).expect("presented resting node");
        let (actual, next_origin) = scene
            .presented_resting_with_parent_origin(id, parent_origin)
            .expect("fast resting lookup must succeed");
        assert_presented_bits_eq(&actual, &expected, &format!("depth-{idx}"));
        assert_eq!(
            next_origin[0].to_bits(),
            scene.exact_x_f64(id).unwrap().to_bits(),
            "depth-{idx}: origin_x64 must match exact_x_f64"
        );
        assert_eq!(
            next_origin[1].to_bits(),
            scene.exact_y_f64(id).unwrap().to_bits(),
            "depth-{idx}: origin_y64 must match exact_y_f64"
        );
        parent_origin = next_origin;
    }

    // Promote depth-1 (NodeId(2)) into the active tier via an animated spring move:
    // NodeId(2) and its direct child NodeId(3) must return None from the fast path.
    scene.set_frame(
        NodeId(2),
        Rect::new(15.0, 24.35, 320.25, 240.75),
        LayoutAnim::new(Spring::SNAPPY),
    );
    scene.frame_at(1.0 / 60.0);
    assert!(!scene.is_all_resting());
    assert!(!scene.is_resting(NodeId(2)));
    assert!(scene.presented_resting_with_parent_origin(NodeId(2), [0.3, 0.7]).is_none());
    assert!(scene.presented_resting_with_parent_origin(NodeId(3), [15.3, 25.05]).is_none());
}

fn assert_scene_eq(lazy: &Scene, eager: &Scene, ids: &[NodeId], label: &str) {
    assert_eq!(lazy.changed().len(), eager.changed().len(), "{label}: changed len");
    for (a, b) in lazy.changed().iter().zip(eager.changed()) {
        assert_presented_bits_eq(a, b, label);
    }
    assert_eq!(lazy.paint_changed(), eager.paint_changed(), "{label}: paint_changed");
    for &id in ids {
        assert_presented_bits_eq(
            &lazy.presented(id).unwrap(),
            &eager.presented(id).unwrap(),
            &format!("{label}: node {}", id.0),
        );
    }
}

#[test]
fn animate_offset_axes_and_trailing_rebase_handle_direct_store_mut_set_remove_and_velocity() {
    let mut s = Scene::new();
    let n = NodeId(1);
    s.insert(n, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 20.0)), Mount::Initial);
    s.frame_at(0.0);

    // 1. Direct store_mut().set before frame() must bind and mark scene-owned without panicking.
    s.store_mut().set(n, prop::OFFSET, Vec2::new(12.0, -6.0));
    s.animate_offset_axes(n, Vec2::new(50.0, 10.0), [Spring::SMOOTH, Spring::new(0.4, 0.0)]);
    let tid = s.store().track_id(n, prop::OFFSET).expect("OFFSET track exists");
    assert!(s.store().is_scene_owned(tid));
    s.frame_at(0.04);
    let mid = s.store().sample(n, prop::OFFSET).unwrap();
    assert!(mid.x > 12.0 && mid.x < 50.0 && mid.y > -6.0 && mid.y < 10.0, "mid={mid:?}");
    let stale_v = s.store().velocity(n, prop::OFFSET).unwrap();

    // 2. Advancing time without frame() must inherit exact velocity at now(), not stale tick vel.
    s.set_time(0.22);
    let expected_v = s.store().sample_velocity(n, prop::OFFSET).unwrap();
    assert!((expected_v.x - stale_v.x).abs() > 1.0 && expected_v.x > 1.0);
    assert!((expected_v.y - stale_v.y).abs() > 1.0 && expected_v.y > 1.0);
    s.animate_offset_axes(n, Vec2::new(-20.0, -20.0), [Spring::SMOOTH, Spring::SMOOTH]);
    let actual_v = s.store().sample_velocity(n, prop::OFFSET).unwrap();
    assert!((actual_v.x - expected_v.x).abs() < 1e-2, "vx: {actual_v:?} vs {expected_v:?}");
    assert!((actual_v.y - expected_v.y).abs() < 1e-2, "vy: {actual_v:?} vs {expected_v:?}");

    // 3. Removing cached OFFSET and reusing its slot with a 1-lane prop must not corrupt the slot.
    let other = NodeId(2);
    s.insert(other, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    s.store_mut().remove(n, prop::OFFSET);
    s.store_mut().set(other, prop::OPACITY, 0.42);
    let ni = s.slot(n).unwrap();
    assert!(!s.has_track(ni, prop::OFFSET));
    s.animate_offset_axes(n, Vec2::new(8.0, 4.0), [Spring::SMOOTH, Spring::SMOOTH]);
    s.frame_at(5.0);
    assert!((s.get(other, prop::OPACITY).unwrap() - 0.42).abs() < 1e-5);
    assert!((s.get(n, prop::OFFSET).unwrap().x - 8.0).abs() < 1e-3);

    // 4. Trailing/vertical rebase and translate_root_y tolerate stale removal and direct creation.
    let (parent, child, guard1, guard2) = (NodeId(10), NodeId(11), NodeId(12), NodeId(13));
    s.insert(parent, NodeSpec::new(Rect::new(0.0, 0.0, 100.0, 80.0)), Mount::Initial);
    s.insert(child, NodeSpec::new(Rect::new(70.0, 50.0, 20.0, 20.0)).parent(parent), Mount::Initial);
    s.set_ride_trailing(child, true);
    s.set_ride_vertical(child, 1.0);
    s.set_frame(child, Rect::new(75.0, 55.0, 20.0, 20.0), Spring::SMOOTH);
    s.frame_at(10.0);
    assert!(s.node_track(s.slot(child).unwrap(), prop::FRAME.id).is_some());
    s.store_mut().remove(child, prop::FRAME);
    s.store_mut().set(guard1, prop::OPACITY, 0.77);
    s.set_frame(parent, Rect::new(0.0, 0.0, 140.0, 100.0), LayoutAnim::INSTANT);
    assert!((s.store().get(guard1, prop::OPACITY).unwrap() - 0.77).abs() < 1e-6);

    s.store_mut().set(child, prop::FRAME, Rect::new(115.0, 75.0, 20.0, 20.0));
    s.set_frame(parent, Rect::new(0.0, 0.0, 160.0, 110.0), Spring::SMOOTH);
    let cf = s.store().get(child, prop::FRAME).unwrap();
    assert!((cf.x - 135.0).abs() < 1e-4 && (cf.y - 85.0).abs() < 1e-4);

    s.frame_at(15.0);
    assert!(s.node_track(s.slot(parent).unwrap(), prop::FRAME.id).is_some());
    s.store_mut().remove(parent, prop::FRAME);
    s.store_mut().set(guard2, prop::OPACITY, 0.33);
    s.translate_root_y(parent, 15.0);
    assert!((s.store().get(guard2, prop::OPACITY).unwrap() - 0.33).abs() < 1e-6);

    s.store_mut().set(parent, prop::FRAME, Rect::new(0.0, 15.0, 160.0, 110.0));
    s.translate_root_y(parent, 25.0);
    assert!((s.store().get(parent, prop::FRAME).unwrap().y - 40.0).abs() < 1e-4);

    // 5. Pre-existing store tracks bypass lazy resting and bind on insert and promotion.
    let (pre_lazy, pre_ins, lazy_prom) = (NodeId(20), NodeId(21), NodeId(22));
    s.store_mut().set(pre_lazy, prop::OPACITY, 0.25);
    s.store_mut().set(pre_ins, prop::OPACITY, 0.6);
    s.frame_at(16.0);
    let r = Rect::new(0.0, 0.0, 10.0, 10.0);
    s.insert_lazy_resting(pre_lazy, None, None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    assert!(!s.is_resting(pre_lazy));
    assert!(s.node_track(s.slot(pre_lazy).unwrap(), prop::OPACITY.id).is_some());
    s.insert(pre_ins, NodeSpec::new(r), Mount::Initial);
    assert!(s.node_track(s.slot(pre_ins).unwrap(), prop::OPACITY.id).is_some());
    s.insert_lazy_resting(lazy_prom, None, None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    s.frame_at(17.0);
    assert!((s.presented(pre_lazy).unwrap().opacity - 0.25).abs() < 1e-5);
    assert!((s.presented(pre_ins).unwrap().opacity - 0.6).abs() < 1e-5);
    s.store_mut().set(lazy_prom, prop::OFFSET, Vec2::new(3.0, 4.0));
    let li = s.active_or_promote(lazy_prom).unwrap();
    assert!(s.node_track(li, prop::OFFSET.id).is_some());
}

#[test]
fn self_only_fill_radius_and_stationary_origin_springs_keep_resting_children_unpromoted() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (parent, child, grand) = (NodeId(1), NodeId(2), NodeId(3));
    let pr = Rect::new(10.0, 20.0, 200.0, 120.0);
    let cr = Rect::new(8.0, 12.0, 80.0, 30.0);
    let gr = Rect::new(4.0, 6.0, 32.0, 14.0);
    let ids = [parent, child, grand];

    lazy.insert(parent, NodeSpec::new(pr), Mount::Initial);
    let cs = lazy.insert_lazy_resting(child, Some(parent), None, cr, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    lazy.insert_lazy_resting(grand, Some(child), Some(cs), gr, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    eager.insert(parent, NodeSpec::new(pr), Mount::Initial);
    eager.insert(child, NodeSpec::new(cr).parent(parent), Mount::Initial);
    eager.insert(grand, NodeSpec::new(gr).parent(child), Mount::Initial);

    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (1, 2));
    let gen0 = lazy.mutation_gen();
    assert_eq!(gen0, eager.mutation_gen());

    // Self-only FILL + RADIUS springs must not promote or leak ancestor intent.
    for scene in [&mut lazy, &mut eager] {
        scene.animate(parent, prop::FILL, Color::rgba(0.9, 0.2, 0.1, 1.0), Spring::SMOOTH);
        scene.animate(parent, prop::RADIUS, Corners::all(12.0), Spring::SMOOTH);
    }
    lazy.frame_at(0.05);
    eager.frame_at(0.05);
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (1, 2));
    assert_eq!(lazy.mutation_gen(), gen0);
    assert_eq!(lazy.changed().len(), 1);
    assert_scene_eq(&lazy, &eager, &ids, "fill-radius-mid");

    // Mid-flight cascading stationary-origin resize propagates current intent without promoting.
    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(parent, Rect::new(10.0, 20.0, 260.0, 140.0), LayoutAnim::INSTANT);
    }
    lazy.frame_at(0.1);
    eager.frame_at(0.1);
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (1, 2));
    assert_ne!((lazy.presented(child).unwrap().flags >> 16) & Intent::CONTENTS, 0);
    assert_scene_eq(&lazy, &eager, &ids, "fill-radius-resize-mid");

    // Settling FILL + RADIUS is self-only; descendants keep the last cascaded intent.
    lazy.frame_at(5.0);
    eager.frame_at(5.0);
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (1, 2));
    assert_scene_eq(&lazy, &eager, &ids, "fill-radius-settled");

    // Independent instant move of a resting child resets its own and its child's ancestor intent.
    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(child, Rect::new(12.0, 12.0, 80.0, 30.0), LayoutAnim::INSTANT);
    }
    lazy.frame_at(5.05);
    eager.frame_at(5.05);
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (1, 2));
    assert_eq!(lazy.presented(child).unwrap().flags, flags::ANIMATED);
    assert_eq!(lazy.presented(grand).unwrap().flags, flags::ANCESTOR_ANIMATED);
    assert_scene_eq(&lazy, &eager, &ids, "child-independent-after-fill");

    // Stationary-origin width/height, opacity, blur, and scale springs cascade without promoting.
    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(parent, Rect::new(10.0, 20.0, 320.0, 180.0), Spring::SMOOTH);
        scene.animate(parent, prop::OPACITY, 0.5, Spring::SMOOTH);
        scene.animate(parent, prop::BLUR, 4.0, Spring::SMOOTH);
        scene.animate(parent, prop::SCALE, 1.25, Spring::SMOOTH);
    }
    for (t, label) in [(5.15, "stationary-mid-1"), (5.3, "stationary-mid-2"), (12.0, "stationary-settled")] {
        lazy.frame_at(t);
        eager.frame_at(t);
        assert_eq!((lazy.materialized_len(), lazy.resting_len()), (1, 2), "{label}");
        assert_eq!(lazy.mutation_gen(), gen0, "{label}");
        assert_eq!(lazy.rest(child), eager.rest(child), "{label}: rest");
        assert_scene_eq(&lazy, &eager, &ids, label);
    }

    // Moving the parent's origin still promotes its resting descendants.
    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(parent, Rect::new(25.0, 20.0, 320.0, 180.0), Spring::SMOOTH);
    }
    lazy.frame_at(12.1);
    eager.frame_at(12.1);
    assert!(!lazy.is_resting(child) && !lazy.is_resting(grand));
    assert_eq!(lazy.mutation_gen(), gen0);
    assert_scene_eq(&lazy, &eager, &ids, "origin-move-promoted");
}

#[test]
fn sparse_resting_sibling_resize_preserves_exact_order_across_monotonic_and_recycled_slots() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let root = NodeId(1);
    let rr = Rect::new(0.0, 0.0, 400.0, 400.0);
    lazy.insert_lazy_resting(root, None, None, rr, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    eager.insert(root, NodeSpec::new(rr), Mount::Initial);
    for k in 10..26u64 {
        let r = Rect::new(4.0, (k - 10) as f32 * 20.0, 100.0, 16.0);
        lazy.insert_lazy_resting(NodeId(k), Some(root), None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
        eager.insert(NodeId(k), NodeSpec::new(r).parent(root), Mount::Initial);
    }
    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert!(!lazy.resting.slots_reordered);

    // 1. Monotonic slots take the O(K log K) sort-by-slot shortcut in exact sibling order.
    let gen0 = lazy.mutation_gen();
    for k in [25u64, 11, 20, 14] {
        let r = Rect::new(4.0, (k - 10) as f32 * 20.0, 180.0, 16.0);
        lazy.set_frame(NodeId(k), r, LayoutAnim::INSTANT);
        eager.set_frame(NodeId(k), r, LayoutAnim::INSTANT);
    }
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    let order: Vec<u64> = lazy.changed().iter().map(|p| p.node.0).collect();
    assert_eq!(order, vec![11, 14, 20, 25]);
    assert_eq!((lazy.materialized_len(), lazy.resting_len()), (0, 17));
    assert_eq!(lazy.mutation_gen(), gen0);
    assert_scene_eq(&lazy, &eager, &[root, NodeId(11), NodeId(25)], "monotonic-sparse");

    // 2. Recycled slots inserted before tail mark slots_reordered and preserve sibling list order.
    for id in [NodeId(10), NodeId(12)] {
        lazy.unmount(id);
        eager.unmount(id);
    }
    for k in [100u64, 101] {
        let r = Rect::new(4.0, k as f32 * 2.0, 100.0, 16.0);
        lazy.insert_lazy_resting(NodeId(k), Some(root), None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
        eager.insert(NodeId(k), NodeSpec::new(r).parent(root), Mount::Initial);
    }
    lazy.frame_at(2.0 / 60.0);
    eager.frame_at(2.0 / 60.0);
    assert!(lazy.resting.slots_reordered);
    for k in [101u64, 100, 25, 11, 15] {
        let r = Rect::new(8.0, k as f32 * 2.0, 160.0, 16.0);
        lazy.set_frame(NodeId(k), r, LayoutAnim::INSTANT);
        eager.set_frame(NodeId(k), r, LayoutAnim::INSTANT);
    }
    lazy.frame_at(3.0 / 60.0);
    eager.frame_at(3.0 / 60.0);
    let order: Vec<u64> = lazy.changed().iter().map(|p| p.node.0).collect();
    assert_eq!(order, vec![11, 15, 25, 100, 101]);
    assert_scene_eq(&lazy, &eager, &[NodeId(11), NodeId(100), NodeId(101)], "recycled-sparse");

    // 3. Compaction recomputes slots_reordered once out-of-order nodes are gone.
    for k in [100u64, 101].into_iter().chain(13..25u64) {
        lazy.unmount(NodeId(k));
        eager.unmount(NodeId(k));
    }
    lazy.frame_at(4.0 / 60.0);
    eager.frame_at(4.0 / 60.0);
    lazy.shrink_to_live();
    assert!(!lazy.resting.slots_reordered);

    // 4. Multi-active-parent sparse seeds preserve BFS order and trim touched_active_parents.
    let (a1, a2, a3) = (NodeId(200), NodeId(201), NodeId(202));
    let (c1, c2, c3) = (NodeId(300), NodeId(301), NodeId(302));
    for (idx, (a, c)) in [(a1, c1), (a2, c2), (a3, c3)].into_iter().enumerate() {
        let ar = Rect::new(0.0, idx as f32 * 50.0, 200.0, 40.0);
        let cr = Rect::new(4.0, 4.0, 80.0, 20.0);
        lazy.insert(a, NodeSpec::new(ar), Mount::Initial);
        lazy.insert_lazy_resting(c, Some(a), None, cr, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
        eager.insert(a, NodeSpec::new(ar), Mount::Initial);
        eager.insert(c, NodeSpec::new(cr).parent(a), Mount::Initial);
    }
    lazy.frame_at(5.0 / 60.0);
    eager.frame_at(5.0 / 60.0);
    for (c, w) in [(c3, 140.0), (c1, 120.0)] {
        let r = Rect::new(4.0, 4.0, w, 20.0);
        lazy.set_frame(c, r, LayoutAnim::INSTANT);
        eager.set_frame(c, r, LayoutAnim::INSTANT);
    }
    lazy.frame_at(6.0 / 60.0);
    eager.frame_at(6.0 / 60.0);
    let order: Vec<NodeId> = lazy.changed().iter().map(|p| p.node).collect();
    assert_eq!(order, vec![c1, c3]);
    assert_scene_eq(&lazy, &eager, &[c1, c2, c3], "multi-active-parents");
    assert!(lazy.resting.touched_active_parents.capacity() >= 2);
    lazy.shrink_to_live();
    assert_eq!(lazy.resting.touched_active_parents.capacity(), 0);

    // 5. Draining live resting count to zero resets slots_reordered without compaction.
    let mut empty = Scene::new();
    let r = Rect::new(0.0, 0.0, 10.0, 10.0);
    empty.insert_lazy_resting(NodeId(1), None, None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    empty.insert_lazy_resting(NodeId(2), None, None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    empty.unmount(NodeId(1));
    empty.insert_lazy_resting(NodeId(3), None, None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    assert!(empty.resting.slots_reordered);
    empty.unmount(NodeId(2));
    empty.unmount(NodeId(3));
    assert_eq!(empty.resting_len(), 0);
    assert!(!empty.resting.slots_reordered);
}

#[test]
fn remove_track_then_snap_or_set_to_base_re_presents_with_matching_dirty_scope() {
    let mut s = Scene::new();
    let r = Rect::new(0.0, 0.0, 40.0, 40.0);
    let (n1, n2, parent, child) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    s.insert(n1, NodeSpec::new(r), Mount::Initial);
    s.insert(n2, NodeSpec::new(r), Mount::Initial);
    s.insert(parent, NodeSpec::new(r), Mount::Initial);
    s.insert_lazy_resting(
        child,
        Some(parent),
        None,
        Rect::new(4.0, 4.0, 12.0, 12.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    s.seed_track(n1, prop::OPACITY, 0.5);
    s.seed_track(n2, prop::OPACITY, 0.4);
    s.seed_track(parent, prop::FILL, Color::rgba(0.8, 0.1, 0.1, 1.0));
    s.frame_at(0.0);
    assert!((s.presented(n1).unwrap().opacity - 0.5).abs() < 1e-6);
    assert!((s.presented(n2).unwrap().opacity - 0.4).abs() < 1e-6);
    assert!(s.is_resting(child));

    // Removing the track and snapping to base 1.0 clears stale cache and marks n1 dirty.
    s.store_mut().remove(n1, prop::OPACITY);
    s.snap(n1, prop::OPACITY, 1.0);
    let i1 = s.slot(n1).unwrap();
    assert!(s.node_track(i1, prop::OPACITY.id).is_none());
    assert!(!s.store().has(n1, prop::OPACITY));
    assert!(s.nodes[i1].is_dirty());
    s.frame_at(1.0 / 60.0);
    assert_eq!(s.changed().len(), 1);
    assert_eq!(s.changed()[0].node, n1);
    assert!((s.presented(n1).unwrap().opacity - 1.0).abs() < 1e-6);
    assert_eq!(s.paint_changed(), &[n1]);

    // Repeating snap to base once cleared is a no-op.
    s.snap(n1, prop::OPACITY, 1.0);
    s.frame_at(2.0 / 60.0);
    assert!(s.changed().is_empty());

    // `set` to base 1.0 after removing the track also re-presents base 1.0.
    s.store_mut().remove(n2, prop::OPACITY);
    s.set(n2, prop::OPACITY, 1.0);
    s.frame_at(3.0 / 60.0);
    assert_eq!(s.changed().len(), 1);
    assert_eq!(s.changed()[0].node, n2);
    assert!((s.presented(n2).unwrap().opacity - 1.0).abs() < 1e-6);

    // Self-only FILL marks paint_dirty only and does not promote or emit the resting child.
    s.store_mut().remove(parent, prop::FILL);
    s.snap(parent, prop::FILL, Color::TRANSPARENT);
    let pi = s.slot(parent).unwrap();
    assert!(!s.nodes[pi].is_dirty() && s.nodes[pi].is_paint_dirty());
    s.frame_at(4.0 / 60.0);
    assert!(s.is_resting(child));
    assert_eq!(s.changed().len(), 1);
    assert_eq!(s.changed()[0].node, parent);
    assert_eq!(s.presented(parent).unwrap().fill, Color::TRANSPARENT);
}

#[test]
fn animate_offset_axes_flushes_due_delayed_segment_before_sampling_velocity() {
    let mut delayed = Scene::new();
    let mut ticked = Scene::new();
    let n = NodeId(1);
    let r = Rect::new(0.0, 0.0, 40.0, 20.0);
    let anim = Anim { delay: 0.1, ..Anim::new(Curve::Spring(Spring::SMOOTH)) };
    for scene in [&mut delayed, &mut ticked] {
        scene.insert(n, NodeSpec::new(r), Mount::Initial);
        scene.frame_at(0.0);
        scene.animate(n, prop::OFFSET, Vec2::new(100.0, -60.0), anim);
    }

    // Advance past delay (0.1s) to 0.22s without ticking `delayed`; tick `ticked` as reference.
    ticked.frame_at(0.22);
    delayed.set_time(0.22);
    let expected_v = ticked.store().sample_velocity(n, prop::OFFSET).unwrap();
    assert!(expected_v.x > 50.0 && expected_v.y < -50.0, "expected_v={expected_v:?}");

    let target = Vec2::new(-40.0, 20.0);
    let springs = [Spring::SMOOTH, Spring::new(0.4, 0.0)];
    delayed.animate_offset_axes(n, target, springs);
    ticked.animate_offset_axes(n, target, springs);

    let got_v = delayed.store().sample_velocity(n, prop::OFFSET).unwrap();
    let ref_v = ticked.store().sample_velocity(n, prop::OFFSET).unwrap();
    let got_x = delayed.store().sample(n, prop::OFFSET).unwrap();
    let ref_x = ticked.store().sample(n, prop::OFFSET).unwrap();
    assert!((got_v.x - ref_v.x).abs() < 1e-3 && (got_v.y - ref_v.y).abs() < 1e-3, "{got_v:?} vs {ref_v:?}");
    assert!((got_v.x - expected_v.x).abs() < 1e-2 && (got_v.y - expected_v.y).abs() < 1e-2);
    assert!((got_x.x - ref_x.x).abs() < 1e-4 && (got_x.y - ref_x.y).abs() < 1e-4, "{got_x:?} vs {ref_x:?}");

    delayed.frame_at(0.28);
    ticked.frame_at(0.28);
    assert_presented_bits_eq(&delayed.presented(n).unwrap(), &ticked.presented(n).unwrap(), "post-retarget");
}

#[test]
fn mixed_active_roots_resting_children_and_scale_change_match_eager_bfs_order() {
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (a_root, b_root, a_child, b_child) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    let ids = [a_root, b_root, a_child, b_child];
    let ar = Rect::new(0.0, 0.0, 120.0, 60.0);
    let br = Rect::new(200.0, 0.0, 120.0, 60.0);
    let cr = Rect::new(4.0, 4.0, 60.0, 20.0);

    lazy.insert(a_root, NodeSpec::new(ar), Mount::Initial);
    lazy.insert(b_root, NodeSpec::new(br), Mount::Initial);
    lazy.insert_lazy_resting(a_child, Some(a_root), None, cr, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    lazy.insert_lazy_resting(b_child, Some(b_root), None, cr, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
    eager.insert(a_root, NodeSpec::new(ar), Mount::Initial);
    eager.insert(b_root, NodeSpec::new(br), Mount::Initial);
    eager.insert(a_child, NodeSpec::new(cr).parent(a_root), Mount::Initial);
    eager.insert(b_child, NodeSpec::new(cr).parent(b_root), Mount::Initial);
    lazy.frame_at(0.0);
    eager.frame_at(0.0);
    assert!(lazy.is_resting(a_child) && lazy.is_resting(b_child));

    // 1. Sparse mixed BFS: animating A's scale + instant moves on both a and b emits [A, a, b].
    for scene in [&mut lazy, &mut eager] {
        scene.animate(a_root, prop::SCALE, 1.2, Spring::SMOOTH);
        scene.set_frame(a_child, Rect::new(10.0, 10.0, 64.0, 20.0), LayoutAnim::INSTANT);
        scene.set_frame(b_child, Rect::new(12.0, 10.0, 68.0, 20.0), LayoutAnim::INSTANT);
    }
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    assert!(lazy.is_resting(a_child) && lazy.is_resting(b_child));
    assert_eq!(lazy.changed().iter().map(|p| p.node).collect::<Vec<_>>(), vec![a_root, a_child, b_child]);
    assert_scene_eq(&lazy, &eager, &ids, "mixed-sparse-a-scale");

    // 2. Full mixed BFS (`scale_changed = false`) emits the same [A, a, b] order.
    lazy.force_full_present = true;
    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(a_child, Rect::new(12.0, 10.0, 66.0, 20.0), LayoutAnim::INSTANT);
        scene.set_frame(b_child, Rect::new(14.0, 10.0, 70.0, 20.0), LayoutAnim::INSTANT);
    }
    lazy.frame_at(2.0 / 60.0);
    eager.frame_at(2.0 / 60.0);
    lazy.force_full_present = false;
    assert_eq!(lazy.changed().iter().map(|p| p.node).collect::<Vec<_>>(), vec![a_root, a_child, b_child]);
    assert_scene_eq(&lazy, &eager, &ids, "mixed-all-a-scale");

    // 3. `scale_changed = true` with A scaling and instant moves on a and b emits [A, B, a, b].
    for scene in [&mut lazy, &mut eager] {
        scene.set_pixel_scale(1.5);
        scene.set_frame(a_child, Rect::new(14.3, 10.7, 70.0, 20.0), LayoutAnim::INSTANT);
        scene.set_frame(b_child, Rect::new(16.3, 10.7, 72.0, 20.0), LayoutAnim::INSTANT);
    }
    lazy.frame_at(3.0 / 60.0);
    eager.frame_at(3.0 / 60.0);
    assert!(lazy.is_resting(a_child) && lazy.is_resting(b_child));
    assert_eq!(lazy.changed().iter().map(|p| p.node).collect::<Vec<_>>(), vec![a_root, b_root, a_child, b_child]);
    assert_scene_eq(&lazy, &eager, &ids, "scale-changed-a-scale");

    // 4. `scale_changed = true` while B promotes b and A keeps a resting still emits [A, B, a, b].
    for scene in [&mut lazy, &mut eager] {
        scene.set_pixel_scale(2.0);
        scene.set_frame(b_root, Rect::new(220.0, 0.0, 120.0, 60.0), Spring::SMOOTH);
    }
    lazy.frame_at(4.0 / 60.0);
    eager.frame_at(4.0 / 60.0);
    assert!(lazy.is_resting(a_child) && !lazy.is_resting(b_child));
    assert_eq!(lazy.changed().iter().map(|p| p.node).collect::<Vec<_>>(), vec![a_root, b_root, a_child, b_child]);
    assert_scene_eq(&lazy, &eager, &ids, "scale-changed-b-promote");
}

#[test]
fn replaced_store_colliding_track_id_invalidates_cache_for_different_owner() {
    let r = Rect::new(0.0, 0.0, 20.0, 20.0);
    let (a, b) = (NodeId(1), NodeId(2));

    // Different node and property reusing the exact same (index, generation) on snap to base.
    let mut s = Scene::new();
    s.insert(a, NodeSpec::new(r), Mount::Initial);
    s.insert(b, NodeSpec::new(r), Mount::Initial);
    s.set(a, prop::OFFSET, Vec2::new(10.0, 20.0));
    let old_tid = s.store().track_id(a, prop::OFFSET).unwrap();
    s.frame_at(0.0);
    assert!((s.presented(a).unwrap().rect.x - 10.0).abs() < 1e-6);

    *s.store_mut() = AnimationStore::new();
    let new_tid = s.store_mut().set(b, prop::OPACITY, 0.35);
    assert_eq!(old_tid, new_tid);
    let ai = s.slot(a).unwrap();
    assert!(!s.has_track(ai, prop::OFFSET));
    s.snap(a, prop::OFFSET, Vec2::ZERO);
    assert!(s.node_track(ai, prop::OFFSET.id).is_none());
    s.frame_at(1.0 / 60.0);
    assert_eq!(s.presented(a).unwrap().rect.x, 0.0);
    assert!((s.get(b, prop::OPACITY).unwrap() - 0.35).abs() < 1e-6);
    assert_eq!(s.store().owner(new_tid), Some((b, prop::OPACITY.id)));

    // Colliding (index, generation) during `animate_offset_axes` allocates a fresh track for `a`.
    let mut s2 = Scene::new();
    s2.insert(a, NodeSpec::new(r), Mount::Initial);
    s2.insert(b, NodeSpec::new(r), Mount::Initial);
    s2.set(a, prop::OFFSET, Vec2::new(5.0, 6.0));
    let old2 = s2.store().track_id(a, prop::OFFSET).unwrap();
    *s2.store_mut() = AnimationStore::new();
    let collide = s2.store_mut().set(b, prop::OPACITY, 0.25);
    assert_eq!(old2, collide);
    s2.animate_offset_axes(a, Vec2::new(30.0, -10.0), [Spring::SMOOTH, Spring::SMOOTH]);
    assert_ne!(s2.node_track(s2.slot(a).unwrap(), prop::OFFSET.id), Some(collide));
    s2.frame_at(5.0);
    assert!((s2.get(b, prop::OPACITY).unwrap() - 0.25).abs() < 1e-6);
    assert!((s2.get(a, prop::OFFSET).unwrap().x - 30.0).abs() < 1e-3);

    // Same node, different property reusing the same (index, generation) is also rejected.
    let mut s3 = Scene::new();
    s3.insert(a, NodeSpec::new(r), Mount::Initial);
    s3.seed_track(a, prop::OPACITY, 0.5);
    let old3 = s3.store().track_id(a, prop::OPACITY).unwrap();
    *s3.store_mut() = AnimationStore::new();
    let collide3 = s3.store_mut().set(a, prop::SCALE, 1.5);
    assert_eq!(old3, collide3);
    let a3 = s3.slot(a).unwrap();
    assert!(!s3.has_track(a3, prop::OPACITY));
    assert_eq!(s3.sync_node_track(a3, prop::OPACITY), None);
    assert!(s3.node_track(a3, prop::OPACITY.id).is_none());
}

#[test]
fn mixed_sibling_and_root_promotion_preserves_eager_bfs_order() {
    let r = Rect::new(4.3, 6.7, 80.0, 30.0);
    let insert_pair = |lazy: &mut Scene, eager: &mut Scene, id: NodeId, parent: Option<NodeId>| {
        lazy.insert_lazy_resting(id, parent, None, r, 1.0, Corners::ZERO, Color::TRANSPARENT, None, false, 0.0);
        let mut spec = NodeSpec::new(r);
        if let Some(pid) = parent {
            spec = spec.parent(pid);
        }
        eager.insert(id, spec, Mount::Initial);
    };

    // 1. P with resting `a` then `b`: promote only `b`, then change pixel scale -> `[P, a, b]`.
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (p, a, b) = (NodeId(1), NodeId(2), NodeId(3));
    insert_pair(&mut lazy, &mut eager, p, None);
    insert_pair(&mut lazy, &mut eager, a, Some(p));
    insert_pair(&mut lazy, &mut eager, b, Some(p));
    let gen0 = lazy.mutation_gen();
    assert_eq!(gen0, eager.mutation_gen());
    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    for scene in [&mut lazy, &mut eager] {
        scene.animate(b, prop::SCALE, 1.2, Spring::SMOOTH);
    }
    assert_eq!(lazy.mutation_gen(), gen0);
    assert!(lazy.is_resting(a) && !lazy.is_resting(b));
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    assert_scene_eq(&lazy, &eager, &[p, a, b], "p-a-b-promote-b");

    for scene in [&mut lazy, &mut eager] {
        scene.set_pixel_scale(1.5);
    }
    lazy.frame_at(2.0 / 60.0);
    eager.frame_at(2.0 / 60.0);
    assert!(lazy.is_resting(a) && !lazy.is_resting(b));
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), [p, a, b]);
    assert_eq!(lazy.paint_changed(), &[p, a, b]);
    assert_scene_eq(&lazy, &eager, &[p, a, b], "p-a-b-scale");

    // 2. Two-level tree: P -> [a -> a1, b -> b1, c -> c1] across scale, sparse, out-of-order,
    //    and cascading promotions (plus rebuilt `order` on the following frame).
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (a1, b1, c, c1) = (NodeId(4), NodeId(5), NodeId(6), NodeId(7));
    let all = [p, a, b, c, a1, b1, c1];
    for (id, parent) in [
        (p, None),
        (a, Some(p)),
        (a1, Some(a)),
        (b, Some(p)),
        (b1, Some(b)),
        (c, Some(p)),
        (c1, Some(c)),
    ] {
        insert_pair(&mut lazy, &mut eager, id, parent);
    }
    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    for scene in [&mut lazy, &mut eager] {
        scene.animate(b, prop::OPACITY, 0.9, Spring::SMOOTH);
        scene.set_pixel_scale(1.25);
    }
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    assert!(lazy.is_resting(a) && lazy.is_resting(a1) && !lazy.is_resting(b) && lazy.is_resting(b1));
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), all);
    assert_scene_eq(&lazy, &eager, &all, "tree-b-active-scale");

    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(b1, Rect::new(8.0, 9.0, 70.0, 24.0), LayoutAnim::INSTANT);
        scene.set_frame(a1, Rect::new(6.0, 7.0, 68.0, 24.0), LayoutAnim::INSTANT);
    }
    lazy.frame_at(2.0 / 60.0);
    eager.frame_at(2.0 / 60.0);
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), [b, a1, b1]);
    assert_scene_eq(&lazy, &eager, &all, "tree-mixed-sparse");

    for scene in [&mut lazy, &mut eager] {
        scene.animate(b1, prop::SCALE, 1.1, Spring::SMOOTH);
        scene.animate(c, prop::OPACITY, 0.85, Spring::SMOOTH);
        scene.set_pixel_scale(1.75);
    }
    lazy.frame_at(3.0 / 60.0);
    eager.frame_at(3.0 / 60.0);
    assert!(lazy.is_resting(a) && lazy.is_resting(a1) && !lazy.is_resting(b1) && !lazy.is_resting(c));
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), all);
    assert_scene_eq(&lazy, &eager, &all, "tree-b1-c-promoted-scale");

    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(p, Rect::new(20.0, 12.0, 80.0, 30.0), Spring::SMOOTH);
    }
    lazy.frame_at(4.0 / 60.0);
    eager.frame_at(4.0 / 60.0);
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), all);
    assert_scene_eq(&lazy, &eager, &all, "tree-cascade-promote");

    for scene in [&mut lazy, &mut eager] {
        scene.set_pixel_scale(2.0);
    }
    lazy.frame_at(5.0 / 60.0);
    eager.frame_at(5.0 / 60.0);
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), all);
    assert_scene_eq(&lazy, &eager, &all, "tree-post-rebuild-scale");

    // 3. Mixed roots: resting `ra` -> `ra1`, promoted `rb` -> `rb1`, resting `rc` -> `rc1`,
    //    resting-only pending merge, compaction, and out-of-order root promotion.
    let mut lazy = Scene::new();
    let mut eager = Scene::new();
    let (ra, ra1, rb, rb1, rc, rc1) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6));
    let roots_all = [ra, rb, rc, ra1, rb1, rc1];
    for (id, parent) in [
        (ra, None),
        (ra1, Some(ra)),
        (rb, None),
        (rb1, Some(rb)),
        (rc, None),
        (rc1, Some(rc)),
    ] {
        insert_pair(&mut lazy, &mut eager, id, parent);
    }
    lazy.frame_at(0.0);
    eager.frame_at(0.0);

    for scene in [&mut lazy, &mut eager] {
        scene.animate(rb, prop::SCALE, 1.15, Spring::SMOOTH);
        scene.set_pixel_scale(1.5);
    }
    lazy.frame_at(1.0 / 60.0);
    eager.frame_at(1.0 / 60.0);
    assert!(lazy.is_resting(ra) && !lazy.is_resting(rb) && lazy.is_resting(rc));
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), roots_all);
    assert_scene_eq(&lazy, &eager, &roots_all, "mixed-roots-scale");

    lazy.frame_at(10.0);
    eager.frame_at(10.0);
    lazy.frame_at(10.1);
    eager.frame_at(10.1);
    for scene in [&mut lazy, &mut eager] {
        scene.set_frame(rb1, Rect::new(12.0, 4.0, 50.0, 20.0), LayoutAnim::INSTANT);
        scene.set_frame(ra1, Rect::new(9.0, 5.0, 52.0, 20.0), LayoutAnim::INSTANT);
    }
    lazy.frame_at(10.2);
    eager.frame_at(10.2);
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), [ra1, rb1]);
    assert_scene_eq(&lazy, &eager, &roots_all, "mixed-roots-pending-resting");

    lazy.shrink_to_live();
    let bytes = lazy.estimated_bytes();
    lazy.shrink_to_live();
    assert_eq!(lazy.estimated_bytes(), bytes);
    for scene in [&mut lazy, &mut eager] {
        scene.animate(ra, prop::OPACITY, 0.8, Spring::SMOOTH);
        scene.set_pixel_scale(1.25);
    }
    lazy.frame_at(10.3);
    eager.frame_at(10.3);
    assert_eq!(lazy.changed().iter().map(|x| x.node).collect::<Vec<_>>(), roots_all);
    assert_scene_eq(&lazy, &eager, &roots_all, "mixed-roots-out-of-order-promote");
    assert_eq!(lazy.mutation_gen(), eager.mutation_gen());
}


#[test]
fn presented_stationary_top_down_preserves_f64_active_origin_and_fails_closed() {
    let delta = 2.0_f64.powi(-15);
    let child_off: f32 = -1023.0 - 127.0 / 128.0;
    let build = |ox: f64| {
        let mut s = Scene::new();
        s.set_pixel_scale(1.0);
        s.insert(NodeId(1), NodeSpec::new(Rect::new(0.0, 0.0, 100.0, 100.0)), Mount::Initial);
        s.insert_lazy_resting(
            NodeId(2),
            Some(NodeId(1)),
            None,
            Rect::new(child_off, 0.0, 20.0, 10.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
        s.frame_at(0.0);
        let a = s.active_or_promote(NodeId(1)).expect("active parent");
        assert!(s.is_resting(NodeId(2)), "child must stay in resting tier");
        s.nodes[a].origin.x = ox as f32;
        s.rests[a].origin_x = ox;
        s.rests[a].rest_x = ox;
        s.rests[a].moving = false;
        (s, a)
    };

    let (mut s_hi, a_hi) = build(1024.0 + delta);
    let (s_lo, _) = build(1024.0 - delta);
    // Both f64 origins round to the exact same f32 bit pattern, yet remain distinct in f64.
    assert_eq!((1024.0 + delta) as f32, (1024.0 - delta) as f32);
    let (_, orig_hi, sz_hi) =
        s_hi.presented_stationary_top_down(NodeId(1), None, [0.0, 0.0]).expect("active hi");
    let (_, orig_lo, _) =
        s_lo.presented_stationary_top_down(NodeId(1), None, [0.0, 0.0]).expect("active lo");
    assert_ne!(orig_hi[0].to_bits(), orig_lo[0].to_bits(), "f64 active origin must not round through f32");
    assert_eq!(sz_hi, [100.0, 100.0]);

    let (p_hi, c_hi, c_sz) =
        s_hi.presented_stationary_top_down(NodeId(2), Some(NodeId(1)), orig_hi).expect("child hi");
    let (p_lo, c_lo, _) =
        s_lo.presented_stationary_top_down(NodeId(2), Some(NodeId(1)), orig_lo).expect("child lo");
    assert_ne!(c_hi[0].to_bits(), c_lo[0].to_bits());
    assert_ne!(p_hi.rect.x.to_bits(), p_lo.rect.x.to_bits());
    assert_eq!(c_sz, [20.0, 10.0]);

    // Mismatched parent returns None immediately without walking ancestors.
    assert!(s_hi.presented_stationary_top_down(NodeId(2), Some(NodeId(99)), orig_hi).is_none());
    assert!(s_hi.presented_stationary_top_down(NodeId(1), Some(NodeId(99)), [0.0, 0.0]).is_none());

    // Sub-snap rest != origin (even with moving == false) must fail closed.
    s_hi.rests[a_hi].rest_x = s_hi.rests[a_hi].origin_x + 1e-6;
    assert!(s_hi.presented_stationary_top_down(NodeId(1), None, [0.0, 0.0]).is_none());
    assert!(s_hi.presented_stationary_top_down(NodeId(2), Some(NodeId(1)), orig_hi).is_none());
    s_hi.rests[a_hi].rest_x = s_hi.rests[a_hi].origin_x;

    // Active `moving == true` must fail closed.
    s_hi.rests[a_hi].moving = true;
    assert!(s_hi.presented_stationary_top_down(NodeId(1), None, [0.0, 0.0]).is_none());
    assert!(s_hi.presented_stationary_top_down(NodeId(2), Some(NodeId(1)), orig_hi).is_none());
}

#[test]
fn presented_with_parent_origin_matches_presented_across_active_prefixes_and_gaps() {
    for scale in [1.0_f32, 1.052_083_4, 1.25, 2.0] {
        let mut s = Scene::new();
        s.set_pixel_scale(scale);
        let count = 72usize; // exceeds 64-entry ancestor stack
        let mut prev = None;
        for idx in 0..count {
            let id = NodeId(idx as u64 + 1);
            let parent = (idx > 0).then_some(NodeId(idx as u64));
            let frame = if idx == 0 {
                Rect::new(-0.0, -0.0, 900.0, 700.0)
            } else {
                Rect::new((idx as f32) * 0.37 + 0.1, (idx as f32) * 0.19, 200.5, 40.25)
            };
            let op = if idx == 4 { 0.7 } else { 1.0 };
            let c = Color { r: 0.2, g: 0.3, b: 0.4, a: 1.0 };
            prev = Some(s.insert_lazy_resting(id, parent, prev, frame, op, Corners::ZERO, c, None, false, 0.0));
        }
        assert!(s.presented_with_parent_origin(NodeId(1), None, [0.0; 2], 0).is_none());
        assert!(s.presented_with_parent_origin(NodeId(99_999), None, [0.0; 2], 0).is_none());

        s.frame_at(0.0);
        let (_, r_orig, _) = s.presented_with_parent_origin(NodeId(1), None, [0.0; 2], 0).unwrap();
        assert_eq!(r_orig[0].to_bits(), 0.0_f64.to_bits());
        assert_eq!(r_orig[1].to_bits(), 0.0_f64.to_bits());

        // Promote a 2-node active prefix with nonzero cascaded intent while NodeId(3..) stay resting.
        let a2 = s.active_or_promote(NodeId(2)).expect("active prefix");
        assert!(s.is_resting(NodeId(3)));
        s.rests[a2].origin_x = 1024.0 + 3e-5;
        s.nodes[a2].last = LastPose::from_presented_resting(1.0, 0x05u32 << 8);
        for k in 3u64..=7 {
            if let Some(SlotRef::Resting(rk)) = s.slot_ref(NodeId(k)) {
                s.resting.nodes[rk].set_ancestor_presented(k != 5);
                if k == 4 {
                    s.resting.nodes[rk].set_edge_frame(true);
                }
            }
        }
        assert_eq!(s.presented(NodeId(4)).unwrap().flags, flags::ANCESTOR_ANIMATED | (0x05 << 16));
        assert_eq!(s.presented(NodeId(6)).unwrap().flags, flags::ANCESTOR_ANIMATED);
        s.land_frame(NodeId(6), Rect::new(50.0, 60.0, 100.0, 20.0));

        // Walk top-down with a 64-entry stack (forcing a gap + re-seed at depth 65).
        let mut stack = [(NodeId(0), [0.0_f64; 2], 0u32); 64];
        let mut len = 0usize;
        for idx in 0..count {
            let id = NodeId(idx as u64 + 1);
            let want_parent = (idx > 0).then_some(NodeId(idx as u64));
            let (pid, porig, pint) = match want_parent {
                Some(wp) => {
                    while len > 0 && stack[len - 1].0 != wp {
                        len -= 1;
                    }
                    if len > 0 {
                        (Some(stack[len - 1].0), stack[len - 1].1, stack[len - 1].2)
                    } else {
                        (None, [0.0; 2], 0)
                    }
                }
                None => {
                    len = 0;
                    (None, [0.0; 2], 0)
                }
            };
            let (actual, orig, cint) = s.presented_with_parent_origin(id, pid, porig, pint).expect("node");
            let expected = s.presented(id).expect("expected");
            assert_presented_bits_eq(&actual, &expected, &format!("s={scale} idx={idx}"));
            assert_eq!(orig[0].to_bits(), s.exact_x_f64(id).unwrap().to_bits());
            assert_eq!(orig[1].to_bits(), s.exact_y_f64(id).unwrap().to_bits());
            if idx + 1 < count && len < stack.len() {
                stack[len] = (id, orig, cint);
                len += 1;
            }
        }
        // Mismatched parent_id with bogus origin falls back cleanly.
        let (fb, forig, _) =
            s.presented_with_parent_origin(NodeId(6), Some(NodeId(70)), [9999.0, -9999.0], 0xff).unwrap();
        assert_presented_bits_eq(&fb, &s.presented(NodeId(6)).unwrap(), "mismatch");
        assert_eq!(forig[0].to_bits(), s.exact_x_f64(NodeId(6)).unwrap().to_bits());
        // Unpresented active parent returns None for resting child; unmounted node returns None.
        s.nodes[a2].last = LastPose::NONE;
        assert!(s.presented_with_parent_origin(NodeId(3), Some(NodeId(2)), [0.0; 2], 0).is_none());
        s.unmount(NodeId(count as u64));
        assert!(s.presented_with_parent_origin(NodeId(count as u64), None, [0.0; 2], 0).is_none());
    }
}
