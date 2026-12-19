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

#[test]
fn warm_clean_same_key_recycle_during_retry_marks_mutated_and_recomputes() {
    let style_a = fixed_style(60.0, 24.0);
    let style_b = fixed_style(140.0, 52.0);

    // Build a clean warm snapshot for key 10 with different geometry.
    let mut other = LayoutStore::new();
    other.begin_commit();
    let om = other.begin_children();
    let (other_slot, _) = other.sync_node(10, 0, style_b.clone(), None, false, om, false);
    other.finish_flatten();
    other.compute_layout(other_slot, Size::MAX_CONTENT, zero_leaf);
    let snap_b = other.snapshot_parked_slot(other_slot);
    assert!(!snap_b.cache.is_empty());

    // Committed frame: key 10 owns `orig_slot` with `style_a` (60x24).
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m0 = st.begin_children();
    let (orig_slot, _) = st.sync_node(10, 0, style_a.clone(), None, false, m0, false);
    st.finish_flatten();
    st.compute_layout(orig_slot, Size::MAX_CONTENT, zero_leaf);
    st.compact_if_sparse(|_, _| {});
    assert!(!st.meta[orig_slot.0 as usize].has_mutated());

    // Retry pass 1 (aborted, no `compact_if_sparse`): unmount key 10 so `orig_slot` enters `free`.
    st.begin_commit();
    st.finish_flatten();
    assert_eq!(st.live_count(), 0);
    assert_eq!(st.free, vec![orig_slot.0]);
    assert!(st.mutated_slots.is_empty());

    // Retry pass 2 (aborted, no `compact_if_sparse`): clean warm splice regains `(10, orig_slot)`
    // with `style_b` (140x52). Because `orig_slot` was freed after the last drain, `MUTATED_BIT`
    // must be set even though the warm cache itself is clean (`!warm_dirty`).
    st.begin_commit();
    let mut warm_b = [(10u64, SlotId(0))];
    let (recycled, warm_dirty) = st.splice_parked_subtree(
        &mut warm_b,
        0,
        &[style_b.clone()],
        &[],
        &[0],
        &[],
        Some(&[snap_b]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert_eq!(recycled, orig_slot);
    assert!(!warm_dirty);
    assert!(st.meta[recycled.0 as usize].has_mutated());
    assert_ne!(st.meta[recycled.0 as usize].len_and_flags & MUTATED_BIT, 0);
    assert!(st.mutated_slots.contains(&recycled.0));
    assert_eq!(st.box_layout(recycled).w, 140.0);
    assert_eq!(st.box_layout(recycled).h, 52.0);
    st.finish_flatten();

    // Retry pass 3: caller still holding the committed `(10, orig_slot)` handle must be rejected
    // by `can_reuse`, forcing reconciliation and recomputation back to `style_a` (60x24).
    st.begin_commit();
    assert!(!st.can_reuse(10, orig_slot));
    let m3 = st.begin_children();
    let (reconciled, reconciled_dirty) = st.sync_node(10, 0, style_a, None, false, m3, false);
    assert_eq!(reconciled, orig_slot);
    assert!(reconciled_dirty);
    st.finish_flatten();
    st.compute_layout(reconciled, Size::MAX_CONTENT, zero_leaf);
    assert_eq!(st.last_computed_nodes(), 1);
    assert_eq!(st.box_layout(reconciled).w, 60.0);
    assert_eq!(st.box_layout(reconciled).h, 24.0);

    // Committing (draining `mutated_slots`) restores `can_reuse` for the committed slot.
    st.compact_if_sparse(|_, _| {});
    assert!(st.mutated_slots.is_empty());
    assert!(!st.meta[reconciled.0 as usize].has_mutated());
    st.begin_commit();
    assert!(st.can_reuse(10, reconciled));
    st.reuse_slot(reconciled, 0);
    st.finish_flatten();

    // Mid-retry `trim_in_place` clearing `free` after an uncommitted unmount still protects the
    // reclaimed slot index when re-pushed on the non-free-list path, then resets after drain.
    st.begin_commit();
    st.finish_flatten();
    st.trim_in_place(false);
    assert!(st.meta.is_empty());
    assert!(st.free.is_empty());

    st.begin_commit();
    let mut repushed_b = [(10u64, SlotId(0))];
    let (repushed, repushed_dirty) = st.splice_parked_subtree(
        &mut repushed_b,
        0,
        &[style_b.clone()],
        &[],
        &[0],
        &[],
        Some(&[snap_b]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert_eq!(repushed, orig_slot);
    assert!(!repushed_dirty);
    assert!(st.meta[repushed.0 as usize].has_mutated());
    assert!(st.mutated_slots.contains(&repushed.0));
    st.finish_flatten();

    st.begin_commit();
    assert!(!st.can_reuse(10, orig_slot));
    st.finish_flatten();
    st.compact_if_sparse(|_, _| {});

    // After draining, clean warm splices skip `MUTATED_BIT` again.
    st.begin_commit();
    let mut clean_after_drain = [(20u64, SlotId(0))];
    let (fresh, fresh_dirty) = st.splice_parked_subtree(
        &mut clean_after_drain,
        0,
        &[style_b],
        &[],
        &[0],
        &[],
        Some(&[snap_b]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert!(!fresh_dirty);
    assert!(!st.meta[fresh.0 as usize].has_mutated());
    assert!(st.mutated_slots.is_empty());
    st.finish_flatten();
}

#[test]
fn trim_in_place_preserves_uncommitted_floor_across_mixed_free_slots() {
    let style_a = fixed_style(40.0, 20.0);
    let style_b = fixed_style(90.0, 30.0);

    let mut other = LayoutStore::new();
    other.begin_commit();
    let om = other.begin_children();
    let (os, _) = other.sync_node(10, 0, style_b.clone(), None, false, om, false);
    other.finish_flatten();
    other.compute_layout(os, Size::MAX_CONTENT, zero_leaf);
    let snap_b = other.snapshot_parked_slot(os);

    let mut st = LayoutStore::new();
    st.begin_commit();
    let m1 = st.begin_children();
    let (s_anchor, _) = st.sync_node(1, 0, style_a.clone(), None, false, m1, false);
    let m2 = st.begin_children();
    let (s_keep, _) = st.sync_node(10, 1, style_a.clone(), None, false, m2, false);
    let m3 = st.begin_children();
    let _ = st.sync_node(11, 2, style_a, None, false, m3, false);
    st.finish_flatten();
    st.compact_if_sparse(|_, _| {});

    // Drop key 11 and drain (slot 2 is a pre-drain committed free slot).
    st.begin_commit();
    st.reuse_slot(s_anchor, 0);
    st.reuse_slot(s_keep, 1);
    st.finish_flatten();
    st.compact_if_sparse(|_, _| {});
    assert_eq!(st.free.len(), 1);
    assert_eq!(st.committed_free_len, 1);

    // Drop key 10 without draining (slot 1 is freed after the drain), then truncate both tails.
    st.begin_commit();
    st.reuse_slot(s_anchor, 0);
    st.finish_flatten();
    assert_eq!(st.free.len(), 2);
    assert_eq!(st.committed_free_len, 1);
    st.trim_in_place(false);
    assert_eq!(st.meta.len(), 1);
    assert!(st.free.is_empty());

    // Re-pushing slot 1 with a clean warm splice must still set `MUTATED_BIT` and block reuse.
    st.begin_commit();
    st.reuse_slot(s_anchor, 0);
    let mut warm = [(10u64, SlotId(0))];
    let (reclaimed, dirty) = st.splice_parked_subtree(
        &mut warm,
        1,
        &[style_b],
        &[],
        &[0],
        &[],
        Some(&[snap_b]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert_eq!(reclaimed, s_keep);
    assert!(!dirty);
    assert!(st.meta[reclaimed.0 as usize].has_mutated());
    assert!(st.mutated_slots.contains(&reclaimed.0));
    st.finish_flatten();

    st.begin_commit();
    assert!(!st.can_reuse(10, s_keep));
    st.finish_flatten();
}

#[test]
fn clear_and_reserve_reuse_allocations_and_reset_all_slots() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut children = Vec::with_capacity(16);
    for i in 0..16u64 {
        let cm = st.begin_children();
        let (child, _) = st.sync_node(100 + i, (i + 1) as u32, fixed_style(20.0, 12.0), None, false, cm, false);
        children.push(child);
    }
    let pm = st.begin_children();
    for child in children {
        st.push_child(child);
    }
    let (parent, _) = st.sync_node(10, 0, fixed_style(400.0, 40.0), None, false, pm, true);
    st.finish_flatten();
    st.compute_layout(parent, Size::MAX_CONTENT, zero_leaf);

    let meta_ptr = st.meta.as_ptr();
    let styles_ptr = st.styles.as_ptr();
    let cap = st.meta.capacity();
    assert_eq!(st.live_count(), 17);

    st.clear();
    st.reserve(17);
    assert_eq!(st.live_count(), 0);
    assert!(st.meta.is_empty());
    assert!(st.styles.is_empty());
    assert!(st.dense_by_key.is_empty());
    assert!(st.sparse_by_key.is_empty());
    assert_eq!(st.cache_overflows.live_count(), 0);
    assert_eq!(st.meta.as_ptr(), meta_ptr);
    assert_eq!(st.styles.as_ptr(), styles_ptr);
    assert_eq!(st.meta.capacity(), cap);
    assert!(!st.can_reuse(10, parent));

    let mut fresh = LayoutStore::new();
    let mut build = |store: &mut LayoutStore| {
        store.begin_commit();
        let mut kids = Vec::with_capacity(8);
        for i in 0..8u64 {
            let cm = store.begin_children();
            let (c, _) = store.sync_node(200 + i, (i + 1) as u32, fixed_style(15.0, 10.0), None, false, cm, false);
            kids.push(c);
        }
        let pm = store.begin_children();
        for c in kids {
            store.push_child(c);
        }
        let (root, _) = store.sync_node(20, 0, fixed_style(200.0, 30.0), None, false, pm, true);
        store.finish_flatten();
        store.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
        root
    };
    let reused_root = build(&mut st);
    let fresh_root = build(&mut fresh);
    assert!(st.layout(reused_root).bit_eq(&fresh.layout(fresh_root)));
    assert_eq!(st.meta.as_ptr(), meta_ptr);
    assert_eq!(st.styles.as_ptr(), styles_ptr);
}

#[test]
fn absolute_child_update_preserves_parent_measure_cache_and_updates_layout() {
    let make_abs = |pos: Position, x: f32, y: f32, w: f32, h: f32| {
        let mut s = fixed_style(w, h);
        s.set_position(pos);
        if pos.is_out_of_flow() {
            s.set_inset(Rect {
                left: LengthPercentageAuto::length(x),
                top: LengthPercentageAuto::length(y),
                right: LengthPercentageAuto::AUTO,
                bottom: LengthPercentageAuto::AUTO,
            });
        }
        s
    };
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(400.0), length(400.0)));
    let mut panel_s = LayoutStyle::rune_base(FlexDirection::Column);
    panel_s.set_size(Size::new(length(200.0), auto()));

    let sync_tree = |store: &mut LayoutStore, flow_h: f32, abs_s: LayoutStyle| {
        store.begin_commit();
        let fm = store.begin_children();
        let (flow, fd) = store.sync_node(3, 2, fixed_style(100.0, flow_h), None, false, fm, false);
        let am = store.begin_children();
        let (abs, ad) = store.sync_node(4, 3, abs_s, None, false, am, false);
        let pm = store.begin_children();
        store.push_child(flow);
        store.push_child(abs);
        let (panel, pd) = store.sync_node(2, 1, panel_s.clone(), None, false, pm, fd || ad);
        let rm = store.begin_children();
        store.push_child(panel);
        let (root, _) = store.sync_node(1, 0, root_s.clone(), None, false, rm, pd);
        store.finish_flatten();
        (root, panel, flow, abs)
    };

    let mut st = LayoutStore::new();
    let (root, panel, _, _) = sync_tree(&mut st, 30.0, make_abs(Position::Absolute, 10.0, 5.0, 40.0, 20.0));
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    assert!(st.has_cached_layout(panel));
    assert!(st.content_size(panel).width >= 100.0);

    // 1. Mutating an existing Position::Absolute child clears parent's final entry (so content_size
    //    and child placement recompute) while keeping parent's ComputeSize measure entries.
    let moved_abs = make_abs(Position::Absolute, 220.0, 80.0, 60.0, 25.0);
    let (root, panel, flow, abs) = sync_tree(&mut st, 30.0, moved_abs.clone());
    assert!(!st.has_cached_layout(abs));
    assert!(st.has_cached_layout(flow));
    assert!(st.has_cached_layout(panel), "parent ComputeSize cache should remain populated");
    assert_eq!(st.content_size(panel), Size::ZERO, "parent final entry must be invalidated");
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);

    let mut fresh = LayoutStore::new();
    let (fr, fp, ff, fa) = sync_tree(&mut fresh, 30.0, moved_abs);
    fresh.compute_layout(fr, Size::MAX_CONTENT, zero_leaf);
    assert!(st.layout(abs).bit_eq(&fresh.layout(fa)));
    assert!(st.layout(panel).bit_eq(&fresh.layout(fp)));
    assert!(st.layout(flow).bit_eq(&fresh.layout(ff)));
    assert_eq!(st.content_size(panel), fresh.content_size(fp));

    // 2. Changing Position::Absolute -> Position::Relative clears parent's full cache.
    let rel = make_abs(Position::Relative, 0.0, 0.0, 60.0, 25.0);
    let (root, panel, _, _) = sync_tree(&mut st, 30.0, rel);
    assert!(!st.has_cached_layout(panel));
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);

    // 3. Changing back to Position::Absolute then mutating an in-flow sibling clears full cache.
    let abs_again = make_abs(Position::Absolute, 12.0, 6.0, 40.0, 20.0);
    let (root, _, _, _) = sync_tree(&mut st, 30.0, abs_again);
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    let (_, panel, _, _) = sync_tree(&mut st, 45.0, make_abs(Position::Absolute, 20.0, 10.0, 50.0, 20.0));
    assert!(!st.has_cached_layout(panel));
}

#[test]
fn clear_final_emptying_ancestor_clears_grandparent_measure_cache() {
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(400.0), length(400.0)));
    let mut gp_s = LayoutStyle::rune_base(FlexDirection::Column);
    gp_s.set_size(Size::new(length(200.0), auto()));
    let mut anc_s = LayoutStyle::rune_base(FlexDirection::Column);
    anc_s.set_size(Size::new(length(150.0), length(60.0)));
    anc_s.set_min_height(LengthPercentageAuto::length(0.0));

    let make_abs = |x: f32, y: f32| {
        let mut s = fixed_style(30.0, 20.0);
        s.set_position(Position::Absolute);
        s.set_inset(Rect {
            left: LengthPercentageAuto::length(x),
            top: LengthPercentageAuto::length(y),
            right: LengthPercentageAuto::AUTO,
            bottom: LengthPercentageAuto::AUTO,
        });
        s
    };

    let sync_tree = |store: &mut LayoutStore, x: f32, y: f32| {
        store.begin_commit();
        let fm = store.begin_children();
        let (flow, fd) = store.sync_node(5, 4, fixed_style(50.0, 20.0), None, false, fm, false);
        let am = store.begin_children();
        let (abs, ad) = store.sync_node(4, 3, make_abs(x, y), None, false, am, false);
        let ancm = store.begin_children();
        store.push_child(flow);
        store.push_child(abs);
        let (anc, ancd) = store.sync_node(3, 2, anc_s.clone(), None, false, ancm, fd || ad);
        let gpm = store.begin_children();
        store.push_child(anc);
        let (gp, gpd) = store.sync_node(2, 1, gp_s.clone(), None, false, gpm, ancd);
        let rm = store.begin_children();
        store.push_child(gp);
        let (root, _) = store.sync_node(1, 0, root_s.clone(), None, false, rm, gpd);
        store.finish_flatten();
        (root, gp, anc, flow, abs)
    };

    let mut st = LayoutStore::new();
    let (root, gp, anc, _, _) = sync_tree(&mut st, 5.0, 5.0);
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);

    // Confirm precondition: `gp` retains a ComputeSize entry past `clear_final` while `anc` only
    // holds `FINAL_VALID_BIT` (empties under `clear_final`).
    let mut probe = st.clone();
    probe.caches[gp.0 as usize]
        .clear_final(&mut probe.cache_overflow[gp.0 as usize], &mut probe.cache_overflows);
    assert!(probe.has_cached_layout(gp));
    probe.caches[anc.0 as usize]
        .clear_final(&mut probe.cache_overflow[anc.0 as usize], &mut probe.cache_overflows);
    assert!(!probe.has_cached_layout(anc));

    // Updating `abs` empties `anc` via `clear_final`, so `anc` must not propagate `OOF_ONLY_DIRTY`
    // and `gp` must clear fully (leaving no stale ComputeSize behind an `AlreadyEmpty` barrier).
    let (root, gp, anc, _, abs) = sync_tree(&mut st, 20.0, 25.0);
    assert!(!st.has_cached_layout(anc));
    assert!(!st.has_cached_layout(gp));
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);

    let mut fresh = LayoutStore::new();
    let (fr, fg, fa, _, fabs) = sync_tree(&mut fresh, 20.0, 25.0);
    fresh.compute_layout(fr, Size::MAX_CONTENT, zero_leaf);
    assert!(st.layout(abs).bit_eq(&fresh.layout(fabs)));
    assert!(st.layout(anc).bit_eq(&fresh.layout(fa)));
    assert!(st.layout(gp).bit_eq(&fresh.layout(fg)));
}

#[test]
fn partial_commit_same_size_updates_in_place_and_preserves_outside_slots() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut kids = Vec::new();
    for i in 0..8u64 {
        let m = st.begin_children();
        let (s, _) = st.sync_node(100 + i, (i + 1) as u32, fixed_style(20.0, 10.0), None, false, m, false);
        kids.push(s);
    }
    let pm = st.begin_children();
    st.push_child(kids[0]);
    let (host, _) = st.sync_node(10, 9, fixed_style(100.0, 40.0), None, false, pm, true);
    let rm = st.begin_children();
    for &k in &kids[1..] {
        st.push_child(k);
    }
    st.push_child(host);
    let (root, _) = st.sync_node(1, 0, fixed_style(300.0, 200.0), None, false, rm, true);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);

    let before_children_len = st.curr_children.len();
    let before_live = st.live_count();
    let before_outside_node_idx = st.node_idx[kids[3].0 as usize];
    let before_outside_meta = st.meta[kids[3].0 as usize];
    let before_outside_cache = format!("{:?}", st.caches[kids[3].0 as usize]);

    // Update only `kids[0]` and `host` (same child count `1`) via partial commit.
    st.begin_partial_commit([host, kids[0]]);
    assert!(st.can_reuse(100, kids[0]) || st.node_idx[kids[0].0 as usize] == super::UNMOUNTED);
    assert_eq!(st.node_idx[kids[3].0 as usize], before_outside_node_idx);
    let km = st.begin_children();
    let (new_kid, kid_dirty) =
        st.sync_node(100, 1, fixed_style(55.0, 18.0), None, false, km, false);
    assert_eq!(new_kid, kids[0]);
    assert!(kid_dirty);
    let hm = st.begin_children();
    st.push_child(new_kid);
    let (new_host, host_dirty) =
        st.sync_node(10, 9, fixed_style(100.0, 40.0), None, false, hm, kid_dirty);
    assert_eq!(new_host, host);
    assert!(host_dirty);
    st.finish_partial_commit();

    assert_eq!(st.curr_children.len(), before_children_len);
    assert_eq!(st.dead_children(), 0);
    assert_eq!(st.live_count(), before_live);
    assert_eq!(st.node_idx[kids[3].0 as usize], before_outside_node_idx);
    assert_eq!(st.meta[kids[3].0 as usize], before_outside_meta);
    assert_eq!(format!("{:?}", st.caches[kids[3].0 as usize]), before_outside_cache);
    assert!(st.has_cached_layout(kids[3]));
    assert!(!st.has_cached_layout(host));

    // Re-solving only the host subtree updates the dirty leaf cleanly.
    st.compute_subtree_layout(host, Size::MAX_CONTENT, zero_leaf);
    assert!((st.box_layout(kids[0]).w - 55.0).abs() < 1e-4);
    assert!((st.box_layout(kids[0]).h - 18.0).abs() < 1e-4);
}

#[test]
fn partial_commit_different_size_and_removed_slot_tracks_dead_children_and_frees() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m1 = st.begin_children();
    let (a, _) = st.sync_node(2, 1, fixed_style(20.0, 10.0), None, false, m1, false);
    let pm = st.begin_children();
    st.push_child(a);
    let (root, _) = st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, pm, true);
    st.finish_flatten();
    assert_eq!(st.live_count(), 2);
    assert_eq!(st.curr_children.len(), 1);

    // Replace `[a]` with `[b, c]` (grow `1 -> 2`, remove `a`).
    st.begin_partial_commit([root, a]);
    let mb = st.begin_children();
    let (b, bd) = st.sync_node(3, 1, fixed_style(30.0, 10.0), None, false, mb, false);
    let mc = st.begin_children();
    let (c, cd) = st.sync_node(4, 2, fixed_style(40.0, 10.0), None, false, mc, false);
    let rm = st.begin_children();
    st.push_child(b);
    st.push_child(c);
    let (r2, _) = st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, bd || cd);
    assert_eq!(r2, root);
    st.finish_partial_commit();

    assert_eq!(st.live_count(), 3);
    assert_eq!(st.mounted_node_index(2), None);
    assert_eq!(st.mounted_node_index(3), Some(1));
    assert_eq!(st.mounted_node_index(4), Some(2));
    assert!(st.free.contains(&a.0));
    assert_eq!(st.dead_children(), 1);
    assert_eq!(st.curr_children.len(), 3);

    // Replace `[b, c]` with `[b, d]` (same len `2 -> 2`, overwrites in place, frees `c`).
    let len_before = st.curr_children.len();
    st.begin_partial_commit([root, c]);
    let md = st.begin_children();
    let (d, dd) = st.sync_node(5, 2, fixed_style(15.0, 10.0), None, false, md, false);
    let rm = st.begin_children();
    st.push_child(b);
    st.push_child(d);
    st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, dd);
    st.finish_partial_commit();

    assert_eq!(st.curr_children.len(), len_before);
    assert_eq!(st.dead_children(), 1);
    assert_eq!(st.live_count(), 3);
    assert_eq!(st.mounted_node_index(4), None);
    assert_eq!(st.mounted_node_index(5), Some(2));

    // With a persistent child arena, a full `begin_commit` keeps `curr_children` intact when
    // `dead_children <= len / 2` so `reuse_slot` copies zero child slices; `trim_in_place(true)`
    // compacts the dead span back out.
    let root_child_start = st.meta[root.0 as usize].child_start;
    st.begin_commit();
    assert_eq!(st.dead_children(), 1);
    st.reuse_slot(root, 0);
    st.reuse_slot(b, 1);
    st.reuse_slot(d, 2);
    st.finish_flatten();
    assert_eq!(st.meta[root.0 as usize].child_start, root_child_start);
    assert_eq!(st.curr_children.len(), 3);
    st.trim_in_place(true);
    assert_eq!(st.dead_children(), 0);
    assert_eq!(st.curr_children.len(), 2);
}

#[test]
fn partial_commit_abort_restores_bit_exact_state() {
    let mut st = LayoutStore::new();
    // Initial commit with a sacrificial slot to populate `free` on the second commit.
    st.begin_commit();
    let ms = st.begin_children();
    let (sac, _) = st.sync_node(99, 1, fixed_style(5.0, 5.0), None, false, ms, false);
    let rm = st.begin_children();
    st.push_child(sac);
    st.sync_node(1, 0, fixed_style(200.0, 80.0), None, false, rm, true);
    st.finish_flatten();

    st.begin_commit();
    let ma = st.begin_children();
    let (a, ad) = st.sync_node(2, 1, fixed_style(40.0, 20.0), Some(0x1234), false, ma, false);
    let mb = st.begin_children();
    let (b, bd) = st.sync_node(3, 2, fixed_style(50.0, 20.0), None, false, mb, false);
    let rm = st.begin_children();
    st.push_child(a);
    st.push_child(b);
    let (root, _) = st.sync_node(1, 0, fixed_style(200.0, 80.0), None, false, rm, ad || bd);
    st.finish_flatten();
    st.compact_if_sparse(|_, _| {});
    st.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    st.clear_box_written();

    let snap = st.clone();

    // Mutate style, measure hash, overwrite same-len child list in place, insert new slots
    // (consuming `free` and extending `meta`), and leave `b` unvisited — then abort.
    st.begin_partial_commit([root, a, b]);
    let ma2 = st.begin_children();
    let (a2, a2d) = st.sync_node(2, 7, fixed_style(99.0, 33.0), Some(0x5678), false, ma2, false);
    assert_eq!(a2, a);
    let mn1 = st.begin_children();
    let (n1, _) = st.sync_node(50, 8, fixed_style(10.0, 10.0), None, false, mn1, false);
    let mn2 = st.begin_children();
    let (n2, _) = st.sync_node(51, 9, fixed_style(12.0, 12.0), None, false, mn2, false);
    // Re-visit newly born slot `n1` to verify `is_preexisting_partial` ignores born-this-commit slots.
    let mn1b = st.begin_children();
    st.push_child(n2);
    st.sync_node(50, 8, fixed_style(14.0, 14.0), None, false, mn1b, true);
    let rm = st.begin_children();
    st.push_child(n1);
    st.push_child(a2);
    st.sync_node(1, 0, fixed_style(200.0, 80.0), None, false, rm, a2d || n1 != n2);
    st.abort_partial_commit();

    assert_eq!(st.node_idx, snap.node_idx);
    assert_eq!(st.meta, snap.meta);
    assert_eq!(st.curr_children, snap.curr_children);
    assert_eq!(st.child_free, snap.child_free);
    assert_eq!(st.curr_live_slots, snap.curr_live_slots);
    assert_eq!(st.live_count(), snap.live_count());
    assert_eq!(st.free, snap.free);
    assert_eq!(st.committed_free_len, snap.committed_free_len);
    assert_eq!(st.reclaim_floor, snap.reclaim_floor);
    assert_eq!(st.parents, snap.parents);
    assert_eq!(st.leaf_hashes, snap.leaf_hashes);
    assert_eq!(st.born_commit, snap.born_commit);
    assert_eq!(st.slot_keys, snap.slot_keys);
    assert_eq!(st.styles, snap.styles);
    assert_eq!(st.dead_children(), snap.dead_children());
    assert_eq!(st.mutated_slots, snap.mutated_slots);
    assert_eq!(st.zero_key_slot, snap.zero_key_slot);
    assert_eq!(st.dense_live, snap.dense_live);
    assert_eq!(st.dense_by_key, snap.dense_by_key);
    assert_eq!(st.sparse_by_key, snap.sparse_by_key);
    assert_eq!(st.box_written_slots, snap.box_written_slots);
    assert_eq!(st.boxes_clean_since_apply(), snap.boxes_clean_since_apply());
    assert_eq!(st.cache_overflow, snap.cache_overflow);
    assert_eq!(st.commit_gen, snap.commit_gen);
    assert_eq!(st.phase, super::CommitPhase::BetweenCommits);
    assert_eq!(format!("{:?}", st.caches), format!("{:?}", snap.caches));
    for (a_box, b_box) in st.boxes.iter().zip(snap.boxes.iter()) {
        assert!(a_box.bit_eq(b_box));
    }
    assert_eq!(st.mounted_node_index(50), None);
    assert_eq!(st.mounted_node_index(51), None);
    assert_eq!(st.mounted_node_index(3), Some(2));
}

#[test]
fn partial_commit_dead_children_compaction_bounds_arena_and_stats() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let ma = st.begin_children();
    let (a, _) = st.sync_node(2, 1, fixed_style(20.0, 10.0), None, false, ma, false);
    let mb = st.begin_children();
    let (b, _) = st.sync_node(3, 2, fixed_style(20.0, 10.0), None, false, mb, false);
    let rm = st.begin_children();
    st.push_child(a);
    let (root, _) = st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, true);
    st.finish_flatten();

    let mut compactions = 0usize;
    let mut extra_child = false;
    let _ = b;
    for step in 0..200u64 {
        if st.needs_children_compact() {
            st.trim_in_place(false);
            assert!(!st.needs_children_compact());
            compactions += 1;
        }
        extra_child = !extra_child;
        st.begin_partial_commit([root]);
        let rm = st.begin_children();
        st.push_child(a);
        if extra_child {
            let mk = st.begin_children();
            let (k, _) = st.sync_node(1000 + step, 2, fixed_style(10.0, 10.0), None, false, mk, false);
            st.push_child(k);
        }
        st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, true);
        st.finish_partial_commit();
        // Also prune the previous extra slot when shrinking via a scoped commit.
        if !extra_child && let Some(prev_s) = st.key_get(1000 + step - 1) {
            st.begin_partial_commit([SlotId(prev_s)]);
            st.finish_partial_commit();
        }
    }
    assert!(compactions > 0, "expected dead_children compaction to trigger");
    assert!(
        st.curr_children.len() <= 16,
        "curr_children grew unbounded: {}",
        st.curr_children.len()
    );
    let stats_before_rest = st.storage_stats();
    st.trim_in_place(true);
    let stats_after_rest = st.storage_stats();
    assert_eq!(st.dead_children(), 0);
    assert!(stats_after_rest.inline_buffer_bytes <= stats_before_rest.inline_buffer_bytes);
}

#[test]
fn partial_commit_tail_unmount_then_trim_in_place_and_full_flatten() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let ma = st.begin_children();
    let (a, _) = st.sync_node(2, 1, fixed_style(20.0, 10.0), None, false, ma, false);
    let mb = st.begin_children();
    let (b, _) = st.sync_node(3, 2, fixed_style(20.0, 10.0), None, false, mb, false);
    let rm = st.begin_children();
    st.push_child(a);
    st.push_child(b);
    let (root, _) = st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, true);
    st.finish_flatten();

    // Add `tail` in a second commit so it occupies the highest slot index.
    st.begin_commit();
    st.reuse_slot(a, 1);
    st.reuse_slot(b, 2);
    let mt = st.begin_children();
    let (tail, td) = st.sync_node(4, 3, fixed_style(20.0, 10.0), None, false, mt, false);
    let rm = st.begin_children();
    st.push_child(a);
    st.push_child(b);
    st.push_child(tail);
    let (root2, _) = st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, td);
    assert_eq!(root2, root);
    st.finish_flatten();
    assert_eq!(tail.0 as usize, st.meta.len() - 1);

    // Unmount `tail` via partial commit, then truncate trailing dead slots in place.
    st.begin_partial_commit([root, tail]);
    let rm = st.begin_children();
    st.push_child(a);
    st.push_child(b);
    st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, true);
    st.finish_partial_commit();

    st.trim_in_place(false);
    assert_eq!(st.meta.len(), 3);
    assert!(st.curr_live_slots.iter().all(|&s| (s as usize) < st.meta.len()));

    // A subsequent full commit that also unmounts `b` sweeps `prev_live_slots` without OOB.
    st.begin_commit();
    st.reuse_slot(a, 1);
    let rm = st.begin_children();
    st.push_child(a);
    st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, true);
    st.finish_flatten();
    assert_eq!(st.live_count(), 2);
    assert_eq!(st.mounted_node_index(1), Some(0));
    assert_eq!(st.mounted_node_index(2), Some(1));
    assert_eq!(st.mounted_node_index(3), None);
    assert_eq!(st.mounted_node_index(4), None);

    // Repeated same-length slot replacement must eventually flag `needs_children_compact` via
    // `curr_live_slots` growth even when `dead_children` stays 0.
    let mut cur_key = 2u64;
    let mut cur_slot = a;
    for step in 0..80u64 {
        let next_key = 500 + step;
        st.begin_partial_commit([root, cur_slot]);
        let mk = st.begin_children();
        let (next_slot, kd) =
            st.sync_node(next_key, 1, fixed_style(20.0, 10.0), None, false, mk, false);
        let rm = st.begin_children();
        st.push_child(next_slot);
        st.sync_node(1, 0, fixed_style(200.0, 50.0), None, false, rm, kd);
        st.finish_partial_commit();
        cur_key = next_key;
        cur_slot = next_slot;
    }
    assert_eq!(st.dead_children(), 0);
    assert!(st.needs_children_compact());
    st.trim_in_place(false);
    assert!(!st.needs_children_compact());
    assert_eq!(st.mounted_node_index(cur_key), Some(1));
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
    root = sync_parent(&mut st, 1, 0, &[a_slots[0]]);
    st.finish_flatten();
    assert_eq!(st.meta.len(), meta_len_before);
    assert_eq!(st.parked_count(), 0);
    assert_eq!(st.live_count(), 5);
    st.repark_slots(
        a_keys
            .iter()
            .copied()
            .zip(a_slots.iter().copied())
            .enumerate()
            .map(|(i, (k, s))| (k, s, i == 0)),
    );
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
    assert_eq!(st.node_idx, snap.node_idx);
    assert_eq!(st.meta, snap.meta);
    assert_eq!(st.free, snap.free);
    assert_eq!(st.curr_live_slots, snap.curr_live_slots);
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
