use super::*;
use crate::props::prop;
use crate::value::Vec2;

const TEST_X: Prop<f32> = Prop::custom(91, PropClass::Spatial);
const TEST_XY: Prop<Vec2> = Prop::custom(92, PropClass::Spatial);

fn assert_all_empty_queries(store: &AnimationStore, node: NodeId) {
    assert_eq!(store.track_len(), 0);
    assert_eq!(store.active_len(), 0);
    assert_eq!(store.get(node, TEST_X), None);
    assert_eq!(store.get(node, prop::OPACITY), None);
    assert_eq!(store.velocity(node, TEST_X), None);
    assert_eq!(store.sample(node, TEST_X), None);
    assert_eq!(store.sample_velocity(node, TEST_X), None);
    assert_eq!(store.sample_if_moving_at(node, TEST_X, 0.5), None);
    assert_eq!(store.origin(node, TEST_X), None);
    assert_eq!(store.target(node, TEST_X), None);
    assert!(!store.has(node, TEST_X));
    assert!(!store.is_animating(node, TEST_X));
    assert!(!store.is_moving(node, TEST_X));
    assert!(!store.is_lane_animating(node, TEST_XY, 0));
    assert!(!store.is_node_animating(node));
    assert!(!store.is_reflowing(node, TEST_X));
    assert_eq!(store.track_id(node, TEST_X), None);
}

#[test]
fn empty_store_fast_outs_match_populated_then_cleared_store() {
    let n1 = NodeId(1);
    let n2 = NodeId(42);

    // 1. Fresh empty store.
    let mut fresh = AnimationStore::new();
    assert_all_empty_queries(&fresh, n1);
    assert_all_empty_queries(&fresh, n2);
    // Mutation no-ops on empty store must not panic or allocate tracks.
    fresh.mark_reflow(n1, TEST_X);
    fresh.remove(n1, TEST_X);
    fresh.remove_node(n1);
    assert_all_empty_queries(&fresh, n1);

    // 2. Populated, animated, reflow-marked, then cleared store.
    let mut cleared = AnimationStore::new();
    cleared.set(n1, TEST_X, 10.0);
    cleared.animate(n1, TEST_X, 100.0, Spring::SMOOTH);
    cleared.mark_reflow(n1, TEST_X);
    cleared.set(n2, TEST_XY, Vec2::new(1.0, 2.0));
    cleared.animate(n2, TEST_XY, Vec2::new(20.0, 30.0), Spring::SMOOTH);
    cleared.tick_at(0.05);
    assert_eq!(cleared.track_len(), 2);
    assert_eq!(cleared.active_len(), 2);
    assert!(cleared.has(n1, TEST_X));
    assert!(cleared.is_animating(n1, TEST_X));
    assert!(cleared.is_moving(n1, TEST_X));
    assert!(cleared.is_lane_animating(n2, TEST_XY, 0));
    assert!(cleared.is_node_animating(n1));
    assert!(cleared.is_reflowing(n1, TEST_X));
    assert!(cleared.sample_if_moving_at(n1, TEST_X, 0.08).is_some());

    // Remove via both `remove` and `remove_node`, verify queries match `fresh` identically.
    cleared.remove(n1, TEST_X);
    assert_eq!(cleared.track_len(), 1);
    cleared.remove_node(n2);
    assert_all_empty_queries(&cleared, n1);
    assert_all_empty_queries(&cleared, n2);

    // Also verify after compaction.
    cleared.compact_with_remap();
    assert_all_empty_queries(&cleared, n1);
    assert_all_empty_queries(&cleared, n2);
}

#[test]
fn dormant_settled_tracks_fast_out_active_queries_while_preserving_read_values() {
    let node = NodeId(7);
    let mut store = AnimationStore::new();
    store.set(node, TEST_X, 0.0);
    store.animate(node, TEST_X, 50.0, Spring::SMOOTH);
    store.tick_at(5.0);

    // Track is live (dormant), `active_len == 0`.
    assert_eq!(store.track_len(), 1);
    assert_eq!(store.active_len(), 0);
    assert!(store.has(node, TEST_X));
    assert_eq!(store.get(node, TEST_X), Some(50.0));
    assert_eq!(store.target(node, TEST_X), Some(50.0));
    assert_eq!(store.origin(node, TEST_X), Some(50.0));
    assert_eq!(store.velocity(node, TEST_X), Some(0.0));
    assert_eq!(store.sample(node, TEST_X), Some(50.0));
    assert_eq!(store.sample_velocity(node, TEST_X), Some(0.0));
    assert!(store.track_id(node, TEST_X).is_some());

    // All active-only queries fast-out cleanly on `active.is_empty()`.
    assert!(!store.is_animating(node, TEST_X));
    assert!(!store.is_moving(node, TEST_X));
    assert!(!store.is_lane_animating(node, TEST_X, 0));
    assert!(!store.is_node_animating(node));
    assert!(!store.is_reflowing(node, TEST_X));
    assert_eq!(store.sample_if_moving_at(node, TEST_X, 5.1), None);
    store.mark_reflow(node, TEST_X);
    assert!(!store.is_reflowing(node, TEST_X));
}

#[test]
fn pre_compaction_dead_track_ids_never_alias_survivors_or_fresh_allocations() {
    use crate::scene::{Mount, NodeSpec, Scene};
    use crate::value::Rect;

    // 1. `live_tracks > 0` compaction in `Scene` (all tracks `scene_owned`).
    let mut scene = Scene::new();
    let stay = NodeId(1);
    let dead = NodeId(2);
    let survivor = NodeId(500);
    let box_rect = Rect::new(0.0, 0.0, 20.0, 20.0);
    scene.insert(stay, NodeSpec::new(box_rect), Mount::Initial);
    scene.seed_track(stay, prop::OPACITY, 0.25);
    scene.insert(dead, NodeSpec::new(box_rect), Mount::Initial);
    scene.seed_track(dead, prop::OPACITY, 0.35);
    for i in 10..210u64 {
        let id = NodeId(i);
        scene.insert(id, NodeSpec::new(box_rect), Mount::Initial);
        scene.seed_track(id, prop::OPACITY, 0.5);
    }
    scene.insert(survivor, NodeSpec::new(box_rect), Mount::Initial);
    scene.seed_track(survivor, prop::OPACITY, 0.75);
    scene.set(survivor, prop::SCALE, 1.25);
    scene.frame_at(0.0);

    let stay_id = scene.store().track_id(stay, prop::OPACITY).expect("stay opacity track");
    let dead_id = scene.store().track_id(dead, prop::OPACITY).expect("dead opacity track");
    let survivor_op_old = scene.store().track_id(survivor, prop::OPACITY).expect("survivor opacity");
    let survivor_sc_old = scene.store().track_id(survivor, prop::SCALE).expect("survivor scale");

    scene.animate(survivor, prop::OPACITY, 0.6, Curve::linear(0.05));
    scene.frame_at(0.1);
    assert_eq!(scene.store().active_len(), 0);

    scene.unmount(dead);
    for i in 10..210u64 {
        scene.unmount(NodeId(i));
    }
    scene.shrink_to_live();

    let survivor_op_new = scene.store().track_id(survivor, prop::OPACITY).expect("remapped opacity");
    let survivor_sc_new = scene.store().track_id(survivor, prop::SCALE).expect("remapped scale");
    assert_eq!(scene.store().track_id(stay, prop::OPACITY), Some(stay_id));
    assert!(scene.store().contains(stay_id));
    assert_eq!(survivor_op_new.index_usize(), dead_id.index_usize());
    assert!(survivor_op_new.generation_raw() > dead_id.generation_raw());
    assert!(survivor_sc_new.generation_raw() > dead_id.generation_raw());
    assert!(!scene.store().contains(dead_id), "dead handle must not alias relocated survivor");
    assert!(!scene.store().contains(survivor_op_old), "pre-relocation handle must not remain valid");
    assert!(!scene.store().contains(survivor_sc_old));
    assert!(scene.store().contains(survivor_op_new));
    assert!(scene.store().contains(survivor_sc_new));

    let settled_track = scene
        .store()
        .events()
        .iter()
        .find_map(|ev| match *ev {
            MotionEvent::Settled { track, node, prop: ev_prop } if node == survivor && ev_prop == prop::OPACITY.id => Some(track),
            _ => None,
        })
        .expect("survivor Settled event retained");
    assert_eq!(settled_track, survivor_op_new, "Settled event remaps both index and generation");

    // Second shrink_to_live is idempotent: zero reallocations and no generation bump.
    let gen_after = scene.store().min_generation;
    let ptr_after = scene.store().t_meta.as_ptr();
    let bytes_after = scene.store().estimated_bytes();
    scene.shrink_to_live();
    assert_eq!(scene.store().min_generation, gen_after);
    assert_eq!(scene.store().t_meta.as_ptr(), ptr_after);
    assert_eq!(scene.store().estimated_bytes(), bytes_after);
    assert_eq!(scene.store().track_id(survivor, prop::OPACITY), Some(survivor_op_new));

    // Cached hot (OPACITY) and cold (SCALE) handles in Scene stay valid on subsequent re-present.
    scene.set(survivor, prop::BLUR, 2.0);
    scene.frame_at(0.2);
    let presented = scene.presented(survivor).expect("survivor presented");
    assert!((presented.opacity - 0.6).abs() < 1e-6);
    assert!((presented.transform.scale.x - 1.25).abs() < 1e-6);

    // 2. `live_tracks == 0` compaction prevents aliasing fresh allocations and wraps MAX -> MIN.
    let mut store = AnimationStore::new();
    for i in 0..150u64 {
        store.set(NodeId(i), TEST_X, i as f32);
    }
    let first_dead = store.track_id(NodeId(0), TEST_X).expect("slot 0 track");
    for i in 0..150u64 {
        store.remove(NodeId(i), TEST_X);
    }
    assert!(store.compact_with_remap().is_some());
    let empty_gen = store.min_generation;
    assert_eq!(store.compact_with_remap(), None, "second empty compact is a no-op");
    assert_eq!(store.min_generation, empty_gen);

    let fresh = store.set(NodeId(999), TEST_X, 7.0);
    assert_eq!(fresh.index_usize(), 0);
    assert!(fresh.generation_raw() > first_dead.generation_raw());
    assert!(!store.contains(first_dead));
    assert!(store.contains(fresh));

    for i in 0..150u64 {
        store.set(NodeId(1000 + i), TEST_X, i as f32);
    }
    store.set_track_generation_for_test(fresh, NonZeroU32::MAX);
    store.remove(NodeId(999), TEST_X);
    for i in 0..150u64 {
        store.remove(NodeId(1000 + i), TEST_X);
    }
    // Wrapping `u32::MAX -> 1` only skips `0` to preserve `NonZeroU32` niche-packing; it does not
    // guarantee infinite ABA prevention once all 2^32 - 1 non-zero generations have been exhausted.
    assert!(store.compact_with_remap().is_some());
    assert_eq!(store.min_generation, NonZeroU32::MIN, "u32::MAX wraps cleanly to 1");
    let wrapped = store.set(NodeId(2000), TEST_X, 9.0);
    assert_eq!(wrapped.generation_raw(), 1);
}

#[test]
fn idle_shrink_to_live_preserves_live_external_and_phase_animator_track_ids() {
    use crate::choreo::{PhaseAnimator, When};
    use crate::scene::{Mount, NodeSpec, Scene};
    use crate::value::Rect;

    let mut scene = Scene::new();
    let box_rect = Rect::new(0.0, 0.0, 20.0, 20.0);
    for i in 1000..1200u64 {
        let id = NodeId(i);
        scene.insert(id, NodeSpec::new(box_rect), Mount::Initial);
        scene.seed_track(id, prop::OPACITY, 0.5);
    }

    let ext_node = NodeId(1);
    let phase_node = NodeId(2);
    scene.insert(ext_node, NodeSpec::new(box_rect), Mount::Initial);
    scene.insert(phase_node, NodeSpec::new(box_rect), Mount::Initial);
    let ext_id = scene.store_mut().set(ext_node, TEST_X, 10.0);

    let mut ph = PhaseAnimator::new()
        .phase(|ops| {
            ops.animate(phase_node, prop::OPACITY, 1.0, Curve::linear(0.05));
        })
        .phase(|ops| {
            ops.animate(phase_node, prop::OPACITY, 0.2, Curve::linear(0.05));
        })
        .phase(|ops| {
            ops.animate(phase_node, prop::OPACITY, 0.9, Curve::linear(0.05));
        })
        .advance_on(When::Settled)
        .hold(0.5)
        .once();
    scene.set_time(0.0);
    ph.tick(scene.store_mut());
    assert_eq!(ph.current(), 1);
    let phase_id = scene.store().track_id(phase_node, prop::OPACITY).expect("phase track");

    // Trailing scene-owned tracks beyond the live external tracks.
    for i in 2000..2200u64 {
        let id = NodeId(i);
        scene.insert(id, NodeSpec::new(box_rect), Mount::Initial);
        scene.seed_track(id, prop::OPACITY, 0.5);
    }
    let trailing_dead = scene.store().track_id(NodeId(2199), prop::OPACITY).expect("trailing track");

    // Let phase 1 settle so the animator sits in its idle 0.5 s hold (`active_len == 0`).
    scene.frame_at(0.1);
    assert_eq!(scene.store().active_len(), 0);
    scene.set_time(0.1);
    ph.tick(scene.store_mut());

    let peak_lane_cap = scene.store().lane_capacity();
    let peak_index_cap = scene.store().index.capacity();
    let peak_head_cap = scene.store().node_head.capacity();
    for i in 1000..1200u64 {
        scene.unmount(NodeId(i));
    }
    for i in 2000..2200u64 {
        scene.unmount(NodeId(i));
    }

    scene.shrink_to_live();
    assert!(scene.store().contains(ext_id), "external TrackId stays valid across idle shrink");
    assert_eq!(scene.store().track_id(ext_node, TEST_X), Some(ext_id));
    assert!(scene.store().contains(phase_id), "PhaseAnimator TrackId stays valid across hold shrink");
    assert_eq!(scene.store().track_id(phase_node, prop::OPACITY), Some(phase_id));
    assert_eq!(scene.store().t_meta.len(), ext_id.index_usize().max(phase_id.index_usize()) + 1);
    assert!(scene.store().lane_capacity() < peak_lane_cap / 2);
    assert!(scene.store().index.capacity() < peak_index_cap);
    assert!(scene.store().node_head.capacity() < peak_head_cap);
    assert!(!scene.store().contains(trailing_dead));

    // Second idle shrink with external tracks is idempotent (no further min_generation bump).
    let gen_after = scene.store().min_generation;
    let bytes_after = scene.store().estimated_bytes();
    scene.shrink_to_live();
    assert_eq!(scene.store().min_generation, gen_after);
    assert_eq!(scene.store().estimated_bytes(), bytes_after);

    // PhaseAnimator advances cleanly after its hold expires.
    scene.set_time(0.7);
    ph.tick(scene.store_mut());
    assert_eq!(ph.current(), 2);
    scene.frame_at(1.0);
    assert!((scene.store().get(phase_node, prop::OPACITY).unwrap() - 0.9).abs() < 1e-3);

    // Direct store check: trailing dead slots shrink all the way to the 64-slot floor and bump gen.
    let mut store = AnimationStore::new();
    let head_ext = store.set(NodeId(1), TEST_X, 1.0);
    for i in 2..202u64 {
        store.set(NodeId(i), TEST_X, i as f32);
    }
    let tail_dead = store.track_id(NodeId(2), TEST_X).expect("slot 1 dead candidate");
    for i in 2..202u64 {
        store.remove(NodeId(i), TEST_X);
    }
    assert_eq!(store.compact_with_remap(), None);
    assert!(store.contains(head_ext));
    assert_eq!(store.t_meta.len(), 1);
    assert!(store.t_meta.capacity() <= 64);
    assert!(store.track_free.is_empty());
    let pushed = store.set(NodeId(300), TEST_X, 3.0);
    assert_eq!(pushed.index_usize(), 1);
    assert!(pushed.generation_raw() > tail_dead.generation_raw());
    assert!(!store.contains(tail_dead));
}

#[test]
fn sub_clocks_reclaim_on_shrink_and_infinite_delay_or_nan_time_never_corrupt_store() {
    use crate::curve::AnimExt;

    let mut store = AnimationStore::new();
    for i in 0..80u64 {
        store.set_node_time_scale(NodeId(100 + i), 2.0 + i as f32 * 0.1);
    }
    let keep = NodeId(1);
    store.set_node_time_scale(keep, 0.5);
    let keep_id = store.set(keep, TEST_X, 0.0);
    store.animate(keep, TEST_X, 100.0, Curve::linear(1.0));
    store.tick_at(0.2);

    for i in 0..80u64 {
        store.remove_node(NodeId(100 + i));
    }
    assert!(store.clocks_sparse());
    assert_eq!(store.compact_with_remap(), None);
    assert_eq!(store.clocks.len(), 2, "sentinel plus one surviving sub-clock");
    assert!(store.clock_free.is_empty() && store.clock_free.capacity() == 0);
    assert_eq!(store.node_clock.len(), 1);
    assert!(store.node_clock.capacity() <= 32);
    assert_eq!(store.t_clock[keep_id.index_usize()], 1);
    assert!(!store.clocks_sparse());
    assert!((store.node_time_scale(keep) - 0.5).abs() < 1e-6);
    assert!((store.node_time(keep) - 0.1).abs() < 1e-12);

    // Remapped sub-clock keeps advancing smoothly at 0.5x.
    store.tick_at(1.2);
    assert!((store.get(keep, TEST_X).unwrap() - 60.0).abs() < 1e-2);

    // Non-finite `set_time` is ignored without corrupting store or sub-clock time.
    let now_before = store.now();
    let sub_before = store.node_time(keep);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        store.set_time(bad);
        assert_eq!(store.now(), now_before);
        assert_eq!(store.node_time(keep), sub_before);
    }

    // Releasing the last scaled node triggers full sub-clock release on compaction.
    store.set_node_time_scale(keep, 1.0);
    store.remove_node(keep);
    assert!(store.clocks_sparse());
    assert!(store.compact_with_remap().is_some());
    assert_eq!(store.clocks.capacity(), 0);
    assert_eq!(store.clock_free.capacity(), 0);
    assert_eq!(store.node_clock.capacity(), 0);
    assert!(!store.clocks_sparse());
    assert_eq!(store.compact_with_remap(), None);

    // Non-finite `set_time` is also ignored when `node_clock` is empty, while finite advances.
    store.set_time(2.0);
    assert_eq!(store.now(), 2.0);
    store.set_time(f64::NAN);
    assert_eq!(store.now(), 2.0);

    // Non-finite delays (`+Inf`, `-Inf`, `NaN`) normalize to 0.0 and never leave orphaned Pending.
    let n = NodeId(50);
    let id = store.set(n, TEST_X, 0.0);
    let l0 = store.t_lane0[id.index_usize()] as usize;
    for (idx, bad_delay) in [f32::INFINITY, f32::NEG_INFINITY, f32::NAN].into_iter().enumerate() {
        let target = (idx as f32 + 1.0) * 10.0;
        let t0 = store.now();
        store.animate(n, TEST_X, target, Curve::linear(0.1).delay(bad_delay));
        assert_eq!(store.l_pending[l0], NONE);
        assert_eq!(store.waiting_until(), None);
        store.tick_at(t0 + 0.05);
        let mid = store.get(n, TEST_X).unwrap();
        assert!(mid > target - 10.0 && mid < target, "delay {bad_delay:?} started immediately: {mid}");
        store.tick_at(t0 + 0.2);
        assert_eq!(store.get(n, TEST_X), Some(target));
        assert!(store.is_settled(id));
        assert_eq!(store.l_pending[l0], NONE);
    }
    assert!(store.pending.is_empty());

    let n2 = NodeId(51);
    let id2 = store.set(n2, TEST_XY, Vec2::ZERO);
    let l2 = store.t_lane0[id2.index_usize()] as usize;
    let t0 = store.now();
    store.animate_axes_2(
        id2.index_usize(),
        [20.0, 40.0],
        [Curve::linear(0.1).delay(f32::INFINITY), Curve::linear(0.1).delay(f32::NAN)],
        [0.0, 0.0],
    );
    assert_eq!(store.l_pending[l2], NONE);
    assert_eq!(store.l_pending[l2 + 1], NONE);
    assert!(store.pending.is_empty());
    store.tick_at(t0 + 0.2);
    assert_eq!(store.get(n2, TEST_XY), Some(Vec2::new(20.0, 40.0)));
    assert!(store.is_settled(id2));
}

#[test]
fn settled_mode_is_not_held_and_tick_updates_t_held_after_apply_due_and_unfreeze() {
    use crate::curve::AnimExt;

    assert!(!tracks::Mode::Settled.holds());
    assert!(tracks::Mode::Frozen.holds());
    assert!(tracks::Mode::Waiting { due: 2.0 }.holds());

    // A track in `Mode::Settled` always settles and deactivates even if `t_held` is stale.
    let mut store = AnimationStore::new();
    let n1 = NodeId(1);
    let id1 = store.set(n1, TEST_X, 0.0);
    store.animate(n1, TEST_X, 100.0, Curve::linear(0.5));
    store.set_time(1.0);
    assert_eq!(store.mode(id1.index_usize()), tracks::Mode::Settled);
    store.t_held[id1.index_usize()] = true;
    store.tick();
    assert!(store.is_settled(id1));
    assert_eq!(store.active_len(), 0);
    assert_eq!(store.get(n1, TEST_X), Some(100.0));
    assert!(store.events().iter().any(|ev| matches!(ev, MotionEvent::Settled { track, .. } if *track == id1)));

    // After `apply_due` runs an instant segment and leaves a future segment, `t_held` becomes true.
    let n2 = NodeId(2);
    let id2 = store.set(n2, TEST_X, 0.0);
    let t2 = id2.index_usize();
    store.schedule(t2, 0, 2.0, 10.0, Curve::Instant, Blend::Merge, None);
    store.schedule(t2, 0, 5.0, 20.0, Curve::linear(1.0), Blend::Merge, None);
    store.commit_scheduled(t2, 6.0, 0);
    store.tick_at(2.0);
    assert_eq!(store.get(n2, TEST_X), Some(10.0));
    assert!(store.t_held[t2]);
    store.tick_at(3.0);
    assert_eq!(store.touched().count(), 0);
    store.tick_at(6.5);
    assert!(store.is_settled(id2));
    assert_eq!(store.get(n2, TEST_X), Some(20.0));

    // Transitioning out of a frozen clock resamples even when `delta == 0.0`.
    let n3 = NodeId(3);
    let id3 = store.set(n3, TEST_X, 0.0);
    store.animate(n3, TEST_X, 50.0, Curve::linear(1.0).delay(4.0));
    store.set_node_time_scale(n3, 0.0);
    store.tick();
    assert!(store.t_held[id3.index_usize()]);
    store.set_node_time_scale(n3, 1.0);
    assert!(!store.t_held[id3.index_usize()]);
    store.tick();
    assert_eq!(store.touched().count(), 1);
    assert!(store.t_held[id3.index_usize()]);
}

#[test]
fn typed_readers_reject_mismatched_lane_counts() {
    const ONE: Prop<f32> = Prop::custom(93, PropClass::Spatial);
    const TWO: Prop<Vec2> = Prop::custom(93, PropClass::Spatial);

    let mut store = AnimationStore::new();
    let n1 = NodeId(4);
    store.set(n1, ONE, 1.0);
    store.animate(n1, ONE, 10.0, Curve::linear(1.0));
    let n2 = NodeId(5);
    store.set(n2, TWO, Vec2::ZERO);
    store.animate(n2, TWO, Vec2::new(10.0, 20.0), Curve::linear(1.0));

    let checks: &[fn(&AnimationStore, NodeId, NodeId)] = &[
        |s, a, _| { let _ = s.get(a, TWO); },
        |s, a, _| { let _ = s.velocity(a, TWO); },
        |s, a, _| { let _ = s.sample_if_moving_at(a, TWO, 0.25); },
        |s, a, _| { let _ = s.sample(a, TWO); },
        |s, a, _| { let _ = s.sample_velocity(a, TWO); },
        |s, a, _| { let _ = s.origin(a, TWO); },
        |s, a, _| { let _ = s.target(a, TWO); },
        |s, _, b| { let _ = s.get(b, ONE); },
        |s, _, b| { let _ = s.velocity(b, ONE); },
        |s, _, b| { let _ = s.sample_if_moving_at(b, ONE, 0.25); },
        |s, _, b| { let _ = s.sample(b, ONE); },
        |s, _, b| { let _ = s.sample_velocity(b, ONE); },
        |s, _, b| { let _ = s.origin(b, ONE); },
        |s, _, b| { let _ = s.target(b, ONE); },
    ];
    for (idx, f) in checks.iter().enumerate() {
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(&store, n1, n2)));
        assert!(caught.is_err(), "check {idx} should reject mismatched lanes");
    }
}

#[test]
fn release_flushes_due_sanitizes_bounds_sets_logical_end_and_clears_scene_owned() {
    use crate::curve::AnimExt;
    use crate::scene::{Mount, NodeSpec, Scene};
    use crate::value::Rect;

    let spring = Spring::new(0.4, 0.0);
    let mut store = AnimationStore::new();
    let n1 = NodeId(10);
    store.set(n1, TEST_X, 0.0);
    store.animate(n1, TEST_X, 100.0, Curve::Instant.delay(0.5));
    store.set_time(0.5);
    let id1 = store.release(
        n1,
        TEST_X,
        0.0,
        Release::DecayClamped { decay: Decay::IOS_NORMAL, min: 0.0, max: 500.0, spring },
    );
    assert_eq!(store.sample(n1, TEST_X), Some(100.0));
    assert!(store.logical_end(id1).unwrap() > 0.5);

    // Multi-lane `DecayClamped` reports the max logical end across lanes.
    let n2 = NodeId(11);
    store.set(n2, TEST_XY, Vec2::new(600.0, 100.0));
    let id2 = store.release(
        n2,
        TEST_XY,
        Vec2::ZERO,
        Release::DecayClamped { decay: Decay::IOS_NORMAL, min: Vec2::ZERO, max: Vec2::new(500.0, 500.0), spring },
    );
    let expected2 = 0.5 + f64::from(0.4_f32.max(1.0 / Decay::IOS_NORMAL.rate));
    assert!((store.logical_end(id2).unwrap() - expected2).abs() < 1e-6);

    // A fling hitting a bound includes both reach time and the clamping spring's logical duration.
    let n3 = NodeId(12);
    store.set(n3, TEST_X, 0.0);
    let id3 = store.release(
        n3,
        TEST_X,
        3000.0,
        Release::DecayClamped { decay: Decay::IOS_NORMAL, min: 0.0, max: 500.0, spring },
    );
    let end3 = store.logical_end(id3).unwrap();
    assert!(end3 > 0.9 && end3.is_finite(), "end3={end3}");

    // Non-finite `min`, `max`, `v`, and overflowing `v / k` never produce non-finite states.
    for (decay, min, max, v) in [
        (Decay::IOS_NORMAL, f32::NAN, 500.0, 100.0),
        (Decay::IOS_NORMAL, 0.0, f32::NAN, -100.0),
        (Decay::IOS_NORMAL, f32::NAN, f32::NAN, 50.0),
        (Decay::IOS_NORMAL, f32::INFINITY, f32::INFINITY, 50.0),
        (Decay::IOS_NORMAL, f32::NEG_INFINITY, f32::NEG_INFINITY, 50.0),
        (Decay::IOS_NORMAL, 0.0, 500.0, f32::NAN),
        (Decay::IOS_NORMAL, 0.0, 500.0, f32::INFINITY),
        (Decay::IOS_NORMAL, 0.0, 500.0, f32::NEG_INFINITY),
        (Decay::IOS_NORMAL, 0.0, 500.0, f32::MAX),
        (Decay { rate: 1e-3 }, 0.0, 500.0, f32::MAX),
        (Decay { rate: 1e-3 }, 0.0, f32::INFINITY, f32::MAX),
    ] {
        let mut s = AnimationStore::new();
        let node = NodeId(20);
        s.set(node, TEST_X, 100.0);
        let tid = s.release(node, TEST_X, v, Release::DecayClamped { decay, min, max, spring });
        assert!(s.logical_end(tid).unwrap().is_finite());
        s.tick_at(0.1);
        assert!(s.get(node, TEST_X).unwrap().is_finite(), "mid min={min} max={max} v={v}");
        s.tick_at(125.0);
        assert!(s.get(node, TEST_X).unwrap().is_finite(), "end min={min} max={max} v={v}");
        assert!(!s.is_animating(node, TEST_X), "settled min={min} max={max} v={v}");
    }

    // `release` clears `scene_owned` like other direct store mutations.
    let mut scene = Scene::new();
    let sn = NodeId(30);
    scene.insert(sn, NodeSpec::new(Rect::new(0.0, 0.0, 10.0, 10.0)), Mount::Initial);
    scene.seed_track(sn, prop::OPACITY, 0.5);
    let stid = scene.store().track_id(sn, prop::OPACITY).unwrap();
    assert!(scene.store().is_scene_owned(stid));
    let rtid = scene.store_mut().release(sn, prop::OPACITY, 0.0, Release::Decay(Decay::IOS_NORMAL));
    assert_eq!(rtid, stid);
    assert!(!scene.store().is_scene_owned(rtid));
}

#[test]
fn touch_log_preserves_settled_and_set_touches_across_ticks_and_overflows_cleanly() {
    let mut store = AnimationStore::new();
    let n1 = NodeId(41);
    let n2 = NodeId(42);
    assert_eq!(store.touch_seq(), 0);
    assert_eq!(store.touches_since(0), Some((&[][..], &[][..])));
    assert_eq!(store.touches_since(5), None);

    // Direct `set` is logged on `tick` and survives later idle ticks that clear `touched`.
    store.set(n1, TEST_X, 5.0);
    store.tick();
    let s1 = store.touch_seq();
    assert_eq!(s1, 1);
    store.tick();
    assert_eq!(store.touched().count(), 0);
    assert_eq!(store.touches_since(0), Some((&[(n1, TEST_X.id)][..], &[][..])));

    // Non-spatial settlements (e.g. >256 opacity/rotation/blur/presence-opacity) never enter or
    // overflow the ring, preserving prior spatial touches intact.
    for k in 0..300u64 {
        store.set(NodeId(1_000 + k), prop::OPACITY, 0.5);
        store.set(NodeId(2_000 + k), prop::ROTATION, 1.0);
        store.set(NodeId(3_000 + k), prop::PRESENCE_OPACITY, 0.25);
    }
    store.tick();
    assert_eq!(store.touch_seq(), s1);
    assert_eq!(store.touches_since(0), Some((&[(n1, TEST_X.id)][..], &[][..])));

    // Running animation does not spam the ring mid-flight, then logs once on settle.
    store.set(n2, TEST_X, 0.0);
    store.tick();
    let s2 = store.touch_seq();
    store.animate(n2, TEST_X, 10.0, Curve::linear(1.0));
    store.tick_at(0.5);
    assert_eq!(store.touch_seq(), s2, "mid-flight tick must not log a retirement");
    store.tick_at(1.5);
    let s3 = store.touch_seq();
    assert_eq!(s3, s2 + 1);
    store.tick_at(2.0);
    assert_eq!(store.touched().count(), 0);
    assert_eq!(store.touches_since(s2), Some((&[(n2, TEST_X.id)][..], &[][..])));

    // Exceeding ring capacity wraps cleanly: stale cursor overflows, wrap-spanning cursor stays exact.
    for k in 0..257u64 {
        store.set(NodeId(100 + k), TEST_X, k as f32);
        store.tick();
    }
    assert_eq!(store.touches_since(s3), None);
    let cur = store.touch_seq();
    let (a, b) = store.touches_since(cur - 6).expect("recent cursor within ring");
    assert!(!a.is_empty() && !b.is_empty(), "expected wrap-spanning slices: {a:?} / {b:?}");
    let got: Vec<_> = a.iter().chain(b).copied().collect();
    assert_eq!(
        got,
        (251..257u64).map(|k| (NodeId(100 + k), TEST_X.id)).collect::<Vec<_>>()
    );
    assert_eq!(store.touches_since(cur + 1), None);

    // Custom filter excludes non-spatial custom `PropClass::Spatial` props (e.g. dash phase).
    const PAINT_ONLY: Prop<f32> = Prop::custom(94, PropClass::Spatial);
    store.set_touch_log_filter(|p| p == TEST_X.id);
    for k in 0..300u64 {
        store.set(NodeId(4_000 + k), PAINT_ONLY, k as f32);
    }
    store.tick();
    assert_eq!(store.touch_seq(), cur);
    assert!(store.touches_since(cur - 6).is_some());
}

#[test]
fn node_tracks_fingerprint_is_order_independent_and_distinguishes_absent_zero_and_nan() {
    const P_A: Prop<f32> = Prop::custom(110, PropClass::Opacity);
    const P_B: Prop<f32> = Prop::custom(111, PropClass::Spatial);
    let mut s = AnimationStore::new();
    let n1 = NodeId(1);
    let n2 = NodeId(2);
    assert_eq!(s.node_tracks_fingerprint(n1), (0, 0));

    s.set(n1, P_A, 0.0);
    let fp_zero = s.node_tracks_fingerprint(n1);
    assert_eq!(fp_zero.0, 1);
    assert_ne!(fp_zero, (0, 0));

    s.set(n1, P_A, f32::from_bits(u32::MAX));
    let fp_nan = s.node_tracks_fingerprint(n1);
    assert_eq!(fp_nan.0, 1);
    assert_ne!(fp_nan, fp_zero);

    s.set(n1, P_A, 1.5);
    s.set(n1, P_B, -2.25);
    s.set(n2, P_B, -2.25);
    s.set(n2, P_A, 1.5);
    assert_eq!(s.node_tracks_fingerprint(n1), s.node_tracks_fingerprint(n2));
    assert_eq!(s.node_tracks_fingerprint(n1).0, 2);

    s.remove_node(n1);
    assert_eq!(s.node_tracks_fingerprint(n1), (0, 0));
}

fn pulse_fade() -> Anim {
    use crate::{curve::Velocity, easing::Easing};
    Anim { blend: Blend::Merge, velocity: Velocity::Zero, ..Anim::new(Curve::tween(0.2, Easing::EASE)) }
}

#[test]
fn repeated_pulse_preserves_in_flight_merge_enter_and_reaches_waiting() {
    use crate::curve::AnimExt;
    let (fade, mut store, n) = (pulse_fade(), AnimationStore::new(), NodeId(201));
    let id = store.set(n, prop::OPACITY, 0.0);
    let t = id.index_usize();
    store.pulse(n, prop::OPACITY, 1.0, fade, 0.0, fade.delay(0.8));
    let settle0 = store.t_settle_at[t];
    assert!((settle0 - f64::from(0.2_f32)).abs() < 1e-9);
    store.tick();
    let (mut prev, mut waiting_frame) = (0.0_f32, None);
    for frame in 1..=20_u32 {
        store.set_time(f64::from(frame) / 60.0);
        store.pulse(n, prop::OPACITY, 1.0, fade, 0.0, fade.delay(0.8));
        assert_eq!(store.t_settle_at[t], settle0, "frame {frame}: enter tween restarted");
        store.tick();
        let v = store.get(n, prop::OPACITY).unwrap();
        assert!(prev <= v && v <= 1.0, "frame {frame}: prev={prev} v={v}");
        prev = v;
        if matches!(store.mode(t), tracks::Mode::Waiting { .. }) { waiting_frame.get_or_insert(frame); }
    }
    let last_due = 20.0 / 60.0 + f64::from(0.8_f32);
    assert_eq!(waiting_frame, Some(13));
    assert_eq!(store.get(n, prop::OPACITY), Some(1.0));
    assert!(!store.is_moving(n, prop::OPACITY));
    assert!(matches!(store.mode(t), tracks::Mode::Waiting { due } if (due - last_due).abs() < 1e-9));
    assert!((store.waiting_until().unwrap() - last_due).abs() < 1e-9);
}

#[test]
fn scene_pulse_during_hold_plateau_extends_waiting_until_and_fades_after_silence() {
    use crate::{curve::AnimExt, scene::{Mount, NodeSpec, Scene}, value::Rect};
    let (fade, mut scene, n) = (pulse_fade(), Scene::new(), NodeId(202));
    scene.insert(n, NodeSpec::new(Rect::new(0.0, 0.0, 8.0, 40.0)).opacity(0.0), Mount::Initial);
    scene.frame_at(0.0);
    scene.pulse(NodeId(999), prop::OPACITY, 1.0, fade, 0.0, fade.delay(0.8));
    scene.pulse(n, prop::OPACITY, 1.0, fade, 0.0, fade.delay(0.8));
    scene.frame_at(0.25);
    let t = scene.store().track_id(n, prop::OPACITY).unwrap().index_usize();
    assert_eq!(scene.get(n, prop::OPACITY), Some(1.0));
    for now in [0.4, 0.6, 0.9] {
        scene.set_time(now);
        scene.pulse(n, prop::OPACITY, 1.0, fade, 0.0, fade.delay(0.8));
        let want = now + f64::from(0.8_f32);
        assert_eq!(scene.store().get(n, prop::OPACITY), Some(1.0));
        assert!(matches!(scene.store().mode(t), tracks::Mode::Waiting { due } if (due - want).abs() < 1e-9));
        assert!((scene.store().waiting_until().unwrap() - want).abs() < 1e-9);
        scene.frame();
        assert_eq!(scene.presented(n).unwrap().opacity, 1.0);
    }
    scene.frame_at(1.2);
    assert!(scene.changed().is_empty());
    scene.frame_at(1.8);
    let mid = scene.presented(n).unwrap().opacity;
    assert!(mid > 0.0 && mid < 1.0, "mid={mid}");
    scene.frame_at(1.95);
    assert_eq!(scene.presented(n).unwrap().opacity, 0.0);
    assert!(!scene.store().is_animating(n, prop::OPACITY) && scene.store().waiting_until().is_none());
}

#[test]
fn pulse_during_fade_out_restarts_enter_and_equal_targets_cancel_pending() {
    use crate::curve::AnimExt;
    let (fade, mut store, n) = (pulse_fade(), AnimationStore::new(), NodeId(203));
    let id = store.set(n, prop::OPACITY, 0.0);
    let t = id.index_usize();
    let l = store.t_lane0[t] as usize;
    store.pulse(n, prop::OPACITY, 1.0, fade, 0.0, fade.delay(0.8));
    store.tick_at(0.9);
    let mid = store.get(n, prop::OPACITY).unwrap();
    assert!(mid > 0.0 && mid < 1.0 && store.l_target[l] == 0.0, "mid={mid}");
    store.pulse(n, prop::OPACITY, 1.0, fade, 0.0, fade.delay(0.8));
    assert!(store.l_target[l] == 1.0 && store.is_moving(n, prop::OPACITY));
    assert!((store.t_settle_at[t] - (0.9 + f64::from(0.2_f32))).abs() < 1e-9);
    assert!((store.t_next_due[t] - (0.9 + f64::from(0.8_f32))).abs() < 1e-9);
    store.tick_at(1.0);
    let rising = store.get(n, prop::OPACITY).unwrap();
    assert!(rising > mid && rising < 1.0, "rising={rising} mid={mid}");
    store.tick_at(1.15);
    assert_eq!(store.get(n, prop::OPACITY), Some(1.0));
    store.pulse(n, prop::OPACITY, 1.0, fade, 0.0, fade.delay(0.8).completion(77));
    store.pulse(n, prop::OPACITY, 1.0, fade, 1.0, fade.delay(0.8));
    assert_eq!(store.t_next_due[t], f64::INFINITY);
    assert_eq!(store.waiting_until(), None);
    store.tick_at(1.2);
    assert!(store.is_settled(id));
    assert!(store.events().iter().any(|e| matches!(e, MotionEvent::Completed { token: 77, finished: false, .. })));
}

#[test]
fn prop_mask_tracks_insert_remove_collision_and_compact() {
    const P_LOW: Prop<f32> = Prop::custom(64, PropClass::Opacity);
    const P_COLLIDE: Prop<f32> = Prop::custom(64 + 128, PropClass::Opacity);
    let mut s = AnimationStore::new();
    let (n1, n2) = (NodeId(1), NodeId(2));

    assert_eq!(s.prop_mask, 0);
    assert!(!s.has_prop_bucket(P_LOW.id));
    assert!(!s.has_prop_bucket(prop::OPACITY.id));

    let t1 = s.set(n1, P_LOW, 0.25);
    assert!(s.has_prop_bucket(P_LOW.id));
    assert!(!s.has_prop_bucket(prop::OPACITY.id), "64 and 0 stay in disjoint 128-bit buckets");
    assert_eq!(s.prop_counts[64], 1);

    // Overwriting an existing `(node, prop)` entry must not double-count its bucket.
    s.set(n1, P_LOW, 0.75);
    assert_eq!(s.prop_counts[64], 1);

    // A second property sharing bucket `64` (`64 + 128`) increments the bucket count.
    let t2 = s.set(n2, P_COLLIDE, 1.0);
    s.set_scene_owned(t1, true);
    s.set_scene_owned(t2, true);
    assert_eq!(s.prop_counts[64], 2);
    assert_eq!(s.get(n1, P_LOW), Some(0.75));
    assert_eq!(s.get(n2, P_COLLIDE), Some(1.0));
    assert_eq!(s.get(n1, prop::OPACITY), None);

    // Force slab sparsity (> 64 free slots) so `compact_with_remap` runs the live rebuild path.
    for k in 10..210_u64 {
        let tk = s.set(NodeId(k), prop::SCALE, 1.0);
        s.set_scene_owned(tk, true);
    }
    assert!(s.has_prop_bucket(prop::SCALE.id));
    for k in 10..210_u64 {
        s.remove_node(NodeId(k));
    }
    assert!(!s.has_prop_bucket(prop::SCALE.id));

    // Removing one colliding track keeps the bucket bit set for the survivor.
    s.remove_node(n1);
    assert_eq!(s.prop_counts[64], 1);
    assert!(s.has_prop_bucket(P_COLLIDE.id));
    assert_eq!(s.get(n1, P_LOW), None);
    assert_eq!(s.get(n2, P_COLLIDE), Some(1.0));

    // Live-track compaction must return `Some(remap)` and preserve the colliding bucket.
    let remap = s.compact_with_remap().expect("sparse scene-owned store must compact live tracks");
    assert!(!remap.is_empty());
    assert_eq!(s.prop_counts[64], 1);
    assert!(s.has_prop_bucket(P_COLLIDE.id));
    assert_eq!(s.get(n2, P_COLLIDE), Some(1.0));

    // Force sparsity again and remove the final track so the empty-reset branch returns `Some(vec![])`.
    for k in 300..500_u64 {
        let tk = s.set(NodeId(k), P_LOW, 0.5);
        s.set_scene_owned(tk, true);
    }
    for k in 300..500_u64 {
        s.remove_node(NodeId(k));
    }
    s.remove_node(n2);
    assert_eq!(s.prop_counts[64], 0);
    assert_eq!(s.prop_mask, 0);
    assert_eq!(s.get(n2, P_COLLIDE), None);
    assert_eq!(s.compact_with_remap(), Some(Vec::new()));
    assert_eq!(s.prop_mask, 0);
}

#[test]
fn is_node_animating_and_fused_fingerprint_match_across_active_counts() {
    let mut store = AnimationStore::new();
    let probe = NodeId(99);
    assert!(!store.is_node_animating(probe));
    assert_eq!(store.node_animating_and_fingerprint_except(probe, prop::FRAME.id), (false, (0, 0)));

    // Step across the `active.len() <= 4` linear-scan threshold (1..=6 active tracks).
    for k in 1..=6_u64 {
        let id = NodeId(k);
        store.set(id, TEST_X, 0.0);
        store.animate(id, TEST_X, 10.0 * k as f32, Spring::SMOOTH);
        store.set(id, prop::FRAME, crate::value::Rect::new(0.0, 0.0, 10.0, 10.0));
        for check in 1..=8_u64 {
            let cid = NodeId(check);
            let expected_anim = check <= k;
            assert_eq!(store.is_node_animating(cid), expected_anim, "k={k} check={check}");
            assert_eq!(
                store.node_animating_and_fingerprint_except(cid, prop::FRAME.id),
                (expected_anim, store.node_tracks_fingerprint_except(cid, prop::FRAME.id)),
                "k={k} check={check}"
            );
        }
    }

    // Animating only `skip_prop` still sets `is_animating == true` while omitting it from fingerprint.
    let frame_only = NodeId(50);
    store.set(frame_only, prop::FRAME, crate::value::Rect::new(0.0, 0.0, 10.0, 10.0));
    store.animate(frame_only, prop::FRAME, crate::value::Rect::new(5.0, 0.0, 10.0, 10.0), Spring::SMOOTH);
    assert_eq!(
        store.node_animating_and_fingerprint_except(frame_only, prop::FRAME.id),
        (true, (0, 0))
    );
    store.set(frame_only, TEST_X, 3.5);
    let fp = store.node_tracks_fingerprint_except(frame_only, prop::FRAME.id);
    assert_eq!(fp.0, 1);
    assert_eq!(store.node_animating_and_fingerprint_except(frame_only, prop::FRAME.id), (true, fp));
    store.remove(frame_only, prop::FRAME);
    assert_eq!(store.node_animating_and_fingerprint_except(frame_only, prop::FRAME.id), (false, fp));
}

#[test]
fn pending_tail_keeps_keyframes_linear_and_preserves_order_drain_cancel_and_compact() {
    use crate::keyframes::Keyframes;
    use crate::value::Rect;

    let mut store = AnimationStore::new();
    let n = NodeId(1);
    let end_rect = Rect::new(10.0, 20.0, 30.0, 40.0);
    let kf = Keyframes::new()
        .linear(Rect::new(1.0, 2.0, 3.0, 4.0), 0.01)
        .linear(end_rect, 0.01)
        .repeat(2_048);

    lanes::reset_pending_push_hops();
    let id = store.play_keyframes(n, prop::FRAME, &kf).unwrap();
    assert_eq!(lanes::pending_push_hops(), 0, "monotonic keyframe scheduling must append at tail in O(K)");
    assert_eq!(store.target(n, prop::FRAME), Some(end_rect));
    let l0 = store.t_lane0[id.index_usize()] as usize;
    for l in l0..l0 + 4 {
        let tail = store.l_pending_tail[l];
        assert_ne!(tail, NONE);
        assert_eq!(store.pending[tail as usize].next, NONE);
    }
    let pool_len = store.pending.len();
    assert_eq!(pool_len, 4_096 * 4);

    // Re-scheduling splices all 4_096 * 4 nodes back onto `pending_free` and reuses them in place.
    let kf2 = Keyframes::new().linear(Rect::new(5.0, 6.0, 7.0, 8.0), 0.01).repeat(4_096);
    lanes::reset_pending_push_hops();
    store.play_keyframes(n, prop::FRAME, &kf2).unwrap();
    assert_eq!(lanes::pending_push_hops(), 0);
    assert_eq!(store.pending.len(), pool_len, "cancel_pending must recycle all spliced nodes");
    assert_eq!(store.target(n, prop::FRAME), Some(Rect::new(5.0, 6.0, 7.0, 8.0)));
    store.tick_at(100.0);
    assert!(store.is_settled(id));
    assert_eq!(store.get(n, prop::FRAME), Some(Rect::new(5.0, 6.0, 7.0, 8.0)));
    for l in l0..l0 + 4 {
        assert_eq!(store.l_pending[l], NONE);
        assert_eq!(store.l_pending_tail[l], NONE);
    }

    // Out-of-order insertion (head, middle, equal-time tie, tail), partial/full drain, and active compact.
    let mut store = AnimationStore::new();
    let n2 = NodeId(2);
    let id2 = store.set(n2, TEST_X, 0.0);
    let t2 = id2.index_usize();
    store.schedule(t2, 0, 2.0, 20.0, Curve::Instant, Blend::Merge, None);
    store.schedule(t2, 0, 5.0, 50.0, Curve::Instant, Blend::Merge, None);
    store.schedule(t2, 0, 5.0, 55.0, Curve::Instant, Blend::Merge, None); // equal-time tie stays after 50.0
    store.schedule(t2, 0, 1.0, 10.0, Curve::Instant, Blend::Merge, None); // head insert
    store.schedule(t2, 0, 3.0, 30.0, Curve::Instant, Blend::Merge, None); // middle insert
    store.schedule(t2, 0, 6.0, 60.0, Curve::Instant, Blend::Merge, None); // tail append after out-of-order
    store.commit_scheduled(t2, 6.0, 0);
    assert_eq!(store.target(n2, TEST_X), Some(60.0));

    // Trigger active-lane compaction (`compact_active_lanes`) while pending nodes are live.
    for k in 10..200_u64 {
        store.set(NodeId(k), TEST_X, k as f32);
    }
    for k in 10..200_u64 {
        store.remove_node(NodeId(k));
    }
    assert_eq!(store.compact_with_remap(), None);
    let l = store.t_lane0[t2] as usize;
    let tail = store.l_pending_tail[l];
    assert_ne!(tail, NONE);
    assert_eq!(store.pending[tail as usize].next, NONE);
    assert_eq!(store.target(n2, TEST_X), Some(60.0));

    // Partial drains preserve tail; final drain clears both head and tail.
    for (at, expected) in [(1.0, 10.0), (2.0, 20.0), (3.0, 30.0), (5.0, 55.0)] {
        store.tick_at(at);
        assert_eq!(store.get(n2, TEST_X), Some(expected));
        assert_ne!(store.l_pending[l], NONE);
        assert_ne!(store.l_pending_tail[l], NONE);
        assert_eq!(store.target(n2, TEST_X), Some(60.0));
    }
    store.tick_at(6.0);
    assert_eq!(store.get(n2, TEST_X), Some(60.0));
    assert!(store.is_settled(id2));
    assert_eq!(store.l_pending[l], NONE);
    assert_eq!(store.l_pending_tail[l], NONE);
}
