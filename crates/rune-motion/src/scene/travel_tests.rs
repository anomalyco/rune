use super::*;

#[test]
fn shortest_angle_delta_and_blend_rotation_guard_overflow_and_non_finite() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(shortest_angle_delta(bad, 0.5), 0.0);
        assert_eq!(shortest_angle_delta(0.5, bad), 0.0);
        assert_eq!(shortest_angle_delta(bad, bad), 0.0);
        assert_eq!(blend_rotation(bad, bad, 0.5), 0.0);
        assert_eq!(blend_rotation(bad, 1.2, 0.5), 1.2);
        assert_eq!(blend_rotation(0.4, bad, 0.5), 0.4);
    }
    assert_eq!(blend_rotation(f32::NAN, f32::INFINITY, 0.5), 0.0);
    assert_eq!(blend_rotation(0.4, 1.2, f32::NEG_INFINITY), 0.4);
    assert_eq!(blend_rotation(0.4, 1.2, f32::INFINITY), 1.2);
    assert_eq!(blend_rotation(0.4, 1.2, f32::NAN), 1.2);
    assert_eq!(blend_rotation(0.3, 0.9, 0.0), 0.3);
    assert_eq!(blend_rotation(0.3, 0.9, 1.0), 0.9);
    assert_eq!(shortest_angle_delta(0.0, core::f32::consts::PI), core::f32::consts::PI);
    assert_eq!(shortest_angle_delta(0.0, -core::f32::consts::PI), core::f32::consts::PI);
    assert_eq!(shortest_angle_delta(0.0, core::f32::consts::TAU), 0.0);

    for (from, to) in [(f32::MAX, -f32::MAX), (-f32::MAX, f32::MAX)] {
        let d = shortest_angle_delta(from, to);
        assert!(d.is_finite() && d > -core::f32::consts::PI && d <= core::f32::consts::PI, "d={d}");
        assert!(blend_rotation(from, to, 0.5).is_finite());
    }
    assert_eq!(blend_rotation(0.0, 2.0, f32::MAX), 2.0);
    assert_eq!(blend_rotation(0.0, 2.0, f32::MIN), 0.0);
}

#[test]
fn match_geometry_rejects_self_under_reduced_motion_and_normal_motion() {
    // 1. Reduced Motion + unplayed delayed entrance (issue #12284 repro): must not unmount `id`,
    //    leave orphaned store tracks, or leak `PresenceSlab` / `HotTrackSlab` entries on reuse.
    let mut scene = Scene::new();
    scene.set_reduced_motion(true);
    let id = NodeId(1);
    scene.insert_delayed(
        id,
        NodeSpec::new(Rect::new(0.0, 0.0, 100.0, 100.0)).transition(Transition::opacity()),
        Mount::Animated,
        1.0,
    );
    scene.match_geometry(id, id, LayoutAnim::new(Spring::SMOOTH));
    assert!(scene.contains(id), "self match_geometry under Reduce Motion must be a no-op");
    assert_eq!(scene.phase(id), Some(Phase::Entering));
    assert!(scene.take_handovers().is_empty());

    // Sibling entry points must also reject self-match cleanly.
    scene.match_geometry_offset(id, id, Vec2::new(4.0, 8.0), LayoutAnim::new(Spring::SMOOTH));
    scene.match_geometry_scaled(id, id, 1.5, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO, LayoutAnim::new(Spring::SMOOTH));
    scene.match_geometry_from_flight(id, id, [0.0; 4], 1.0, LayoutAnim::new(Spring::SMOOTH));
    scene.match_geometry(id, id, LayoutAnim::INSTANT);
    assert!(scene.contains(id));
    assert!(scene.take_handovers().is_empty());

    // Clean removal afterwards must leave zero orphaned tracks or leaked slab entries.
    scene.remove(id);
    assert!(!scene.contains(id));
    assert!(!scene.store().running(), "no orphaned tracks may remain after removing the node");
    assert_eq!(scene.presences.live_len(), 0);
    assert_eq!(scene.hot_tracks.live_len(), 0);
    scene.insert(NodeId(2), NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 40.0)), Mount::Initial);
    scene.shrink_to_live();
    assert_eq!(scene.presences.live_len(), 0);
    assert_eq!(scene.hot_tracks.live_len(), 0);

    // 2. Normal motion + resting node: self-match must be a no-op without destroying the node,
    //    pushing a handover, or spuriously promoting the resting node.
    let mut normal = Scene::new();
    let r = NodeId(10);
    normal.insert_lazy_resting(
        r,
        None,
        None,
        Rect::new(10.0, 20.0, 80.0, 40.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    normal.frame_at(0.0);
    assert!(matches!(normal.slot_ref(r), Some(SlotRef::Resting(_))));
    normal.match_geometry(r, r, LayoutAnim::new(Spring::SMOOTH));
    normal.match_geometry_from_flight(r, r, [1.0, 2.0, 3.0, 4.0], 1.0, LayoutAnim::new(Spring::SMOOTH));
    assert!(normal.contains(r));
    assert!(normal.take_handovers().is_empty());
    assert!(normal.path_end(r).is_none());
    assert!(matches!(normal.slot_ref(r), Some(SlotRef::Resting(_))));

    // 3. Normal motion + active node: self-match must be a no-op without destroying the node.
    let active = NodeId(11);
    normal.insert(active, NodeSpec::new(Rect::new(0.0, 0.0, 50.0, 50.0)), Mount::Initial);
    normal.frame_at(0.0);
    assert!(matches!(normal.slot_ref(active), Some(SlotRef::Active(_))));
    normal.match_geometry(active, active, LayoutAnim::new(Spring::SMOOTH));
    normal.match_geometry(active, active, LayoutAnim::INSTANT);
    assert!(normal.contains(active));
    assert!(normal.take_handovers().is_empty());
    assert!(normal.path_end(active).is_none());
}

#[test]
fn match_geometry_rejects_descendant_target_under_reduced_motion_and_normal_motion() {
    // 1. Reduced Motion + unplayed delayed entrance parent with direct and transitive descendants.
    let mut scene = Scene::new();
    scene.set_reduced_motion(true);
    let parent = NodeId(1);
    let child = NodeId(2);
    let grandchild = NodeId(3);
    scene.insert_delayed(
        parent,
        NodeSpec::new(Rect::new(0.0, 0.0, 200.0, 200.0)).transition(Transition::opacity()),
        Mount::Animated,
        1.0,
    );
    scene.insert(
        child,
        NodeSpec::new(Rect::new(10.0, 10.0, 80.0, 80.0))
            .parent(parent)
            .transition(Transition::opacity()),
        Mount::Initial,
    );
    scene.insert(
        grandchild,
        NodeSpec::new(Rect::new(5.0, 5.0, 30.0, 30.0))
            .parent(child)
            .transition(Transition::opacity()),
        Mount::Initial,
    );

    scene.match_geometry(parent, child, LayoutAnim::new(Spring::SMOOTH));
    scene.match_geometry(parent, grandchild, LayoutAnim::new(Spring::SMOOTH));
    scene.match_geometry_from_flight(parent, grandchild, [0.0; 4], 1.0, LayoutAnim::new(Spring::SMOOTH));
    assert!(scene.contains(parent));
    assert!(scene.contains(child));
    assert!(scene.contains(grandchild));
    assert!(scene.take_handovers().is_empty());

    // Unmounting `parent` cleans up the entire subtree with zero orphaned tracks or slab leaks.
    scene.remove(parent);
    assert!(!scene.contains(parent));
    assert!(!scene.contains(child));
    assert!(!scene.contains(grandchild));
    assert!(!scene.store().running(), "no orphaned tracks may remain after subtree unmount");
    assert_eq!(scene.presences.live_len(), 0);
    assert_eq!(scene.hot_tracks.live_len(), 0);
    scene.insert(NodeId(4), NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    scene.shrink_to_live();
    assert_eq!(scene.presences.live_len(), 0);
    assert_eq!(scene.hot_tracks.live_len(), 0);

    // 2. Normal motion + resting ancestor/descendant hierarchy (and active ancestor -> resting child).
    let mut normal = Scene::new();
    let root = NodeId(10);
    let mid = NodeId(11);
    let leaf = NodeId(12);
    let root_slot = normal.insert_lazy_resting(
        root,
        None,
        None,
        Rect::new(0.0, 0.0, 200.0, 200.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    let mid_slot = normal.insert_lazy_resting(
        mid,
        Some(root),
        Some(root_slot),
        Rect::new(10.0, 10.0, 100.0, 100.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    normal.insert_lazy_resting(
        leaf,
        Some(mid),
        Some(mid_slot),
        Rect::new(10.0, 10.0, 40.0, 40.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    normal.frame_at(0.0);
    assert!(matches!(normal.slot_ref(root), Some(SlotRef::Resting(_))));
    assert!(matches!(normal.slot_ref(leaf), Some(SlotRef::Resting(_))));

    // Resting ancestor -> resting descendant must be a no-op without promoting either node.
    normal.match_geometry(root, mid, LayoutAnim::new(Spring::SMOOTH));
    normal.match_geometry(root, leaf, LayoutAnim::new(Spring::SMOOTH));
    normal.match_geometry_from_flight(root, leaf, [0.0; 4], 1.0, LayoutAnim::new(Spring::SMOOTH));
    assert!(normal.contains(root));
    assert!(normal.contains(mid));
    assert!(normal.contains(leaf));
    assert!(normal.take_handovers().is_empty());
    assert!(matches!(normal.slot_ref(root), Some(SlotRef::Resting(_))));
    assert!(matches!(normal.slot_ref(leaf), Some(SlotRef::Resting(_))));

    // Active ancestor -> resting descendant must also be rejected cleanly.
    normal.animate(root, prop::OPACITY, 0.5, Spring::SMOOTH);
    assert!(matches!(normal.slot_ref(root), Some(SlotRef::Active(_))));
    assert!(matches!(normal.slot_ref(leaf), Some(SlotRef::Resting(_))));
    normal.match_geometry(root, leaf, LayoutAnim::new(Spring::SMOOTH));
    normal.match_geometry(root, leaf, LayoutAnim::INSTANT);
    assert!(normal.contains(root));
    assert!(normal.contains(leaf));
    assert!(normal.take_handovers().is_empty());
    assert!(matches!(normal.slot_ref(leaf), Some(SlotRef::Resting(_))));
}

#[test]
fn match_geometry_allows_descendant_source_to_ancestor_target() {
    // Matching a child `from` into its ancestor `to` only removes `from` and keeps `to` alive.
    let mut normal = Scene::new();
    let parent = NodeId(1);
    let child = NodeId(2);
    normal.insert(parent, NodeSpec::new(Rect::new(0.0, 0.0, 200.0, 200.0)), Mount::Initial);
    normal.insert(child, NodeSpec::new(Rect::new(20.0, 20.0, 60.0, 40.0)).parent(parent), Mount::Initial);
    normal.frame_at(0.0);

    normal.match_geometry(child, parent, LayoutAnim::new(Spring::SMOOTH).screen());
    assert!(!normal.contains(child), "child source unmounts on normal match_geometry");
    assert!(normal.contains(parent), "ancestor target remains mounted");
    assert_eq!(normal.take_handovers().len(), 1);
    assert!(normal.path_end(parent).is_some());

    // Same under Reduce Motion when `child` has a delayed entrance that unmounts immediately.
    let mut reduced = Scene::new();
    reduced.set_reduced_motion(true);
    reduced.insert(
        parent,
        NodeSpec::new(Rect::new(0.0, 0.0, 200.0, 200.0)).transition(Transition::opacity()),
        Mount::Initial,
    );
    reduced.insert_delayed(
        child,
        NodeSpec::new(Rect::new(20.0, 20.0, 60.0, 40.0))
            .parent(parent)
            .transition(Transition::opacity()),
        Mount::Animated,
        1.0,
    );
    reduced.frame_at(0.0);

    reduced.match_geometry(child, parent, LayoutAnim::new(Spring::SMOOTH));
    assert!(!reduced.contains(child));
    assert!(reduced.contains(parent));
    assert_eq!(reduced.phase(parent), Some(Phase::Entering));
}
