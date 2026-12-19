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
