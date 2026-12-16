//! Unit tests for `LayoutStore` commit slot insertion and `MUTATED_BIT` tracking.

use crate::prelude::*;
use crate::{CompactCache, compute_leaf_layout};

use super::slot::MUTATED_BIT;

fn fixed_style(w: f32, h: f32) -> LayoutStyle {
    let mut style = LayoutStyle::rune_base(FlexDirection::Row);
    style.set_size(Size::new(length(w), length(h)));
    style
}

fn zero_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

#[test]
fn warm_clean_insert_skips_mutated_bit_while_dirty_and_cold_set_it() {
    let mut st = LayoutStore::new();
    let parent_style = fixed_style(120.0, 40.0);
    let leaf_style = fixed_style(60.0, 24.0);

    // Cold inserts (`warm == None`) set `MUTATED_BIT` and enqueue `mutated_slots`.
    st.begin_commit();
    let cm = st.begin_children();
    let (leaf, leaf_dirty) = st.sync_node(11, 1, leaf_style.clone(), None, false, cm, false);
    assert!(leaf_dirty);
    assert!(st.meta[leaf.0 as usize].has_mutated());
    assert_ne!(st.meta[leaf.0 as usize].len_and_flags & MUTATED_BIT, 0);
    assert!(st.mutated_slots.contains(&leaf.0));

    let pm = st.begin_children();
    st.push_child(leaf);
    let (parent, parent_dirty) =
        st.sync_node(10, 0, parent_style.clone(), None, false, pm, leaf_dirty);
    assert!(parent_dirty);
    st.finish_flatten();

    st.compute_layout(parent, Size::MAX_CONTENT, zero_leaf);
    let parent_snap = st.snapshot_parked_slot(parent);
    let leaf_snap = st.snapshot_parked_slot(leaf);
    assert!(!parent_snap.cache.is_empty());
    assert!(!leaf_snap.cache.is_empty());

    // Unmount and drain `mutated_slots` so the next splice reuses freed slots first.
    st.begin_commit();
    st.finish_flatten();
    st.compact_if_sparse(|_, _| {});
    assert_eq!(st.live_count(), 0);
    assert_eq!(st.free.len(), 2);
    assert!(st.mutated_slots.is_empty());

    // Warm clean splice (`!dirty`) leaves `MUTATED_BIT` cleared and skips `mutated_slots` on
    // both recycled free slots (`10`, `11`) and a freshly pushed slot (`20`).
    st.clear_box_written();
    st.begin_commit();
    let mut warm_nodes = [(10u64, SlotId(0)), (11u64, SlotId(0))];
    let (warm_parent, warm_dirty) = st.splice_parked_subtree(
        &mut warm_nodes,
        0,
        &[parent_style.clone(), leaf_style.clone()],
        &[],
        &[1, 1],
        &[1],
        Some(&[parent_snap, leaf_snap]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert!(!warm_dirty);
    assert_eq!(warm_parent, warm_nodes[0].1);
    assert!(st.free.is_empty());

    let mut fresh_warm = [(20u64, SlotId(0))];
    let (s20, fresh_dirty) = st.splice_parked_subtree(
        &mut fresh_warm,
        2,
        &[leaf_style.clone()],
        &[],
        &[0],
        &[],
        Some(&[leaf_snap]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert!(!fresh_dirty);
    for slot in [warm_nodes[0].1, warm_nodes[1].1, s20] {
        assert!(!st.meta[slot.0 as usize].has_mutated());
        assert_eq!(st.meta[slot.0 as usize].len_and_flags & MUTATED_BIT, 0);
        assert!(st.is_box_written(slot));
    }
    assert!(st.mutated_slots.is_empty());
    st.finish_flatten();

    // Without draining `mutated_slots`, clean warm slots remain reusable on the next commit.
    st.begin_commit();
    assert!(st.can_reuse(10, warm_nodes[0].1));
    assert!(st.can_reuse(11, warm_nodes[1].1));
    assert!(st.can_reuse(20, s20));

    // Cold splice (`None`), empty warm cache (`41`), and warm parent with a dirty child (`40`)
    // all stay dirty and set `MUTATED_BIT` / enqueue `mutated_slots`.
    let mut cold_node = [(30u64, SlotId(0))];
    let (s30, cold_dirty) = st.splice_parked_subtree(
        &mut cold_node,
        0,
        &[leaf_style.clone()],
        &[],
        &[0],
        &[],
        None,
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert!(cold_dirty);

    let mut empty_leaf_snap = leaf_snap;
    empty_leaf_snap.cache = CompactCache::new();
    let mut dirty_nodes = [(40u64, SlotId(0)), (41u64, SlotId(0))];
    let (s40, dirty_tree) = st.splice_parked_subtree(
        &mut dirty_nodes,
        1,
        &[parent_style, leaf_style],
        &[],
        &[1, 1],
        &[1],
        Some(&[parent_snap, empty_leaf_snap]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    let s41 = dirty_nodes[1].1;
    assert!(dirty_tree);
    assert_eq!(s40, dirty_nodes[0].1);

    for slot in [s30, s40, s41] {
        assert!(st.meta[slot.0 as usize].has_mutated());
        assert!(st.mutated_slots.contains(&slot.0));
    }
    st.finish_flatten();

    st.begin_commit();
    assert!(!st.can_reuse(30, s30));
    assert!(!st.can_reuse(40, s40));
    assert!(!st.can_reuse(41, s41));
    st.finish_flatten();
}
