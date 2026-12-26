//! Unit tests for `LayoutStore::splice_parked_subtree` contract validation and side-effect safety.

use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::compute_leaf_layout;
use crate::prelude::*;

use super::{CulledColumnCache, NODE_IDX_LIMIT};

fn fixed_style(w: f32, h: f32) -> LayoutStyle {
    let mut style = LayoutStyle::rune_base(FlexDirection::Row);
    style.set_size(Size::new(length(w), length(h)));
    style
}

fn zero_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn panic_message(res: Result<(), Box<dyn std::any::Any + Send>>) -> String {
    let payload = res.expect_err("expected splice_parked_subtree to panic");
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        panic!("unexpected non-string panic payload");
    }
}

fn dummy_cull_cache() -> CulledColumnCache {
    CulledColumnCache {
        list_slot: 0,
        child_start: 0,
        count: 1,
        whole_rows: true,
        has_pct_margin: false,
        all_same: true,
        gap_bits: 0,
        inset_top_bits: 0,
        inset_h_bits: 0,
        inset_left_bits: 0,
        cached_inner_w_bits: None,
        align_items: crate::types::AlignItems::STRETCH,
        first_child: 0,
        content_h: 10.0,
        cleared_runs: [(0, 0); 2],
        materializing_slot: super::UNMOUNTED,
    }
}

fn assert_store_untouched(st: &LayoutStore, expected_cull_caches: usize) {
    assert_eq!(st.live_count(), 0);
    assert!(st.meta.is_empty());
    assert!(st.child_scratch.is_empty());
    assert_eq!(st.cull_column_caches.len(), expected_cull_caches);
}

#[test]
fn splice_parked_subtree_rejects_empty_and_mismatched_slices_before_mutation() {
    let style = fixed_style(40.0, 20.0);
    let mut snap_store = LayoutStore::new();
    snap_store.begin_commit();
    let cm = snap_store.begin_children();
    let (leaf, _) = snap_store.sync_node(1, 0, style.clone(), None, false, cm, false);
    snap_store.finish_flatten();
    snap_store.compute_layout(leaf, Size::MAX_CONTENT, zero_leaf);
    let snap = snap_store.snapshot_parked_slot(leaf);

    // 1. Empty `nodes` slice.
    let mut st = LayoutStore::new();
    st.cull_column_caches.push(dummy_cull_cache());
    let msg = panic_message(catch_unwind(AssertUnwindSafe(|| {
        let mut nodes: [(); 0] = [];
        let _ = st.splice_parked_subtree(
            &mut nodes,
            0,
            &[],
            &[],
            &[],
            &[],
            None,
            |_| 0,
            |_| SlotId(0),
            |_, _| {},
        );
    })));
    assert!(
        msg.contains("LayoutStore::splice_parked_subtree: nodes slice must be non-empty"),
        "unexpected panic message: {msg}",
    );
    assert_store_untouched(&st, 1);

    // 2. Mismatched `styles` length (shorter and longer).
    for styles in [vec![], vec![style.clone(), style.clone()]] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        st.cull_column_caches.push(dummy_cull_cache());
        let mut nodes = [(10u64, SlotId(0))];
        let msg = panic_message(catch_unwind(AssertUnwindSafe(|| {
            let _ = st.splice_parked_subtree(
                &mut nodes,
                0,
                &styles,
                &[],
                &[0],
                &[],
                None,
                |n| n.0,
                |n| n.1,
                |n, id| n.1 = id,
            );
        })));
        assert!(
            msg.contains("LayoutStore::splice_parked_subtree: styles len"),
            "unexpected panic message: {msg}",
        );
        assert_store_untouched(&st, 1);
    }

    // 3. Mismatched `child_ends` length (shorter and longer).
    for child_ends in [vec![], vec![0u32, 0]] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        st.cull_column_caches.push(dummy_cull_cache());
        let mut nodes = [(10u64, SlotId(0))];
        let msg = panic_message(catch_unwind(AssertUnwindSafe(|| {
            let _ = st.splice_parked_subtree(
                &mut nodes,
                0,
                std::slice::from_ref(&style),
                &[],
                &child_ends,
                &[],
                None,
                |n| n.0,
                |n| n.1,
                |n, id| n.1 = id,
            );
        })));
        assert!(
            msg.contains("LayoutStore::splice_parked_subtree: child_ends len"),
            "unexpected panic message: {msg}",
        );
        assert_store_untouched(&st, 1);
    }

    // 4. Mismatched `warm_layouts` length (shorter and longer).
    for warm in [vec![], vec![snap, snap]] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        st.cull_column_caches.push(dummy_cull_cache());
        let mut nodes = [(10u64, SlotId(0))];
        let msg = panic_message(catch_unwind(AssertUnwindSafe(|| {
            let _ = st.splice_parked_subtree(
                &mut nodes,
                0,
                std::slice::from_ref(&style),
                &[],
                &[0],
                &[],
                Some(&warm),
                |n| n.0,
                |n| n.1,
                |n, id| n.1 = id,
            );
        })));
        assert!(
            msg.contains("LayoutStore::splice_parked_subtree: warm_layouts len"),
            "unexpected panic message: {msg}",
        );
        assert_store_untouched(&st, 1);
    }
}

#[test]
fn splice_parked_subtree_rejects_bad_child_ranges_indices_and_node_idx_base() {
    let style = fixed_style(40.0, 20.0);
    let two_styles = [style.clone(), style.clone()];

    // 1. Non-monotonic `child_ends` (would otherwise mutate node 1 before panicking on node 0).
    {
        let mut st = LayoutStore::new();
        st.begin_commit();
        st.cull_column_caches.push(dummy_cull_cache());
        let mut nodes = [(10u64, SlotId(0)), (11u64, SlotId(0))];
        let msg = panic_message(catch_unwind(AssertUnwindSafe(|| {
            let _ = st.splice_parked_subtree(
                &mut nodes,
                0,
                &two_styles,
                &[],
                &[1, 0],
                &[1],
                None,
                |n| n.0,
                |n| n.1,
                |n, id| n.1 = id,
            );
        })));
        assert!(
            msg.contains("LayoutStore::splice_parked_subtree: child_ends[1]"),
            "unexpected panic message: {msg}",
        );
        assert_store_untouched(&st, 1);
    }

    // 2. `child_ends` exceeding `children.len()`.
    {
        let mut st = LayoutStore::new();
        st.begin_commit();
        st.cull_column_caches.push(dummy_cull_cache());
        let mut nodes = [(10u64, SlotId(0)), (11u64, SlotId(0))];
        let msg = panic_message(catch_unwind(AssertUnwindSafe(|| {
            let _ = st.splice_parked_subtree(
                &mut nodes,
                0,
                &two_styles,
                &[],
                &[2, 2],
                &[1],
                None,
                |n| n.0,
                |n| n.1,
                |n, id| n.1 = id,
            );
        })));
        assert!(
            msg.contains("LayoutStore::splice_parked_subtree: child_ends[0]"),
            "unexpected panic message: {msg}",
        );
        assert_store_untouched(&st, 1);
    }

    // 3. Out-of-bounds (`>= len`), self-referencing (`== k`), and backward (`< k`) child indices.
    for (child_ends, children, expected_node) in [
        ([1u32, 1], [2u32], 0usize),
        ([1u32, 1], [0u32], 0usize),
        ([0u32, 1], [0u32], 1usize),
    ] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        st.cull_column_caches.push(dummy_cull_cache());
        let mut nodes = [(10u64, SlotId(0)), (11u64, SlotId(0))];
        let msg = panic_message(catch_unwind(AssertUnwindSafe(|| {
            let _ = st.splice_parked_subtree(
                &mut nodes,
                0,
                &two_styles,
                &[],
                &child_ends,
                &children,
                None,
                |n| n.0,
                |n| n.1,
                |n, id| n.1 = id,
            );
        })));
        assert!(
            msg.contains(&format!(
                "LayoutStore::splice_parked_subtree: node {expected_node} child index"
            )),
            "unexpected panic message: {msg}",
        );
        assert_store_untouched(&st, 1);
    }

    // 4. `node_idx_base + (len - 1)` reaching `NODE_IDX_LIMIT` or overflowing `u32`.
    for base in [NODE_IDX_LIMIT - 1, NODE_IDX_LIMIT, u32::MAX] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        st.cull_column_caches.push(dummy_cull_cache());
        let mut nodes = [(10u64, SlotId(0)), (11u64, SlotId(0))];
        let msg = panic_message(catch_unwind(AssertUnwindSafe(|| {
            let _ = st.splice_parked_subtree(
                &mut nodes,
                base,
                &two_styles,
                &[],
                &[1, 1],
                &[1],
                None,
                |n| n.0,
                |n| n.1,
                |n, id| n.1 = id,
            );
        })));
        assert!(
            msg.contains("LayoutStore::splice_parked_subtree: node_idx_base"),
            "unexpected panic message: {msg}",
        );
        assert_store_untouched(&st, 1);
    }
}

#[test]
fn splice_parked_subtree_valid_warm_and_trailing_children_succeeds() {
    let parent_style = fixed_style(120.0, 40.0);
    let leaf_style = fixed_style(60.0, 24.0);

    let mut snap_store = LayoutStore::new();
    snap_store.begin_commit();
    let lm = snap_store.begin_children();
    let (leaf, ld) = snap_store.sync_node(11, 1, leaf_style.clone(), Some(99), false, lm, false);
    let pm = snap_store.begin_children();
    snap_store.push_child(leaf);
    let (parent, _) =
        snap_store.sync_node(10, 0, parent_style.clone(), None, false, pm, ld);
    snap_store.finish_flatten();
    snap_store.compute_layout(parent, Size::MAX_CONTENT, zero_leaf);
    let parent_snap = snap_store.snapshot_parked_slot(parent);
    let leaf_snap = snap_store.snapshot_parked_slot(leaf);

    let mut st = LayoutStore::new();
    st.begin_commit();
    st.cull_column_caches.push(dummy_cull_cache());
    let mut nodes = [(10u64, SlotId(0)), (11u64, SlotId(0))];
    // Extra trailing entry in `children` beyond `child_ends.last()` is untouched and allowed.
    let (root, dirty) = st.splice_parked_subtree(
        &mut nodes,
        NODE_IDX_LIMIT - 2,
        &[parent_style, leaf_style],
        &[(1, 99)],
        &[1, 1],
        &[1, 999],
        Some(&[parent_snap, leaf_snap]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    st.finish_flatten();

    assert!(!dirty);
    assert_eq!(root, nodes[0].1);
    assert_eq!(st.live_count(), 2);
    assert!(st.cull_column_caches.is_empty());
    assert_eq!(st.measure_hash(11), Some(Some(99)));
    assert_eq!(st.box_layout(root).w, 120.0);
    assert_eq!(st.box_layout(nodes[1].1).w, 60.0);
}
