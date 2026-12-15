//! Unit tests for [`super::LayoutStore`].

use super::LayoutStore;

#[test]
fn with_capacity_zero_allocates_no_child_scratch() {
    let zero = LayoutStore::with_capacity(0);
    assert_eq!(zero.slots.capacity(), 0);
    assert_eq!(zero.node_idx.capacity(), 0);
    assert_eq!(zero.slot_keys.capacity(), 0);
    assert_eq!(zero.box_written_slots.capacity(), 0);
    assert!(!zero.boxes_clean_since_apply());
    assert_eq!(zero.dense_by_key.capacity(), 0);
    assert_eq!(zero.sparse_by_key.capacity(), 0);
    assert_eq!(zero.prev_children.capacity(), 0);
    assert_eq!(zero.curr_children.capacity(), 0);
    assert_eq!(zero.child_scratch.capacity(), 0);
    assert_eq!(zero.curr_live_slots.capacity(), 0);
    assert_eq!(zero.prev_live_slots.capacity(), 0);
    assert_eq!(zero.grid_infos.capacity(), 0);
    assert_eq!(zero.resolved_insets.capacity(), 0);
    assert_eq!(zero.cache_overflows.capacity(), 0);
    assert_eq!(zero.scratch.heap_bytes(), 0);

    let nonzero = LayoutStore::with_capacity(8);
    assert!(nonzero.child_scratch.capacity() >= 64);
}

#[test]
fn first_baseline_reads_cached_perform_layout_entry() {
    use crate::style::CompactStyle;
    use taffy::geometry::Size;
    use taffy::style::AvailableSpace;
    use taffy::tree::{Baselines, LayoutOutput};

    let mut store = LayoutStore::new();
    store.begin_commit();
    let mark = store.begin_children();
    let (mut root, _) =
        store.sync_node(1, 0, CompactStyle::default(), Some(7), false, mark, false);
    store.end_commit(&mut root, |_, _| {});
    assert_eq!(store.first_baseline(root), None);

    let room = Size {
        width: AvailableSpace::MaxContent,
        height: AvailableSpace::MaxContent,
    };
    store.compute_layout(root, room, |_, _, _| {
        let mut out = LayoutOutput::from_outer_size(Size {
            width: 40.0,
            height: 20.0,
        });
        out.baselines = Baselines::from_first(Some(14.5));
        out
    });
    assert_eq!(store.first_baseline(root), Some(14.5));

    store.mark_all_dirty();
    assert_eq!(store.first_baseline(root), None);
}

#[test]
fn mounted_style_rejects_retired_and_compacted_slots() {
    use crate::style::CompactStyle;

    let mut store = LayoutStore::new();
    store.begin_commit();
    let mut stale_slot = None;
    let mark_root = store.begin_children();
    for i in 1..=200u64 {
        let m = store.begin_children();
        let (s, _) = store.sync_node(
            i + 1,
            i as u32,
            CompactStyle::default(),
            None,
            false,
            m,
            false,
        );
        if i == 200 {
            stale_slot = Some((i + 1, s));
        }
        store.push_child(s);
    }
    let (mut root, _) =
        store.sync_node(1, 0, CompactStyle::default(), None, false, mark_root, false);
    store.end_commit(&mut root, |_, _| {});
    let (stale_key, stale_id) = stale_slot.unwrap();
    assert!(store.mounted_style(stale_key, stale_id).is_some());

    // Drop all 200 children so compaction shrinks `slots` well below `stale_id`.
    store.begin_commit();
    let mark_root = store.begin_children();
    let (mut root2, _) =
        store.sync_node(1, 0, CompactStyle::default(), None, false, mark_root, false);
    store.end_commit(&mut root2, |_, _| {});
    assert!(
        (stale_id.0 as usize) >= store.slots.len(),
        "compaction should shrink slots below stale_id ({} >= {})",
        stale_id.0,
        store.slots.len()
    );
    assert!(store.mounted_style(stale_key, stale_id).is_none());
    assert!(store.mounted_style(1, root2).is_some());
}

#[test]
fn total_computed_nodes_accumulates_across_multi_pass_and_subtree_solves() {
    use crate::style::CompactStyle;
    use taffy::geometry::Size;
    use taffy::style::{AvailableSpace, Dimension};
    use taffy::tree::LayoutOutput;

    let mut store = LayoutStore::new();
    store.begin_commit();
    let m_leaf = store.begin_children();
    let (leaf, _) =
        store.sync_node(3, 2, CompactStyle::default(), Some(1), false, m_leaf, false);
    let m_sub = store.begin_children();
    store.push_child(leaf);
    let mut sub_style = CompactStyle::default();
    sub_style.set_width(Dimension::length(120.0));
    sub_style.set_height(Dimension::length(80.0));
    let (sub, _) = store.sync_node(2, 1, sub_style, None, false, m_sub, true);
    let m_root = store.begin_children();
    store.push_child(sub);
    let (mut root, _) =
        store.sync_node(1, 0, CompactStyle::default(), None, false, m_root, true);
    store.end_commit(&mut root, |_, _| {});

    store.reset_computed_nodes();
    let room_a = Size {
        width: AvailableSpace::Definite(300.0),
        height: AvailableSpace::Definite(200.0),
    };
    store.compute_layout(root, room_a, |_, _, _| {
        LayoutOutput::from_outer_size(Size {
            width: 40.0,
            height: 20.0,
        })
    });
    let pass1 = store.last_computed_nodes();
    assert!(pass1 >= 3);
    assert_eq!(store.total_computed_nodes(), pass1);

    // Second pass inside the same commit (e.g. subtree refit) adds onto total_computed_nodes
    // while last_computed_nodes reflects only the most recent pass.
    store.mark_dirty_and_ancestors(leaf, [sub]);
    let sub_room = Size {
        width: AvailableSpace::Definite(120.0),
        height: AvailableSpace::Definite(80.0),
    };
    store.compute_subtree_layout(sub, sub_room, |_, _, _| {
        LayoutOutput::from_outer_size(Size {
            width: 48.0,
            height: 22.0,
        })
    });
    let pass2 = store.last_computed_nodes();
    assert!(pass2 >= 2);
    assert_eq!(store.total_computed_nodes(), pass1 + pass2);

    store.reset_computed_nodes();
    assert_eq!(store.total_computed_nodes(), 0);
}

#[test]
fn slot_keys_sync_across_insert_reuse_remove_key_zero_rekey_and_clear() {
    use crate::style::CompactStyle;

    let mut store = LayoutStore::new();
    // Commit 1: mount keys 0, 1, 2, and u64::MAX under root key 10.
    store.begin_commit();
    let m0 = store.begin_children();
    let (s0, _) = store.sync_node(0, 1, CompactStyle::default(), None, false, m0, false);
    let m1 = store.begin_children();
    let (s1, _) = store.sync_node(1, 2, CompactStyle::default(), None, false, m1, false);
    let m2 = store.begin_children();
    let (s2, _) = store.sync_node(2, 3, CompactStyle::default(), None, false, m2, false);
    let mmax = store.begin_children();
    let (smax, _) = store.sync_node(
        u64::MAX,
        4,
        CompactStyle::default(),
        None,
        false,
        mmax,
        false,
    );
    let mroot = store.begin_children();
    store.push_child(s0);
    store.push_child(s1);
    store.push_child(s2);
    store.push_child(smax);
    let (mut root, _) =
        store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
    store.end_commit(&mut root, |_, _| {});

    assert!(store.mounted_style(0, s0).is_some());
    assert!(store.mounted_style(0, s1).is_none());
    assert!(store.mounted_style(1, s1).is_some());
    assert!(store.mounted_style(u64::MAX, smax).is_some());

    // Commit 2: drop key 0 and key 2; verify neither false-matches after retirement.
    store.begin_commit();
    assert!(store.can_reuse(0, s0));
    assert!(store.can_reuse(1, s1));
    assert!(store.can_reuse(u64::MAX, smax));
    assert!(!store.can_reuse(0, s2));
    store.reuse_slot(s1, 1);
    store.reuse_slot(smax, 2);
    let mroot = store.begin_children();
    store.push_child(s1);
    store.push_child(smax);
    let (mut root, _) =
        store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
    store.end_commit(&mut root, |_, _| {});

    assert!(store.mounted_style(0, s0).is_none());
    assert!(store.mounted_style(0, s2).is_none());
    assert!(store.mounted_style(2, s2).is_none());
    assert!(store.mounted_style(1, s1).is_some());
    assert!(store.mounted_style(u64::MAX, smax).is_some());

    // Commit 3: freed slots (with slot_keys[idx] == 0) must NEVER false-match key 0 in can_reuse.
    store.begin_commit();
    assert!(!store.can_reuse(0, s0));
    assert!(!store.can_reuse(0, s2));
    assert!(!store.can_reuse(2, s2));
    // Rekey s1 (key 1 -> key 0) and smax (u64::MAX -> key 77), and recycle a freed slot for key 99.
    let rekeys = [(1u64, 0u64, s1, 1u32), (u64::MAX, 77u64, smax, 2u32)];
    store.rekey_and_reuse_batch(rekeys.into_iter());
    let m99 = store.begin_children();
    let (s99, _) = store.sync_node(99, 3, CompactStyle::default(), None, false, m99, false);
    let mroot = store.begin_children();
    store.push_child(s1);
    store.push_child(smax);
    store.push_child(s99);
    let (mut root, _) =
        store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
    store.end_commit(&mut root, |_, _| {});

    assert!(store.mounted_style(0, s1).is_some());
    assert!(store.mounted_style(0, s0).is_none());
    assert!(store.mounted_style(1, s1).is_none());
    assert!(store.mounted_style(77, smax).is_some());
    assert!(store.mounted_style(u64::MAX, smax).is_none());
    assert!(store.mounted_style(99, s99).is_some());

    // Grow past the 64-slot compaction threshold, drop the fillers without compacting, then
    // compact via `trim` so `compact_slots_inner` remaps key `0` alongside non-zero keys.
    store.begin_commit();
    store.reuse_slot(s1, 1);
    store.reuse_slot(smax, 2);
    store.reuse_slot(s99, 3);
    let mut fillers = Vec::new();
    for f in 0..80u32 {
        let mf = store.begin_children();
        let (sf, _) = store.sync_node(
            1000 + f as u64,
            4 + f,
            CompactStyle::default(),
            None,
            false,
            mf,
            false,
        );
        fillers.push(sf);
    }
    let mroot = store.begin_children();
    store.push_child(s1);
    store.push_child(smax);
    store.push_child(s99);
    for sf in fillers {
        store.push_child(sf);
    }
    let _ = store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
    store.finish_flatten();

    store.begin_commit();
    store.reuse_slot(s1, 1);
    store.reuse_slot(smax, 2);
    store.reuse_slot(s99, 3);
    let mroot = store.begin_children();
    store.push_child(s1);
    store.push_child(smax);
    store.push_child(s99);
    let (mut root_slot, _) =
        store.sync_node(10, 0, CompactStyle::default(), None, false, mroot, true);
    store.finish_flatten();
    assert!(store.needs_compact());

    let mut remapped = [root_slot, s1, smax, s99];
    store.trim(false, Some(&mut root_slot), |me, s| {
        remapped[me as usize] = s
    });
    assert_eq!(remapped[0], root_slot);
    assert!(store.mounted_style(10, remapped[0]).is_some());
    assert!(store.mounted_style(0, remapped[1]).is_some());
    assert!(store.mounted_style(77, remapped[2]).is_some());
    assert!(store.mounted_style(99, remapped[3]).is_some());

    // Clear all nodes (live == 0) and trim both active and idle_rest.
    store.begin_commit();
    store.finish_flatten();
    store.trim(false, None, |_, _| {});
    assert!(store.mounted_style(0, remapped[1]).is_none());
    assert!(store.zero_key_slot.is_none());
    store.trim(true, None, |_, _| {});
    assert_eq!(store.slot_keys.capacity(), 0);
    assert!(store.zero_key_slot.is_none());
}

#[test]
fn box_written_slots_persist_across_discarded_passes_until_clear_box_written() {
    use crate::style::CompactStyle;
    use taffy::geometry::Size;
    use taffy::style::{AvailableSpace, Dimension};
    use taffy::tree::LayoutOutput;

    let mut store = LayoutStore::new();
    store.begin_commit();
    let mut kids = Vec::new();
    for i in 1..=70u32 {
        let m = store.begin_children();
        let mut st = CompactStyle::default();
        st.set_width(Dimension::length(10.0));
        st.set_height(Dimension::length(10.0));
        let (s, _) = store.sync_node(i as u64 + 1, i, st, None, false, m, false);
        kids.push(s);
    }
    let mroot = store.begin_children();
    for &k in &kids {
        store.push_child(k);
    }
    let (mut root, _) =
        store.sync_node(1, 0, CompactStyle::default(), None, false, mroot, true);
    store.end_commit(&mut root, |_, _| {});

    // Fresh store reports written until the first committed `clear_box_written()`.
    assert!(!store.boxes_clean_since_apply());
    assert!(store.is_box_written(root));
    assert!(store.is_box_written(kids[69]));

    store.clear_box_written();
    assert!(store.boxes_clean_since_apply());
    assert!(!store.is_box_written(root));
    assert!(!store.is_box_written(kids[63]));
    assert!(!store.is_box_written(kids[64]));

    let room = Size {
        width: AvailableSpace::Definite(200.0),
        height: AvailableSpace::Definite(200.0),
    };
    store.compute_layout(root, room, |_, _, _| {
        LayoutOutput::from_outer_size(Size {
            width: 10.0,
            height: 10.0,
        })
    });
    assert!(store.is_box_written(root));
    assert!(store.is_box_written(kids[62]));
    assert!(store.is_box_written(kids[63]));
    assert!(store.is_box_written(kids[69]));

    // Simulating a discarded pass (`reset_computed_nodes` + `begin_commit` without
    // `clear_box_written`) MUST retain every written slot bit.
    store.reset_computed_nodes();
    store.begin_commit();
    assert!(store.is_box_written(root));
    assert!(store.is_box_written(kids[63]));
    assert!(store.is_box_written(kids[69]));

    // Landing `apply` clears the bitset cleanly.
    store.clear_box_written();
    assert!(!store.is_box_written(root));
    assert!(!store.is_box_written(kids[63]));
    assert!(!store.is_box_written(kids[69]));
}

#[test]
fn splice_parked_subtree_hits_compact_cache_at_same_width_and_reflows_on_resize() {
    use super::SlotId;
    use crate::style::CompactStyle;
    use taffy::geometry::Size;
    use taffy::style::{AvailableSpace, Dimension, FlexDirection};
    use taffy::tree::LayoutOutput;

    let make_styles = || {
        let mut root_st = CompactStyle::default();
        root_st.set_flex_direction(FlexDirection::Column);
        root_st.set_width(Dimension::percent(1.0));
        root_st.set_height(Dimension::percent(1.0));

        let mut panel_st = CompactStyle::default();
        panel_st.set_flex_direction(FlexDirection::Column);
        panel_st.set_width(Dimension::percent(1.0));
        panel_st.set_padding_all(8.0);
        panel_st.set_border([1.0, 1.0, 1.0, 1.0]);

        let mut leaf_st = CompactStyle::default();
        leaf_st.set_width(Dimension::percent(1.0));
        (root_st, panel_st, leaf_st)
    };
    let (root_st, panel_st, leaf_st) = make_styles();

    // Wrapping leaf measure: height grows when available width shrinks.
    let measure_fn =
        |input: taffy::tree::LayoutInput, _ctx: Option<usize>, _: &CompactStyle| {
            let w = input
                .known_dimensions
                .width
                .or(match input.available_space.width {
                    AvailableSpace::Definite(w) => Some(w),
                    _ => None,
                })
                .unwrap_or(200.0);
            let h = if w >= 220.0 { 24.0 } else { 48.0 };
            LayoutOutput::from_outer_size(Size {
                width: w,
                height: h,
            })
        };

    // Commit 1: mount outer root(1) -> panel(10) -> [leaf(11), leaf(12)].
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m11 = store.begin_children();
    let (s11, _) = store.sync_node(11, 2, leaf_st.clone(), Some(101), false, m11, false);
    let m12 = store.begin_children();
    let (s12, _) = store.sync_node(12, 3, leaf_st.clone(), Some(102), false, m12, false);
    let m10 = store.begin_children();
    store.push_child(s11);
    store.push_child(s12);
    let (s10, _) = store.sync_node(10, 1, panel_st.clone(), None, false, m10, true);
    let m1 = store.begin_children();
    store.push_child(s10);
    let (mut root, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
    store.end_commit(&mut root, |_, _| {});

    let room_wide = Size {
        width: AvailableSpace::Definite(300.0),
        height: AvailableSpace::Definite(200.0),
    };
    store.compute_layout(root, room_wide, measure_fn);
    let orig_panel = store.box_layout(s10);
    let orig_l11 = store.box_layout(s11);
    let orig_l12 = store.box_layout(s12);

    // Commit 2: unmount panel(10) -> snapshot warm slots before finish_flatten recycles them.
    store.begin_commit();
    let m1 = store.begin_children();
    let (root2, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
    let snap = [
        store.snapshot_parked_slot(s10),
        store.snapshot_parked_slot(s11),
        store.snapshot_parked_slot(s12),
    ];
    store.finish_flatten();
    assert_eq!(
        store.live_count(),
        1,
        "only outer root remains live while parked"
    );
    assert!(
        !snap[0].cache.is_empty(),
        "panel snapshot keeps warm CompactCache"
    );
    assert!(
        !snap[1].cache.is_empty(),
        "leaf snapshot keeps warm CompactCache"
    );

    // Commit 3: warm-splice panel(10) back under root(1) at identical width (300x200).
    store.begin_commit();
    let mut parked_nodes = [(10u64, SlotId(0)), (11u64, SlotId(0)), (12u64, SlotId(0))];
    let styles = [panel_st.clone(), leaf_st.clone(), leaf_st.clone()];
    let measures = [(1u32, 101u64), (2u32, 102u64)];
    let child_ends = [2u32, 2u32, 2u32];
    let children = [1u32, 2u32];
    let (sp_root, sp_dirty) = store.splice_parked_subtree(
        &mut parked_nodes,
        1,
        &styles,
        &measures,
        &child_ends,
        &children,
        Some(&snap),
        |n| n.0,
        |n| n.1,
        |n, s| n.1 = s,
    );
    assert!(!sp_dirty, "interior parked slots stay clean on warm splice");
    let m1 = store.begin_children();
    store.push_child(sp_root);
    let (root3, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
    store.finish_flatten();
    assert_eq!(root3, root2);

    let mut leaf_calls = 0usize;
    store.compute_layout(root3, room_wide, |inp, ctx, st| {
        leaf_calls += 1;
        measure_fn(inp, ctx, st)
    });
    assert_eq!(
        leaf_calls, 0,
        "warm parked splice must incur 0 interior leaf_measure calls at same width"
    );
    assert_eq!(
        store.last_computed_nodes(),
        1,
        "only outer root computes; parked root hits CompactCache"
    );
    assert_eq!(store.box_layout(parked_nodes[0].1), orig_panel);
    assert_eq!(store.box_layout(parked_nodes[1].1), orig_l11);
    assert_eq!(store.box_layout(parked_nodes[2].1), orig_l12);

    // Resize viewport to narrow width (180x200): CacheKey must miss and reflow identically to cold build.
    let room_narrow = Size {
        width: AvailableSpace::Definite(180.0),
        height: AvailableSpace::Definite(200.0),
    };
    store.compute_layout(root3, room_narrow, |inp, ctx, st| {
        leaf_calls += 1;
        measure_fn(inp, ctx, st)
    });
    assert!(
        leaf_calls >= 2,
        "viewport width change must miss CompactCache and re-measure leaves"
    );

    let mut cold = LayoutStore::new();
    cold.begin_commit();
    let m11 = cold.begin_children();
    let (c11, _) = cold.sync_node(11, 2, leaf_st.clone(), Some(101), false, m11, false);
    let m12 = cold.begin_children();
    let (c12, _) = cold.sync_node(12, 3, leaf_st.clone(), Some(102), false, m12, false);
    let m10 = cold.begin_children();
    cold.push_child(c11);
    cold.push_child(c12);
    let (c10, _) = cold.sync_node(10, 1, panel_st, None, false, m10, true);
    let m1 = cold.begin_children();
    cold.push_child(c10);
    let (mut croot, _) = cold.sync_node(1, 0, root_st, None, false, m1, true);
    cold.end_commit(&mut croot, |_, _| {});
    cold.compute_layout(croot, room_narrow, measure_fn);

    assert_eq!(store.box_layout(parked_nodes[0].1), cold.box_layout(c10));
    assert_eq!(store.box_layout(parked_nodes[1].1), cold.box_layout(c11));
    assert_eq!(store.box_layout(parked_nodes[2].1), cold.box_layout(c12));
}

#[test]
fn splice_parked_subtree_overwrites_intervening_view_geometry_on_existing_slots() {
    use super::SlotId;
    use crate::style::CompactStyle;
    use taffy::geometry::Size;
    use taffy::style::{AvailableSpace, Dimension, FlexDirection};
    use taffy::tree::LayoutOutput;

    let mut root_st = CompactStyle::default();
    root_st.set_flex_direction(FlexDirection::Column);
    root_st.set_width(Dimension::percent(1.0));
    root_st.set_height(Dimension::percent(1.0));

    let mut panel_a = CompactStyle::default();
    panel_a.set_flex_direction(FlexDirection::Column);
    panel_a.set_width(Dimension::percent(1.0));
    panel_a.set_padding_all(8.0);

    let mut panel_b = CompactStyle::default();
    panel_b.set_flex_direction(FlexDirection::Column);
    panel_b.set_width(Dimension::percent(1.0));
    panel_b.set_padding_all(24.0);

    let mut leaf_st = CompactStyle::default();
    leaf_st.set_width(Dimension::percent(1.0));

    let measure_fn = |input: taffy::tree::LayoutInput, _: Option<usize>, _: &CompactStyle| {
        let w = input
            .known_dimensions
            .width
            .or(match input.available_space.width {
                AvailableSpace::Definite(w) => Some(w),
                _ => None,
            })
            .unwrap_or(200.0);
        LayoutOutput::from_outer_size(Size {
            width: w,
            height: 24.0,
        })
    };
    let room = Size {
        width: AvailableSpace::Definite(300.0),
        height: AvailableSpace::Definite(200.0),
    };

    // Commit 1: panel_a (padding 8) -> [leaf 11, leaf 12].
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m11 = store.begin_children();
    let (s11, _) = store.sync_node(11, 2, leaf_st.clone(), Some(101), false, m11, false);
    let m12 = store.begin_children();
    let (s12, _) = store.sync_node(12, 3, leaf_st.clone(), Some(102), false, m12, false);
    let m10 = store.begin_children();
    store.push_child(s11);
    store.push_child(s12);
    let (s10, _) = store.sync_node(10, 1, panel_a.clone(), None, false, m10, true);
    let m1 = store.begin_children();
    store.push_child(s10);
    let (mut root, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
    store.end_commit(&mut root, |_, _| {});
    store.compute_layout(root, room, measure_fn);
    let orig_l11 = store.box_layout(s11);
    let orig_l12 = store.box_layout(s12);
    assert_eq!(orig_l11.x, 8.0);
    assert_eq!(orig_l11.w, 284.0);

    // Snapshot panel_a + [11, 12] right before Commit 2 mounts panel_b (padding 24) reusing
    // the exact same child keys 11 and 12.
    let snap = [
        store.snapshot_parked_slot(s10),
        store.snapshot_parked_slot(s11),
        store.snapshot_parked_slot(s12),
    ];

    store.begin_commit();
    let m11 = store.begin_children();
    let (b11, d11) = store.sync_node(11, 2, leaf_st.clone(), Some(101), false, m11, false);
    let m12 = store.begin_children();
    let (b12, d12) = store.sync_node(12, 3, leaf_st.clone(), Some(102), false, m12, false);
    let m20 = store.begin_children();
    store.push_child(b11);
    store.push_child(b12);
    let (s20, _) = store.sync_node(20, 1, panel_b, None, false, m20, d11 || d12);
    let m1 = store.begin_children();
    store.push_child(s20);
    let (mut root2, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
    store.end_commit(&mut root2, |_, _| {});
    store.compute_layout(root2, room, measure_fn);
    assert_eq!(store.box_layout(b11).x, 24.0);
    assert_eq!(store.box_layout(b11).w, 252.0);

    // Commit 3: splice parked panel_a -> [11, 12] back while keys 11 and 12 still exist live
    // in `by_key` from panel_b at x=24, w=252. Must restore exact panel_a geometry (x=8, w=284).
    store.begin_commit();
    let mut parked_nodes = [(10u64, SlotId(0)), (11u64, SlotId(0)), (12u64, SlotId(0))];
    let styles = [panel_a, leaf_st.clone(), leaf_st];
    let measures = [(1u32, 101u64), (2u32, 102u64)];
    let child_ends = [2u32, 2u32, 2u32];
    let children = [1u32, 2u32];
    let (sp_root, sp_dirty) = store.splice_parked_subtree(
        &mut parked_nodes,
        1,
        &styles,
        &measures,
        &child_ends,
        &children,
        Some(&snap),
        |n| n.0,
        |n| n.1,
        |n, s| n.1 = s,
    );
    assert!(!sp_dirty);
    let m1 = store.begin_children();
    store.push_child(sp_root);
    let (mut root3, _) = store.sync_node(1, 0, root_st, None, false, m1, true);
    store.end_commit(&mut root3, |_, _| {});

    let mut leaf_calls = 0usize;
    store.compute_layout(root3, room, |inp, ctx, st| {
        leaf_calls += 1;
        measure_fn(inp, ctx, st)
    });
    assert_eq!(leaf_calls, 0);
    assert_eq!(store.box_layout(parked_nodes[1].1), orig_l11);
    assert_eq!(store.box_layout(parked_nodes[2].1), orig_l12);
}

#[test]
fn snapshot_and_splice_parked_slot_preserves_oof_free_cold_final_and_clears_with_oof() {
    use super::SlotId;
    use crate::style::CompactStyle;
    use taffy::geometry::{Rect, Size};
    use taffy::style::{AvailableSpace, Dimension, FlexDirection, Overflow, Position};
    use taffy::tree::{Baselines, CollapsibleMarginSet, LayoutOutput, OofCandidate, OofCandidates};

    let mut root_st = CompactStyle::default();
    root_st.set_flex_direction(FlexDirection::Column);
    root_st.set_size(Size {
        width: Dimension::length(300.0),
        height: Dimension::length(200.0),
    });

    let mut scroll_st = CompactStyle::default();
    scroll_st.set_flex_direction(FlexDirection::Column);
    scroll_st.set_size(Size {
        width: Dimension::length(300.0),
        height: Dimension::length(120.0),
    });
    scroll_st.set_overflow(Overflow::Visible, Overflow::Scroll);

    let mut tall_leaf = CompactStyle::default();
    tall_leaf.set_size(Size {
        width: Dimension::length(300.0),
        height: Dimension::length(400.0),
    });

    let room = Size {
        width: AvailableSpace::Definite(300.0),
        height: AvailableSpace::Definite(200.0),
    };
    let measure_fn = |_: taffy::tree::LayoutInput, _: Option<usize>, _: &CompactStyle| {
        let mut out = LayoutOutput::from_sizes_and_baselines(
            Size {
                width: 300.0,
                height: 400.0,
            },
            Rect {
                left: 0.0,
                top: 0.0,
                right: 320.0,
                bottom: 420.0,
            },
            Baselines {
                first: Some(12.0),
                last: Some(390.0),
            },
        );
        out.top_margin = CollapsibleMarginSet::from_margin(6.0);
        out.bottom_margin = CollapsibleMarginSet::from_margin(4.0);
        out
    };

    // Commit 1: scroll container with tall overflowing leaf allocates cold_final (empty OofCandidates).
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m11 = store.begin_children();
    let (s11, _) = store.sync_node(11, 2, tall_leaf.clone(), Some(55), false, m11, false);
    let m10 = store.begin_children();
    store.push_child(s11);
    let (s10, _) = store.sync_node(10, 1, scroll_st.clone(), None, false, m10, true);
    let m1 = store.begin_children();
    store.push_child(s10);
    let (mut root, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
    store.end_commit(&mut root, |_, _| {});
    store.compute_layout(root, room, measure_fn);

    let snap = [store.snapshot_parked_slot(s10), store.snapshot_parked_slot(s11)];
    assert!(!snap[0].cache.is_empty(), "scroll container cold_final with empty oof_candidates must preserve cache");
    assert!(snap[0].cold_final.is_some(), "scroll container must snapshot ParkedColdFinal");
    assert!(!snap[1].cache.is_empty(), "leaf cold_final with empty oof_candidates must preserve cache");
    assert!(snap[1].cold_final.is_some(), "leaf must snapshot ParkedColdFinal");

    // Commit 2: unmount parked subtree so slots recycle cleanly.
    store.begin_commit();
    let m1 = store.begin_children();
    let (mut root2, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
    store.end_commit(&mut root2, |_, _| {});
    assert_eq!(store.cache_overflows.live_count(), 0);

    // Commit 3: splice parked subtree back into recycled slots -> restores cold_final, 0 leaf recomputes.
    store.begin_commit();
    let mut parked_nodes = [(10u64, SlotId(0)), (11u64, SlotId(0))];
    let styles = [scroll_st.clone(), tall_leaf.clone()];
    let measures = [(1u32, 55u64)];
    let child_ends = [1u32, 1u32];
    let children = [1u32];
    let (sp_root, sp_dirty) = store.splice_parked_subtree(
        &mut parked_nodes,
        1,
        &styles,
        &measures,
        &child_ends,
        &children,
        Some(&snap),
        |n| n.0,
        |n| n.1,
        |n, s| n.1 = s,
    );
    assert!(!sp_dirty);
    let m1 = store.begin_children();
    store.push_child(sp_root);
    let (mut root3, _) = store.sync_node(1, 0, root_st.clone(), None, false, m1, true);
    store.end_commit(&mut root3, |_, _| {});
    assert!(store.cache_overflows.live_count() >= 2, "restored cold_final entries must populate cache_overflows");

    let mut leaf_calls = 0usize;
    store.compute_layout(root3, room, |inp, ctx, st| {
        leaf_calls += 1;
        measure_fn(inp, ctx, st)
    });
    assert_eq!(leaf_calls, 0, "warm parked splice with cold_final must hit CompactCache without recomputing");

    // Non-empty OofCandidates must still clear CompactCache and cold_final on snapshot.
    let mut abs_st = CompactStyle::default();
    abs_st.set_position_absolute();
    store.begin_commit();
    let m20 = store.begin_children();
    let (s20, _) = store.sync_node(20, 1, abs_st, Some(77), false, m20, false);
    let m1 = store.begin_children();
    store.push_child(s20);
    let (mut root4, _) = store.sync_node(1, 0, root_st, None, false, m1, true);
    store.end_commit(&mut root4, |_, _| {});
    store.compute_layout(root4, room, |_, _, _| {
        let mut oof = OofCandidates::new();
        oof.push(OofCandidate {
            node: s20.to_taffy(),
            order: 1,
            position: Position::Absolute,
            static_position: taffy::geometry::Point {
                x: taffy::tree::AxisStaticPosition::from_alignment(
                    taffy::style::AlignSelf::FLEX_START,
                    taffy::geometry::Line { start: 0.0, end: 200.0 },
                    false,
                ),
                y: taffy::tree::AxisStaticPosition::from_alignment(
                    taffy::style::AlignSelf::FLEX_START,
                    taffy::geometry::Line { start: 0.0, end: 60.0 },
                    false,
                ),
            },
        });
        let mut out = LayoutOutput::from_outer_size(Size { width: 40.0, height: 20.0 });
        out.oof_candidates = oof;
        out
    });
    let oof_snap = store.snapshot_parked_slot(s20);
    assert!(oof_snap.cache.is_empty(), "non-empty OofCandidates must clear snapshotted CompactCache");
    assert!(oof_snap.cold_final.is_none(), "non-empty OofCandidates must not retain ParkedColdFinal");
}

#[test]
fn reuse_contiguous_slots_matches_single_reuse_slot() {
    use crate::{CompactStyle, SlotId};

    let mut batched = LayoutStore::new();
    let mut single = LayoutStore::new();

    let build = |store: &mut LayoutStore| -> (SlotId, Vec<SlotId>) {
        store.begin_commit();
        let mut all = Vec::new();
        let m_root = store.begin_children();
        let mut row_slots = Vec::new();
        let mut idx = 1u32;
        for r in 0..4u64 {
            let m_row = store.begin_children();
            let mut leaves = Vec::new();
            for c in 0..2u64 {
                let key = 100 + r * 10 + c;
                let (s, _) = store.sync_node(
                    key,
                    idx + 1 + c as u32,
                    CompactStyle::default(),
                    None,
                    false,
                    store.begin_children(),
                    false,
                );
                leaves.push(s);
            }
            for &l in &leaves {
                store.push_child(l);
            }
            let (rs, _) =
                store.sync_node(10 + r, idx, CompactStyle::default(), None, false, m_row, false);
            row_slots.push(rs);
            all.push(rs);
            all.extend_from_slice(&leaves);
            idx += 3;
        }
        for &rs in &row_slots {
            store.push_child(rs);
        }
        let (root, _) = store.sync_node(1, 0, CompactStyle::default(), None, false, m_root, false);
        store.finish_flatten();
        (root, all)
    };

    let (root_b, slots_b) = build(&mut batched);
    let (root_s, slots_s) = build(&mut single);
    assert_eq!(root_b, root_s);
    assert_eq!(slots_b, slots_s);

    batched.begin_commit();
    batched.reuse_slot(root_b, 0);
    batched.reuse_contiguous_slots(&slots_b, 1);
    batched.finish_flatten();

    single.begin_commit();
    single.reuse_slot(root_s, 0);
    for (k, &s) in slots_s.iter().enumerate() {
        single.reuse_slot(s, 1 + k as u32);
    }
    single.finish_flatten();

    fn kids(store: &LayoutStore, s: SlotId) -> &[u32] {
        let slot = &store.slots[s.0 as usize];
        let start = slot.child_start as usize;
        &store.curr_children[start..start + slot.child_len() as usize]
    }

    assert_eq!(batched.live_count(), single.live_count());
    assert_eq!(kids(&batched, root_b), kids(&single, root_s));
    for &s in &slots_b {
        assert_eq!(kids(&batched, s), kids(&single, s));
        assert_eq!(batched.node_idx[s.0 as usize], single.node_idx[s.0 as usize]);
    }
}