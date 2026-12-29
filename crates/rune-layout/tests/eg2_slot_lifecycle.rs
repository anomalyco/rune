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

#[test]
fn release_exiting_slots_frees_exiting_and_ignores_non_exiting_or_empty() {
    let mut st = LayoutStore::new();
    // Empty iterator on empty store is a no-op.
    st.release_exiting_slots(core::iter::empty());
    assert_eq!(st.exiting_count(), 0);
    assert_eq!(st.resident_count(), 0);

    st.begin_commit();
    let m0 = st.begin_children();
    let (s0, _) = st.sync_node(0, 0, fixed_leaf(10.0, 10.0), None, false, m0, false);
    let m1 = st.begin_children();
    let (s1, _) = st.sync_node(1, 1, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m2 = st.begin_children();
    let (s2, _) = st.sync_node(2, 2, fixed_leaf(10.0, 10.0), None, false, m2, false);
    let m3 = st.begin_children();
    let (s3, _) = st.sync_node(3, 3, fixed_leaf(10.0, 10.0), None, false, m3, false);
    st.finish_flatten();

    st.mark_slot_exiting(s0);
    st.mark_slot_exiting(s2);
    assert_eq!(st.exiting_count(), 2);
    assert_eq!(st.live_count(), 2);
    assert_eq!(st.resident_count(), 4);

    // Empty iterator when exiting slots exist leaves everything untouched.
    st.release_exiting_slots([]);
    assert_eq!(st.exiting_count(), 2);

    // Live slot, mismatched key, out-of-bounds slot, and duplicates are safely ignored.
    st.release_exiting_slots([
        (1, s1),
        (999, s2),
        (2, SlotId(999)),
        (0, s0),
        (2, s2),
        (2, s2),
        (0, s0),
    ]);
    assert_eq!(st.exiting_count(), 0);
    assert_eq!(st.live_count(), 2);
    assert_eq!(st.resident_count(), 2);
    assert_eq!(st.slot_of_key(0), None);
    assert_eq!(st.slot_of_key(2), None);
    assert_eq!(st.slot_of_key(1), Some(s1));
    assert_eq!(st.slot_of_key(3), Some(s3));
    assert!(!st.is_slot_exiting(s0));
    assert!(!st.is_slot_exiting(s2));

    // Re-allocating new keys recycles the released slots without growing `slot_len`.
    let r1 = st.alloc_slot_for_key(10);
    let r2 = st.alloc_slot_for_key(11);
    assert_eq!(st.slot_len(), 4);
    assert_ne!(r1, r2);
    assert!(r1 == s0 || r1 == s2);
    assert!(r2 == s0 || r2 == s2);
    assert_eq!(st.live_count(), 4);
}

#[test]
fn alloc_slot_for_key_under_partial_flattening_abort_and_commit() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m1 = st.begin_children();
    let (s1, _) = st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m2 = st.begin_children();
    let (s2, _) = st.sync_node(2, 1, fixed_leaf(10.0, 10.0), None, false, m2, false);
    let m3 = st.begin_children();
    let (s3, _) = st.sync_node(3, 2, fixed_leaf(10.0, 10.0), None, false, m3, false);
    st.finish_flatten();

    // Free s2 so the partial commit exercises both recycled and newly appended slots.
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m3 = st.begin_children();
    st.sync_node(3, 2, fixed_leaf(10.0, 10.0), None, false, m3, false);
    st.finish_flatten();
    assert_eq!(st.slot_of_key(2), None);
    assert_eq!(st.live_count(), 2);

    // Abort rolls back both recycled and fresh allocations.
    st.begin_partial_commit([s1]);
    let a20 = st.alloc_slot_for_key(20);
    let a21 = st.alloc_slot_for_key(21);
    assert_eq!(a20, s2);
    assert_eq!(a21, SlotId(3));
    assert_eq!(st.mounted_node_index(20), Some(a20.0 as usize));
    assert_eq!(st.mounted_node_index(21), Some(a21.0 as usize));
    st.abort_partial_commit();
    assert_eq!(st.slot_of_key(20), None);
    assert_eq!(st.slot_of_key(21), None);
    assert_eq!(st.slot_len(), 3);
    assert_eq!(st.live_count(), 2);
    assert_eq!(st.slot_of_key(1), Some(s1));
    assert_eq!(st.slot_of_key(3), Some(s3));

    // Commit flushes deferred live slots so the next full commit sweeps them without asserting.
    st.begin_partial_commit([s1]);
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let c30 = st.alloc_slot_for_key(30);
    let c31 = st.alloc_slot_for_key(31);
    let c32 = st.alloc_slot_for_key(32);
    assert_eq!(c30, s2);
    st.mark_slot_exiting(c32);
    st.finish_partial_commit();
    assert_eq!(st.live_count(), 4);
    assert_eq!(st.exiting_count(), 1);
    assert_eq!(st.slot_of_key(30), Some(c30));
    assert_eq!(st.slot_of_key(31), Some(c31));

    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    st.finish_flatten();
    assert_eq!(st.slot_of_key(1), Some(s1));
    assert_eq!(st.slot_of_key(30), None);
    assert_eq!(st.slot_of_key(31), None);
    assert!(st.is_slot_exiting(c32));
    assert_eq!(st.live_count(), 1);
    assert_eq!(st.exiting_count(), 1);
}

#[test]
fn compact_and_trim_with_remap_table_fire_without_parked_and_preserve_exiting() {
    let mut st = LayoutStore::new();
    let mut calls = 0usize;
    st.compact_with_remap_table(None, true, |_| panic!("unexpected parked remap"), |_, _| {
        calls += 1;
    });
    assert_eq!(calls, 0);

    st.begin_commit();
    let m1 = st.begin_children();
    let (s1, _) = st.sync_node(1, 10, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m2 = st.begin_children();
    let (s2, _) = st.sync_node(2, 11, fixed_leaf(10.0, 10.0), None, false, m2, false);
    let m3 = st.begin_children();
    let (s3, _) = st.sync_node(3, 12, fixed_leaf(33.0, 14.0), None, false, m3, false);
    let m4 = st.begin_children();
    let (s4, _) = st.sync_node(4, 13, fixed_leaf(10.0, 10.0), None, false, m4, false);
    st.finish_flatten();
    st.mark_slot_exiting(s3);

    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 10, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m4 = st.begin_children();
    st.sync_node(4, 13, fixed_leaf(10.0, 10.0), None, false, m4, false);
    st.finish_flatten();
    assert_eq!(st.parked_count(), 0);
    assert_eq!(st.staged_parked_count(), 0);
    assert_eq!(st.slot_of_key(2), None);

    // Compact with `remap_mounted_node_idx = true` and zero parked slots.
    let mut root = s4;
    let mut seen_table = Vec::new();
    let mut seen_len = usize::MAX;
    st.compact_with_remap_table(
        Some(&mut root),
        true,
        |_| panic!("unexpected parked remap"),
        |table, new_len| {
            calls += 1;
            seen_table = table.to_vec();
            seen_len = new_len;
        },
    );
    assert_eq!(calls, 1);
    assert_eq!(seen_len, 3);
    assert_eq!(seen_table.len(), 4);
    assert_eq!(seen_table[s1.0 as usize], 0);
    assert_eq!(seen_table[s2.0 as usize], u32::MAX);
    assert_eq!(seen_table[s3.0 as usize], 1);
    assert_eq!(seen_table[s4.0 as usize], 2);
    assert_eq!(root, SlotId(2));
    assert!(st.is_slot_exiting(SlotId(1)));
    assert_eq!(st.exiting_count(), 1);
    assert_eq!(st.mounted_node_index(1), Some(0));
    assert_eq!(st.mounted_node_index(4), Some(2));
    assert_eq!(st.mounted_node_index(3), None);

    // Compact with `remap_mounted_node_idx = false` keeps legacy `node_idx`.
    st.set_node_idx(SlotId(0), 42);
    st.compact_with_remap_table(None, false, |_| panic!("unexpected parked remap"), |_, _| {});
    assert_eq!(st.mounted_node_index(1), Some(42));

    // Inflate then drop to trigger `trim_with_remap_table` compaction with 0 parked slots.
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    for k in 100..300u64 {
        let m = st.begin_children();
        st.sync_node(k, k as u32, fixed_leaf(5.0, 5.0), None, false, m, false);
    }
    st.finish_flatten();

    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 77, fixed_leaf(10.0, 10.0), None, false, m1, false);
    st.finish_flatten();

    let mut trim_calls = 0usize;
    let mut trim_len = usize::MAX;
    st.trim_with_remap_table(
        true,
        None,
        true,
        |_| panic!("unexpected parked remap"),
        |table, new_len| {
            trim_calls += 1;
            trim_len = new_len;
            assert!(table.contains(&u32::MAX));
        },
    );
    assert_eq!(trim_calls, 1);
    assert_eq!(trim_len, 2);
    assert_eq!(st.slot_len(), 2);
    assert_eq!(st.mounted_node_index(1), Some(0));
    assert!(st.is_slot_exiting(SlotId(1)));

    // Dropping all remaining slots and calling `trim_with_remap_table` notifies truncation to 0.
    st.begin_commit();
    st.finish_flatten();
    st.release_exiting_slots([(3, SlotId(1))]);
    assert_eq!(st.resident_count(), 0);
    let old_len = st.slot_len();
    assert!(old_len > 0);
    trim_calls = 0;
    st.trim_with_remap_table(
        true,
        None,
        true,
        |_| panic!("unexpected parked remap"),
        |table, new_len| {
            trim_calls += 1;
            assert_eq!(table.len(), old_len);
            assert!(table.iter().all(|&v| v == u32::MAX));
            assert_eq!(new_len, 0);
        },
    );
    assert_eq!(trim_calls, 1);
    assert_eq!(st.slot_len(), 0);
}

#[test]
fn stage_unvisited_retire_abort_and_commit_semantics() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m1 = st.begin_children();
    let (s1, _) = st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m2 = st.begin_children();
    let (s2, _) = st.sync_node(2, 1, fixed_leaf(20.0, 20.0), None, false, m2, false);
    let m3 = st.begin_children();
    let (s3, _) = st.sync_node(3, 2, fixed_leaf(30.0, 30.0), None, false, m3, false);
    let m4 = st.begin_children();
    let (s4, _) = st.sync_node(4, 3, fixed_leaf(40.0, 40.0), None, false, m4, false);
    st.finish_flatten();

    // Free s3 and mark s4 exiting.
    st.mark_slot_exiting(s4);
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m2 = st.begin_children();
    st.sync_node(2, 1, fixed_leaf(20.0, 20.0), None, false, m2, false);
    st.finish_flatten();
    assert_eq!(st.slot_of_key(3), None);
    assert_eq!(st.slot_len(), 4);
    assert_eq!(st.exiting_count(), 1);
    assert_eq!(st.live_count(), 2);

    // Start full commit: keep s1, omit s2, recycle s3 for key 5, append key 6, resurrect s4,
    // and mark s1 exiting — then stage and abort.
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let s5 = st.alloc_slot_for_key(5);
    let s6 = st.alloc_slot_for_key(6);
    assert_eq!(s5, s3);
    assert_eq!(s6, SlotId(4));
    let m4 = st.begin_children();
    st.sync_node(4, 3, fixed_leaf(40.0, 40.0), None, false, m4, false);
    assert_eq!(st.exiting_count(), 0);
    st.mark_slot_exiting(s1);
    assert_eq!(st.exiting_count(), 1);

    st.stage_unvisited_retire();
    // Staged retirement has not freed s2 yet.
    assert_eq!(st.slot_of_key(2), Some(s2));

    st.abort_full_commit();
    assert_eq!(st.slot_of_key(5), None);
    assert_eq!(st.slot_of_key(6), None);
    assert_eq!(st.slot_len(), 4);
    assert_eq!(st.mounted_node_index(1), Some(s1.0 as usize));
    assert_eq!(st.mounted_node_index(2), Some(s2.0 as usize));
    assert!(st.is_slot_exiting(s4));
    assert_eq!(st.exiting_count(), 1);
    assert_eq!(st.live_count(), 2);
    assert_eq!(st.resident_count(), 3);

    // Resurrecting an exiting slot and re-marking it exiting before abort must not free it.
    st.begin_commit();
    let m4 = st.begin_children();
    st.sync_node(4, 3, fixed_leaf(40.0, 40.0), None, false, m4, false);
    st.mark_slot_exiting(s4);
    st.abort_full_commit();
    assert!(st.is_slot_exiting(s4));
    assert_eq!(st.slot_of_key(4), Some(s4));
    assert_eq!(st.exiting_count(), 1);
    assert_eq!(st.live_count(), 2);

    // Now stage and commit retirement of s2; matches `finish_flatten` semantics.
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    st.stage_unvisited_retire();
    assert_eq!(st.slot_of_key(2), Some(s2));
    st.commit_staged_retire();
    assert_eq!(st.slot_of_key(1), Some(s1));
    assert_eq!(st.slot_of_key(2), None);
    assert!(st.is_slot_exiting(s4));
    assert_eq!(st.live_count(), 1);
    assert_eq!(st.resident_count(), 2);

    // Duplicate `finish_flatten` remains an idempotent no-op.
    st.finish_flatten();
    assert_eq!(st.live_count(), 1);
    assert_eq!(st.resident_count(), 2);
}

#[test]
fn rehydrate_slots_restores_mounted_exiting_and_free_slots_and_stages_unvisited_retire() {
    use rune_layout::RehydrateSlot;

    let mut st = LayoutStore::with_capacity(0);
    let spec = [
        RehydrateSlot::Mounted(0),
        RehydrateSlot::Free,
        RehydrateSlot::Exiting(42),
        RehydrateSlot::Free,
        RehydrateSlot::Mounted(100_000),
        RehydrateSlot::Mounted(7),
    ];
    st.rehydrate_slots(spec.len(), |i| spec[i]);

    assert_eq!(st.slot_len(), 6);
    assert_eq!(st.live_count(), 3);
    assert_eq!(st.exiting_count(), 1);
    assert_eq!(st.resident_count(), 4);
    assert_eq!(st.slot_of_key(0), Some(SlotId(0)));
    assert_eq!(st.slot_of_key(42), Some(SlotId(2)));
    assert_eq!(st.slot_of_key(100_000), Some(SlotId(4)));
    assert_eq!(st.slot_of_key(7), Some(SlotId(5)));
    assert!(st.is_slot_exiting(SlotId(2)));

    // First commit after rehydration: existing mounted slots keep their exact `SlotId`, `can_reuse`
    // is false (`MUTATED_BIT` set), new keys recycle free holes in ascending order, and unvisited
    // mounted slots stage for retirement while exiting slots stay intact.
    st.begin_commit();
    assert!(!st.can_reuse(0, SlotId(0)));
    assert!(!st.can_reuse(100_000, SlotId(4)));
    assert_eq!(st.alloc_slot_for_key(100_000), SlotId(4));
    assert_eq!(st.alloc_slot_for_key(0), SlotId(0));
    assert_eq!(st.alloc_slot_for_key(99), SlotId(1));
    assert_eq!(st.alloc_slot_for_key(100), SlotId(3));

    let m0 = st.begin_children();
    let (s0, d0) = st.sync_node(0, 0, LayoutStyle::default(), None, false, m0, false);
    assert_eq!(s0, SlotId(0));
    assert!(d0, "rehydrated mounted slot must re-sync even when authored style matches default");
    let m4 = st.begin_children();
    let (s4, d4) = st.sync_node(100_000, 4, fixed_leaf(24.0, 12.0), None, false, m4, false);
    assert_eq!(s4, SlotId(4));
    assert!(d4);
    let m99 = st.begin_children();
    st.sync_node(99, 1, fixed_leaf(10.0, 10.0), None, false, m99, false);
    let m100 = st.begin_children();
    st.sync_node(100, 3, fixed_leaf(10.0, 10.0), None, false, m100, false);

    // Key 7 (SlotId(5)) was not visited so it stages for retirement; exiting key 42 stays untouched.
    st.stage_unvisited_retire();
    assert_eq!(st.staged_retire_slots(), &[SlotId(5)]);
    st.commit_staged_retire();

    assert_eq!(st.slot_of_key(7), None);
    assert_eq!(st.slot_of_key(0), Some(SlotId(0)));
    assert_eq!(st.slot_of_key(99), Some(SlotId(1)));
    assert_eq!(st.slot_of_key(42), Some(SlotId(2)));
    assert_eq!(st.slot_of_key(100), Some(SlotId(3)));
    assert_eq!(st.slot_of_key(100_000), Some(SlotId(4)));
    assert!(st.is_slot_exiting(SlotId(2)));
    assert_eq!(st.live_count(), 4);
    assert_eq!(st.exiting_count(), 1);
}

#[test]
fn reuse_and_unpark_slots_identity_preserve_slot_indices() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m1 = st.begin_children();
    let (s1, _) = st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m2 = st.begin_children();
    let (_s2, _) = st.sync_node(2, 1, fixed_leaf(20.0, 20.0), None, false, m2, false);
    let m3 = st.begin_children();
    let (s3, _) = st.sync_node(3, 2, fixed_leaf(30.0, 30.0), None, false, m3, false);
    let m4 = st.begin_children();
    let (s4, _) = st.sync_node(4, 3, fixed_leaf(40.0, 40.0), None, false, m4, false);
    st.finish_flatten();

    // Drop key 2 (leaving a hole at slot 1) and park keys 3 and 4.
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    st.stage_park_slots(&[s3, s4], |_| true, |_| false);
    st.finish_flatten();
    st.commit_staged_park_slots(&[s3, s4]);
    assert_eq!(st.slot_of_key(2), None);
    assert_eq!(st.parked_count(), 2);

    // Unpark in reverse order with identity indices (slot 1 remains free).
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    st.unpark_slots_identity(&[]);
    st.unpark_slots_identity(&[s4, s3]);
    st.finish_flatten();
    assert_eq!(st.parked_count(), 0);
    assert_eq!(st.mounted_node_index(3), Some(s3.0 as usize));
    assert_eq!(st.mounted_node_index(4), Some(s4.0 as usize));

    // Reuse in arbitrary sparse order with identity indices.
    st.begin_commit();
    st.reuse_slots_identity(core::iter::empty());
    st.reuse_slots_identity([s4, s1, s3].into_iter());
    st.finish_flatten();
    assert_eq!(st.mounted_node_index(1), Some(s1.0 as usize));
    assert_eq!(st.mounted_node_index(3), Some(s3.0 as usize));
    assert_eq!(st.mounted_node_index(4), Some(s4.0 as usize));
}

#[test]
fn abort_full_commit_and_restore_and_clear_prev_boxes_restore_geometry() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m1 = st.begin_children();
    let (s1, _) = st.sync_node(1, 0, fixed_leaf(10.0, 10.0), None, false, m1, false);
    let m2 = st.begin_children();
    let (s2, _) = st.sync_node(2, 1, fixed_leaf(20.0, 20.0), None, false, m2, false);
    let mr = st.begin_children();
    st.push_child(s1);
    st.push_child(s2);
    let (root, _) = st.sync_node(100, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, mr, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    st.clear_box_written();
    let (b_root, b1, b2) = (st.box_layout(root), st.box_layout(s1), st.box_layout(s2));

    // Standalone relayout rollback via `restore_and_clear_prev_boxes`.
    st.set_style_and_mark_ancestors(s1, fixed_leaf(77.0, 33.0), [root]);
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    assert!(!st.box_layout(s1).bit_eq(&b1));
    assert!(st.is_box_written(s1));
    assert!(
        st.box_written_slots()
            .get(s1.0 as usize >> 6)
            .is_some_and(|&w| (w & (1u64 << (s1.0 & 63))) != 0)
    );
    st.restore_and_clear_prev_boxes();
    assert!(st.box_layout(s1).bit_eq(&b1));
    assert!(st.box_layout(root).bit_eq(&b_root));
    assert!(!st.has_any_box_written());
    assert!(st.box_written_slots().iter().all(|&w| w == 0));

    // Full-commit abort with no appended tail slots restores mutated boxes and clears staged retire.
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(99.0, 50.0), None, false, m1, false);
    let mr = st.begin_children();
    st.push_child(s1);
    st.sync_node(100, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, mr, false);
    st.stage_unvisited_retire();
    assert_eq!(st.staged_retire_slots(), &[s2]);
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    assert!(!st.box_layout(s1).bit_eq(&b1));
    st.abort_full_commit();
    assert!(st.staged_retire_slots().is_empty());
    assert!(st.box_layout(s1).bit_eq(&b1));
    assert!(st.box_layout(s2).bit_eq(&b2));
    assert!(st.box_layout(root).bit_eq(&b_root));
    assert!(!st.has_any_box_written());

    // Full-commit abort with an appended tail slot truncates the tail and restores pre-existing boxes.
    st.begin_commit();
    let m1 = st.begin_children();
    st.sync_node(1, 0, fixed_leaf(44.0, 22.0), None, false, m1, false);
    let m3 = st.begin_children();
    let (s3, _) = st.sync_node(3, 3, fixed_leaf(5.0, 5.0), None, false, m3, false);
    let mr = st.begin_children();
    st.push_child(s1);
    st.push_child(s3);
    st.sync_node(100, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, mr, false);
    st.stage_unvisited_retire();
    assert_eq!(st.staged_retire_slots(), &[s2]);
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    assert!(!st.box_layout(s1).bit_eq(&b1));
    st.abort_full_commit();
    assert_eq!(st.slot_len(), 3);
    assert!(st.staged_retire_slots().is_empty());
    assert!(st.box_layout(s1).bit_eq(&b1));
    assert!(st.box_layout(s2).bit_eq(&b2));
    assert!(st.box_layout(root).bit_eq(&b_root));
    assert!(!st.has_any_box_written());
}

#[test]
fn abort_partial_commit_clears_sibling_final_caches_after_speculative_solve() {
    let col_style = || LayoutStyle::rune_base(FlexDirection::Column);
    let mut root_style = col_style();
    root_style.set_size(Size::new(length(400.0), length(400.0)));
    let mut grow_style = col_style();
    grow_style.set_flex_grow(1.0);
    grow_style.set_flex_shrink(1.0);
    grow_style.set_min_height(LengthPercentageAuto::length(0.0));
    let mut pill_style = col_style();
    pill_style.set_position(Position::Absolute);
    pill_style.set_inset(Rect {
        left: LengthPercentageAuto::length(0.0),
        right: LengthPercentageAuto::length(0.0),
        top: LengthPercentageAuto::AUTO,
        bottom: LengthPercentageAuto::length(10.0),
    });
    pill_style.set_height(length(32.0));
    let dock_style = col_style();
    let editor_style = |h: f32| {
        let mut s = col_style();
        s.set_height(length(h));
        s
    };
    let room = Size::new(AvailableSpace::Definite(400.0), AvailableSpace::Definite(400.0));

    let sync_full = |st: &mut LayoutStore, editor_h: f32| {
        st.begin_commit();
        let mp = st.begin_children();
        let (pill, pd) = st.sync_node(10, 0, pill_style.clone(), None, false, mp, false);
        let mi = st.begin_children();
        st.push_child(pill);
        let (inner, id) = st.sync_node(11, 1, grow_style.clone(), None, false, mi, pd);
        let ms = st.begin_children();
        st.push_child(inner);
        let (sibling, sd) = st.sync_node(12, 2, grow_style.clone(), None, false, ms, id);
        let me = st.begin_children();
        let (editor, ed) = st.sync_node(20, 3, editor_style(editor_h), None, false, me, false);
        let md = st.begin_children();
        st.push_child(editor);
        let (dock, dd) = st.sync_node(21, 4, dock_style.clone(), None, false, md, ed);
        let mr = st.begin_children();
        st.push_child(sibling);
        st.push_child(dock);
        let (root, _) = st.sync_node(1, 5, root_style.clone(), None, false, mr, sd || dd);
        st.finish_flatten();
        (root, sibling, inner, pill, dock, editor)
    };

    let mut st = LayoutStore::new();
    let (root, sibling, inner, pill, dock, editor) = sync_full(&mut st, 40.0);
    st.compute_layout(root, room, zero_leaf);
    st.clear_box_written();
    assert_eq!(st.box_layout(sibling).h, 360.0);
    assert_eq!(st.box_layout(inner).h, 360.0);
    assert_eq!(st.box_layout(pill).y, 318.0);
    assert_eq!(st.box_layout(dock).h, 40.0);

    // Speculative partial solve grows `editor` 40 -> 64, shrinking `sibling` and moving `pill` up,
    // then aborts. Re-solving the rolled-back tree must keep `dock` at 40 (no stale 64 measure).
    let run_aborted_growth = |st: &mut LayoutStore| {
        st.begin_partial_commit([editor]);
        let me = st.begin_children();
        st.sync_node(20, 3, editor_style(64.0), None, false, me, false);
        st.mark_dirty_and_ancestors(editor, [dock, root]);
        st.compute_layout(root, room, zero_leaf);
        assert_eq!(st.box_layout(pill).y, 294.0);
        st.abort_partial_commit();
        assert_eq!(st.box_layout(sibling).h, 360.0);
        assert_eq!(st.box_layout(inner).h, 360.0);
        assert_eq!(st.box_layout(pill).y, 318.0);
        assert_eq!(st.box_layout(dock).h, 40.0);
    };

    run_aborted_growth(&mut st);
    st.compute_layout(root, room, zero_leaf);
    st.clear_box_written();
    assert_eq!(st.box_layout(dock).h, 40.0);
    assert_eq!(st.box_layout(sibling).h, 360.0);
    assert_eq!(st.box_layout(inner).h, 360.0);
    assert_eq!(st.box_layout(pill).y, 318.0);

    // Now abort a speculative 40 -> 64 growth and immediately run the fallback full commit at 64.
    // Clean `sibling` must not hit the aborted `PerformLayout` cache with rolled-back child boxes.
    run_aborted_growth(&mut st);
    sync_full(&mut st, 64.0);
    st.compute_layout(root, room, zero_leaf);
    assert_eq!(st.box_layout(dock).h, 64.0);
    assert_eq!(st.box_layout(sibling).h, 336.0);
    assert_eq!(st.box_layout(inner).h, 336.0);
    assert_eq!(st.box_layout(pill).y, 294.0);
}
