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
