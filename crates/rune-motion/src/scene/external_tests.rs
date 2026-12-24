use crate::TraceHeader;
use super::resting::{RESTING_BIT, RestingNode};
use super::*;

fn mount_resting(scene: &mut Scene, slot: ExternalSlot, id: u64, parent: Option<NodeId>, rect: Rect) -> u32 {
    scene.insert_lazy_resting_with_slot(
        slot,
        NodeId(id),
        parent,
        None,
        rect,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    )
}

fn assert_rigid_eq(
    a: Option<(RigidChildPose, [f64; 2], u32, bool)>,
    b: Option<(RigidChildPose, [f64; 2], u32, bool)>,
    label: &str,
) {
    match (a, b) {
        (None, None) => {}
        (Some((pa, oa, ia, ma)), Some((pb, ob, ib, mb))) => {
            assert_eq!(pa.rect, pb.rect, "{label}: rect");
            assert_eq!(pa.anchor, pb.anchor, "{label}: anchor");
            assert_eq!(pa.opacity.to_bits(), pb.opacity.to_bits(), "{label}: opacity");
            assert_eq!(pa.radius, pb.radius, "{label}: radius");
            assert_eq!(pa.fill, pb.fill, "{label}: fill");
            assert_eq!(pa.flags, pb.flags, "{label}: flags");
            assert_eq!(pa.has_rest, pb.has_rest, "{label}: has_rest");
            assert_eq!(pa.is_resting, pb.is_resting, "{label}: is_resting");
            assert_eq!(oa.map(f64::to_bits), ob.map(f64::to_bits), "{label}: origin");
            assert_eq!(ia, ib, "{label}: intent");
            assert_eq!(ma, mb, "{label}: moving");
        }
        _ => panic!("{label}: Some/None mismatch ({a:?} vs {b:?})"),
    }
}

#[test]
fn sizes_and_lazy_zero_capacity_when_unused() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(core::mem::size_of::<Node>(), 128);
        assert_eq!(core::mem::size_of::<RestingNode>(), 56);
    }
    assert!(core::mem::size_of::<Node>() <= 128);
    assert!(core::mem::size_of::<RestingNode>() <= 56);

    let mut scene = Scene::new();
    let empty_bytes = scene.estimated_bytes();
    assert_eq!(scene.slot_to_scene.capacity(), 0);
    assert_eq!(scene.active_ext.capacity(), 0);
    assert_eq!(scene.resting_ext.capacity(), 0);
    assert_eq!(scene.parked_exiting.capacity(), 0);
    assert_eq!(scene.parked_clocks.capacity(), 0);
    assert_eq!(scene.parked_active_count, 0);
    assert_eq!(scene.parked_resting_count, 0);

    for i in 1..=64u64 {
        scene.insert_lazy_resting(
            NodeId(i),
            None,
            None,
            Rect::new(0.0, i as f32, 10.0, 10.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
    }
    for i in 101..=132u64 {
        scene.insert(NodeId(i), NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    }
    scene.frame_at(0.0);
    scene.set_frame(NodeId(1), Rect::new(5.0, 5.0, 10.0, 10.0), LayoutAnim::INSTANT);
    scene.animate(NodeId(2), prop::OPACITY, 0.5, Spring::SMOOTH);
    scene.frame_at(0.05);
    scene.unmount(NodeId(3));
    scene.unmount(NodeId(101));

    let bytes_before_queries = scene.estimated_bytes();
    assert_eq!(scene.slot_raw(0), SCENE_NONE);
    assert_eq!(scene.slot_raw(SCENE_NONE), SCENE_NONE);
    assert_eq!(scene.external_slot_of(NodeId(1)), None);
    assert!(!scene.contains_by_slot(0));
    assert!(!scene.is_parked_slot(0));
    assert!(!scene.park_subtree(0));
    assert!(!scene.park_subtree(SCENE_NONE));
    assert!(!scene.unpark_subtree(0, None));
    assert!(!scene.unpark_subtree(SCENE_NONE, None));
    scene.clear_external_slot(0);
    scene.clear_external_slot(SCENE_NONE);
    scene.set_external_slot(NodeId(999_999), 4);
    scene.remap_external_slots(&[0, 1, 2], 3);
    assert_eq!(scene.estimated_bytes(), bytes_before_queries);

    assert_eq!(scene.slot_to_scene.capacity(), 0);
    assert_eq!(scene.active_ext.capacity(), 0);
    assert_eq!(scene.resting_ext.capacity(), 0);
    assert_eq!(scene.parked_exiting.capacity(), 0);
    assert_eq!(scene.parked_clocks.capacity(), 0);
    assert!(empty_bytes <= bytes_before_queries);
}

#[test]
#[should_panic(expected = "SCENE_NONE")]
fn set_external_slot_rejects_sentinel() {
    let mut scene = Scene::new();
    scene.insert(NodeId(1), NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.set_external_slot(NodeId(1), SCENE_NONE);
}

#[test]
#[should_panic(expected = "SCENE_NONE")]
fn insert_lazy_resting_with_slot_rejects_sentinel() {
    let mut scene = Scene::new();
    mount_resting(&mut scene, SCENE_NONE, 1, None, Rect::new(0.0, 0.0, 10.0, 10.0));
}

#[test]
fn set_clear_rebind_promote_unmount_and_reuse() {
    let mut scene = Scene::new();
    let r_raw = mount_resting(&mut scene, 3, 10, None, Rect::new(0.0, 0.0, 40.0, 20.0));
    assert_ne!(r_raw & RESTING_BIT, 0);
    assert_eq!(scene.slot_raw(3), r_raw);
    assert_eq!(scene.external_slot_of(NodeId(10)), Some(3));
    assert_eq!(scene.active_ext.capacity(), 0);

    // Idempotent set.
    scene.set_external_slot(NodeId(10), 3);
    assert_eq!(scene.slot_raw(3), r_raw);

    // Rebind same node to a new slot clears old slot.
    scene.set_external_slot(NodeId(10), 1);
    assert_eq!(scene.slot_raw(3), SCENE_NONE);
    assert_eq!(scene.slot_raw(1), r_raw);
    assert_eq!(scene.external_slot_of(NodeId(10)), Some(1));

    // Active node binding and stealing an occupied slot clears evicted reverse map.
    scene.insert(NodeId(20), NodeSpec::new(Rect::new(0.0, 0.0, 30.0, 30.0)), Mount::Initial);
    scene.set_external_slot(NodeId(20), 1);
    assert_eq!(scene.external_slot_of(NodeId(10)), None);
    assert_eq!(scene.external_slot_of(NodeId(20)), Some(1));
    assert_eq!(scene.slot_raw(1), scene.slot_of(NodeId(20)).unwrap());

    // Binding an absent NodeId clears the target slot.
    scene.set_external_slot(NodeId(999), 1);
    assert_eq!(scene.slot_raw(1), SCENE_NONE);
    assert_eq!(scene.external_slot_of(NodeId(20)), None);

    // Promote resting -> active preserves external slot binding and updates raw handle.
    scene.set_external_slot(NodeId(10), 2);
    scene.set_external_slot(NodeId(20), 5);
    scene.frame_at(0.0);
    scene.animate(NodeId(10), prop::OPACITY, 0.25, Spring::SMOOTH);
    let promoted_raw = scene.slot_of(NodeId(10)).unwrap();
    assert_eq!(promoted_raw & RESTING_BIT, 0);
    assert_eq!(scene.slot_raw(2), promoted_raw);
    assert_eq!(scene.external_slot_of(NodeId(10)), Some(2));
    assert!(!scene.is_resting_by_slot(2));

    // Unmount resting and active clears bindings cleanly.
    let r2_raw = mount_resting(&mut scene, 4, 30, None, Rect::new(0.0, 0.0, 10.0, 10.0));
    assert_eq!(scene.slot_raw(4), r2_raw);
    scene.unmount(NodeId(30));
    assert_eq!(scene.slot_raw(4), SCENE_NONE);
    assert_eq!(scene.external_slot_of(NodeId(30)), None);
    assert!(!scene.contains_by_slot(4));

    scene.unmount(NodeId(10));
    assert_eq!(scene.slot_raw(2), SCENE_NONE);
    assert_eq!(scene.external_slot_of(NodeId(10)), None);

    // Free-list reuse must not inherit a cleared external slot.
    scene.insert(NodeId(40), NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    assert_eq!(scene.external_slot_of(NodeId(40)), None);
    scene.insert_lazy_resting(
        NodeId(41),
        None,
        None,
        Rect::new(0.0, 0.0, 10.0, 10.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    assert_eq!(scene.external_slot_of(NodeId(41)), None);

    // clear_external_slot + shrink_to_live releases unused side-table capacity and stays idempotent.
    let peak = scene.estimated_bytes();
    scene.clear_external_slot(5);
    scene.clear_external_slot(500);
    scene.clear_external_slot(SCENE_NONE);
    scene.unmount(NodeId(20));
    scene.unmount(NodeId(40));
    scene.unmount(NodeId(41));
    scene.shrink_to_live();
    assert_eq!(scene.slot_to_scene.capacity(), 0);
    assert_eq!(scene.active_ext.capacity(), 0);
    assert_eq!(scene.resting_ext.capacity(), 0);
    let after = scene.estimated_bytes();
    assert!(after <= peak);
    scene.shrink_to_live();
    assert_eq!(scene.estimated_bytes(), after);
}

#[test]
fn compaction_preserves_active_and_resting_external_slots() {
    let mut scene = Scene::new();
    for i in 0..200u64 {
        let id = NodeId(1000 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32, 10.0, 10.0)), Mount::Initial);
        scene.set_external_slot(id, i as u32);
    }
    for i in 0..200u64 {
        mount_resting(&mut scene, 200 + i as u32, 2000 + i, None, Rect::new(0.0, i as f32, 10.0, 10.0));
    }
    scene.frame_at(0.0);

    for i in 0..180u64 {
        scene.unmount(NodeId(1000 + i));
        scene.unmount(NodeId(2000 + i));
    }
    let before_compact = scene.estimated_bytes();
    scene.shrink_to_live();
    let after_compact = scene.estimated_bytes();
    assert!(after_compact < before_compact);
    scene.shrink_to_live();
    assert_eq!(scene.estimated_bytes(), after_compact);

    for i in 0..180u32 {
        assert_eq!(scene.slot_raw(i), SCENE_NONE);
        assert_eq!(scene.slot_raw(200 + i), SCENE_NONE);
    }
    for i in 180..200u64 {
        let aid = NodeId(1000 + i);
        let a_ext = i as u32;
        assert_eq!(scene.slot_raw(a_ext), scene.slot_of(aid).unwrap());
        assert_eq!(scene.external_slot_of(aid), Some(a_ext));

        let rid = NodeId(2000 + i);
        let r_ext = 200 + i as u32;
        assert_eq!(scene.slot_raw(r_ext), scene.slot_of(rid).unwrap());
        assert_eq!(scene.external_slot_of(rid), Some(r_ext));
    }

    // Unmount all remaining resting nodes and confirm resting_ext reclaims to 0-cap.
    for i in 180..200u64 {
        scene.unmount(NodeId(2000 + i));
    }
    scene.shrink_to_live();
    assert_eq!(scene.resting_len(), 0);
    assert_eq!(scene.resting_ext.capacity(), 0);
}

#[test]
fn remap_external_slots_identity_swaps_cycles_holes_and_empty() {
    let mut scene = Scene::new();
    scene.remap_external_slots(&[], 0);
    scene.remap_external_slots(&[0, 1], 2);
    assert_eq!(scene.slot_to_scene.capacity(), 0);

    let r0 = mount_resting(&mut scene, 0, 1, None, Rect::new(0.0, 0.0, 10.0, 10.0));
    scene.insert(NodeId(2), NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.set_external_slot(NodeId(2), 1);
    let r1 = scene.slot_of(NodeId(2)).unwrap();
    let r2 = mount_resting(&mut scene, 2, 3, None, Rect::new(0.0, 0.0, 10.0, 10.0));
    scene.insert(NodeId(4), NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.set_external_slot(NodeId(4), 3);
    let r3 = scene.slot_of(NodeId(4)).unwrap();

    // Identity remaps (explicit and empty-slice with new_len >= len).
    scene.remap_external_slots(&[0, 1, 2, 3], 4);
    scene.remap_external_slots(&[], 4);
    scene.remap_external_slots(&[], 10);
    assert_eq!([scene.slot_raw(0), scene.slot_raw(1), scene.slot_raw(2), scene.slot_raw(3)], [r0, r1, r2, r3]);

    // 2-cycle swap (0 <-> 1).
    scene.remap_external_slots(&[1, 0, 2, 3], 4);
    assert_eq!([scene.slot_raw(0), scene.slot_raw(1), scene.slot_raw(2), scene.slot_raw(3)], [r1, r0, r2, r3]);
    assert_eq!(scene.external_slot_of(NodeId(1)), Some(1));
    assert_eq!(scene.external_slot_of(NodeId(2)), Some(0));

    // 3-cycle (0 -> 1 -> 2 -> 0).
    scene.remap_external_slots(&[1, 2, 0, 3], 4);
    assert_eq!([scene.slot_raw(0), scene.slot_raw(1), scene.slot_raw(2), scene.slot_raw(3)], [r2, r1, r0, r3]);
    assert_eq!(scene.external_slot_of(NodeId(3)), Some(0));
    assert_eq!(scene.external_slot_of(NodeId(2)), Some(1));
    assert_eq!(scene.external_slot_of(NodeId(1)), Some(2));
    assert_eq!(scene.external_slot_of(NodeId(4)), Some(3));

    // Compact with u32::MAX hole and out-of-range target (>= new_len).
    // old 0 (r2) -> 2, old 1 (r1) -> u32::MAX (dropped), old 2 (r0) -> 0, old 3 (r3) -> 9 (dropped).
    scene.remap_external_slots(&[2, u32::MAX, 0, 9], 3);
    assert_eq!(scene.slot_raw(0), r0);
    assert_eq!(scene.slot_raw(1), SCENE_NONE);
    assert_eq!(scene.slot_raw(2), r2);
    assert_eq!(scene.slot_raw(3), SCENE_NONE);
    assert_eq!(scene.external_slot_of(NodeId(1)), Some(0));
    assert_eq!(scene.external_slot_of(NodeId(2)), None);
    assert_eq!(scene.external_slot_of(NodeId(3)), Some(2));
    assert_eq!(scene.external_slot_of(NodeId(4)), None);
    assert!(scene.contains(NodeId(2)), "remap must not unmount dropped nodes");
    assert!(scene.contains(NodeId(4)), "remap must not unmount dropped nodes");

    // Promote and compact after remap to ensure reverse tables stayed synchronized.
    scene.animate(NodeId(1), prop::OPACITY, 0.5, Spring::SMOOTH);
    let r0_active = scene.slot_of(NodeId(1)).unwrap();
    assert_eq!(scene.slot_raw(0), r0_active);
    assert_eq!(scene.external_slot_of(NodeId(1)), Some(0));

    // Empty remap resets all 3 side tables to 0 capacity.
    scene.remap_external_slots(&[], 0);
    assert_eq!(scene.slot_to_scene.capacity(), 0);
    assert_eq!(scene.active_ext.capacity(), 0);
    assert_eq!(scene.resting_ext.capacity(), 0);
    assert_eq!(scene.external_slot_of(NodeId(1)), None);
    assert_eq!(scene.external_slot_of(NodeId(3)), None);
    assert_eq!(scene.slot_raw(0), SCENE_NONE);

    // Re-bind then clear with all-u32::MAX remap.
    scene.set_external_slot(NodeId(1), 0);
    scene.remap_external_slots(&[u32::MAX], 0);
    assert_eq!(scene.slot_to_scene.capacity(), 0);
    assert_eq!(scene.active_ext.capacity(), 0);
}

#[test]
fn park_unpark_resting_and_pending_frames_isolation() {
    let mut scene = Scene::new();
    let keep = NodeId(1);
    let park = NodeId(2);
    let child = NodeId(3);
    let other = NodeId(4);

    mount_resting(&mut scene, 0, 1, None, Rect::new(0.0, 0.0, 50.0, 50.0));
    mount_resting(&mut scene, 1, 2, None, Rect::new(10.0, 10.0, 40.0, 20.0));
    mount_resting(&mut scene, 2, 3, Some(park), Rect::new(1.0, 2.0, 10.0, 10.0));
    mount_resting(&mut scene, 3, 4, None, Rect::new(100.0, 200.0, 300.0, 300.0));
    scene.frame_at(0.0);

    assert!(!scene.unpark_subtree(1, None));
    assert!(scene.park_subtree(1));
    assert!(!scene.park_subtree(1), "parking an already-parked root is a no-op");
    assert!(!scene.park_subtree(2), "parking a descendant of a parked root is a no-op");
    assert!(!scene.unpark_subtree(2, None), "cannot unpark a non-root descendant");
    assert!(!scene.is_parked_slot(0));
    assert!(scene.is_parked_slot(1));
    assert!(scene.is_parked_slot(2));
    assert!(!scene.is_parked_slot(3));
    assert_eq!(scene.parked_resting_count, 1);

    // Queue pending frames on parked root and child only.
    scene.set_frame_by_slot(1, Rect::new(5.0, 6.0, 40.0, 20.0), LayoutAnim::INSTANT);
    scene.set_frame_by_slot(2, Rect::new(2.0, 3.0, 10.0, 10.0), LayoutAnim::INSTANT);
    assert!(!scene.has_pending_present());
    scene.frame_at(0.1);
    assert!(scene.changed().is_empty());
    assert!(scene.paint_changed().is_empty());
    assert_eq!(scene.resting.pending_frames.len(), 2);

    // Mix unparked pending frame with parked pending frames (single unparked root + parked siblings).
    scene.set_frame_by_slot(0, Rect::new(2.0, 2.0, 50.0, 50.0), LayoutAnim::INSTANT);
    assert!(scene.has_pending_present());
    scene.frame_at(0.2);
    assert_eq!(scene.changed().len(), 1);
    assert_eq!(scene.changed()[0].node, keep);
    assert_eq!(scene.paint_changed(), &[keep]);
    assert_eq!(scene.resting.pending_frames.len(), 2);

    // Scale change must not emit parked resting subtree or drop its pending frames.
    scene.set_pixel_scale(1.5);
    scene.frame_at(0.3);
    assert!(!scene.changed().iter().any(|p| p.node == park || p.node == child));
    assert!(scene.changed().iter().any(|p| p.node == keep));
    assert!(scene.changed().iter().any(|p| p.node == other));
    assert_eq!(scene.resting.pending_frames.len(), 2);

    // Cycle guards.
    assert!(!scene.unpark_subtree(1, Some(1)));
    assert!(!scene.unpark_subtree(1, Some(2)));
    assert!(scene.is_parked_slot(1));

    // Unpark under `other` (100, 200) and verify queued pending frames flush under the new parent.
    assert!(scene.unpark_subtree(1, Some(3)));
    assert!(!scene.is_parked_slot(1));
    assert!(!scene.is_parked_slot(2));
    assert_eq!(scene.parked_resting_count, 0);
    scene.frame_at(0.4);
    assert!(scene.resting.pending_frames.is_empty());
    assert!(scene.changed().iter().any(|p| p.node == park));
    assert!(scene.changed().iter().any(|p| p.node == child));
    assert_eq!(scene.exact_rect_by_slot(1), Some(Rect::new(105.0, 206.0, 40.0, 20.0)));
    assert_eq!(scene.exact_rect_by_slot(2), Some(Rect::new(107.0, 209.0, 10.0, 10.0)));
}

#[test]
fn park_unpark_active_clocks_exiting_and_promotes_resting_parent() {
    let mut scene = Scene::new();
    let keep = NodeId(1);
    let park = NodeId(2);
    let child = NodeId(3);
    let r_grand = NodeId(4);
    let r_parent = NodeId(5);
    let exit_child = NodeId(6);

    scene.insert(keep, NodeSpec::new(Rect::new(0.0, 0.0, 50.0, 50.0)), Mount::Initial);
    scene.insert(park, NodeSpec::new(Rect::new(10.0, 20.0, 80.0, 40.0)), Mount::Initial);
    scene.insert(child, NodeSpec::new(Rect::new(5.0, 5.0, 20.0, 20.0)).parent(park), Mount::Initial);
    scene.insert(exit_child, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)).parent(park), Mount::Initial);
    scene.set_external_slot(keep, 0);
    scene.set_external_slot(park, 1);
    scene.set_external_slot(child, 2);
    scene.set_external_slot(exit_child, 5);
    mount_resting(&mut scene, 3, 4, Some(park), Rect::new(3.0, 4.0, 12.0, 12.0));
    mount_resting(&mut scene, 4, 5, None, Rect::new(50.0, 60.0, 200.0, 200.0));
    scene.frame_at(0.0);

    scene.animate(park, prop::OPACITY, 0.0, Spring::SMOOTH);
    scene.set_time_scale(child, 0.5);
    scene.animate(child, prop::OPACITY, 0.25, Spring::SMOOTH);
    scene.remove(exit_child);
    let mid_animating = scene.frame_at(0.05).animating;
    assert!(mid_animating);
    assert!(scene.exiting().contains(&exit_child));
    let frozen_opacity = scene.get_by_slot(1, prop::OPACITY).unwrap();
    assert!(frozen_opacity > 0.05 && frozen_opacity < 0.99);

    assert!(scene.park_subtree(1));
    assert_eq!(scene.parked_active_count, 1);
    assert!(scene.is_parked_slot(1));
    assert!(scene.is_parked_slot(2));
    assert!(scene.is_parked_slot(3), "resting child of parked active root reports parked");
    assert!(scene.is_parked_slot(5));
    assert!(!scene.exiting().contains(&exit_child));

    // Pending frame on resting child of parked active root is also skipped.
    scene.set_frame_by_slot(3, Rect::new(7.0, 8.0, 12.0, 12.0), LayoutAnim::INSTANT);

    let parked_ids = [park, child, r_grand, exit_child];
    let (anim_while_parked, any_parked_changed) = {
        let out = scene.frame_at(10.0);
        (out.animating, out.changed.iter().any(|p| parked_ids.contains(&p.node)))
    };
    assert!(!anim_while_parked, "frozen parked tracks must not keep animating true");
    assert!(!any_parked_changed, "parked active subtree must not emit during frame");
    assert!(scene.contains(exit_child), "parked exiting node must not retire while parked");
    assert_eq!(scene.get_by_slot(1, prop::OPACITY).unwrap().to_bits(), frozen_opacity.to_bits());
    let park_slot = scene.slot(park).unwrap();
    assert_eq!(scene.order_pos[park_slot], NONE);

    // Cycle guards against self, active child, and resting grandchild.
    assert!(!scene.unpark_subtree(1, Some(1)));
    assert!(!scene.unpark_subtree(1, Some(2)));
    assert!(!scene.unpark_subtree(1, Some(3)));

    // Unparking active root under resting parent must promote the resting parent.
    assert!(scene.is_resting_by_slot(4));
    assert!(scene.unpark_subtree(1, Some(4)));
    assert!(!scene.is_resting_by_slot(4));
    assert!(!scene.is_resting(r_parent));
    assert_eq!(scene.parked_active_count, 0);
    assert!((scene.store().node_time_scale(child) - 0.5).abs() < 1e-6);
    assert!(scene.exiting().contains(&exit_child));

    let (resumed_anim, saw_park) = {
        let out = scene.frame_at(10.01);
        (out.animating, out.changed.iter().any(|p| p.node == park))
    };
    assert!(resumed_anim);
    assert!(saw_park);
    assert!(scene.resting.pending_frames.is_empty());

    scene.frame_at(20.0);
    assert!(!scene.contains(exit_child), "unparked exiting node retires normally");
    assert!(scene.get_by_slot(1, prop::OPACITY).unwrap() < 0.01);
}

#[test]
fn unmount_materialize_promote_and_compact_with_parked_roots() {
    let mut scene = Scene::new();
    let a0 = NodeId(1);
    let a_park = NodeId(2);
    let a_exit = NodeId(3);
    let a1 = NodeId(4);
    scene.insert(a0, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.insert(a_park, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.insert(a_exit, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)).parent(a_park), Mount::Initial);
    scene.insert(a1, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.set_external_slot(a0, 0);
    scene.set_external_slot(a_park, 1);
    scene.set_external_slot(a_exit, 2);
    scene.set_external_slot(a1, 3);

    let r0 = NodeId(10);
    let r_park = NodeId(11);
    let r_park_child = NodeId(12);
    let r1 = NodeId(13);
    mount_resting(&mut scene, 10, 10, None, Rect::new(0.0, 0.0, 10.0, 10.0));
    mount_resting(&mut scene, 11, 11, None, Rect::new(0.0, 0.0, 10.0, 10.0));
    mount_resting(&mut scene, 12, 12, Some(r_park), Rect::new(1.0, 1.0, 5.0, 5.0));
    mount_resting(&mut scene, 13, 13, None, Rect::new(0.0, 0.0, 10.0, 10.0));
    scene.frame_at(0.0);

    scene.animate(a_park, prop::OPACITY, 0.5, Spring::SMOOTH);
    scene.remove(a_exit);
    assert!(scene.park_subtree(1));
    assert!(scene.park_subtree(11));
    let (ah, at) = (scene.root_head, scene.root_tail);
    let (rh, rt) = (scene.resting.root_head, scene.resting.root_tail);
    assert_ne!(ah, NONE);
    assert_ne!(at, NONE);
    assert_ne!(rh, NONE);
    assert_ne!(rt, NONE);

    // Unmounting parked roots must not overwrite active/resting root_head or root_tail.
    scene.unmount(a_park);
    scene.unmount(r_park);
    assert_eq!((scene.root_head, scene.root_tail), (ah, at));
    assert_eq!((scene.resting.root_head, scene.resting.root_tail), (rh, rt));
    assert_eq!(scene.parked_active_count, 0);
    assert_eq!(scene.parked_resting_count, 0);
    assert!(scene.parked_exiting.is_empty());
    assert!(scene.parked_clocks.is_empty());
    assert!(!scene.contains(a_exit));
    assert!(!scene.contains(r_park_child));
    assert_eq!(scene.slot_raw(1), SCENE_NONE);
    assert_eq!(scene.slot_raw(11), SCENE_NONE);
    assert_eq!(scene.slot_raw(12), SCENE_NONE);

    // Promoting inside a parked resting subtree transfers FLAG_PARKED without linking into roots.
    let rp2 = NodeId(20);
    let rp2_c = NodeId(21);
    mount_resting(&mut scene, 20, 20, None, Rect::new(0.0, 0.0, 20.0, 20.0));
    mount_resting(&mut scene, 21, 21, Some(rp2), Rect::new(2.0, 2.0, 8.0, 8.0));
    scene.frame_at(0.1);
    assert!(scene.park_subtree(20));
    let (ah2, at2) = (scene.root_head, scene.root_tail);
    scene.animate(rp2_c, prop::OPACITY, 0.4, Spring::SMOOTH);
    assert!(!scene.is_resting_by_slot(20));
    assert!(!scene.is_resting_by_slot(21));
    assert!(scene.is_parked_slot(20));
    assert!(scene.is_parked_slot(21));
    assert_eq!(scene.parked_resting_count, 0);
    assert_eq!(scene.parked_active_count, 1);
    assert_eq!((scene.root_head, scene.root_tail), (ah2, at2));
    assert_eq!(scene.slot_raw(20), scene.slot_of(rp2).unwrap());

    // Compaction while both active and resting parked roots exist.
    let rp3 = NodeId(30);
    let rp3_c = NodeId(31);
    mount_resting(&mut scene, 30, 30, None, Rect::new(0.0, 0.0, 15.0, 15.0));
    mount_resting(&mut scene, 31, 31, Some(rp3), Rect::new(1.0, 1.0, 5.0, 5.0));
    scene.frame_at(0.2);
    assert!(scene.park_subtree(30));
    scene.set_frame_by_slot(31, Rect::new(4.0, 5.0, 5.0, 5.0), LayoutAnim::INSTANT);
    for k in 0..150u64 {
        scene.insert(NodeId(500 + k), NodeSpec::new(Rect::new(0.0, 0.0, 4.0, 4.0)), Mount::Initial);
        scene.insert_lazy_resting(
            NodeId(700 + k),
            None,
            None,
            Rect::new(0.0, 0.0, 4.0, 4.0),
            1.0,
            Corners::ZERO,
            Color::TRANSPARENT,
            None,
            false,
            0.0,
        );
    }
    for k in 0..150u64 {
        scene.unmount(NodeId(500 + k));
        scene.unmount(NodeId(700 + k));
    }
    scene.shrink_to_live();
    assert!(scene.is_parked_slot(20));
    assert!(scene.is_parked_slot(30));
    assert_eq!(scene.slot_raw(20), scene.slot_of(rp2).unwrap());
    assert_eq!(scene.slot_raw(30), scene.slot_of(rp3).unwrap());
    assert_eq!(scene.slot_raw(31), scene.slot_of(rp3_c).unwrap());
    assert_eq!(scene.parked_active_count, 1);
    assert_eq!(scene.parked_resting_count, 1);

    // `set_trace(Some(_))` (`materialize_all_resting`) drains parked resting roots cleanly.
    let (trace, _buf) = MotionTrace::in_memory(&TraceHeader {
        launch: "external-slot-test".to_owned(),
        width: 400.0,
        height: 300.0,
        hz: 120.0,
        scale: 1.0,
    });
    scene.set_trace(Some(trace));
    assert_eq!(scene.resting_len(), 0);
    assert_eq!(scene.parked_resting_count, 0);
    assert_eq!(scene.parked_active_count, 2);
    assert!(scene.is_parked_slot(30));
    assert!(scene.is_parked_slot(31));
    assert!(scene.unpark_subtree(30, None));
    scene.frame_at(0.3);
    assert!(scene.changed().iter().any(|p| p.node == rp3));
    assert!(scene.changed().iter().any(|p| p.node == rp3_c));
    assert_eq!(scene.exact_rect_by_slot(31), Some(Rect::new(4.0, 5.0, 5.0, 5.0)));
    assert!(scene.contains(r0) && scene.contains(r1));
}

#[test]
fn by_slot_methods_match_node_id_methods() {
    let mut scene = Scene::new();
    let a0 = NodeId(1);
    let a1 = NodeId(2);
    let r1 = NodeId(3);
    let r0 = NodeId(4);
    let r2 = NodeId(5);
    let missing = NodeId(999);

    scene.insert(a0, NodeSpec::new(Rect::new(10.0, 20.0, 200.0, 100.0)).radius(4.0), Mount::Initial);
    scene.insert(a1, NodeSpec::new(Rect::new(5.0, 6.0, 40.0, 30.0)).parent(a0), Mount::Initial);
    scene.set_external_slot(a0, 0);
    scene.set_external_slot(a1, 1);
    mount_resting(&mut scene, 2, 3, Some(a0), Rect::new(12.0, 14.0, 25.0, 25.0));
    mount_resting(&mut scene, 3, 4, None, Rect::new(50.0, 60.0, 100.0, 80.0));
    scene.insert_lazy_resting_with_slot(4, r2, Some(r0), None, Rect::new(7.0, 8.0, 16.0, 16.0), 1.0, Corners::ZERO, Color::TRANSPARENT, Some(Transition::scale(0.5)), false, 0.0);

    let check_all = |scene: &Scene, phase_label: &str| {
        let cases: [(NodeId, ExternalSlot, Option<NodeId>, [f64; 2], u32, bool); 7] = [
            (a0, 0, None, [0.0, 0.0], 0, false),
            (a1, 1, Some(a0), [10.0, 20.0], 0, false),
            (r1, 2, Some(a0), [10.0, 20.0], 0, false),
            (r0, 3, None, [0.0, 0.0], 0, false),
            (r2, 4, Some(r0), [50.0, 60.0], 0, false),
            (missing, 77, None, [0.0, 0.0], 0, false),
            (missing, SCENE_NONE, None, [0.0, 0.0], 0, false),
        ];
        for (id, slot, pid, porig, pintent, pmov) in cases {
            let tag = format!("{phase_label} id={id:?} slot={slot}");
            assert_eq!(scene.contains_by_slot(slot), scene.contains(id), "{tag}: contains");
            assert_eq!(scene.phase_by_slot(slot), scene.phase(id), "{tag}: phase");
            assert_eq!(scene.is_resting_by_slot(slot), scene.is_resting(id), "{tag}: is_resting");
            assert_eq!(scene.is_presented_by_slot(slot), scene.is_presented(id), "{tag}: is_presented");
            assert_eq!(scene.presented_by_slot(slot), scene.presented(id), "{tag}: presented");
            assert_eq!(scene.exact_rect_by_slot(slot), scene.exact_rect(id), "{tag}: exact_rect");
            assert_eq!(scene.rest_by_slot(slot), scene.rest(id), "{tag}: rest");
            assert_eq!(scene.exact_x_f64_by_slot(slot), scene.exact_x_f64(id), "{tag}: exact_x_f64");
            assert_eq!(scene.exact_y_f64_by_slot(slot), scene.exact_y_f64(id), "{tag}: exact_y_f64");
            assert_eq!(scene.get_by_slot(slot, prop::OPACITY), scene.get(id, prop::OPACITY), "{tag}: opacity");
            assert_eq!(scene.get_by_slot(slot, prop::FRAME), scene.get(id, prop::FRAME), "{tag}: frame");
            assert_eq!(scene.get_by_slot(slot, prop::RADIUS), scene.get(id, prop::RADIUS), "{tag}: radius");
            assert_eq!(
                scene.is_resting_at_by_slot(slot, Rect::new(50.0, 60.0, 100.0, 80.0)),
                scene.is_resting_at(id, Rect::new(50.0, 60.0, 100.0, 80.0)),
                "{tag}: is_resting_at",
            );
            assert_eq!(scene.is_pose_settled_by_slot(slot), scene.is_pose_settled(id), "{tag}: is_pose_settled");
            assert_eq!(
                scene.presented_with_parent_origin_by_slot(slot, pid, porig, pintent),
                scene.presented_with_parent_origin(id, pid, porig, pintent),
                "{tag}: presented_with_parent_origin",
            );
            assert_eq!(
                scene.offscreen_rect_with_parent_origin_by_slot(slot, pid, porig, pintent),
                scene.offscreen_rect_with_parent_origin(id, pid, porig, pintent),
                "{tag}: offscreen_rect_with_parent_origin",
            );
            assert_rigid_eq(
                scene.rigid_child_pose_with_parent_origin_by_slot(slot, pid, porig, pintent, pmov),
                scene.rigid_child_pose_with_parent_origin(id, pid, porig, pintent, pmov),
                &tag,
            );
            assert_eq!(
                scene.presented_stationary_top_down_by_slot(slot, pid, porig),
                scene.presented_stationary_top_down(id, pid, porig),
                "{tag}: presented_stationary_top_down",
            );
        }
    };

    check_all(&scene, "before-frame");
    scene.frame_at(0.0);
    check_all(&scene, "after-frame");

    // Mutate via _by_slot (active animated frame, resting instant frame, resting land_frame, transition).
    scene.set_frame_by_slot(1, Rect::new(15.0, 16.0, 40.0, 30.0), Spring::SMOOTH);
    scene.set_frame_by_slot(3, Rect::new(55.0, 65.0, 100.0, 80.0), LayoutAnim::INSTANT);
    scene.land_frame_by_slot(2, Rect::new(20.0, 22.0, 25.0, 25.0));
    scene.set_transition_by_slot(4, Transition::blur(4.0));
    // Absent and sentinel mutations are safe no-ops.
    scene.set_frame_by_slot(SCENE_NONE, Rect::new(1.0, 1.0, 1.0, 1.0), LayoutAnim::INSTANT);
    scene.land_frame_by_slot(88, Rect::new(1.0, 1.0, 1.0, 1.0));
    scene.set_transition_by_slot(SCENE_NONE, Transition::opacity());

    assert!(scene.presence_scales(r2));
    assert!(!scene.is_resting_by_slot(4), "changing insertion fx promotes resting node");
    assert_eq!(scene.slot_raw(4), scene.slot_of(r2).unwrap());

    scene.frame_at(0.05);
    assert!(scene.rest_by_slot(1).is_some());
    assert_eq!(scene.rest_by_slot(1), scene.rest(a1));
    assert_eq!(scene.exact_rect_by_slot(3), Some(Rect::new(55.0, 65.0, 100.0, 80.0)));
    assert_eq!(scene.exact_rect_by_slot(2), Some(Rect::new(30.0, 42.0, 25.0, 25.0)));
    check_all(&scene, "mid-motion");
}

#[test]
fn insert_presented_resting_with_slot_is_presented_without_bumping_gens() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.5);
    scene.frame_at(0.0);
    let pg0 = scene.presence_gen();
    let mg0 = scene.mutation_gen();
    let pres_gen0 = scene.present_gen();

    let r0 = NodeId(10);
    let r1 = NodeId(11);
    let f0 = Rect::new(10.0, 20.0, 200.0, 100.0);
    let f1 = Rect::new(5.5, 12.25, 80.0, 30.0);

    let raw0 = scene.insert_presented_resting_with_slot(
        0,
        r0,
        None,
        None,
        f0,
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    let raw1 = scene.insert_presented_resting_with_slot(
        3,
        r1,
        Some(r0),
        Some(raw0),
        f1,
        0.75,
        Corners::all(4.0),
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );

    assert_ne!(raw0, SCENE_NONE);
    assert_ne!(raw1, SCENE_NONE);
    assert_eq!(scene.slot_raw(0), raw0);
    assert_eq!(scene.slot_raw(3), raw1);
    assert_eq!(scene.presence_gen(), pg0, "must not bump presence_gen");
    assert_eq!(scene.mutation_gen(), mg0, "must not bump mutation_gen");
    assert_eq!(scene.materialized_len(), 0);
    assert_eq!(scene.resting_len(), 2);
    assert!(!scene.has_pending_present(), "must not mark has_unpresented or queue pending_frames");
    assert!(scene.is_presented_by_slot(0));
    assert!(scene.is_presented_by_slot(3));
    assert_eq!(scene.exact_rect_by_slot(0), Some(f0));
    assert_eq!(scene.exact_rect_by_slot(3), Some(Rect::new(15.5, 32.25, 80.0, 30.0)));
    assert_eq!(scene.presented_by_slot(3).unwrap().opacity, 0.75);
    assert_eq!(scene.presented_by_slot(3).unwrap().radius, Corners::all(4.0));
    assert_eq!(scene.presented_by_slot(3).unwrap().parent, Some(r0));

    // Idempotent re-insert returns existing handle without bumping gens.
    let raw1_again = scene.insert_presented_resting_with_slot(
        3,
        r1,
        Some(r0),
        Some(raw0),
        Rect::new(99.0, 99.0, 1.0, 1.0),
        0.1,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    assert_eq!(raw1_again, raw1);
    assert_eq!(scene.presence_gen(), pg0);
    assert_eq!(scene.exact_rect_by_slot(3), Some(Rect::new(15.5, 32.25, 80.0, 30.0)));

    // Immediate animated set_frame starts smoothly from seeded presented pose (not an unpresented snap).
    scene.set_frame_by_slot(3, Rect::new(105.5, 12.25, 80.0, 30.0), Spring::SMOOTH);
    scene.frame_at(1.0 / 60.0);
    assert_ne!(scene.present_gen(), pres_gen0);
    let mid = scene.exact_rect_by_slot(3).unwrap();
    assert!(mid.x > 15.5 && mid.x < 115.5, "expected smooth spring from 15.5 toward 115.5, got {}", mid.x);
    assert_eq!(scene.slot_raw(0), scene.slot_of(r0).unwrap());
    assert_eq!(scene.slot_raw(3), scene.slot_of(r1).unwrap());

    // AncestorPose reflects moving active parent vs stationary resting sibling.
    let ap0 = scene.ancestor_pose_by_slot(0).unwrap();
    assert!(ap0.is_active);
    assert_eq!(ap0.origin, [10.0, 20.0]);
    assert!(ap0.settled_stationary);
    let ap1 = scene.ancestor_pose_by_slot(3).unwrap();
    assert!(ap1.is_active);
    assert!(ap1.anc_moving);
    assert!(!ap1.settled_stationary);
}

#[test]
fn insert_implicit_resting_unpresented_and_empty_present_gen() {
    let mut scene = Scene::new();
    let g0 = scene.present_gen();
    scene.present();
    let g1 = scene.present_gen();
    assert_ne!(g0, g1, "empty present() must advance present_gen");
    scene.frame_at(0.0);
    let g2 = scene.present_gen();
    assert_ne!(g1, g2, "empty frame() must advance present_gen");

    let pg = scene.presence_gen();
    let id = NodeId(42);
    let raw = scene.insert_implicit_resting(
        Some(1),
        false,
        id,
        None,
        None,
        Rect::new(0.0, 0.0, 50.0, 20.0),
        1.0,
        Corners::ZERO,
        Color::TRANSPARENT,
        None,
        false,
        0.0,
    );
    assert_eq!(scene.slot_raw(1), raw);
    assert_eq!(scene.presence_gen(), pg);
    assert!(!scene.is_presented_by_slot(1));
    assert!(scene.ancestor_pose_by_slot(1).is_none());
    scene.present();
    assert!(scene.is_presented_by_slot(1));
    assert!(scene.ancestor_pose_by_slot(1).is_some());
}

#[test]
fn unpark_resting_under_unpresented_parent_presents_together() {
    // 1. Active ancestor dirty + newly mounted resting holder (repro from #11935).
    let mut scene = Scene::new();
    let (list, row, inside, holder) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    scene.insert(list, NodeSpec::new(Rect::new(0.0, 0.0, 200.0, 400.0)), Mount::Initial);
    mount_resting(&mut scene, 0, row.0, Some(list), Rect::new(0.0, 0.0, 200.0, 20.0));
    mount_resting(&mut scene, 1, inside.0, Some(row), Rect::new(4.0, 2.0, 50.0, 16.0));
    scene.frame_at(0.0);
    assert!(scene.park_subtree(0));
    scene.frame_at(0.1);

    mount_resting(&mut scene, 2, holder.0, Some(list), Rect::new(0.0, 100.0, 200.0, 40.0));
    assert!(scene.unpark_subtree(0, Some(2)));
    assert!(!scene.is_presented_by_slot(0));
    assert!(!scene.is_presented_by_slot(1));
    assert!(scene.resting.pending_frames.is_empty());
    scene.set_frame(list, Rect::new(0.0, 10.0, 200.0, 400.0), LayoutAnim::INSTANT);
    scene.frame_at(0.2);

    assert_eq!(scene.exact_rect_by_slot(0), Some(Rect::new(0.0, 110.0, 200.0, 20.0)));
    assert_eq!(scene.exact_rect_by_slot(1), Some(Rect::new(4.0, 112.0, 50.0, 16.0)));
    assert!(scene.frame_at(0.3).changed.is_empty(), "nothing is left for the next frame");

    // 2. Queued pending frames while parked + resting ancestor pending (drain_resting_batches)
    //    and follow-up instant set_frame before the frame lands.
    let mut scene = Scene::new();
    let (grand, row, inside, holder) = (NodeId(10), NodeId(11), NodeId(12), NodeId(13));
    mount_resting(&mut scene, 0, grand.0, None, Rect::new(0.0, 0.0, 300.0, 300.0));
    mount_resting(&mut scene, 1, row.0, Some(grand), Rect::new(0.0, 0.0, 100.0, 20.0));
    mount_resting(&mut scene, 2, inside.0, Some(row), Rect::new(2.0, 3.0, 40.0, 10.0));
    scene.frame_at(0.0);
    assert!(scene.park_subtree(1));
    scene.set_frame_by_slot(1, Rect::new(5.0, 6.0, 100.0, 20.0), LayoutAnim::INSTANT);
    scene.set_frame_by_slot(2, Rect::new(7.0, 8.0, 40.0, 10.0), LayoutAnim::INSTANT);
    scene.frame_at(0.1);
    assert_eq!(scene.resting.pending_frames.len(), 2);

    mount_resting(&mut scene, 3, holder.0, Some(grand), Rect::new(10.0, 20.0, 200.0, 50.0));
    assert!(scene.unpark_subtree(1, Some(3)));
    assert!(scene.resting.pending_frames.is_empty());
    scene.set_frame_by_slot(2, Rect::new(9.0, 10.0, 40.0, 10.0), LayoutAnim::INSTANT);
    assert!(scene.resting.pending_frames.is_empty());
    scene.set_frame_by_slot(0, Rect::new(100.0, 200.0, 300.0, 300.0), LayoutAnim::INSTANT);
    scene.frame_at(0.2);

    assert_eq!(scene.exact_rect_by_slot(1), Some(Rect::new(115.0, 226.0, 100.0, 20.0)));
    assert_eq!(scene.exact_rect_by_slot(2), Some(Rect::new(124.0, 236.0, 40.0, 10.0)));
    assert!(scene.resting.pending_frames.is_empty());
    assert!(scene.frame_at(0.3).changed.is_empty());

    // 3. Unpresented active parent + nested resting child with pending frame.
    let mut scene = Scene::new();
    let (row, inside, active_holder) = (NodeId(20), NodeId(21), NodeId(22));
    mount_resting(&mut scene, 0, row.0, None, Rect::new(0.0, 0.0, 80.0, 20.0));
    mount_resting(&mut scene, 1, inside.0, Some(row), Rect::new(3.0, 4.0, 20.0, 10.0));
    scene.frame_at(0.0);
    assert!(scene.park_subtree(0));
    scene.set_frame_by_slot(1, Rect::new(6.0, 8.0, 20.0, 10.0), LayoutAnim::INSTANT);
    scene.frame_at(0.1);

    scene.insert(active_holder, NodeSpec::new(Rect::new(50.0, 60.0, 150.0, 100.0)), Mount::Initial);
    scene.set_external_slot(active_holder, 2);
    assert!(scene.unpark_subtree(0, Some(2)));
    assert!(!scene.is_presented_by_slot(0));
    assert!(!scene.is_presented_by_slot(1));
    assert!(scene.resting.pending_frames.is_empty());
    scene.frame_at(0.2);

    assert_eq!(scene.exact_rect_by_slot(0), Some(Rect::new(50.0, 60.0, 80.0, 20.0)));
    assert_eq!(scene.exact_rect_by_slot(1), Some(Rect::new(56.0, 68.0, 20.0, 10.0)));
    assert!(scene.frame_at(0.3).changed.is_empty());
}
