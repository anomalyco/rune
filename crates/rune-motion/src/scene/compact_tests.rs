use crate::{Anim, LayoutAnim, Mount, NodeId, NodeSpec, Rect, Scene, Spring, prop};

#[test]
fn shrink_to_live_compacts_unmounted_nodes_and_tracks_preserving_live_state() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 900.0, 700.0)), Mount::Initial);
    let kept = [NodeId(2), NodeId(3), NodeId(4)];
    for (i, &id) in kept.iter().enumerate() {
        scene.insert(id, NodeSpec::new(Rect::new(10.0, i as f32 * 30.0, 200.0, 24.0)).parent(root), Mount::Initial);
    }
    for i in 0..2000u64 {
        let id = NodeId(100 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 20.0, 800.0, 18.0)).parent(root), Mount::Initial);
        scene.set(id, prop::OPACITY, 0.9);
    }
    scene.frame_at(0.0);
    assert_eq!(scene.len(), 2004);
    assert!(scene.nodes.capacity() >= 2004);

    // Unmount all 2000 temporary nodes and settle.
    for i in 0..2000u64 {
        scene.remove(NodeId(100 + i));
    }
    scene.frame_at(1.0);
    assert_eq!(scene.len(), 4);
    let before: Vec<_> = std::iter::once(root)
        .chain(kept)
        .map(|id| (id, scene.world(id), scene.presented(id)))
        .collect();

    scene.shrink_to_live();
    assert!(scene.nodes.capacity() <= 64, "nodes capacity shrank: {}", scene.nodes.capacity());
    assert!(scene.rests.capacity() <= 64, "rests capacity shrank: {}", scene.rests.capacity());
    assert!(scene.free.is_empty());
    assert_eq!(scene.len(), 4);

    // Live nodes keep identical geometry, presented state, and accept new animations cleanly.
    for (id, w, p) in before {
        assert_eq!(scene.world(id), w);
        assert_eq!(scene.presented(id), p);
    }
    scene.set_frame(kept[0], Rect::new(20.0, 40.0, 220.0, 28.0), LayoutAnim::new(Anim::from(Spring::snappy(0.25, 0.0))));
    let out = scene.frame_at(1.016);
    assert!(out.animating, "compacted live node still animates cleanly");

    // Calling shrink_to_live while animating does not drop active motion.
    scene.shrink_to_live();
    assert!(scene.store.is_animating_any());
}

#[test]
fn scene_estimated_bytes_tracks_growth_and_shrink_to_live() {
    let mut scene = Scene::new();
    let empty_bytes = scene.estimated_bytes();
    let root = NodeId(1);
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 900.0, 700.0)), Mount::Initial);
    for i in 0..1000u64 {
        let id = NodeId(10 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 20.0, 400.0, 18.0)).parent(root), Mount::Initial);
        scene.set(id, prop::OPACITY, 0.8);
    }
    scene.frame_at(0.0);
    let peak_scene = scene.estimated_bytes();
    let peak_store = scene.store().estimated_bytes();
    assert!(peak_scene > empty_bytes + 1000 * std::mem::size_of::<crate::scene::Node>(), "peak scene bytes: {peak_scene}");
    assert!(peak_store > 0, "store bytes must be positive with active tracks");
    assert!(peak_scene > peak_store, "scene bytes include both node tables and store");

    for i in 0..1000u64 {
        scene.remove(NodeId(10 + i));
    }
    scene.frame_at(1.0);
    scene.shrink_to_live();
    let rested_scene = scene.estimated_bytes();
    let rested_store = scene.store().estimated_bytes();
    assert!(rested_scene < peak_scene / 4, "shrink_to_live must drop scene bytes: {rested_scene} vs {peak_scene}");
    assert!(rested_store < peak_store / 4, "shrink_to_live must drop store bytes: {rested_store} vs {peak_store}");
}

#[test]
fn node_and_track_id_packing_size_locks() {
    assert_eq!(std::mem::size_of::<crate::TrackId>(), 8);
    assert_eq!(std::mem::size_of::<Option<crate::TrackId>>(), 8);
    assert_eq!(std::mem::size_of::<[Option<crate::TrackId>; crate::prop::BUILTIN_COUNT]>(), 96);
    #[cfg(target_pointer_width = "64")]
    assert!(
        std::mem::size_of::<crate::scene::Node>() <= 488,
        "packed scene::Node exceeded 488 B ceiling: {}",
        std::mem::size_of::<crate::scene::Node>()
    );
}

#[test]
fn track_id_generation_starts_at_one_and_wraps_nonzero() {
    use core::num::NonZeroU32;
    use crate::{AnimationStore, Prop, PropClass};

    const X: Prop<f32> = Prop::custom(64, PropClass::Spatial);
    let mut store = AnimationStore::new();
    let id1 = store.set(NodeId(1), X, 10.0);
    assert_eq!(id1.generation_raw(), 1, "first TrackId generation starts at 1");
    assert!(store.contains(id1));

    // Force generation to u32::MAX, free the slot, and reuse it: must wrap to 1 (never 0).
    store.set_track_generation_for_test(id1, NonZeroU32::MAX);
    let max_id = store.track_id(NodeId(1), X).expect("track alive");
    assert_eq!(max_id.generation_raw(), u32::MAX);
    store.remove(NodeId(1), X);
    assert!(!store.contains(max_id));

    let wrapped = store.set(NodeId(2), X, 20.0);
    assert_eq!(wrapped.index_usize(), max_id.index_usize(), "reuses freed slot");
    assert_eq!(wrapped.generation_raw(), 1, "u32::MAX generation wraps cleanly to 1");
    assert!(store.contains(wrapped));
    assert!(!store.contains(max_id), "stale u32::MAX handle stays invalid after wrap");
}

#[test]
fn transition_interning_deduplicates_compacts_and_handles_overflow() {
    use crate::Transition;

    let mut scene = Scene::new();
    let t_a = Transition::opacity();
    let t_b = Transition::scale(0.95);
    for i in 0..500u64 {
        let t = if i % 2 == 0 { t_a } else { t_b };
        scene.insert(NodeId(i), NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 20.0)).transition(t), Mount::Initial);
    }
    assert_eq!(scene.transitions.len(), 2, "500 nodes sharing 2 transitions intern to 2 table entries");
    assert_eq!(scene.transitions.overflow_len(), 0);

    // Updating a node's transition updates its interned handle cleanly; re-setting the same
    // transition hits the O(1) identity fast path.
    let t_c = Transition::blur(2.0);
    scene.set_transition(NodeId(0), t_c);
    assert_eq!(scene.transitions.len(), 3);
    let slot0 = scene.slot(NodeId(0)).expect("node 0 live");
    assert_eq!(scene.node_transition(slot0), t_c);
    scene.set_transition(NodeId(0), t_c);
    assert_eq!(scene.transitions.len(), 3);

    // Exercise > 65,535 distinct transitions overflow fallback and compaction back into u16 slots.
    let mut table = crate::scene::intern::TransitionTable::new();
    let mut overflow_node = NodeId(0);
    let mut overflow_transition = Transition::opacity();
    let mut overflow_tid = crate::scene::intern::TransitionId::OVERFLOW;
    for i in 0..=(u16::MAX as u32 + 1) {
        let t = Transition::offset(i as f32, 0.0);
        let nid = NodeId(10_000 + u64::from(i));
        let tid = table.intern(nid, t);
        assert_eq!(table.get(tid, nid), t);
        if i == u16::MAX as u32 {
            overflow_node = nid;
            overflow_transition = t;
            overflow_tid = tid;
        }
    }
    assert_eq!(table.len(), u16::MAX as usize);
    assert_eq!(overflow_tid, crate::scene::intern::TransitionId::OVERFLOW);
    assert_eq!(table.overflow_len(), 2);
    assert_eq!(table.get(overflow_tid, overflow_node), overflow_transition);

    // Releasing another entry marks the table dirty; compacting around one live overflow node
    // reclaims all dead entries and promotes it back into the u16 table.
    let second_overflow_node = NodeId(10_000 + u64::from(u16::MAX) + 1);
    table.release(crate::scene::intern::TransitionId::OVERFLOW, second_overflow_node);
    assert_eq!(table.overflow_len(), 1);
    let mut compact_scene = Scene::new();
    compact_scene.insert(overflow_node, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    compact_scene.transitions = table;
    compact_scene.nodes[0].transition = overflow_tid;
    compact_scene.transitions.compact(&mut compact_scene.nodes);
    assert_eq!(compact_scene.transitions.len(), 1);
    assert_eq!(compact_scene.transitions.overflow_len(), 0);
    assert_ne!(compact_scene.nodes[0].transition, crate::scene::intern::TransitionId::OVERFLOW);
    assert_eq!(compact_scene.node_transition(0), overflow_transition);
}

#[test]
fn sparse_path_lifecycle_allocates_only_while_travelling_and_clears_on_exit() {
    let mut scene = Scene::new();
    let a = NodeId(1);
    let b = NodeId(2);
    let c = NodeId(3);
    scene.insert(a, NodeSpec::new(Rect::new(0.0, 0.0, 100.0, 40.0)), Mount::Initial);
    scene.insert(b, NodeSpec::new(Rect::new(120.0, 0.0, 100.0, 40.0)), Mount::Initial);
    scene.insert(c, NodeSpec::new(Rect::new(240.0, 0.0, 100.0, 40.0)), Mount::Initial);
    scene.frame_at(0.0);
    assert!(scene.paths.is_empty(), "idle scene keeps sparse path map empty");

    // Start a screen-space path on `a` and a matched handover `b -> c`.
    scene.set_frame(a, Rect::new(40.0, 60.0, 100.0, 40.0), LayoutAnim::new(Spring::snappy(0.25, 0.0)).screen());
    scene.match_geometry(b, c, LayoutAnim::new(Spring::snappy(0.25, 0.0)));
    assert_eq!(scene.paths.len(), 2);
    assert!(scene.path_end(a).is_some());
    assert!(scene.path_end(c).is_some());

    // Land `a` explicitly and unmount `c` mid-flight: both sparse paths clear immediately.
    scene.land_path(a);
    assert_eq!(scene.paths.len(), 1);
    assert!(scene.path_end(a).is_none());

    scene.unmount(c);
    assert!(scene.paths.is_empty(), "unmounting a travelling node clears its sparse path");
    scene.frame_at(0.1);
    scene.shrink_to_live();
    assert_eq!(scene.paths.capacity(), 0, "empty sparse path map frees capacity on shrink_to_live");
}

#[test]
fn shrink_to_live_is_loop_safe_while_animating_and_remaps_moved_slots_and_paths() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    let loop_node = NodeId(2);
    let traveller = NodeId(3);
    let dirty_node = NodeId(4);

    // Place dead holes BEFORE and BETWEEN surviving nodes so compaction physically relocates
    // live slots, dirty_slots, order, travelling, and sparse path keys.
    for i in 0..500u64 {
        scene.insert(NodeId(1000 + i), NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)), Mount::Initial);
    }
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 900.0, 700.0)), Mount::Initial);
    for i in 500..1000u64 {
        scene.insert(NodeId(1000 + i), NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)).parent(root), Mount::Initial);
    }
    scene.insert(loop_node, NodeSpec::new(Rect::new(10.0, 10.0, 120.0, 24.0)).parent(root), Mount::Initial);
    for i in 1000..1500u64 {
        scene.insert(NodeId(1000 + i), NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)).parent(root), Mount::Initial);
    }
    scene.insert(traveller, NodeSpec::new(Rect::new(10.0, 50.0, 120.0, 24.0)).parent(root), Mount::Initial);
    scene.insert(dirty_node, NodeSpec::new(Rect::new(10.0, 90.0, 120.0, 24.0)).parent(root), Mount::Initial);

    scene.frame_at(0.0);
    assert!(scene.nodes.capacity() >= 1504);
    assert!(scene.out.capacity() >= 1504);

    let root_slot_before = scene.slot(root).unwrap();
    let loop_slot_before = scene.slot(loop_node).unwrap();
    let traveller_slot_before = scene.slot(traveller).unwrap();
    let dirty_slot_before = scene.slot(dirty_node).unwrap();
    assert!(root_slot_before >= 500);
    assert!(loop_slot_before >= 1001);
    assert!(traveller_slot_before >= 1502);

    // Unmount all 1500 temporary nodes and run one frame so `out`/`paint_changed` shrink to live.
    for i in 0..1500u64 {
        scene.unmount(NodeId(1000 + i));
    }
    scene.frame_at(0.1);
    assert_eq!(scene.len(), 4);

    // Start continuous animation on `loop_node` and an active screen path on `traveller`.
    scene.animate(loop_node, prop::OPACITY, 0.25, Spring::new(0.6, 0.0));
    scene.set_frame(traveller, Rect::new(220.0, 180.0, 140.0, 32.0), LayoutAnim::new(Spring::new(0.5, 0.0)).screen());
    let mid = scene.frame_at(0.15);
    assert!(mid.animating);
    assert!(scene.store.is_animating_any());

    // Queue a pending dirty change on `dirty_node` right before compacting to verify `dirty_slots` remapping.
    scene.set(dirty_node, prop::OPACITY, 0.5);

    let gen_before = scene.mutation_gen();
    let track_before = scene.store.track_id(loop_node, prop::OPACITY).expect("active opacity track");

    // Loop-safe shrink runs while animating: dead node slots & transient scratch trim cleanly.
    scene.shrink_to_live();
    assert_eq!(scene.mutation_gen(), gen_before, "compaction must not bump mutation_gen");
    assert!(scene.slot(root).unwrap() < root_slot_before, "root slot physically compacted downward");
    assert!(scene.slot(loop_node).unwrap() < loop_slot_before, "loop_node slot physically compacted downward");
    assert!(scene.slot(traveller).unwrap() < traveller_slot_before, "traveller slot physically compacted downward");
    assert!(scene.slot(dirty_node).unwrap() < dirty_slot_before, "dirty_node slot physically compacted downward");
    assert!(scene.nodes.capacity() <= 64, "dead slots compacted during active loop: {}", scene.nodes.capacity());
    assert!(scene.rests.capacity() <= 64, "rests compacted during active loop: {}", scene.rests.capacity());
    assert!(scene.out.capacity() <= 64, "out scratch trimmed during active loop: {}", scene.out.capacity());
    assert!(scene.paint_changed.capacity() <= 64, "paint_changed trimmed during active loop: {}", scene.paint_changed.capacity());
    assert!(scene.free.is_empty());
    assert!(scene.store.is_animating_any(), "active loop animation stays alive");
    assert!(scene.store.contains(track_before), "active TrackId remains valid across slot compaction");
    assert_eq!(scene.paths.len(), 1, "active screen path remapped across slot compaction");
    assert!(scene.path_end(traveller).is_some());

    // `order` stays valid immediately after active compaction for `sampling_error`.
    let (samples, err) = scene.sampling_error();
    assert_eq!(samples, 4 * 4, "all 4 live nodes stay present in order immediately after compaction");
    assert!(err < 1.0, "sampling error stays tiny after compaction: {err}");

    // Idempotent second call while still animating.
    let bytes_after_first = scene.estimated_bytes();
    scene.shrink_to_live();
    assert_eq!(scene.estimated_bytes(), bytes_after_first);

    // Active animations, remapped dirty_slots, and relocated screen travel finish cleanly.
    let settled = scene.frame_at(4.0);
    assert!(!settled.animating);
    assert!((scene.presented(loop_node).unwrap().opacity - 0.25).abs() < 1e-3);
    assert!((scene.presented(dirty_node).unwrap().opacity - 0.5).abs() < 1e-3);
    assert_eq!(scene.presented(traveller).unwrap().rect, Rect::new(220.0, 180.0, 140.0, 32.0));
    assert!(scene.paths.is_empty());
}
