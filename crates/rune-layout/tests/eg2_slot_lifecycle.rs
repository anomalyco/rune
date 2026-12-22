#![forbid(unsafe_code)]
//! Unit tests for `LayoutStore` slot lifecycle helpers (`alloc_slot_for_key`, `slot_of_key`,
//! `mark_slot_exiting`, `is_slot_exiting`, and `compact_slots_with_remap`).

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

fn fixed_leaf(w: f32, h: f32) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_size(Size::new(length(w), length(h)));
    s
}

fn zero_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::new(0.0, 0.0))
}

#[test]
fn alloc_slot_for_key_reuses_existing_and_supports_key_zero_and_sparse() {
    let mut st = LayoutEngine::new();
    assert_eq!(st.slot_len(), 0);
    assert_eq!(st.slot_of_key(0), None);
    assert_eq!(st.slot_of_key(10), None);

    let s0 = st.alloc_slot_for_key(0);
    let s1 = st.alloc_slot_for_key(10);
    let s2 = st.alloc_slot_for_key(1_000_000);
    assert_ne!(s0, s1);
    assert_ne!(s1, s2);
    assert_ne!(s0, s2);
    assert_eq!(st.slot_len(), 3);
    assert_eq!(st.live_count(), 3);
    assert_eq!(st.resident_count(), 3);

    assert_eq!(st.alloc_slot_for_key(0), s0);
    assert_eq!(st.alloc_slot_for_key(10), s1);
    assert_eq!(st.alloc_slot_for_key(1_000_000), s2);
    assert_eq!(st.slot_of_key(0), Some(s0));
    assert_eq!(st.slot_of_key(10), Some(s1));
    assert_eq!(st.slot_of_key(1_000_000), Some(s2));
    assert_eq!(st.slot_of_key(99), None);
}

#[test]
fn alloc_slot_for_key_recycles_freed_slot_and_preserves_commit_invariants() {
    let mut st = LayoutStore::new();
    let s1 = st.alloc_slot_for_key(1);
    let s2 = st.alloc_slot_for_key(2);
    let s3 = st.alloc_slot_for_key(3);
    assert_eq!(st.slot_len(), 3);

    // Drop key 2 via a normal commit so its slot enters `free`.
    st.begin_commit();
    let m1 = st.begin_children();
    let (synced_1, dirty_1) = st.sync_node(1, 0, fixed_leaf(20.0, 10.0), None, false, m1, false);
    assert_eq!(synced_1, s1);
    assert!(dirty_1);
    let m3 = st.begin_children();
    let (synced_3, _) = st.sync_node(3, 1, fixed_leaf(30.0, 10.0), None, false, m3, false);
    assert_eq!(synced_3, s3);
    st.finish_flatten();

    assert_eq!(st.slot_of_key(2), None);
    assert_eq!(st.live_count(), 2);

    // Allocating key 4 reuses freed slot `s2` without growing `slot_len`.
    let s4 = st.alloc_slot_for_key(4);
    assert_eq!(s4, s2);
    assert_eq!(st.slot_len(), 3);
    assert_eq!(st.slot_of_key(4), Some(s2));
    assert_eq!(st.live_count(), 3);
}

#[test]
fn exiting_slot_survives_commits_trim_and_compaction_with_box_intact() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m1 = st.begin_children();
    let (s1, _) = st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m2 = st.begin_children();
    let (s2, _) = st.sync_node(2, 1, fixed_leaf(25.0, 15.0), None, false, m2, false);
    let m3 = st.begin_children();
    let (s3, _) = st.sync_node(3, 2, fixed_leaf(42.0, 18.0), None, false, m3, false);
    let rm = st.begin_children();
    st.push_child(s1);
    st.push_child(s2);
    st.push_child(s3);
    let (root, _) = st.sync_node(100, 3, fixed_leaf(200.0, 100.0), None, false, rm, true);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    let saved_box = st.box_layout(s3);
    assert!((saved_box.w - 42.0).abs() < 1e-3);

    // Out-of-bounds mark is a no-op.
    st.mark_slot_exiting(SlotId(999));
    assert!(!st.is_slot_exiting(SlotId(999)));

    // Mark s3 exiting (idempotent on repeat call) and drop s2.
    st.mark_slot_exiting(s3);
    st.mark_slot_exiting(s3);
    assert!(st.is_slot_exiting(s3));
    assert_eq!(st.exiting_count(), 1);
    assert_eq!(st.live_count(), 3);
    assert_eq!(st.resident_count(), 4);
    assert!(st.mounted_style(3, s3).is_none());
    assert_eq!(st.mounted_node_index(3), None);
    assert!(!st.has_cached_layout(s3));
    assert!(st.box_layout(s3).bit_eq(&saved_box));

    // Drop s2 and root in the next commit; s3 remains EXITING (never freed as UNMOUNTED).
    st.begin_commit();
    let m1 = st.begin_children();
    let (s1_again, _) = st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    assert_eq!(s1_again, s1);
    st.finish_flatten();
    assert_eq!(st.slot_of_key(2), None);
    assert!(st.is_slot_exiting(s3));
    assert_eq!(st.live_count(), 1);
    assert_eq!(st.resident_count(), 2);

    // Marking a freed slot exiting must remain a no-op.
    st.mark_slot_exiting(s2);
    assert!(!st.is_slot_exiting(s2));
    assert_eq!(st.exiting_count(), 1);

    // `trim_in_place` must not truncate the trailing EXITING slot.
    st.trim_in_place(true);
    assert!(st.is_slot_exiting(s3));
    assert_eq!(st.slot_of_key(3), Some(s3));

    // Compaction keeps both mounted `s1` (at 0) and exiting `s3` (moved from 2 -> 1).
    let mut moves = Vec::new();
    st.compact_slots_with_remap(|old, new| moves.push((old, new)));
    assert_eq!(moves, vec![(s3, SlotId(1))]);
    assert_eq!(st.slot_len(), 2);
    assert_eq!(st.slot_of_key(1), Some(SlotId(0)));
    assert_eq!(st.slot_of_key(3), Some(SlotId(1)));
    assert!(st.is_slot_exiting(SlotId(1)));
    assert!(!st.is_slot_exiting(s3));
    assert_eq!(st.exiting_count(), 1);
    assert_eq!(st.live_count(), 1);
    assert!(st.box_layout(SlotId(1)).bit_eq(&saved_box));

    // Re-syncing the exiting key restores it to mounted and clears exiting state.
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m3 = st.begin_children();
    let (resurrected, dirty) = st.sync_node(3, 1, LayoutStyle::default(), None, false, m3, false);
    assert_eq!(resurrected, SlotId(1));
    assert!(dirty);
    st.finish_flatten();
    assert!(!st.is_slot_exiting(SlotId(1)));
    assert_eq!(st.exiting_count(), 0);
    assert_eq!(st.live_count(), 2);
}

#[test]
fn partial_commit_abort_restores_exiting_state_and_alloc() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m1 = st.begin_children();
    let (s1, _) = st.sync_node(1, 0, fixed_leaf(12.0, 12.0), None, false, m1, false);
    st.finish_flatten();

    st.begin_partial_commit([s1]);
    st.mark_slot_exiting(s1);
    let s2 = st.alloc_slot_for_key(2);
    assert_eq!(s2, SlotId(1));
    assert!(st.is_slot_exiting(s1));
    assert_eq!(st.exiting_count(), 1);
    st.abort_partial_commit();

    assert!(!st.is_slot_exiting(s1));
    assert_eq!(st.exiting_count(), 0);
    assert_eq!(st.slot_of_key(1), Some(s1));
    assert_eq!(st.slot_of_key(2), None);
    assert_eq!(st.slot_len(), 1);
    assert_eq!(st.live_count(), 1);
}

#[test]
fn compact_slots_with_remap_reports_exact_moves_and_empty_noop() {
    let mut st = LayoutStore::new();
    let mut moves = Vec::new();
    st.compact_slots_with_remap(|o, n| moves.push((o, n)));
    assert!(moves.is_empty());

    // Allocate keys 1..=5 at slots 0..=4, then drop keys 2 and 4.
    let mut orig = [SlotId(0); 5];
    st.begin_commit();
    for i in 0..5u64 {
        let m = st.begin_children();
        orig[i as usize] = st.sync_node(i + 1, i as u32, fixed_leaf(10.0, 10.0), None, false, m, false).0;
    }
    st.finish_flatten();

    st.begin_commit();
    for (ni, &k) in [1u64, 3, 5].iter().enumerate() {
        let m = st.begin_children();
        st.sync_node(k, ni as u32, fixed_leaf(10.0, 10.0), None, false, m, false);
    }
    st.finish_flatten();

    st.compact_slots_with_remap(|o, n| moves.push((o, n)));
    assert_eq!(moves, vec![(orig[2], SlotId(1)), (orig[4], SlotId(2))]);
    assert_eq!(st.slot_len(), 3);
    assert_eq!(st.slot_of_key(1), Some(SlotId(0)));
    assert_eq!(st.slot_of_key(3), Some(SlotId(1)));
    assert_eq!(st.slot_of_key(5), Some(SlotId(2)));

    // Second compaction emits zero moves when already dense in key order.
    moves.clear();
    st.compact_slots_with_remap(|o, n| moves.push((o, n)));
    assert!(moves.is_empty());
}
