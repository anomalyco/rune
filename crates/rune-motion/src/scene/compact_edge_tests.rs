use crate::scene::intern::{TransitionId, TransitionTable};
use crate::scene::storage::PresenceSlot;
use crate::{
    AnimExt, Choreography, Color, Cue, Curve, LayoutAnim, MotionEvent, Mount, NodeId, NodeSpec,
    Rect, Scene, Spring, Transition, Vec2, Velocity, prop,
};

#[test]
fn active_lane_compaction_preserves_external_choreography_and_track_ids() {
    let mut scene = Scene::new();
    for i in 0..500u64 {
        let id = NodeId(5000 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 40.0, 4.0)), Mount::Initial);
        scene.set(id, prop::OPACITY, 0.5);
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

    // Once s1 settles, s2 fires cleanly and reaches its exact target.
    scene.set_time(2.5);
    scene.frame();
    choreo.tick(scene.store_mut());
    assert!(choreo.start_time(s2).is_some(), "s2 starts once s1 settles");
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
    scene.set(done_node, prop::OPACITY, 0.9);
    for i in 0..200u64 {
        let id = NodeId(100 + i);
        scene.insert(id, NodeSpec::new(Rect::new(0.0, i as f32 * 4.0, 20.0, 4.0)), Mount::Initial);
        scene.set(id, prop::OPACITY, 0.8);
    }
    let survivor = NodeId(999);
    scene.insert(survivor, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 20.0)), Mount::Initial);
    scene.set(survivor, prop::OPACITY, 0.7);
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
    empty_scene.set(dying, prop::OPACITY, 0.9);
    for i in 0..200u64 {
        let id = NodeId(100 + i);
        empty_scene.insert(id, NodeSpec::new(Rect::new(0.0, 0.0, 20.0, 4.0)), Mount::Initial);
        empty_scene.set(id, prop::OPACITY, 0.6);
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
    empty_scene.set(fresh, prop::OPACITY, 0.25);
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
    scene.set(id, prop::OPACITY, 0.85);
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
    scene.set(temp, prop::OPACITY, 0.5);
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
