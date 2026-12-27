use crate::scene::NONE;
use crate::scene::intern::{TransitionId, TransitionTable, VisualId, VisualTable};
use crate::scene::storage::PresenceSlot;
use crate::{
    AnimExt, Choreography, Color, Corners, Cue, Curve, Edge, LayoutAnim, MotionEvent, Mount,
    NodeId, NodeSpec, Rect, Scene, Spring, Transition, Vec2, Velocity, prop,
};

#[test]
fn active_lane_compaction_preserves_external_choreography_and_track_ids() {
    let mut scene = Scene::new();
    for i in 0..500u64 {
        let id = NodeId(5000 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)), Mount::Initial);
        scene.seed_track(id, prop::OPACITY, 0.5);
        scene.set(id, prop::SCALE, 1.1);
        scene.set_frame(id, Rect::new(4.0, i as f32 * 4.0, 40.0, 4.0), LayoutAnim::INSTANT);
    }
    scene.frame_at(0.0);
    let peak_lane_cap = scene.store.lane_capacity();
    for i in 0..500u64 {
        scene.unmount(NodeId(5000 + i));
    }

    let a = NodeId(1);
    let b = NodeId(2);
    scene.insert(a, NodeSpec::new(Rect::new(0.0, 0.0, 80.0, 20.0)), Mount::Initial);
    scene.insert(b, NodeSpec::new(Rect::new(0.0, 30.0, 80.0, 20.0)), Mount::Initial);
    scene.store_mut().set(a, prop::OPACITY, 1.0);
    scene.store_mut().set(b, prop::SCALE, 1.0);
    scene.frame_at(0.0);

    let mut choreo = Choreography::new();
    let s1 = choreo.step(Cue::now(), |ops| {
        ops.animate(a, prop::OPACITY, 0.2, Spring::new(0.4, 0.0));
    });
    let s2 = choreo.step(Cue::settled(s1), |ops| {
        ops.animate(b, prop::SCALE, 1.5, Spring::new(0.2, 0.0));
    });

    choreo.tick(scene.store_mut());
    let a_track = scene.store().track_id(a, prop::OPACITY).expect("s1 track alive");
    scene.frame_at(0.05);
    assert!(choreo.start_time(s2).is_none(), "s2 waits for s1 to settle");

    // Active compaction trims dead lanes without renumbering `t_meta` slots, so external
    // `TrackId` handles held by `Choreography` remain valid and s2 does not trigger early.
    scene.shrink_to_live();
    assert!(scene.store().contains(a_track), "external TrackId remains valid while active");
    assert!(
        scene.store.lane_capacity() < peak_lane_cap / 4,
        "dead lanes compacted while choreography runs: {} vs {peak_lane_cap}",
        scene.store.lane_capacity()
    );

    scene.set_time(0.06);
    choreo.tick(scene.store_mut());
    assert!(choreo.start_time(s2).is_none(), "s2 must still wait after active lane compaction");
    scene.frame();

    // Once s1 settles, s2 springs smoothly from its seeded 1.0 pose toward 1.5.
    scene.set_time(2.5);
    scene.frame();
    assert!(scene.store().has(b, prop::SCALE), "seeded scale track survives active compaction");
    choreo.tick(scene.store_mut());
    assert!(choreo.start_time(s2).is_some(), "s2 starts once s1 settles");
    scene.frame_at(2.55);
    let mid_scale = scene.presented(b).unwrap().transform.scale.x;
    assert!(
        mid_scale > 1.05 && mid_scale < 1.45,
        "s2 must spring smoothly from seeded 1.0 toward 1.5, got {mid_scale}"
    );
    scene.frame_at(5.0);
    assert!(choreo.is_done(scene.store()), "choreography completes cleanly");
    assert!((scene.presented(a).unwrap().opacity - 0.2).abs() < 1e-3);
    assert!((scene.presented(b).unwrap().transform.scale.x - 1.5).abs() < 1e-3);
}

#[test]
fn dead_settled_event_never_aliases_compacted_or_reallocated_track() {
    // 1. `live_tracks > 0` compaction path: dead `Settled` handle at slot 0 (gen 1) is invalidated
    //    when survivor (also gen 1) compacts straight into slot 0.
    let mut scene = Scene::new();
    let done_node = NodeId(1);
    scene.insert(done_node, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    scene.seed_track(done_node, prop::OPACITY, 0.9);
    for i in 0..200u64 {
        let id = NodeId(100 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 20.0, 4.0)), Mount::Initial);
        scene.seed_track(id, prop::OPACITY, 0.8);
    }
    let survivor = NodeId(999);
    scene.insert(survivor, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    scene.seed_track(survivor, prop::OPACITY, 0.7);
    scene.frame_at(0.0);

    scene.animate(done_node, prop::OPACITY, 0.3, Curve::linear(0.05));
    scene.frame_at(0.1);
    assert!(
        scene.store().events().iter().any(|ev| matches!(ev, MotionEvent::Settled { node, .. } if *node == done_node)),
        "Settled event emitted for done_node"
    );

    // Unmount `done_node` and temporary nodes before the next frame, then compact while idle.
    scene.unmount(done_node);
    for i in 0..200u64 {
        scene.unmount(NodeId(100 + i));
    }
    scene.shrink_to_live();
    let settled_dead = scene
        .store()
        .events()
        .iter()
        .find_map(|ev| match *ev {
            MotionEvent::Settled { track, node, .. } if node == done_node => Some(track),
            _ => None,
        })
        .expect("Settled event kept for current frame");
    assert!(!scene.store().contains(settled_dead), "dead Settled track must not alias compacted survivor");

    // 2. `live_tracks == 0` compaction path: dead `Settled` handle at slot 0 (gen 1) must not
    //    alias a freshly allocated slot-0 track (also gen 1).
    let mut empty_scene = Scene::new();
    let dying = NodeId(1);
    empty_scene.insert(dying, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    empty_scene.seed_track(dying, prop::OPACITY, 0.9);
    for i in 0..200u64 {
        let id = NodeId(100 + i);
        empty_scene.insert(id, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 4.0)), Mount::Initial);
        empty_scene.seed_track(id, prop::OPACITY, 0.6);
    }
    empty_scene.frame_at(0.0);
    empty_scene.animate(dying, prop::OPACITY, 0.4, Curve::linear(0.05));
    empty_scene.frame_at(0.1);
    empty_scene.unmount(dying);
    for i in 0..200u64 {
        empty_scene.unmount(NodeId(100 + i));
    }
    empty_scene.shrink_to_live();

    let fresh = NodeId(42);
    empty_scene.insert(fresh, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    empty_scene.seed_track(fresh, prop::OPACITY, 0.25);
    let settled_empty = empty_scene
        .store()
        .events()
        .iter()
        .find_map(|ev| match *ev {
            MotionEvent::Settled { track, node, .. } if node == dying => Some(track),
            _ => None,
        })
        .expect("Settled event kept across zero-track compact");
    assert!(
        !empty_scene.store().contains(settled_empty),
        "dead Settled track must not alias newly allocated slot-0 track"
    );
}

#[test]
fn overflow_transition_migration_preserves_landed_presence_across_overflow_and_table() {
    let mut table = TransitionTable::new();
    let first_table_t = Transition::offset(1.0, 0.0);
    for i in 0..(u16::MAX as u32) {
        let t = if i == 0 { first_table_t } else { Transition::offset((i + 1) as f32, 0.0) };
        let tid = table.intern(NodeId(100_000 + u64::from(i)), t);
        assert_ne!(tid, TransitionId::OVERFLOW);
    }
    assert_eq!(table.len(), u16::MAX as usize);

    let mut scene = Scene::new();
    scene.transitions = table;
    let id = NodeId(7);
    let ov_scale = Transition::scale(0.92);
    let ov_blur = Transition::blur(2.0);
    scene.insert(id, NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 20.0)).transition(ov_scale), Mount::Initial);
    let slot = scene.slot(id).unwrap();
    assert_eq!(scene.nodes[slot].transition, TransitionId::OVERFLOW);
    assert_eq!(scene.nodes[slot].presence, PresenceSlot::LandedTransition);
    assert!(scene.presence_scales(id));

    // OVERFLOW -> OVERFLOW with different insertion look must snapshot `old_fx` before overwriting
    // `overflow[id.0]` and must not skip presence preservation because `old == next == OVERFLOW`.
    scene.set_transition(id, ov_blur);
    assert_eq!(scene.nodes[slot].transition, TransitionId::OVERFLOW);
    assert_eq!(scene.node_transition(slot), ov_blur);
    assert!(matches!(scene.nodes[slot].presence, PresenceSlot::Active(_)));
    assert!(scene.presence_scales(id), "previous overflow scale look preserved across OVERFLOW -> OVERFLOW");

    // Switching back to `ov_scale` folds `Active` back into `LandedTransition`.
    scene.set_transition(id, ov_scale);
    assert_eq!(scene.nodes[slot].presence, PresenceSlot::LandedTransition);
    assert_eq!(scene.presences.live_len(), 0);

    // OVERFLOW -> table entry also snapshots `old_fx` before `intern_with_key` removes `overflow[id.0]`.
    scene.set_transition(id, first_table_t);
    assert_ne!(scene.nodes[slot].transition, TransitionId::OVERFLOW);
    assert_eq!(scene.node_transition(slot), first_table_t);
    assert!(matches!(scene.nodes[slot].presence, PresenceSlot::Active(_)));
    assert!(scene.presence_scales(id), "previous overflow scale look preserved across OVERFLOW -> table");
}

#[test]
fn animate_completion_token_and_velocity_impulse_work_after_base_track_retirement() {
    let mut scene = Scene::new();
    let id = NodeId(1);
    scene.insert(id, NodeSpec::new(Rect::new(0.0, 0.0, 60.0, 20.0)), Mount::Initial);
    scene.frame_at(0.0);

    // Move away and settle back onto base, then retire both tracks.
    let fast = Spring::new(0.15, 0.0);
    scene.animate(id, prop::OPACITY, 0.5, fast);
    scene.animate(id, prop::OFFSET, Vec2::new(20.0, 0.0), fast);
    scene.frame_at(0.05);
    scene.animate(id, prop::OPACITY, 1.0, fast);
    scene.animate(id, prop::OFFSET, Vec2::ZERO, fast);
    scene.frame_at(3.0);
    scene.shrink_to_live();
    assert_eq!(scene.store().track_len(), 0, "settled at-base tracks retired");

    // 1. No-op animation at base with a completion token still emits `Completed { finished: true }`.
    scene.animate(id, prop::OPACITY, 1.0, Spring::SMOOTH.completion(42));
    let out = scene.frame_at(3.01);
    assert!(
        out.events.iter().any(|ev| matches!(
            *ev,
            MotionEvent::Completed { token: 42, node, prop, finished: true }
                if node == id && prop == prop::OPACITY.id
        )),
        "completion token on retired at-base prop must emit Completed"
    );
    assert_eq!(scene.store().track_len(), 0, "no-op completion token avoids allocating a track");

    // 2. Explicit velocity impulse at base kicks the spring off base and delivers its completion token.
    scene.animate(
        id,
        prop::OFFSET,
        Vec2::ZERO,
        Spring::new(0.3, 0.0).velocity(Velocity::Uniform(400.0)).completion(99),
    );
    let kicked = scene.frame_at(3.03);
    assert!(kicked.animating, "velocity impulse animates from retired base");
    assert!(scene.presented(id).unwrap().rect.x > 1.0, "velocity impulse displaced rect.x");

    let landed = scene.frame_at(6.0);
    assert!(!landed.animating);
    assert!(
        landed.events.iter().any(|ev| matches!(
            *ev,
            MotionEvent::Completed { token: 99, node, prop, finished: true }
                if node == id && prop == prop::OFFSET.id
        )),
        "velocity impulse delivers its completion token on settle"
    );
    assert_eq!(scene.presented(id).unwrap().rect.x, 0.0);
}

#[test]
fn transparent_red_fill_guard_prevents_drift_and_dead_set_touched_keeps_compact_idempotent() {
    let mut scene = Scene::new();
    let transparent_red = Color::rgba(1.0, 0.0, 0.0, 0.0);
    let id = NodeId(1);
    scene.insert(
        id,
        NodeSpec::new(Rect::new(0.0, 0.0, 50.0, 20.0)).fill(transparent_red),
        Mount::Initial,
    );
    scene.frame_at(0.0);

    // Animate away and back to `Color::TRANSPARENT` (same premul OKLab lanes `[0,0,0,0]` as
    // `transparent_red`, but decoded RGBA is `(0,0,0,0)` != `(1,0,0,0)`).
    let fast = Spring::new(0.1, 0.0);
    scene.animate(id, prop::FILL, Color::rgba(0.1, 0.2, 0.9, 1.0), fast);
    scene.frame_at(0.03);
    scene.animate(id, prop::FILL, Color::TRANSPARENT, fast);
    scene.frame_at(2.0);
    assert_eq!(scene.presented(id).unwrap().fill, Color::TRANSPARENT);

    // Must NOT retire `FILL` because `Color::read_lanes` does not bit-match `transparent_red`.
    scene.shrink_to_live();
    assert!(scene.store().has(id, prop::FILL), "non-round-tripping FILL must not retire");
    scene.seed_track(id, prop::OPACITY, 0.85);
    scene.frame_at(2.1);
    assert_eq!(
        scene.presented(id).unwrap().fill,
        Color::TRANSPARENT,
        "dirty re-present keeps Color::TRANSPARENT without drifting to transparent red"
    );

    // Dead `set_touched` from an unmounted node must not delay base-track retirement until call 2.
    for i in 0..80u64 {
        let nid = NodeId(100 + i);
        scene.insert(nid, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)), Mount::Initial);
        scene.set_frame(nid, Rect::new(8.0, i as f32 * 4.0, 40.0, 4.0), LayoutAnim::new(fast));
    }
    scene.frame_at(5.0);
    let temp = NodeId(9999);
    scene.insert(temp, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.seed_track(temp, prop::OPACITY, 0.5);
    scene.unmount(temp);

    scene.shrink_to_live();
    let tracks_after_first = scene.store().track_len();
    let bytes_after_first = scene.estimated_bytes();
    assert_eq!(tracks_after_first, 2, "settled FRAME tracks retired on first shrink despite dead set_touched");
    scene.shrink_to_live();
    assert_eq!(scene.store().track_len(), tracks_after_first, "second shrink_to_live is idempotent");
    assert_eq!(scene.estimated_bytes(), bytes_after_first, "estimated_bytes identical on second shrink_to_live");
}

#[test]
fn shrink_to_live_preserves_unread_changed_and_paint_changed_then_shrinks_after_clean_frame() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 900.0, 700.0)), Mount::Initial);
    for i in 0..600u64 {
        scene.insert(
            NodeId(10 + i),
            NodeSpec::new(Rect::new(0.0, i as f32 * 6.0, 200.0, 5.0)).parent(root),
            Mount::Initial,
        );
    }
    scene.frame_at(0.0);
    assert_eq!(scene.changed().len(), 601);
    assert_eq!(scene.paint_changed().len(), 601);
    let unread_changed = scene.changed().to_vec();
    let unread_paint = scene.paint_changed().to_vec();

    // Calling `shrink_to_live()` while `out`/`paint_changed` hold unread frame output must never erase them.
    scene.shrink_to_live();
    assert_eq!(scene.changed(), unread_changed.as_slice(), "unread changed() preserved");
    assert_eq!(scene.paint_changed(), unread_paint.as_slice(), "unread paint_changed() preserved");

    // Once a clean idle frame empties `out`/`paint_changed`, `shrink_to_live()` trims both to <= 256.
    scene.frame_at(0.1);
    assert!(scene.changed().is_empty() && scene.paint_changed().is_empty());
    scene.shrink_to_live();
    assert!(scene.out.capacity() <= 256, "idle out trimmed to <= 256: {}", scene.out.capacity());
    assert!(
        scene.paint_changed.capacity() <= 256,
        "idle paint_changed trimmed to <= 256: {}",
        scene.paint_changed.capacity()
    );
}

#[test]
fn direct_store_mut_set_pixel_scale_re_presents_without_presented_scale_drift() {
    let mut scene = Scene::new();
    scene.set_pixel_scale(1.0);
    let id = NodeId(1);
    scene.insert(
        id,
        NodeSpec::new(Rect::new(1.1111, 2.2222, 40.3333, 20.4444)),
        Mount::Initial,
    );
    scene.frame_at(0.0);
    let at_1x = scene.presented(id).unwrap();

    // Mutate pixel scale directly through `store_mut()` (bypassing `Scene::set_pixel_scale`).
    scene.store_mut().set_pixel_scale(1.5);
    assert_eq!(scene.presented(id).unwrap(), at_1x, "pre-frame presented() stays at previous 1x snap");

    let out = scene.frame_at(0.1);
    assert_eq!(out.changed.len(), 1, "store_mut pixel_scale change forces full re-present");
    let emitted = out.changed[0];
    assert_eq!(scene.presented(id).unwrap(), emitted, "reconstructed presented() matches 1.5x emitted pose");
    assert_ne!(emitted.rect, at_1x.rect, "1.5x snapping differs from 1.0x snapping");
}

#[test]
fn hot_track_slab_alloc_retire_and_live_compact_parity() {
    let mut compacted = Scene::new();
    let mut reference = Scene::new();

    // Resting nodes consume zero hot-track slab entries.
    let root = NodeId(1);
    let mover = NodeId(2);
    let fader = NodeId(3);
    let enterer = NodeId(4);
    compacted.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 800.0, 600.0)), Mount::Initial);
    reference.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 800.0, 600.0)), Mount::Initial);
    assert_eq!(compacted.nodes[compacted.slot(root).unwrap()].hot_slot, NONE);
    assert_eq!(compacted.hot_tracks.live_len(), 0);
    assert_eq!(compacted.hot_tracks.slots_capacity(), 0);

    // Populate 300 temporary nodes with hot tracks ahead of surviving nodes on `compacted`.
    let fast = Spring::new(0.25, 0.0);
    for i in 0..300u64 {
        let id = NodeId(4000 + i);
        compacted.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)).parent(root), Mount::Initial);
        compacted.seed_track(id, prop::OPACITY, 0.7);
        compacted.set_frame(id, Rect::new(8.0, i as f32 * 4.0, 40.0, 4.0), LayoutAnim::new(fast));
    }
    compacted.frame_at(0.0);
    reference.frame_at(0.0);
    assert_eq!(compacted.hot_tracks.live_len(), 300);
    assert!(compacted.hot_tracks.slots_capacity() >= 300);

    for s in [&mut compacted, &mut reference] {
        s.insert(mover, NodeSpec::new(Rect::new(10.0, 10.0, 100.0, 30.0)).parent(root), Mount::Initial);
        s.insert(fader, NodeSpec::new(Rect::new(10.0, 50.0, 100.0, 30.0)).parent(root), Mount::Initial);
        s.insert(
            enterer,
            NodeSpec::new(Rect::new(10.0, 90.0, 100.0, 30.0)).parent(root).transition(Transition::opacity()),
            Mount::Animated,
        );
    }

    // Unmount temporary nodes on `compacted`, leaving 3 live animating nodes with hot tracks.
    for i in 0..300u64 {
        compacted.unmount(NodeId(4000 + i));
    }
    let slow = Spring::new(0.6, 0.1);
    for s in [&mut compacted, &mut reference] {
        s.set_frame(mover, Rect::new(120.0, 40.0, 160.0, 44.0), LayoutAnim::new(slow));
        s.animate(mover, prop::OFFSET, Vec2::new(14.0, -8.0), slow);
        s.animate(fader, prop::OPACITY, 0.35, slow);
        s.frame_at(0.05);
    }

    let mover_frame_tid = compacted.store().track_id(mover, prop::FRAME).expect("mover FRAME track");
    let fader_op_tid = compacted.store().track_id(fader, prop::OPACITY).expect("fader OPACITY track");
    assert_eq!(compacted.hot_tracks.live_len(), 3, "exactly mover, fader, enterer hold hot slots");

    // Compact while animations run: hot slab shrinks without disturbing active TrackIds.
    compacted.shrink_to_live();
    assert_eq!(compacted.hot_tracks.live_len(), 3);
    assert!(
        compacted.hot_tracks.slots_capacity() <= 16,
        "hot track slab compacted while animating: {}",
        compacted.hot_tracks.slots_capacity()
    );
    assert!(compacted.store().contains(mover_frame_tid));
    assert!(compacted.store().contains(fader_op_tid));
    let bytes_once = compacted.estimated_bytes();
    compacted.shrink_to_live();
    assert_eq!(compacted.estimated_bytes(), bytes_once, "live compact is idempotent");

    // Step frame-by-frame to settle: exact parity against uncompacted reference.
    let mut t = 0.05;
    for step in 1..=600 {
        t = 0.05 + step as f64 / 120.0;
        let a = compacted.frame_at(t).animating;
        let b = reference.frame_at(t).animating;
        assert_eq!(a, b, "step {step}: animating flag diverged");
        for id in [root, mover, fader, enterer] {
            assert_eq!(compacted.presented(id), reference.presented(id), "step {step}: {id:?}");
        }
        if !a {
            break;
        }
    }
    assert!(!compacted.store().is_animating_any());

    // Partial retirement: `fader` stays at non-base 0.35 while `mover` returns `OFFSET` to base.
    compacted.animate(mover, prop::OFFSET, Vec2::ZERO, fast);
    compacted.frame_at(t + 3.0);
    compacted.shrink_to_live();
    assert_eq!(compacted.nodes[compacted.slot(mover).unwrap()].hot_slot, NONE, "mover retired FRAME & OFFSET");
    assert_eq!(compacted.nodes[compacted.slot(enterer).unwrap()].hot_slot, NONE, "enterer retired PRESENCE");
    assert_ne!(compacted.nodes[compacted.slot(fader).unwrap()].hot_slot, NONE, "fader keeps non-base OPACITY");
    assert_eq!(compacted.hot_tracks.live_len(), 1);

    // Return `fader` to base opacity 1.0 and retire: hot slab frees all heap capacity.
    compacted.animate(fader, prop::OPACITY, 1.0, fast);
    compacted.frame_at(t + 6.0);
    compacted.shrink_to_live();
    assert_eq!(compacted.nodes[compacted.slot(fader).unwrap()].hot_slot, NONE);
    assert_eq!(compacted.hot_tracks.live_len(), 0);
    assert_eq!(compacted.hot_tracks.slots_capacity(), 0);
}

#[test]
fn visual_table_default_zero_alloc_dedup_overflow_and_compaction() {
    let mut scene = Scene::new();
    // Default `(Corners::ZERO, Color::TRANSPARENT)` nodes share `VisualId::DEFAULT` with zero table alloc.
    for i in 0..200u64 {
        scene.insert(NodeId(i), NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)), Mount::Initial);
        let slot = scene.slot(NodeId(i)).unwrap();
        assert_eq!(scene.nodes[slot].visual, VisualId::DEFAULT);
    }
    assert_eq!(scene.visuals.len(), 0);
    assert_eq!(scene.visuals.entries_capacity(), 0);
    assert_eq!(scene.visuals.overflow_len(), 0);

    // Deduplicate custom visuals, keeping bitwise-distinct colors separate.
    let c_a = Color::rgba(0.2, 0.4, 0.8, 1.0);
    let r_a = Corners::all(8.0);
    let c_b = Color::rgba(0.9, 0.1, 0.3, 0.75);
    let r_b = Corners([2.0, 4.0, 6.0, 8.0]);
    let transparent_red = Color::rgba(1.0, 0.0, 0.0, 0.0);
    for i in 0..100u64 {
        let (r, c) = if i % 2 == 0 { (r_a, c_a) } else { (r_b, c_b) };
        scene.insert(
            NodeId(1000 + i),
            NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 20.0)).radius(r).fill(c),
            Mount::Initial,
        );
    }
    scene.insert(
        NodeId(2000),
        NodeSpec::new(Rect::new(0.0, 0.0, 40.0, 20.0)).fill(transparent_red),
        Mount::Initial,
    );
    // Slot 0 = default + 3 distinct custom pairs = 4 entries.
    assert_eq!(scene.visuals.len(), 4);
    assert_eq!(scene.visuals.overflow_len(), 0);
    scene.frame_at(0.0);
    assert_eq!(scene.presented(NodeId(1000)).unwrap().radius, r_a);
    assert_eq!(scene.presented(NodeId(1000)).unwrap().fill, c_a);
    assert_eq!(scene.presented(NodeId(1001)).unwrap().radius, r_b);
    assert_eq!(scene.presented(NodeId(1001)).unwrap().fill, c_b);
    assert_eq!(scene.presented(NodeId(2000)).unwrap().fill.r.to_bits(), transparent_red.r.to_bits());

    // Unmount all custom-visual nodes: `shrink_to_live()` drops VisualTable back to 0 capacity.
    for i in 0..100u64 {
        scene.unmount(NodeId(1000 + i));
    }
    scene.unmount(NodeId(2000));
    scene.shrink_to_live();
    assert_eq!(scene.visuals.len(), 0);
    assert_eq!(scene.visuals.entries_capacity(), 0);

    // Exercise > 65,534 custom visuals: overflow to `VisualId::OVERFLOW` and promote on compact.
    let mut table = VisualTable::new();
    assert_eq!(table.intern(NodeId(0), Corners::ZERO, Color::TRANSPARENT), VisualId::DEFAULT);
    let mut overflow_node = NodeId(0);
    let mut overflow_visual = (Corners::ZERO, Color::TRANSPARENT);
    let mut overflow_vid = VisualId::OVERFLOW;
    for i in 1..=(u16::MAX as u32 + 1) {
        let r = Corners([i as f32, 0.0, 0.0, 0.0]);
        let c = Color::rgba(0.5, 0.25, 0.75, 1.0);
        let nid = NodeId(10_000 + u64::from(i));
        let vid = table.intern(nid, r, c);
        assert_eq!(table.get(vid, nid), (r, c));
        if i == u16::MAX as u32 {
            overflow_node = nid;
            overflow_visual = (r, c);
            overflow_vid = vid;
        }
    }
    assert_eq!(table.len(), u16::MAX as usize, "slot 0 default + 65,534 custom entries");
    assert_eq!(overflow_vid, VisualId::OVERFLOW);
    assert_eq!(table.overflow_len(), 2);
    assert_eq!(table.intern(NodeId(99_999), Corners::ZERO, Color::TRANSPARENT), VisualId::DEFAULT);

    let second_overflow = NodeId(10_000 + u64::from(u16::MAX) + 1);
    table.release(VisualId::OVERFLOW, second_overflow);
    assert_eq!(table.overflow_len(), 1);

    let mut compact_scene = Scene::new();
    compact_scene.insert(overflow_node, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    compact_scene.visuals = table;
    compact_scene.nodes[0].visual = overflow_vid;
    compact_scene.visuals.compact(&mut compact_scene.nodes);
    assert_eq!(compact_scene.visuals.len(), 2, "slot 0 default + promoted live overflow entry");
    assert_eq!(compact_scene.visuals.overflow_len(), 0);
    assert_ne!(compact_scene.nodes[0].visual, VisualId::OVERFLOW);
    assert_eq!(compact_scene.node_visual(0), overflow_visual);

    // Bit-exact separation for signed `-0.0` and distinct `NaN` payloads (inline and overflow).
    let neg_zero_r = Corners([-0.0, 0.0, 0.0, 0.0]);
    let neg_zero_c = Color::rgba(-0.0, 0.0, 0.0, 0.0);
    let nan_a = Corners([f32::from_bits(0x7fc0_0001), 0.0, 0.0, 0.0]);
    let nan_b = Corners([f32::from_bits(0x7fc0_0002), 0.0, 0.0, 0.0]);
    let mut bit_table = VisualTable::new();
    let v_neg = bit_table.intern(NodeId(1), neg_zero_r, neg_zero_c);
    let v_nan_a = bit_table.intern(NodeId(2), nan_a, Color::TRANSPARENT);
    let v_nan_b = bit_table.intern(NodeId(3), nan_b, Color::TRANSPARENT);
    assert_ne!(v_neg, VisualId::DEFAULT, "signed -0.0 must not alias default +0.0");
    assert_ne!(v_nan_a, v_nan_b, "distinct NaN payloads must stay distinct");
    let (got_neg_r, got_neg_c) = bit_table.get(v_neg, NodeId(1));
    assert_eq!(got_neg_r.0[0].to_bits(), (-0.0_f32).to_bits());
    assert_eq!(got_neg_c.r.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(bit_table.get(v_nan_a, NodeId(2)).0.0[0].to_bits(), 0x7fc0_0001);
    assert_eq!(bit_table.get(v_nan_b, NodeId(3)).0.0[0].to_bits(), 0x7fc0_0002);

    // Overflow bit-exactness for `-0.0` and distinct `NaN` payloads past 65,534 custom entries.
    let mut full_table = VisualTable::new();
    for i in 1..(u16::MAX as u32) {
        let _ = full_table.intern(
            NodeId(50_000 + u64::from(i)),
            Corners([i as f32, 0.0, 0.0, 0.0]),
            Color::WHITE,
        );
    }
    let ov_neg_id = NodeId(900_001);
    let ov_nan_a_id = NodeId(900_002);
    let ov_nan_b_id = NodeId(900_003);
    assert_eq!(full_table.intern(ov_neg_id, neg_zero_r, neg_zero_c), VisualId::OVERFLOW);
    assert_eq!(full_table.intern(ov_nan_a_id, nan_a, Color::TRANSPARENT), VisualId::OVERFLOW);
    assert_eq!(full_table.intern(ov_nan_b_id, nan_b, Color::TRANSPARENT), VisualId::OVERFLOW);
    let (ov_r, ov_c) = full_table.get(VisualId::OVERFLOW, ov_neg_id);
    assert_eq!(ov_r.0[0].to_bits(), (-0.0_f32).to_bits());
    assert_eq!(ov_c.r.to_bits(), (-0.0_f32).to_bits());
    assert_eq!(full_table.get(VisualId::OVERFLOW, ov_nan_a_id).0.0[0].to_bits(), 0x7fc0_0001);
    assert_eq!(full_table.get(VisualId::OVERFLOW, ov_nan_b_id).0.0[0].to_bits(), 0x7fc0_0002);
}

#[test]
fn direct_store_mut_remove_prunes_stale_hot_slot_while_animating() {
    let mut scene = Scene::new();
    let root = NodeId(1);
    let victim = NodeId(2);
    let runner = NodeId(3);
    let reuser = NodeId(4);
    scene.insert(root, NodeSpec::new(Rect::new(0.0, 0.0, 800.0, 600.0)), Mount::Initial);
    for i in 0..200u64 {
        let id = NodeId(7000 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)).parent(root), Mount::Initial);
        scene.seed_track(id, prop::OPACITY, 0.8);
    }
    scene.insert(victim, NodeSpec::new(Rect::new(10.0, 10.0, 80.0, 24.0)).parent(root), Mount::Initial);
    scene.insert(runner, NodeSpec::new(Rect::new(10.0, 40.0, 80.0, 24.0)).parent(root), Mount::Initial);
    scene.insert(reuser, NodeSpec::new(Rect::new(10.0, 70.0, 80.0, 24.0)).parent(root), Mount::Initial);
    scene.seed_track(victim, prop::OPACITY, 0.5);
    scene.animate(runner, prop::OPACITY, 0.25, Spring::new(0.6, 0.0));
    scene.frame_at(0.05);
    for i in 0..200u64 {
        scene.unmount(NodeId(7000 + i));
    }
    assert_ne!(scene.nodes[scene.slot(victim).unwrap()].hot_slot, NONE);
    assert_eq!(scene.hot_tracks.live_len(), 2);

    // Directly remove `victim`'s track via `store_mut()` and reuse its track slot with a bumped
    // generation while `runner` is still actively animating.
    scene.store_mut().remove(victim, prop::OPACITY);
    scene.store_mut().set(reuser, prop::SCALE, 1.25);
    assert!(scene.store().is_animating_any());

    scene.shrink_to_live();
    let victim_slot = scene.slot(victim).unwrap();
    assert_eq!(scene.nodes[victim_slot].hot_slot, NONE, "stale hot_slot pruned while animating");
    assert_eq!(scene.nodes[victim_slot].track_mask, 0, "stale track_mask bit cleared");
    assert_eq!(scene.hot_tracks.live_len(), 1, "only live animating runner retains a hot slot");
    assert!(scene.hot_tracks.slots_capacity() <= 16, "hot slab compacted around runner");
    assert_eq!(scene.get(reuser, prop::SCALE), Some(1.25), "generation-reused store track untouched");

    // `runner` finishes cleanly to its target opacity.
    let done = scene.frame_at(4.0);
    assert!(!done.animating);
    assert!((scene.presented(runner).unwrap().opacity - 0.25).abs() < 1e-3);
}

#[test]
fn sparse_reveal_anchor_and_ride_vertical_remap_across_shrink_to_live() {
    let mut compacted = Scene::new();
    let mut reference = Scene::new();

    let parent = NodeId(1);
    let wiped = NodeId(2);
    let anchored = NodeId(3);
    let rider = NodeId(4);
    let bottom_rider = NodeId(5);

    // Dead holes before and between live nodes on `compacted` force physical slot relocation.
    for i in 0..250u64 {
        compacted.insert(NodeId(8000 + i), NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)), Mount::Initial);
    }
    assert!(compacted.reveals.is_empty() && compacted.reveals.capacity() == 0);
    assert!(compacted.anchors.is_empty() && compacted.anchors.capacity() == 0);
    assert!(compacted.ride_verticals.is_empty() && compacted.ride_verticals.capacity() == 0);

    for s in [&mut compacted, &mut reference] {
        s.insert(parent, NodeSpec::new(Rect::new(10.0, 20.0, 300.0, 200.0)), Mount::Initial);
    }
    for i in 250..500u64 {
        compacted.insert(
            NodeId(8000 + i),
            NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)).parent(parent),
            Mount::Initial,
        );
    }
    let anchor_in = Vec2::new(0.2, 0.8);
    let anchor_out = Vec2::new(0.9, 0.1);
    for s in [&mut compacted, &mut reference] {
        s.insert(
            wiped,
            NodeSpec::new(Rect::new(12.0, 16.0, 140.0, 48.0)).parent(parent).transition(Transition::reveal(Edge::Top)),
            Mount::Animated,
        );
        s.insert(
            anchored,
            NodeSpec::new(Rect::new(20.0, 70.0, 100.0, 40.0))
                .parent(parent)
                .transition(Transition::asymmetric(
                    Transition::scale_anchor(0.92, anchor_in),
                    Transition::scale_anchor(0.95, anchor_out),
                )),
            Mount::Initial,
        );
        s.insert(rider, NodeSpec::new(Rect::new(220.0, 80.0, 60.0, 24.0)).parent(parent), Mount::Initial);
        s.insert(bottom_rider, NodeSpec::new(Rect::new(20.0, 160.0, 80.0, 24.0)).parent(parent), Mount::Initial);
        s.set_ride_trailing(rider, true);
        s.set_ride_vertical(rider, 0.5);
        s.set_ride_vertical(bottom_rider, 1.0);
        s.frame_at(0.0);
    }

    let wiped_slot_before = compacted.slot(wiped).unwrap();
    let anchored_slot_before = compacted.slot(anchored).unwrap();
    let rider_slot_before = compacted.slot(rider).unwrap();
    let bottom_slot_before = compacted.slot(bottom_rider).unwrap();
    for i in 0..500u64 {
        compacted.unmount(NodeId(8000 + i));
    }

    let slow = Spring::new(0.5, 0.0);
    for s in [&mut compacted, &mut reference] {
        s.set_frame(parent, Rect::new(10.0, 20.0, 420.0, 320.0), LayoutAnim::new(slow));
        s.animate(anchored, prop::SCALE, 1.15, slow);
        s.frame_at(0.05);
    }

    compacted.shrink_to_live();
    assert!(compacted.slot(wiped).unwrap() < wiped_slot_before);
    assert!(compacted.slot(anchored).unwrap() < anchored_slot_before);
    assert!(compacted.slot(rider).unwrap() < rider_slot_before);
    assert!(compacted.slot(bottom_rider).unwrap() < bottom_slot_before);
    assert_eq!(compacted.reveals.len(), 1);
    assert_eq!(compacted.anchors.len(), 1);
    assert_eq!(compacted.ride_verticals.len(), 2);
    assert_eq!(compacted.anchor_frac(anchored), Some(anchor_in));
    assert_eq!(compacted.ride_vertical(rider), 0.5);
    assert_eq!(compacted.ride_vertical(bottom_rider), 1.0);

    // Every frame through settle matches the uncompacted reference bit-for-bit.
    let ids = [parent, wiped, anchored, rider, bottom_rider];
    for step in 1..=600 {
        let t = 0.05 + step as f64 / 120.0;
        let a = compacted.frame_at(t).animating;
        let b = reference.frame_at(t).animating;
        assert_eq!(a, b, "step {step}: animating flag diverged");
        for id in ids {
            assert_eq!(compacted.presented(id), reference.presented(id), "step {step}: {id:?}");
        }
        if !a {
            break;
        }
    }

    // Resetting `ride_vertical` to 0 and unmounting sparse nodes frees every sparse map to 0 capacity.
    compacted.set_ride_vertical(rider, 0.0);
    assert_eq!(compacted.ride_vertical(rider), 0.0);
    assert_eq!(compacted.ride_verticals.len(), 1);
    compacted.unmount(wiped);
    compacted.unmount(anchored);
    compacted.unmount(bottom_rider);
    compacted.shrink_to_live();
    assert!(compacted.reveals.is_empty() && compacted.reveals.capacity() == 0);
    assert!(compacted.anchors.is_empty() && compacted.anchors.capacity() == 0);
    assert!(compacted.ride_verticals.is_empty() && compacted.ride_verticals.capacity() == 0);
}

#[test]
fn idle_compaction_prunes_stale_cold_and_presence_opacity_handles_after_slot_reuse() {
    let mut scene = Scene::new();
    let box_rect = Rect::new(0.0, 0.0, 40.0, 40.0);
    let base_radius = Corners::all(2.0);
    let node_a = NodeId(1);
    let node_b_radius = NodeId(2);
    let node_b_presence = NodeId(3);
    let survivor = NodeId(4);

    // Dead leading tracks so `compact_with_remap` triggers full idle compaction and relocation.
    for i in 0..200u64 {
        let id = NodeId(9000 + i);
        scene.insert(id, NodeSpec::new(box_rect), Mount::Initial);
        scene.seed_track(id, prop::OPACITY, 0.5);
    }

    scene.insert(
        node_a,
        NodeSpec::new(box_rect).radius(base_radius).transition(Transition::opacity()),
        Mount::Initial,
    );
    scene.insert(node_b_radius, NodeSpec::new(box_rect), Mount::Initial);
    scene.insert(node_b_presence, NodeSpec::new(box_rect), Mount::Initial);
    scene.insert(survivor, NodeSpec::new(box_rect), Mount::Initial);

    scene.seed_track(node_a, prop::RADIUS, Corners::all(12.0));
    scene.set(node_a, prop::PRESENCE_OPACITY, 0.4);
    scene.seed_track(survivor, prop::OPACITY, 0.8);
    scene.frame_at(0.0);

    let old_radius = scene.store().track_id(node_a, prop::RADIUS).expect("node_a radius track");
    let old_presence_opacity =
        scene.store().track_id(node_a, prop::PRESENCE_OPACITY).expect("node_a presence opacity track");
    let survivor_old = scene.store().track_id(survivor, prop::OPACITY).expect("survivor opacity track");
    let a_slot_before = scene.slot(node_a).expect("node_a active");
    assert_eq!(scene.node_track(a_slot_before, prop::RADIUS.id), Some(old_radius));
    assert_eq!(scene.presence_opacity_tracks.get(&node_a.0).copied(), Some(old_presence_opacity));

    // Drop fillers first so removing `node_a`'s two tracks leaves their slots on top of `track_free`.
    for i in 0..200u64 {
        scene.unmount(NodeId(9000 + i));
    }
    scene.store_mut().remove(node_a, prop::RADIUS);
    scene.store_mut().remove(node_a, prop::PRESENCE_OPACITY);

    // Reuse both freed slots with scene-owned 1-lane `OPACITY` tracks (LIFO order).
    scene.seed_track(node_b_presence, prop::OPACITY, 0.25);
    scene.seed_track(node_b_radius, prop::OPACITY, 0.35);
    let b_presence_id = scene.store().track_id(node_b_presence, prop::OPACITY).expect("b_presence track");
    let b_radius_id = scene.store().track_id(node_b_radius, prop::OPACITY).expect("b_radius track");
    assert_eq!(b_presence_id.index_usize(), old_presence_opacity.index_usize());
    assert_eq!(b_radius_id.index_usize(), old_radius.index_usize());
    assert_ne!(b_presence_id, old_presence_opacity);
    assert_ne!(b_radius_id, old_radius);
    assert_eq!(scene.store().active_len(), 0);

    // Idle compaction compacts `AnimationStore` and must prune `node_a`'s stale handles instead of
    // re-stamping them onto the new 1-lane occupants of those indices, without bumping
    // `mutation_gen()`.
    let gen_before = scene.mutation_gen();
    scene.shrink_to_live();
    assert_eq!(scene.mutation_gen(), gen_before, "pruning stale handles must not bump mutation_gen");

    let survivor_new = scene.store().track_id(survivor, prop::OPACITY).expect("remapped survivor");
    assert!(survivor_new.index_usize() < survivor_old.index_usize(), "full idle compaction ran");
    let a_slot = scene.slot(node_a).expect("node_a still active");
    assert_eq!(scene.node_track(a_slot, prop::RADIUS.id), None, "stale cold RADIUS handle pruned");
    assert_eq!(
        scene.nodes[a_slot].track_mask & (1u16 << prop::RADIUS.id.0),
        0,
        "stale cold RADIUS track_mask bit cleared"
    );
    assert!(scene.cold_tracks.is_empty(), "cold_tracks drained of stale entry");
    assert!(
        !scene.presence_opacity_tracks.contains_key(&node_a.0),
        "stale presence_opacity_tracks handle pruned"
    );
    assert!(scene.presence_opacity_tracks.is_empty());

    // Pruning marks `node_a` dirty, so the next normal frame automatically re-presents its base
    // radius (`2.0`, not stale `12.0`) and opacity and emits `node_a` in `changed()` and
    // `paint_changed()` without panicking in `Corners::read_lanes` or aliasing either 1-lane track.
    scene.frame_at(0.1);
    let emitted_a =
        scene.changed().iter().find(|p| p.node == node_a).expect("pruned node_a emitted in changed()");
    assert_eq!(emitted_a.radius, base_radius);
    assert!(scene.paint_changed().contains(&node_a), "pruned node_a emitted in paint_changed()");
    let presented_a = scene.presented(node_a).expect("node_a presented");
    assert_eq!(presented_a.radius, base_radius);
    assert!((presented_a.opacity - 1.0).abs() < 1e-6);
    assert!((scene.presence_opacity_value(a_slot, 0.75) - 0.75).abs() < 1e-6);
    assert!((scene.presented(node_b_presence).expect("b_presence").opacity - 0.25).abs() < 1e-6);
    assert!((scene.presented(node_b_radius).expect("b_radius").opacity - 0.35).abs() < 1e-6);

    // Whole-store replacement recreating exact `(index, generation)` pairs for a different
    // `(node, prop)` owner is also pruned before retirement and remap, re-dirtying a clean node.
    let mut replaced = Scene::new();
    replaced.insert(node_a, NodeSpec::new(box_rect).radius(base_radius), Mount::Initial);
    replaced.insert(node_b_radius, NodeSpec::new(box_rect), Mount::Initial);
    replaced.seed_track(node_a, prop::RADIUS, Corners::all(16.0));
    replaced.seed_track(node_a, prop::OPACITY, 0.6);
    replaced.set(node_a, prop::PRESENCE_OPACITY, 0.5);
    replaced.frame_at(0.0);
    let prev_r = replaced.store().track_id(node_a, prop::RADIUS).unwrap();
    let prev_o = replaced.store().track_id(node_a, prop::OPACITY).unwrap();
    let prev_p = replaced.store().track_id(node_a, prop::PRESENCE_OPACITY).unwrap();

    *replaced.store_mut() = crate::store::AnimationStore::new();
    assert_eq!(replaced.store_mut().set(node_b_radius, prop::OPACITY, 1.0), prev_r);
    assert_eq!(replaced.store_mut().set(node_b_radius, prop::SCALE, 1.0), prev_o);
    assert_eq!(replaced.store_mut().set(node_b_radius, prop::BLUR, 1.0), prev_p);
    replaced.store_mut().set_scene_owned(prev_r, true);
    replaced.store_mut().set_scene_owned(prev_o, true);
    replaced.store_mut().set_scene_owned(prev_p, true);
    replaced.store_mut().tick();
    replaced.shrink_to_live();

    let ra_slot = replaced.slot(node_a).expect("node_a active after store replace");
    assert_eq!(replaced.nodes[ra_slot].hot_slot, NONE, "replaced-store hot handle pruned");
    assert_eq!(replaced.nodes[ra_slot].track_mask, 0, "replaced-store track_mask cleared");
    assert!(replaced.cold_tracks.is_empty());
    assert!(replaced.presence_opacity_tracks.is_empty());
    assert_eq!(replaced.store().get(node_b_radius, prop::OPACITY), Some(1.0));
    assert_eq!(replaced.store().get(node_b_radius, prop::SCALE), Some(1.0));
    assert_eq!(replaced.store().get(node_b_radius, prop::BLUR), Some(1.0));
    replaced.frame_at(0.1);
    let emitted_ra = replaced
        .changed()
        .iter()
        .find(|p| p.node == node_a)
        .expect("replaced-store pruned node_a emitted in changed()");
    assert_eq!(emitted_ra.radius, base_radius);
    assert!(replaced.paint_changed().contains(&node_a), "replaced-store pruned node_a in paint_changed()");
    let presented_ra = replaced.presented(node_a).expect("node_a presented after replace");
    assert_eq!(presented_ra.radius, base_radius);
    assert!((presented_ra.opacity - 1.0).abs() < 1e-6);
}
