//! Unit tests for `LayoutStore`'s persistent free-listed child arena and detached `PARKED` slots.

use crate::NO_OVERFLOW;
use crate::compute_leaf_layout;
use crate::prelude::*;
use crate::types::{AlignContent, AlignItems, DetailedLayoutInfo, GridAutoFlow};

use super::uniform::{OverflowEdges, UniformDirtyState, UniformGridCache, UniformGridSig};

fn fixed_style(w: f32, h: f32) -> LayoutStyle {
    let mut style = LayoutStyle::rune_base(FlexDirection::Row);
    style.set_size(Size::new(length(w), length(h)));
    style
}

fn zero_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn add_leaves(st: &mut LayoutStore, base_key: u64, count: usize, next_idx: &mut u32) -> Vec<SlotId> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let m = st.begin_children();
        let (s, _) = st.sync_node(
            base_key + i as u64,
            *next_idx,
            fixed_style(10.0, 10.0),
            None,
            false,
            m,
            false,
        );
        *next_idx += 1;
        out.push(s);
    }
    out
}

fn sync_parent(st: &mut LayoutStore, key: u64, idx: u32, kids: &[SlotId]) -> SlotId {
    let m = st.begin_children();
    for &k in kids {
        st.push_child(k);
    }
    st.sync_node(key, idx, fixed_style(100.0, 40.0), None, false, m, true).0
}

#[test]
fn persistent_child_arena_reuses_size_classes_and_avoids_copy_on_reuse_slot() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut ni = 0u32;
    let leaves = add_leaves(&mut st, 1_000, 40, &mut ni);
    let anchor = sync_parent(&mut st, 10, ni, &leaves[..40]);
    ni += 1;
    let counts = [1usize, 2, 3, 5, 9, 18];
    let mut parents = Vec::new();
    for (i, &c) in counts.iter().enumerate() {
        parents.push(sync_parent(&mut st, 20 + i as u64, ni, &leaves[..c]));
        ni += 1;
    }
    st.finish_flatten();

    // Anchor (40) + rounded classes (1 + 2 + 4 + 8 + 16 = 31) + unpooled (18) = 89.
    assert_eq!(st.curr_children.len(), 89);
    assert_eq!(st.dead_children(), 0);
    assert_eq!(
        st.curr_children[st.meta[parents[2].0 as usize].child_start as usize + 3],
        super::UNMOUNTED
    );

    // Full commit with reuse_slot / reuse_slots_iter leaves every child_start and arena length intact.
    let starts_before: Vec<u32> = parents.iter().map(|p| st.meta[p.0 as usize].child_start).collect();
    let anchor_start = st.meta[anchor.0 as usize].child_start;
    st.begin_commit();
    st.reuse_slots_iter(leaves.iter().copied(), 0);
    st.reuse_slot(anchor, 40);
    for (i, &p) in parents.iter().enumerate() {
        st.reuse_slot(p, 41 + i as u32);
    }
    st.finish_flatten();
    assert_eq!(st.meta[anchor.0 as usize].child_start, anchor_start);
    for (p, &expected) in parents.iter().zip(&starts_before) {
        assert_eq!(st.meta[p.0 as usize].child_start, expected);
    }
    assert_eq!(st.curr_children.len(), 89);

    // Growing 3 -> 4 and shrinking 4 -> 3 stays in the same size class (cap 4) in place.
    let p3_start = starts_before[2];
    st.begin_commit();
    st.reuse_slots_iter(leaves.iter().copied(), 0);
    st.reuse_slot(anchor, 40);
    for (i, &p) in parents.iter().enumerate() {
        if i == 2 {
            sync_parent(&mut st, 22, 43, &leaves[..4]);
        } else {
            st.reuse_slot(p, 41 + i as u32);
        }
    }
    st.finish_flatten();
    assert_eq!(st.meta[parents[2].0 as usize].child_start, p3_start);
    assert_eq!(st.curr_children.len(), 89);

    st.begin_commit();
    st.reuse_slots_iter(leaves.iter().copied(), 0);
    st.reuse_slot(anchor, 40);
    for (i, &p) in parents.iter().enumerate() {
        if i == 2 {
            sync_parent(&mut st, 22, 43, &leaves[..3]);
        } else {
            st.reuse_slot(p, 41 + i as u32);
        }
    }
    st.finish_flatten();
    assert_eq!(st.meta[parents[2].0 as usize].child_start, p3_start);
    assert_eq!(st.curr_children[p3_start as usize + 3], super::UNMOUNTED);

    // Unmount the 5 pooled parents (1 + 2 + 4 + 8 + 16 = 31 dead <= 89 / 2 = 44): each class gets 1 entry.
    st.begin_commit();
    st.reuse_slots_iter(leaves.iter().copied(), 0);
    st.reuse_slot(anchor, 40);
    st.reuse_slot(parents[5], 41);
    st.finish_flatten();
    assert_eq!(st.dead_children(), 31);
    for c in 0..super::CHILD_FREE_CLASSES {
        assert_eq!(st.child_free[c].len(), 1, "expected class {c} free entry");
    }

    // Re-inserting 1, 2, 4, 8, 16-child parents pops all 5 free spans without growing curr_children.
    st.begin_commit();
    st.reuse_slots_iter(leaves.iter().copied(), 0);
    st.reuse_slot(anchor, 40);
    st.reuse_slot(parents[5], 41);
    let mut new_parents = Vec::new();
    for (i, &c) in [1usize, 2, 4, 8, 16].iter().enumerate() {
        new_parents.push(sync_parent(&mut st, 50 + i as u64, 42 + i as u32, &leaves[..c]));
    }
    st.finish_flatten();
    assert_eq!(st.curr_children.len(), 89);
    assert_eq!(st.dead_children(), 0);
    for c in 0..super::CHILD_FREE_CLASSES {
        assert!(st.child_free[c].is_empty(), "class {c} free entry should be reused");
    }

    // Unmount the >16 parent (18 children): unpooled, does not enter child_free, compacted on idle trim.
    st.begin_commit();
    st.reuse_slots_iter(leaves.iter().copied(), 0);
    st.reuse_slot(anchor, 40);
    for (i, &p) in new_parents.iter().enumerate() {
        st.reuse_slot(p, 41 + i as u32);
    }
    st.finish_flatten();
    assert_eq!(st.dead_children(), 18);
    assert!(st.child_free.iter().all(Vec::is_empty));
    st.trim_in_place(true);
    assert_eq!(st.dead_children(), 0);
    assert_eq!(st.curr_children.len(), 71);
    for (p, &c) in new_parents.iter().zip(&[1usize, 2, 4, 8, 16]) {
        let got: Vec<SlotId> = st.child_ids(*p).map(SlotId::from_node).collect();
        assert_eq!(got, leaves[..c]);
    }
}

#[test]
fn parked_slots_survive_commits_compaction_and_unpark_or_adopt() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut ni = 1u32;
    let a_kids = add_leaves(&mut st, 11, 3, &mut ni);
    let a_root = sync_parent(&mut st, 10, 4, &a_kids);
    let mut root = sync_parent(&mut st, 1, 0, &[a_root]);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    let a_box_before = st.box_layout(a_root);
    let mut a_slots = vec![a_root, a_kids[0], a_kids[1], a_kids[2]];
    let a_keys = [10u64, 11, 12, 13];

    // Switch to B and stage A as parked before finish_flatten.
    st.begin_commit();
    let mut ni = 1u32;
    let b_kids = add_leaves(&mut st, 20, 2, &mut ni);
    root = sync_parent(&mut st, 1, 0, &b_kids);
    st.stage_park_slots(&a_slots, |k| k == 0, |_| false);
    assert_eq!(st.staged_parked_count(), 4);
    assert_eq!(st.parked_count(), 0);
    assert_eq!(st.live_count(), 3);
    assert_eq!(st.resident_count(), 7);
    assert!(st.is_slot_staged_parked(10, a_slots[0]));
    assert!(!st.is_used_this_commit(10));
    assert_eq!(st.mounted_node_index(10), None);
    assert!(st.mounted_style(10, a_slots[0]).is_none());
    assert!(!st.can_reuse(10, a_slots[0]));
    assert_eq!(st.parents[a_slots[0].0 as usize], super::UNMOUNTED);
    assert_eq!(st.parents[a_slots[1].0 as usize], a_slots[0].0);
    st.finish_flatten();

    st.commit_staged_park_slots(&a_slots);
    assert_eq!(st.staged_parked_count(), 0);
    assert_eq!(st.parked_count(), 4);
    assert_eq!(st.live_count(), 3);
    assert_eq!(st.resident_count(), 7);

    // Inflate with 200 temporary slots and drop them so trim_with_parked compacts both
    // `curr_children` and SoA slot arrays across mounted + PARKED slots.
    st.begin_commit();
    st.reuse_slots_iter(b_kids.iter().copied(), 1);
    let mut ni = 3u32;
    let temps = add_leaves(&mut st, 500, 200, &mut ni);
    let mut all_kids = b_kids.clone();
    all_kids.extend_from_slice(&temps);
    root = sync_parent(&mut st, 1, 0, &all_kids);
    st.finish_flatten();

    st.begin_commit();
    st.reuse_slots_iter(b_kids.iter().copied(), 1);
    root = sync_parent(&mut st, 1, 0, &b_kids);
    st.finish_flatten();
    assert!(st.needs_compact());

    let mut mounted_slots = vec![root, b_kids[0], b_kids[1]];
    let mut saw_parked_remap = false;
    st.trim_with_parked(
        false,
        Some(&mut root),
        |me, slot| mounted_slots[me as usize] = slot,
        |table| {
            saw_parked_remap = true;
            for s in &mut a_slots {
                let ns = table[s.0 as usize];
                assert_ne!(ns, super::UNMOUNTED);
                *s = SlotId(ns);
            }
        },
    );
    assert!(saw_parked_remap);
    assert!(st.mounted_style(20, mounted_slots[1]).is_some());
    assert!(st.mounted_style(21, mounted_slots[2]).is_some());
    assert_eq!(st.dead_children(), 0);
    assert_eq!(st.parked_count(), 4);
    assert_eq!(st.live_count(), 3);
    for (&k, &s) in a_keys.iter().zip(&a_slots) {
        assert!(st.is_slot_parked(k, s));
    }
    let got_a_kids: Vec<SlotId> = st.child_ids(a_slots[0]).map(SlotId::from_node).collect();
    assert_eq!(got_a_kids, &a_slots[1..]);
    assert_eq!(st.parents[a_slots[0].0 as usize], super::UNMOUNTED);
    assert_eq!(st.parents[a_slots[1].0 as usize], a_slots[0].0);
    assert!(st.box_layout(a_slots[0]).bit_eq(&a_box_before));
    assert!(st.has_cached_layout(a_slots[0]));

    // Unpark A in place, simulate a discarded retry via repark_slots, then adopt one slot.
    let meta_len_before = st.meta.len();
    st.begin_commit();
    st.unpark_slots(&a_slots, 1);
    let _root = sync_parent(&mut st, 1, 0, &[a_slots[0]]);
    st.finish_flatten();
    assert_eq!(st.meta.len(), meta_len_before);
    assert_eq!(st.parked_count(), 0);
    assert_eq!(st.live_count(), 5);
    st.repark_slots(&a_slots, |k| a_keys[k], |k| k == 0, |_| false);
    assert_eq!(st.parked_count(), 4);
    assert_eq!(st.live_count(), 1);
    assert_eq!(st.parents[a_slots[0].0 as usize], super::UNMOUNTED);

    // Adopt one parked slot (key 11) via normal sync_node; release_parked_slots frees only the rest.
    st.begin_commit();
    let m11 = st.begin_children();
    let (adopted, _) = st.sync_node(11, 1, fixed_style(10.0, 10.0), None, false, m11, false);
    assert_eq!(adopted, a_slots[1]);
    let _root = sync_parent(&mut st, 1, 0, &[adopted]);
    st.finish_flatten();
    assert!(st.take_adopted_parked());
    assert!(!st.take_adopted_parked());
    assert_eq!(st.parked_count(), 3);
    assert_eq!(st.live_count(), 2);

    st.release_parked_slots(a_keys.iter().copied().zip(a_slots.iter().copied()));
    assert_eq!(st.parked_count(), 0);
    assert_eq!(st.live_count(), 2);
    assert_eq!(st.resident_count(), 2);
    assert_eq!(st.mounted_node_index(11), Some(1));
    assert!(st.key_get(10).is_none());
}

#[test]
fn repark_slots_cleans_overflow_grids_and_propagates_warm_ancestors() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut ni = 1u32;
    let leaves = add_leaves(&mut st, 12, 3, &mut ni);
    let (child_clear, child_ov, grid_child) = (leaves[0], leaves[1], leaves[2]);
    let parent = sync_parent(&mut st, 11, ni, &[child_clear, child_ov]);
    ni += 1;
    let grandparent = sync_parent(&mut st, 10, ni, &[parent]);
    let root = sync_parent(&mut st, 1, 0, &[grandparent, grid_child]);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);

    let slots = [grandparent, parent, child_clear, child_ov, grid_child];
    let keys = [10u64, 11, 12, 13, 14];
    for s in slots {
        assert!(st.has_cached_layout(s));
    }
    assert_eq!(st.cache_overflow[child_ov.0 as usize], NO_OVERFLOW);

    // Park both roots (grandparent and grid_child), then unpark them under `root`.
    st.begin_commit();
    let _root = sync_parent(&mut st, 1, 0, &[]);
    st.stage_park_slots(&slots, |k| k == 0 || k == 4, |_| false);
    st.finish_flatten();
    st.commit_staged_park_slots(&slots);

    st.begin_commit();
    st.unpark_slots(&slots, 1);
    let _root = sync_parent(&mut st, 1, 0, &[grandparent, grid_child]);
    st.finish_flatten();
    assert_ne!(st.parents[grandparent.0 as usize], super::UNMOUNTED);
    assert_ne!(st.parents[grid_child.0 as usize], super::UNMOUNTED);

    // Populate artifacts a discarded `solve` can leave behind before `repark_slots`.
    let ov = st.cache_overflows.alloc();
    st.cache_overflow[child_ov.0 as usize] = ov;
    st.grid_infos.insert(grid_child.0 as u64, DetailedLayoutInfo::None);
    st.uniform_grids.insert(
        grid_child.0 as u64,
        UniformGridCache {
            sig: UniformGridSig {
                child_count: 0,
                cols: 1,
                rows: 1,
                col_w_bits: 0,
                row_h_bits: 0,
                gap_w_bits: 0,
                gap_h_bits: 0,
                pad_bits: [0; 4],
                border_bits: [0; 4],
                outer_w_bits: 0,
                outer_h_bits: 0,
                align_items: AlignItems::default(),
                justify_items: AlignItems::default(),
                align_content: AlignContent::default(),
                justify_content: AlignContent::default(),
                flow: GridAutoFlow::default(),
            },
            col_origin: 0.0,
            row_origin: 0.0,
            col_step: 0.0,
            row_step: 0.0,
            first_baseline: None,
            overflow: OverflowEdges::new(),
            is_scroll_container: false,
            dirty: UniformDirtyState::Clean,
        },
    );

    // Repark with `child_clear` requesting cache clear; `grid_child` is a separate root so
    // clearing `parent` and `grandparent` proves multi-level warm-ancestor propagation.
    st.repark_slots(&slots, |k| keys[k], |k| k == 0 || k == 4, |k| k == 2);

    assert_eq!(st.parked_count(), 5);
    assert_eq!(st.live_count(), 1);
    assert_eq!(st.parents[grandparent.0 as usize], super::UNMOUNTED);
    assert_eq!(st.parents[grid_child.0 as usize], super::UNMOUNTED);
    assert_eq!(st.cache_overflow[child_ov.0 as usize], NO_OVERFLOW);
    assert_eq!(st.cache_overflows.live_count(), 0);
    assert!(st.has_cached_layout(child_ov));
    assert!(st.grid_infos.is_empty());
    assert!(st.uniform_grids.is_empty());
    assert!(!st.has_cached_layout(grid_child));
    assert!(!st.has_cached_layout(child_clear));
    assert!(!st.has_cached_layout(parent));
    assert!(!st.has_cached_layout(grandparent));
}

#[test]
fn partial_commit_abort_restores_child_free_and_parked_counts() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut ni = 0u32;
    let leaves = add_leaves(&mut st, 100, 12, &mut ni);
    let anchor = sync_parent(&mut st, 1, ni, &leaves[..10]);
    ni += 1;
    let p_grow = sync_parent(&mut st, 2, ni, &leaves[..1]);
    ni += 1;
    let p_same = sync_parent(&mut st, 3, ni, &leaves[..3]);
    ni += 1;
    let p_park = sync_parent(&mut st, 4, ni, &leaves[10..11]);
    ni += 1;
    let _p_drop = sync_parent(&mut st, 5, ni, &leaves[..1]);
    st.finish_flatten();

    // Free _p_drop (populates child_free[0]) and park [p_park, leaves[10]].
    let parked = [p_park, leaves[10]];
    st.begin_commit();
    for (i, &l) in leaves[..10].iter().enumerate() {
        st.reuse_slot(l, i as u32);
    }
    st.reuse_slot(leaves[11], 10);
    st.reuse_slot(anchor, 11);
    st.reuse_slot(p_grow, 12);
    st.reuse_slot(p_same, 13);
    st.stage_park_slots(&parked, |k| k == 0, |_| false);
    st.finish_flatten();
    st.commit_staged_park_slots(&parked);
    assert_eq!(st.child_free[0].len(), 1);
    assert_eq!(st.parked_count(), 2);

    let snap = st.clone();

    st.begin_partial_commit([p_grow, p_same, p_park]);
    assert!(st.is_slot_parked(4, p_park));
    sync_parent(&mut st, 2, 12, &leaves[..2]);
    sync_parent(&mut st, 3, 13, &leaves[..4]);
    let _born = sync_parent(&mut st, 99, 14, &leaves[..2]);
    let mp = st.begin_children();
    st.sync_node(110, 15, fixed_style(10.0, 10.0), None, false, mp, false);
    st.abort_partial_commit();

    assert_eq!(st.child_free, snap.child_free);
    assert_eq!(st.curr_children, snap.curr_children);
    assert_eq!(st.dead_children(), snap.dead_children());
    assert_eq!(st.parked_count(), snap.parked_count());
    assert_eq!(st.staged_parked_count(), snap.staged_parked_count());
    assert!(!st.take_adopted_parked());
    assert_eq!(st.slot_state, snap.slot_state);
    assert_eq!(st.custom_node_idx, snap.custom_node_idx);
    assert_eq!(st.meta, snap.meta);
    assert_eq!(st.free, snap.free);
    assert_eq!(st.mounted_bits, snap.mounted_bits);
    assert_eq!(st.live_count(), snap.live_count());
    assert!(st.is_slot_parked(4, p_park));
    assert!(st.is_slot_parked(110, leaves[10]));
}

#[test]
fn clear_and_trim_empty_release_parked_slots_and_child_free() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut ni = 0u32;
    let leaves = add_leaves(&mut st, 10, 2, &mut ni);
    let parent = sync_parent(&mut st, 1, ni, &leaves);
    st.finish_flatten();

    let parked = [parent, leaves[0], leaves[1]];
    st.begin_commit();
    st.stage_park_slots(&parked, |k| k == 0, |_| false);
    st.finish_flatten();
    st.commit_staged_park_slots(&parked);
    assert_eq!(st.live_count(), 0);
    assert_eq!(st.parked_count(), 3);
    assert_eq!(st.resident_count(), 3);

    // trim_in_place must NOT wipe parked slots even when live_count() == 0.
    st.trim_in_place(true);
    assert_eq!(st.parked_count(), 3);
    assert!(st.is_slot_parked(1, parent));

    // Releasing parked slots leaves resident_count() == 0 and clears child_free on trim.
    st.release_parked_slots([(1, parent), (10, leaves[0]), (11, leaves[1])]);
    assert_eq!(st.parked_count(), 0);
    assert_eq!(st.resident_count(), 0);
    assert_eq!(st.child_free[1].len(), 1);
    st.trim_in_place(true);
    assert!(st.child_free.iter().all(Vec::is_empty));
    assert_eq!(st.curr_children.len(), 0);
    assert_eq!(st.dead_children(), 0);

    // clear() resets parked_count / staged_parked_count / child_free cleanly.
    st.begin_commit();
    let m = st.begin_children();
    let (s, _) = st.sync_node(42, 0, fixed_style(10.0, 10.0), None, false, m, false);
    st.finish_flatten();
    st.begin_commit();
    st.stage_park_slots(&[s], |_| true, |_| false);
    st.finish_flatten();
    assert_eq!(st.staged_parked_count(), 1);
    st.clear();
    assert_eq!(st.parked_count(), 0);
    assert_eq!(st.staged_parked_count(), 0);
    assert_eq!(st.resident_count(), 0);
}
