use crate::scene::storage::{HOT_TRACK_COUNT, LastPose, PresenceSlot, cold_track_key};
use crate::{
    Anim, AnimExt, Color, Corners, Edge, LayoutAnim, Mount, NodeId, NodeSpec, Phase, Presented,
    Rect, Scene, Sides, Spring, Transition, Vec2, prop,
};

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
        scene.seed_track(id, prop::OPACITY, 0.9);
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
        scene.seed_track(id, prop::OPACITY, 0.8);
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
    assert_eq!(scene.len(), 1, "all 1000 exiting children retired");
    assert_eq!(scene.changed().len(), 1000, "final exit frame emitted 1000 changed snapshots");
    assert_eq!(scene.paint_changed().len(), 1000, "final exit frame emitted 1000 paint_changed IDs");
    let unread_changed = scene.changed().to_vec();
    let unread_paint = scene.paint_changed().to_vec();

    // First trim keeps unread outputs intact while compacting dead node and store storage.
    scene.shrink_to_live();
    assert_eq!(scene.changed(), unread_changed.as_slice(), "first shrink_to_live preserves unread changed()");
    assert_eq!(
        scene.paint_changed(),
        unread_paint.as_slice(),
        "first shrink_to_live preserves unread paint_changed()"
    );
    assert!(
        scene.store().estimated_bytes() < peak_store / 4,
        "shrink_to_live must drop store bytes: {} vs {peak_store}",
        scene.store().estimated_bytes()
    );

    // Once a clean idle frame drains unread outputs, `shrink_to_live()` trims output buffers too.
    scene.frame_at(1.1);
    assert!(scene.changed().is_empty() && scene.paint_changed().is_empty());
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
    assert_eq!(std::mem::size_of::<[Option<crate::TrackId>; HOT_TRACK_COUNT]>(), 32);
    assert_eq!(std::mem::size_of::<PresenceSlot>(), 8);
    assert_eq!(std::mem::size_of::<LastPose>(), 28);
    assert_eq!(std::mem::size_of::<crate::scene::intern::TransitionId>(), 2);
    assert_eq!(std::mem::size_of::<crate::scene::intern::VisualId>(), 2);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(
        std::mem::size_of::<crate::scene::Node>(),
        128,
        "packed scene::Node must stay 128 B (2 cache lines)"
    );
    assert!(
        std::mem::size_of::<crate::scene::Node>() <= 128,
        "packed scene::Node exceeded 128 B ceiling: {}",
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

fn assert_presented_bits_eq(a: Presented, b: Presented, label: &str) {
    assert_eq!(a.node, b.node, "{label}: node");
    assert_eq!(a.parent, b.parent, "{label}: parent");
    assert_eq!(
        [a.rect.x.to_bits(), a.rect.y.to_bits(), a.rect.w.to_bits(), a.rect.h.to_bits()],
        [b.rect.x.to_bits(), b.rect.y.to_bits(), b.rect.w.to_bits(), b.rect.h.to_bits()],
        "{label}: rect"
    );
    assert_eq!(a.opacity.to_bits(), b.opacity.to_bits(), "{label}: opacity");
    assert_eq!(
        [
            a.transform.translate.x.to_bits(),
            a.transform.translate.y.to_bits(),
            a.transform.scale.x.to_bits(),
            a.transform.scale.y.to_bits(),
            a.transform.rotate.to_bits(),
        ],
        [
            b.transform.translate.x.to_bits(),
            b.transform.translate.y.to_bits(),
            b.transform.scale.x.to_bits(),
            b.transform.scale.y.to_bits(),
            b.transform.rotate.to_bits(),
        ],
        "{label}: transform"
    );
    assert_eq!(
        [a.anchor.x.to_bits(), a.anchor.y.to_bits()],
        [b.anchor.x.to_bits(), b.anchor.y.to_bits()],
        "{label}: anchor"
    );
    assert_eq!(a.blur.to_bits(), b.blur.to_bits(), "{label}: blur");
    assert_eq!(a.radius.0.map(f32::to_bits), b.radius.0.map(f32::to_bits), "{label}: radius");
    assert_eq!(
        [a.fill.r.to_bits(), a.fill.g.to_bits(), a.fill.b.to_bits(), a.fill.a.to_bits()],
        [b.fill.r.to_bits(), b.fill.g.to_bits(), b.fill.b.to_bits(), b.fill.a.to_bits()],
        "{label}: fill"
    );
    assert_eq!(
        a.mask.inset.0.map(f32::to_bits),
        b.mask.inset.0.map(f32::to_bits),
        "{label}: mask.inset"
    );
    assert_eq!(
        a.mask.feather.0.map(f32::to_bits),
        b.mask.feather.0.map(f32::to_bits),
        "{label}: mask.feather"
    );
    assert_eq!(a.phase, b.phase, "{label}: phase");
    assert_eq!(a.in_flow, b.in_flow, "{label}: in_flow");
    assert_eq!(a.flags, b.flags, "{label}: flags");
    assert_eq!(a.draw.to_bits(), b.draw.to_bits(), "{label}: draw");
}

#[test]
fn presented_reconstructs_bit_exact_across_transforms_visuals_mask_blur_draw_and_in_flow() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.5);
    let root = NodeId(1);
    let styled = NodeId(2);
    let wiped = NodeId(3);
    let drawn = NodeId(4);
    let held_exit = NodeId(5);
    let pop_exit = NodeId(6);
    let anchor_shift = NodeId(7);

    scene.insert(root, NodeSpec::new(Rect::new(3.25, 4.75, 600.0, 400.0)), Mount::Initial);
    scene.insert(
        styled,
        NodeSpec::new(Rect::new(12.3, 18.7, 140.0, 64.0))
            .parent(root)
            .opacity(0.85)
            .radius(Corners([4.0, 6.0, 8.0, 10.0]))
            .fill(Color::rgba(0.2, 0.4, 0.8, 0.9))
            .transition(Transition::asymmetric(
                Transition::scale_anchor(0.92, Vec2::new(0.2, 0.8)),
                Transition::scale_anchor(0.95, Vec2::new(0.9, 0.1)),
            )),
        Mount::Initial,
    );
    scene.insert(
        wiped,
        NodeSpec::new(Rect::new(20.0, 100.0, 180.0, 48.0))
            .parent(root)
            .transition(Transition::reveal(Edge::Top)),
        Mount::Animated,
    );
    scene.insert(
        drawn,
        NodeSpec::new(Rect::new(220.0, 100.0, 120.0, 48.0))
            .parent(root)
            .transition(Transition::draw()),
        Mount::Animated,
    );
    scene.insert(
        held_exit,
        NodeSpec::new(Rect::new(20.0, 180.0, 100.0, 40.0))
            .parent(root)
            .transition(Transition::opacity().hold_layout()),
        Mount::Initial,
    );
    scene.insert(
        pop_exit,
        NodeSpec::new(Rect::new(140.0, 180.0, 100.0, 40.0))
            .parent(root)
            .transition(Transition::opacity()),
        Mount::Initial,
    );
    scene.insert(
        anchor_shift,
        NodeSpec::new(Rect::new(260.0, 180.0, 100.0, 40.0))
            .parent(root)
            .transition(Transition::asymmetric(
                Transition::scale_anchor(0.92, Vec2::new(0.1, 0.2)),
                Transition::scale_anchor(0.95, Vec2::new(0.8, 0.9)),
            )),
        Mount::Initial,
    );

    scene.set(styled, prop::SCALE, 1.15);
    scene.set(styled, prop::ROTATION, 0.42);
    scene.set(styled, prop::BLUR, 2.5);
    scene.set(styled, prop::RADIUS, Corners([12.0, 10.0, 8.0, 6.0]));
    scene.set(styled, prop::FILL, Color::rgba(0.9, 0.3, 0.1, 1.0));
    scene.set(styled, prop::MASK, Sides([2.0, 4.0, 6.0, 8.0]));
    scene.frame_at(0.0);

    scene.remove(held_exit);
    scene.remove(pop_exit);
    let emitted = scene.frame_at(0.05).changed.to_vec();
    for p in &emitted {
        let got = scene.presented(p.node).expect("presented available");
        assert_presented_bits_eq(got, *p, "emitted vs presented");
    }
    let styled_snap = scene.presented(styled).unwrap();
    let wiped_snap = scene.presented(wiped).unwrap();
    let drawn_snap = scene.presented(drawn).unwrap();
    let held_snap = scene.presented(held_exit).unwrap();
    let pop_snap = scene.presented(pop_exit).unwrap();
    let anchor_snap = scene.presented(anchor_shift).unwrap();
    assert!(!scene.nodes[scene.slot(anchor_shift).unwrap()].last.has_extra());

    assert!(wiped_snap.mask.inset.0[3] > 0.0 && wiped_snap.mask.feather.0[3] > 0.0);
    assert!(drawn_snap.draw > 0.0 && drawn_snap.draw < 1.0);
    assert!(held_snap.in_flow && matches!(held_snap.phase, Phase::Exiting { generation: 1 }));
    assert!(!pop_snap.in_flow && matches!(pop_snap.phase, Phase::Exiting { generation: 1 }));

    // Mutate tracks, pixel scale, and presence/anchor BEFORE the next frame: `presented()` must
    // still report the exact last-presented snapshot bit-for-bit.
    scene.set(styled, prop::FILL, Color::rgba(0.0, 1.0, 0.0, 1.0));
    scene.set(styled, prop::RADIUS, Corners::all(24.0));
    scene.set(styled, prop::MASK, Sides([1.0; 4]));
    scene.remove(styled);
    scene.remove(anchor_shift);
    scene.set_pixel_scale(2.0);
    assert_presented_bits_eq(scene.presented(styled).unwrap(), styled_snap, "pre-frame isolation styled");
    assert_presented_bits_eq(scene.presented(wiped).unwrap(), wiped_snap, "pre-frame isolation wiped");
    assert_presented_bits_eq(scene.presented(drawn).unwrap(), drawn_snap, "pre-frame isolation drawn");
    assert_presented_bits_eq(scene.presented(held_exit).unwrap(), held_snap, "pre-frame isolation held_exit");
    assert_presented_bits_eq(scene.presented(pop_exit).unwrap(), pop_snap, "pre-frame isolation pop_exit");
    assert_presented_bits_eq(scene.presented(anchor_shift).unwrap(), anchor_snap, "pre-frame isolation anchor_shift");

    // Compaction preserves every snapshot bit-for-bit too.
    scene.shrink_to_live();
    assert_presented_bits_eq(scene.presented(styled).unwrap(), styled_snap, "post-compact styled");
    assert_presented_bits_eq(scene.presented(held_exit).unwrap(), held_snap, "post-compact held_exit");
}

#[test]
fn presence_slot_enter_land_exit_revive_and_slab_compact_transitions() {
    let mut scene = Scene::new();
    let id_node = NodeId(1);
    let trans_node = NodeId(2);
    scene.insert(
        id_node,
        NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 20.0)).transition(Transition::identity()),
        Mount::Initial,
    );
    scene.insert(
        trans_node,
        NodeSpec::new(Rect::new(50.0, 0.0, 40.0, 20.0)).transition(Transition::opacity()),
        Mount::Initial,
    );
    assert_eq!(scene.nodes[scene.slot(id_node).unwrap()].presence, PresenceSlot::LandedIdentity);
    assert_eq!(scene.nodes[scene.slot(trans_node).unwrap()].presence, PresenceSlot::LandedTransition);
    assert_eq!(scene.presences.live_len(), 0, "landed nodes use zero presence slab entries");

    // Enter 120 nodes with scale transition: each takes one active slab entry while entering.
    let anim_t = Transition::scale(0.95);
    for i in 0..120u64 {
        scene.insert(
            NodeId(100 + i),
            NodeSpec::new(Rect::new(0.0, i as f32 * 10.0, 60.0, 10.0)).transition(anim_t),
            Mount::Animated,
        );
    }
    scene.frame_at(0.0);
    assert_eq!(scene.presences.live_len(), 120);
    assert_eq!(scene.phase(NodeId(100)), Some(Phase::Entering));

    // Once entrances settle, every node returns to `LandedTransition` and releases its slab slot.
    scene.frame_at(3.0);
    assert_eq!(scene.phase(NodeId(100)), Some(Phase::Present));
    assert_eq!(scene.nodes[scene.slot(NodeId(100)).unwrap()].presence, PresenceSlot::LandedTransition);
    assert_eq!(scene.presences.live_len(), 0);
    scene.shrink_to_live();
    assert_eq!(scene.presences.entries_capacity(), 0, "empty presence slab releases heap capacity");

    // Exit -> revive mid-exit -> land -> exit -> complete unmount.
    let target = NodeId(100);
    scene.remove(target);
    scene.frame_at(3.05);
    assert!(matches!(scene.phase(target), Some(Phase::Exiting { generation: 1 })));
    assert_eq!(scene.presences.live_len(), 1);
    let mid_exit_opacity = scene.presented(target).unwrap().opacity;
    assert!(mid_exit_opacity > 0.05 && mid_exit_opacity < 0.95);

    scene.insert(target, NodeSpec::new(Rect::new(0.0, 0.0, 60.0, 10.0)).transition(anim_t), Mount::Animated);
    assert_eq!(scene.phase(target), Some(Phase::Entering));
    scene.frame_at(3.05);
    let at_revive_opacity = scene.presented(target).unwrap().opacity;
    assert!((at_revive_opacity - mid_exit_opacity).abs() < 1e-3, "revive keeps opacity continuous");

    scene.frame_at(7.0);
    assert_eq!(scene.phase(target), Some(Phase::Present));

    scene.remove(target);
    let out = scene.frame_at(10.0);
    assert!(out.exited.contains(&target));
    assert!(!scene.contains(target));
    assert_eq!(scene.presences.live_len(), 0);
    scene.shrink_to_live();
    assert_eq!(scene.presences.entries_capacity(), 0);
}

#[test]
fn cold_tracks_round_trip_and_remap_across_node_and_store_compaction() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    let static_cold = NodeId(2);
    let anim_cold = NodeId(3);

    // Populate dead holes with cold tracks ahead of surviving nodes so compaction moves both
    // scene slots and store track indices.
    for i in 0..300u64 {
        let id = NodeId(1000 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)), Mount::Initial);
        scene.set(id, prop::SCALE, 1.1);
        scene.set(id, prop::BLUR, 1.5);
    }
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 800.0, 600.0)), Mount::Initial);
    scene.insert(
        static_cold,
        NodeSpec::new(Rect::new(10.0, 10.0, 100.0, 40.0)).parent(root),
        Mount::Initial,
    );
    scene.insert(
        anim_cold,
        NodeSpec::new(Rect::new(120.0, 10.0, 100.0, 40.0)).parent(root),
        Mount::Initial,
    );

    let custom_fill = Color::rgba(0.25, 0.65, 0.85, 1.0);
    let custom_radius = Corners([3.0, 5.0, 7.0, 9.0]);
    let custom_mask = Sides([1.0, 2.0, 3.0, 4.0]);
    let custom_scroll = Vec2::new(12.0, 48.0);
    scene.set(static_cold, prop::SCALE, 1.25);
    scene.set(static_cold, prop::ROTATION, 0.5);
    scene.set(static_cold, prop::BLUR, 3.0);
    scene.set(static_cold, prop::RADIUS, custom_radius);
    scene.set(static_cold, prop::FILL, custom_fill);
    scene.set(static_cold, prop::MASK, custom_mask);
    scene.set(static_cold, prop::SCROLL, custom_scroll);
    scene.frame_at(0.0);

    let spring = Spring::new(0.35, 0.0);
    let target_fill = Color::rgba(0.8, 0.2, 0.4, 1.0);
    let target_radius = Corners::all(14.0);
    let target_mask = Sides([4.0, 0.0, 4.0, 0.0]);
    scene.animate(anim_cold, prop::SCALE, 0.85, spring);
    scene.animate(anim_cold, prop::ROTATION, 1.0, spring);
    scene.animate(anim_cold, prop::BLUR, 2.0, spring);
    scene.animate(anim_cold, prop::RADIUS, target_radius, spring);
    scene.animate(anim_cold, prop::FILL, target_fill, spring);
    scene.animate(anim_cold, prop::MASK, target_mask, spring);
    scene.frame_at(0.05);

    let slot_before = scene.slot(static_cold).unwrap();
    let static_before = scene.presented(static_cold).unwrap();
    for i in 0..300u64 {
        scene.unmount(NodeId(1000 + i));
    }
    scene.frame_at(0.06);
    scene.shrink_to_live();

    assert!(scene.slot(static_cold).unwrap() < slot_before, "cold-track node slot compacted downward");
    assert_presented_bits_eq(scene.presented(static_cold).unwrap(), static_before, "static cold preserved");
    assert_eq!(scene.get(static_cold, prop::SCROLL), Some(custom_scroll));
    assert!(scene.cold_tracks.len() <= 13, "dead cold tracks pruned: {}", scene.cold_tracks.len());

    // Animating cold tracks run cleanly to their exact targets after slot + store compaction.
    let done = scene.frame_at(4.0);
    assert!(!done.animating);
    let p = scene.presented(anim_cold).unwrap();
    assert!((p.transform.scale.x - 0.85).abs() < 1e-4);
    assert!((p.transform.rotate - 1.0).abs() < 1e-4);
    assert!((p.blur - 2.0).abs() < 1e-4);
    assert_eq!(p.radius, target_radius);
    assert_eq!(p.mask.inset, target_mask);
    assert!((p.fill.r - target_fill.r).abs() < 1e-3 && (p.fill.g - target_fill.g).abs() < 1e-3);
}

#[test]
fn active_store_compaction_runs_while_spring_animates_with_zero_discontinuity() {
    let mut compacted = Scene::new();
    let mut reference = Scene::new();

    // Bloating `compacted.store` with 600 temporary multi-track nodes ahead of the live ones.
    for i in 0..600u64 {
        let id = NodeId(2000 + i);
        compacted.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 50.0, 4.0)), Mount::Initial);
        compacted.seed_track(id, prop::OPACITY, 0.5);
        compacted.set(id, prop::SCALE, 1.2);
        compacted.set_frame(id, Rect::new(4.0, i as f32 * 4.0, 50.0, 4.0), LayoutAnim::new(Spring::new(0.1, 0.0)));
    }
    compacted.frame_at(0.0);
    let peak_store_bytes = compacted.store().estimated_bytes();
    let peak_lane_cap = compacted.store.lane_capacity();
    for i in 0..600u64 {
        compacted.unmount(NodeId(2000 + i));
    }

    let root = NodeId(1);
    let spinner = NodeId(2);
    let mover = NodeId(3);
    let additive = NodeId(4);
    for s in [&mut compacted, &mut reference] {
        s.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 800.0, 600.0)), Mount::Initial);
        s.insert(spinner, NodeSpec::new(Rect::new(10.0, 10.0, 32.0, 32.0)).parent(root), Mount::Initial);
        s.insert(mover, NodeSpec::new(Rect::new(60.0, 10.0, 120.0, 40.0)).parent(root), Mount::Initial);
        s.insert(additive, NodeSpec::new(Rect::new(200.0, 10.0, 80.0, 40.0)).parent(root), Mount::Initial);
        s.frame_at(0.0);

        // Start active springs, a delayed pending segment, and stacked additive layers.
        let slow = Spring::new(0.8, 0.15);
        s.animate(spinner, prop::ROTATION, core::f32::consts::TAU, slow);
        s.animate(spinner, prop::OPACITY, 0.3, Spring::new(0.6, 0.0));
        s.set_frame(mover, Rect::new(180.0, 90.0, 200.0, 64.0), LayoutAnim::new(slow));
        s.animate(mover, prop::OFFSET, Vec2::new(24.0, -16.0), Spring::new(0.4, 0.0).delay(0.25));
        s.animate(additive, prop::SCALE, 1.3, Spring::new(0.5, 0.0).additive());
        s.frame_at(0.05);
        s.animate(additive, prop::SCALE, 0.9, Spring::new(0.4, 0.0).additive());
        s.frame_at(0.10);
    }

    let spinner_track = compacted.store.track_id(spinner, prop::ROTATION).expect("active spinner track");
    assert!(compacted.store.is_animating_any(), "animations actively running before compact");
    compacted.shrink_to_live();
    assert!(compacted.store.is_animating_any(), "active animations preserved across store compaction");
    assert!(compacted.store.contains(spinner_track), "external TrackId stays valid across active lane compaction");
    assert!(
        compacted.store.lane_capacity() < peak_lane_cap / 4,
        "lanes compacted while active: {} vs peak {peak_lane_cap}",
        compacted.store.lane_capacity()
    );
    let compacted_store_bytes = compacted.store().estimated_bytes();
    assert!(
        compacted_store_bytes < peak_store_bytes / 2,
        "store compacted lanes while active: {compacted_store_bytes} vs peak {peak_store_bytes}"
    );

    // Idempotent second call while still animating.
    let scene_bytes_after_first = compacted.estimated_bytes();
    compacted.shrink_to_live();
    assert_eq!(compacted.estimated_bytes(), scene_bytes_after_first, "active compact must be idempotent");

    // Step both scenes frame-by-frame to settle: every frame must match bit-for-bit.
    for step in 1..=600 {
        let t = 0.10 + step as f64 / 120.0;
        let a = compacted.frame_at(t).animating;
        let b = reference.frame_at(t).animating;
        assert_eq!(a, b, "step {step}: animating flag diverged");
        for id in [root, spinner, mover, additive] {
            assert_presented_bits_eq(
                compacted.presented(id).unwrap(),
                reference.presented(id).unwrap(),
                "active compact continuity",
            );
        }
        if !a {
            break;
        }
    }
    assert!(!compacted.store.is_animating_any(), "all springs settled cleanly");
    compacted.shrink_to_live();
    assert!(
        compacted.store().estimated_bytes() < peak_store_bytes / 8,
        "full track compaction runs once idle: {} vs peak {peak_store_bytes}",
        compacted.store().estimated_bytes()
    );
}

#[test]
fn settled_at_base_tracks_retire_and_idle_out_buffer_shrinks_to_256() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 1000.0, 800.0)), Mount::Initial);
    let base_fill = Color::TRANSPARENT;
    for i in 0..1000u64 {
        let id = NodeId(10 + i);
        let mount = if i < 200 { Mount::Animated } else { Mount::Initial };
        scene.insert(
            id,
            NodeSpec::new(Rect::new(0.0, i as f32 * 10.0, 200.0, 8.0))
                .parent(root)
                .fill(base_fill),
            mount,
        );
    }
    scene.frame_at(0.0);
    assert!(scene.out.capacity() >= 1000, "initial mount grew Scene::out: {}", scene.out.capacity());

    // Exercise built-in tracks that settle back to each node's base value.
    let fast = Spring::new(0.15, 0.0);
    for i in 0..200u64 {
        let id = NodeId(10 + i);
        scene.set_frame(id, Rect::new(16.0, i as f32 * 10.0, 220.0, 8.0), LayoutAnim::new(fast));
        scene.animate(id, prop::OPACITY, 0.4, fast);
        scene.animate(id, prop::OFFSET, Vec2::new(12.0, 0.0), fast);
        scene.animate(id, prop::SCALE, 0.9, fast);
        scene.animate(id, prop::FILL, Color::rgba(0.9, 0.1, 0.1, 1.0), fast);
    }
    scene.frame_at(0.05);
    for i in 0..200u64 {
        let id = NodeId(10 + i);
        scene.animate(id, prop::OPACITY, 1.0, fast);
        scene.animate(id, prop::OFFSET, Vec2::ZERO, fast);
        scene.animate(id, prop::SCALE, 1.0, fast);
        scene.animate(id, prop::FILL, base_fill, fast);
    }

    // Keep one non-base track (`OPACITY = 0.4`) and one no-base track (`SCROLL`) that must survive.
    let keep_opacity = NodeId(500);
    let keep_scroll = NodeId(501);
    scene.seed_track(keep_opacity, prop::OPACITY, 0.4);
    scene.set(keep_scroll, prop::SCROLL, Vec2::new(0.0, 120.0));

    scene.frame_at(4.0);
    scene.frame_at(4.1);
    assert!(!scene.store.is_animating_any());
    assert!(scene.changed().is_empty() && scene.paint_changed().is_empty());
    assert!(scene.store.track_len() >= 1000, "settled tracks present before retirement: {}", scene.store.track_len());

    let sample_id = NodeId(10);
    let sample_before = scene.presented(sample_id).unwrap();
    let bytes_before = scene.estimated_bytes();
    let cold_cap_before = scene.cold_tracks.capacity();
    assert!(cold_cap_before >= 400, "cold_tracks grew for 200 SCALE + 200 FILL + 1 SCROLL: {cold_cap_before}");

    scene.shrink_to_live();
    assert_eq!(scene.store.track_len(), 2, "only non-base OPACITY and no-base SCROLL survive");
    assert_eq!(scene.nodes[scene.slot(sample_id).unwrap()].track_mask, 0, "retired node clears track_mask");
    let scroll_slot = scene.slot(keep_scroll).unwrap();
    let scroll_tid = scene
        .store
        .track_id(keep_scroll, prop::SCROLL)
        .expect("live SCROLL track survives in store");
    assert_eq!(scene.cold_tracks.len(), 1, "only live no-base SCROLL cold track survives");
    assert_eq!(
        scene.cold_tracks.get(&cold_track_key(scroll_slot as u32, prop::SCROLL.id)).copied(),
        Some(scroll_tid),
        "cold_tracks retains remapped TrackId for keep_scroll"
    );
    assert!(
        scene.cold_tracks.capacity() < cold_cap_before && scene.cold_tracks.capacity() <= 32,
        "cold_tracks shrank to idle floor around surviving SCROLL: {} (was {cold_cap_before})",
        scene.cold_tracks.capacity()
    );
    assert!(scene.out.capacity() <= 256, "idle Scene::out shrank to <= 256: {}", scene.out.capacity());
    assert!(
        scene.paint_changed.capacity() <= 256,
        "idle Scene::paint_changed shrank to <= 256: {}",
        scene.paint_changed.capacity()
    );
    assert!(scene.estimated_bytes() < bytes_before, "retiring tracks + shrinking out drops estimated_bytes");

    // Presented snapshots, non-base tracks, and follow-up layout animations stay intact.
    assert_presented_bits_eq(scene.presented(sample_id).unwrap(), sample_before, "retired sample presented");
    assert_eq!(scene.get(keep_opacity, prop::OPACITY), Some(0.4));
    assert_eq!(scene.get(keep_scroll, prop::SCROLL), Some(Vec2::new(0.0, 120.0)));
    assert_eq!(scene.get(sample_id, prop::FRAME), Some(Rect::new(16.0, 0.0, 220.0, 8.0)));

    scene.set_frame(sample_id, Rect::new(32.0, 0.0, 240.0, 8.0), LayoutAnim::new(fast));
    assert!(scene.frame_at(4.05).animating, "retired node animates smoothly from settled base frame");
    assert!(!scene.frame_at(8.0).animating);
    assert_eq!(scene.presented(sample_id).unwrap().rect, Rect::new(32.0, 0.0, 240.0, 8.0));

    // Unmounting the node with the sole surviving cold track empties `cold_tracks` and releases its table.
    scene.unmount(keep_scroll);
    scene.shrink_to_live();
    assert!(scene.store.track_id(keep_scroll, prop::SCROLL).is_none());
    assert!(
        scene.cold_tracks.is_empty() && scene.cold_tracks.capacity() == 0,
        "unmounting keep_scroll releases cold_tracks capacity: len={}, cap={}",
        scene.cold_tracks.len(),
        scene.cold_tracks.capacity()
    );
}

#[test]
fn shrink_to_live_bounds_active_out_capacity_and_compacts_at_one_point_five_x() {
    // 1. Active loop on a 1,500-node scene shrinks Scene::out and paint_changed to <= 256 while
    // preserving unread changed entries and running animations.
    let mut scene = Scene::new();
    let root = NodeId(1);
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 1000.0, 800.0)), Mount::Initial);
    for i in 0..1500u64 {
        scene.insert(
            NodeId(10 + i),
            NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 200.0, 4.0)).parent(root),
            Mount::Initial,
        );
    }
    scene.frame_at(0.0);
    assert!(scene.out.capacity() >= 1500);
    assert!(scene.paint_changed.capacity() >= 1500);

    let active_node = NodeId(10);
    scene.animate(active_node, prop::OPACITY, 0.25, Spring::new(1.0, 0.0));
    let mid = scene.frame_at(0.05);
    assert!(mid.animating);
    assert!(scene.store.is_animating_any());
    assert_eq!(scene.out.len(), 1);
    let unread = scene.changed().to_vec();

    scene.shrink_to_live();
    assert!(scene.store.is_animating_any(), "active spring stays running");
    assert_eq!(scene.changed(), unread.as_slice(), "unread changed entry preserved");
    assert!(
        scene.out.capacity() <= 256,
        "active Scene::out must shrink to <= 256: {}",
        scene.out.capacity()
    );
    assert!(
        scene.paint_changed.capacity() <= 256,
        "active Scene::paint_changed must shrink to <= 256: {}",
        scene.paint_changed.capacity()
    );

    // 2. With dead slots present, nodes_sparse compacts in the (1.5x, 2.0x] window even while
    // free.capacity() <= 64, stays pointer-idempotent on a second call, and does NOT thrash
    // when growing by 1 node with zero dead slots.
    let mut sparse = Scene::new();
    for i in 0..185u64 {
        sparse.insert(
            NodeId(1 + i),
            NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)),
            Mount::Initial,
        );
    }
    sparse.frame_at(0.0);
    for i in 150..185u64 {
        sparse.unmount(NodeId(1 + i));
    }
    sparse.frame_at(0.1);
    assert_eq!(sparse.len(), 150);
    assert!(sparse.free.capacity() <= 64, "free list stays <= 64 so 1.5x vector check drives compaction");
    assert!(
        sparse.nodes.capacity() > 150 + 150 / 2 && sparse.nodes.capacity() <= 150 * 2,
        "capacity {} must lie strictly inside (1.5x, 2.0x] of 150 live nodes",
        sparse.nodes.capacity()
    );

    sparse.shrink_to_live();
    assert_eq!(sparse.nodes.capacity(), 150, "dead slots compacted at 1.5x threshold");
    let ptr_once = sparse.nodes.as_ptr();
    let bytes_once = sparse.estimated_bytes();
    sparse.shrink_to_live();
    assert_eq!(sparse.nodes.as_ptr(), ptr_once, "second shrink_to_live must not reallocate");
    assert_eq!(sparse.estimated_bytes(), bytes_once, "second shrink_to_live is idempotent");

    // Adding 1 node with zero dead slots doubles capacity (<= 2x) and must not trigger compaction.
    sparse.insert(NodeId(9999), NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 4.0)), Mount::Initial);
    sparse.frame_at(0.2);
    assert_eq!(sparse.len(), 151);
    assert_eq!(sparse.nodes.len(), 151);
    let ptr_grown = sparse.nodes.as_ptr();
    sparse.shrink_to_live();
    assert_eq!(sparse.nodes.as_ptr(), ptr_grown, "zero-dead-slot growth within 2x must not re-compact");

    // 3. Hashbrown load-boundary idempotency (live = 113 has index.capacity() == 224 > 113 * 1.5).
    let mut boundary = Scene::new();
    for i in 0..150u64 {
        boundary.insert(
            NodeId(1 + i),
            NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)),
            Mount::Initial,
        );
    }
    boundary.frame_at(0.0);
    for i in 113..150u64 {
        boundary.unmount(NodeId(1 + i));
    }
    boundary.frame_at(0.1);
    boundary.shrink_to_live();
    assert_eq!(boundary.nodes.capacity(), 113);
    let boundary_ptr = boundary.nodes.as_ptr();
    let boundary_bytes = boundary.estimated_bytes();
    boundary.shrink_to_live();
    assert_eq!(boundary.nodes.as_ptr(), boundary_ptr, "live=113 boundary must stay pointer-idempotent");
    assert_eq!(boundary.estimated_bytes(), boundary_bytes);
}
