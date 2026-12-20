//! Integration tests verifying `clear_hidden_subtree` skips redundant `box_written` invalidations
//! on already-zeroed `Display::None` subtrees while still clearing newly dirtied descendants and
//! restoring geometry cleanly on unhide.

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn fixed(dir: FlexDirection, w: f32, h: f32) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(dir);
    s.set_size(Size::new(length(w), length(h)));
    s
}

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() <= 1e-2, "expected {b}, got {a}");
}

fn sync_leaf(st: &mut LayoutStore, key: u64, ni: u32, style: LayoutStyle) -> (SlotId, bool) {
    let m = st.begin_children();
    st.sync_node(key, ni, style, None, false, m, false)
}

fn sync_branch(
    st: &mut LayoutStore,
    key: u64,
    ni: u32,
    style: LayoutStyle,
    children: &[SlotId],
    children_dirty: bool,
) -> (SlotId, bool) {
    let m = st.begin_children();
    for &c in children {
        st.push_child(c);
    }
    st.sync_node(key, ni, style, None, false, m, children_dirty)
}

fn check_hide_relayout_mutate_unhide(root_style: LayoutStyle) {
    let mut st = LayoutStore::new();
    let gc_s = fixed(FlexDirection::Row, 40.0, 20.0);
    let mid_s = fixed(FlexDirection::Row, 120.0, 60.0);
    let panel_s = fixed(FlexDirection::Row, 120.0, 60.0);
    let mut sib_s = fixed(FlexDirection::Row, 20.0, 10.0);

    st.begin_commit();
    let (gc, _) = sync_leaf(&mut st, 4, 3, gc_s);
    let (mid, _) = sync_branch(&mut st, 3, 2, mid_s.clone(), &[gc], true);
    let (panel, _) = sync_branch(&mut st, 2, 1, panel_s.clone(), &[mid], true);
    let (sib, _) = sync_leaf(&mut st, 5, 4, sib_s.clone());
    let (root, _) = sync_branch(&mut st, 1, 0, root_style.clone(), &[panel, sib], true);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 40.0);
    assert!(st.has_cached_layout(mid));
    assert!(st.has_cached_layout(gc));

    // Hide `panel`: boxes transition from non-zero to `ZERO`, so `is_box_written` is true once.
    st.clear_box_written();
    let mut hidden_s = panel_s.clone();
    hidden_s.set_hidden(true);
    st.set_style_and_mark_ancestors(panel, hidden_s.clone(), [root]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    for slot in [panel, mid, gc] {
        assert!(st.box_layout(slot).bit_eq(&BoxLayout::ZERO));
        assert!(st.is_box_written(slot));
    }
    assert!(!st.has_cached_layout(mid));
    assert!(!st.has_cached_layout(gc));

    // Parent relayout after resizing a visible sibling keeps hidden nodes box-clean.
    st.clear_box_written();
    sib_s.set_width(length(80.0));
    st.set_style_and_mark_ancestors(sib, sib_s.clone(), [root]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    for slot in [panel, mid, gc] {
        assert!(st.box_layout(slot).bit_eq(&BoxLayout::ZERO));
        assert!(!st.is_box_written(slot), "unchanged hidden slot must stay box-clean");
    }
    assert!(st.is_box_written(sib));

    // Clean parent relayout with unchanged sizes leaves `has_any_box_written()` false.
    st.clear_box_written();
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(!st.has_any_box_written());

    // Mutate a descendant while hidden via `sync_node`, then relayout parent.
    st.clear_box_written();
    let gc_wide = fixed(FlexDirection::Row, 90.0, 30.0);
    st.begin_commit();
    let (gc2, gc_d) = sync_leaf(&mut st, 4, 3, gc_wide.clone());
    assert_eq!(gc2, gc);
    assert!(gc_d);
    let (mid2, mid_d) = sync_branch(&mut st, 3, 2, mid_s.clone(), &[gc2], gc_d);
    let (panel2, panel_d) = sync_branch(&mut st, 2, 1, hidden_s, &[mid2], mid_d);
    let (sib2, sib_d) = sync_leaf(&mut st, 5, 4, sib_s.clone());
    let (root2, _) = sync_branch(
        &mut st,
        1,
        0,
        root_style.clone(),
        &[panel2, sib2],
        panel_d || sib_d,
    );
    st.finish_flatten();
    assert_eq!(root2, root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    for slot in [panel, mid, gc] {
        assert!(st.box_layout(slot).bit_eq(&BoxLayout::ZERO));
        assert!(!st.is_box_written(slot), "already-zero hidden slot must not be marked written");
    }

    // Subsequent commit reusing the hidden subtree keeps `is_box_written` false across relayout.
    st.clear_box_written();
    st.begin_commit();
    st.reuse_slot(gc, 3);
    st.reuse_slot(mid, 2);
    st.reuse_slot(panel, 1);
    sib_s.set_width(length(60.0));
    let (sib3, sib3_d) = sync_leaf(&mut st, 5, 4, sib_s.clone());
    let (root3, _) = sync_branch(&mut st, 1, 0, root_style.clone(), &[panel, sib3], sib3_d);
    st.finish_flatten();
    assert_eq!(root3, root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    for slot in [panel, mid, gc] {
        assert!(!st.is_box_written(slot));
    }

    // Unhide `panel`: mutated descendant geometry restores accurately.
    st.clear_box_written();
    st.begin_commit();
    let (gc4, gc4_d) = sync_leaf(&mut st, 4, 3, gc_wide);
    let (mid4, mid4_d) = sync_branch(&mut st, 3, 2, mid_s, &[gc4], gc4_d);
    let (panel4, panel4_d) = sync_branch(&mut st, 2, 1, panel_s, &[mid4], mid4_d);
    let (sib4, sib4_d) = sync_leaf(&mut st, 5, 4, sib_s);
    let (root4, _) = sync_branch(&mut st, 1, 0, root_style, &[panel4, sib4], panel4_d || sib4_d);
    st.finish_flatten();
    assert_eq!(root4, root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 90.0);
    approx(st.box_layout(gc).h, 30.0);
    assert!(st.is_box_written(gc));
}

#[test]
fn hide_parent_relayout_skips_box_written_and_unhide_restores() {
    check_hide_relayout_mutate_unhide(fixed(FlexDirection::Column, 400.0, 200.0));
    check_hide_relayout_mutate_unhide(fixed(FlexDirection::Row, 400.0, 200.0));
    let mut wrap = fixed(FlexDirection::Row, 400.0, 200.0);
    wrap.set_flex_wrap(FlexWrap::Wrap);
    check_hide_relayout_mutate_unhide(wrap);

    #[cfg(feature = "css-grid")]
    {
        let mut grid = fixed(FlexDirection::Row, 400.0, 200.0);
        grid.set_grid_columns(&[(150.0, 0.0), (150.0, 0.0)]);
        grid.set_grid_rows(&[(100.0, 0.0)]);
        check_hide_relayout_mutate_unhide(grid);
    }

    #[cfg(feature = "block-layout")]
    {
        let mut block = fixed(FlexDirection::Column, 400.0, 200.0);
        block.set_display(Display::Block);
        check_hide_relayout_mutate_unhide(block);
    }
}

#[test]
fn subtree_solve_reparent_and_partial_commit_invalidate_hidden_cleared() {
    let mut st = LayoutStore::new();
    let gc_s = fixed(FlexDirection::Row, 40.0, 20.0);
    let mid_s = fixed(FlexDirection::Row, 120.0, 60.0);
    let mut hidden_s = fixed(FlexDirection::Row, 120.0, 60.0);
    hidden_s.set_hidden(true);
    let sib_s = fixed(FlexDirection::Row, 80.0, 10.0);
    let root_s = fixed(FlexDirection::Column, 400.0, 200.0);

    st.begin_commit();
    let (gc, _) = sync_leaf(&mut st, 4, 3, gc_s);
    let (mid, _) = sync_branch(&mut st, 3, 2, mid_s.clone(), &[gc], true);
    let (panel, _) = sync_branch(&mut st, 2, 1, hidden_s, &[mid], true);
    let (sib, _) = sync_leaf(&mut st, 5, 4, sib_s);
    let (root, _) = sync_branch(&mut st, 1, 0, root_s.clone(), &[panel, sib], true);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(sib).w, 80.0);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));

    // Solving a descendant directly while `panel` is hidden must be cleared on next root layout.
    st.compute_subtree_layout(gc, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 40.0);
    assert!(st.has_cached_layout(gc));
    st.clear_box_written();
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(!st.has_cached_layout(gc));
    assert!(st.is_box_written(gc));

    // Partial commit moving a visible sibling into `mid` and aborting keeps prior state intact.
    st.begin_partial_commit([root, mid]);
    let _ = sync_branch(&mut st, 3, 2, mid_s.clone(), &[gc, sib], true);
    let _ = sync_branch(&mut st, 1, 0, root_s.clone(), &[panel], true);
    st.abort_partial_commit();
    approx(st.box_layout(sib).w, 80.0);
    st.clear_box_written();
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(!st.has_any_box_written());
    approx(st.box_layout(sib).w, 80.0);

    // Committing that reparent (without syncing `panel`) clears `sib` on the next root layout.
    st.begin_partial_commit([root, mid]);
    let _ = sync_branch(&mut st, 3, 2, mid_s, &[gc, sib], true);
    let _ = sync_branch(&mut st, 1, 0, root_s, &[panel], true);
    st.finish_partial_commit();
    st.clear_box_written();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(sib).bit_eq(&BoxLayout::ZERO));
    assert!(!st.has_cached_layout(sib));
    assert!(st.is_box_written(sib));
}

#[test]
fn restore_prev_boxes_and_nested_hidden_preserve_invariants() {
    let mut st = LayoutStore::new();
    let gc_s = fixed(FlexDirection::Row, 40.0, 20.0);
    let inner_s = fixed(FlexDirection::Row, 60.0, 30.0);
    let mid_s = fixed(FlexDirection::Row, 100.0, 50.0);
    let outer_s = fixed(FlexDirection::Row, 120.0, 60.0);
    let root_s = fixed(FlexDirection::Column, 300.0, 200.0);

    st.begin_commit();
    let (gc, _) = sync_leaf(&mut st, 5, 4, gc_s);
    let (inner, _) = sync_branch(&mut st, 4, 3, inner_s.clone(), &[gc], true);
    let (mid, _) = sync_branch(&mut st, 3, 2, mid_s, &[inner], true);
    let (outer, _) = sync_branch(&mut st, 2, 1, outer_s.clone(), &[mid], true);
    let (root, _) = sync_branch(&mut st, 1, 0, root_s, &[outer], true);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 40.0);

    // Hide `outer`, then roll back boxes via `restore_prev_boxes`; re-solving zeroes `gc` again.
    let mut outer_hidden = outer_s.clone();
    outer_hidden.set_hidden(true);
    st.clear_box_written();
    st.set_style_and_mark_ancestors(outer, outer_hidden.clone(), [root]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    st.restore_prev_boxes();
    approx(st.box_layout(gc).w, 40.0);
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));

    // Nested hidden: hide `inner`, unhide `outer`, re-hide `outer` without dirtying `inner`/`gc`.
    let mut inner_hidden = inner_s;
    inner_hidden.set_hidden(true);
    st.set_style_and_mark_ancestors(inner, inner_hidden, [mid, outer, root]);
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));

    st.clear_box_written();
    st.set_style_and_mark_ancestors(outer, outer_s, [root]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(mid).w, 100.0);
    assert!(st.box_layout(inner).bit_eq(&BoxLayout::ZERO));
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(!st.is_box_written(inner));
    assert!(!st.is_box_written(gc));

    st.clear_box_written();
    st.set_style_and_mark_ancestors(outer, outer_hidden, [root]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(mid).bit_eq(&BoxLayout::ZERO));
    assert!(!st.has_cached_layout(mid));
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(!st.is_box_written(inner));
    assert!(!st.is_box_written(gc));
}

#[test]
fn displaced_slot_recycle_warm_splice_under_hidden_ancestor_is_cleared() {
    let mut st = LayoutStore::new();
    let gc_s = fixed(FlexDirection::Row, 40.0, 20.0);
    let mid_s = fixed(FlexDirection::Row, 120.0, 60.0);
    let mut hidden_s = fixed(FlexDirection::Row, 120.0, 60.0);
    hidden_s.set_hidden(true);
    let mover_s = fixed(FlexDirection::Row, 10.0, 10.0);
    let donor_s = fixed(FlexDirection::Row, 55.0, 25.0);
    let root_s = fixed(FlexDirection::Column, 400.0, 200.0);

    st.begin_commit();
    let (gc, _) = sync_leaf(&mut st, 4, 3, gc_s);
    let (mid, _) = sync_branch(&mut st, 3, 2, mid_s.clone(), &[gc], true);
    let (panel, _) = sync_branch(&mut st, 2, 1, hidden_s.clone(), &[mid], true);
    let (mover, _) = sync_leaf(&mut st, 8, 4, mover_s);
    let (donor, _) = sync_leaf(&mut st, 10, 5, donor_s.clone());
    let (mut root, _) = sync_branch(&mut st, 1, 0, root_s.clone(), &[panel, mover, donor], true);
    // Drain `MUTATED_BIT` so clean reconciliation in the next commit can keep `HIDDEN_CLEARED`.
    st.end_commit(&mut root, |_, _| {});

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(donor).w, 55.0);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(!st.has_cached_layout(gc));
    let snap = st.snapshot_parked_slot(donor);

    // Displace `gc` (key 4) via `rekey_and_reuse_batch`, then reclaim its exact slot index with a
    // clean warm splice while `mid` and `panel` reconcile with unchanged child IDs and `!dirty`.
    st.begin_commit();
    st.rekey_and_reuse_batch([(8, 4, mover, 4)].into_iter());
    let mut nodes = [(99u64, SlotId(0))];
    let (reclaimed, warm_dirty) = st.splice_parked_subtree(
        &mut nodes,
        3,
        &[donor_s],
        &[],
        &[0],
        &[],
        Some(&[snap]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    assert_eq!(reclaimed, gc);
    assert!(!warm_dirty);
    approx(st.box_layout(reclaimed).w, 55.0);
    assert!(st.has_cached_layout(reclaimed));

    let (mid2, mid_d) = sync_branch(&mut st, 3, 2, mid_s, &[reclaimed], warm_dirty);
    let (panel2, panel_d) = sync_branch(&mut st, 2, 1, hidden_s, &[mid2], mid_d);
    assert_eq!(mid2, mid);
    assert_eq!(panel2, panel);
    assert!(!mid_d && !panel_d);
    let (root2, _) = sync_branch(&mut st, 1, 0, root_s, &[panel2, mover], true);
    assert_eq!(root2, root);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(
        st.box_layout(reclaimed).bit_eq(&BoxLayout::ZERO),
        "warm-spliced recycled slot under hidden ancestor must be cleared",
    );
    assert!(!st.has_cached_layout(reclaimed));
}

#[test]
fn partial_commit_abort_clears_hidden_flag_after_descendant_solve_and_parked_release() {
    let mut st = LayoutStore::new();
    let gc_s = fixed(FlexDirection::Row, 40.0, 20.0);
    let mid_s = fixed(FlexDirection::Row, 120.0, 60.0);
    let mut hidden_s = fixed(FlexDirection::Row, 120.0, 60.0);
    hidden_s.set_hidden(true);
    let root_s = fixed(FlexDirection::Column, 400.0, 200.0);

    st.begin_commit();
    let (gc, _) = sync_leaf(&mut st, 4, 3, gc_s);
    let (mid, _) = sync_branch(&mut st, 3, 2, mid_s, &[gc], true);
    let (panel, _) = sync_branch(&mut st, 2, 1, hidden_s.clone(), &[mid], true);
    let (parked_leaf, _) = sync_leaf(&mut st, 21, 5, fixed(FlexDirection::Row, 30.0, 15.0));
    let (parked_panel, _) = sync_branch(&mut st, 20, 4, hidden_s, &[parked_leaf], true);
    let (root, _) = sync_branch(&mut st, 1, 0, root_s.clone(), &[panel, parked_panel], true);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(st.box_layout(parked_leaf).bit_eq(&BoxLayout::ZERO));

    // 1a. Direct `compute_subtree_layout` on a visible descendant during `PartialFlattening`
    // followed by abort must not restore `panel`'s skip bit while `gc`'s box/cache survive.
    st.begin_partial_commit([root]);
    st.compute_subtree_layout(gc, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 40.0);
    assert!(st.has_cached_layout(gc));
    st.abort_partial_commit();
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(!st.has_cached_layout(gc));

    // 1b. Same for direct `compute_layout` on the descendant during `PartialFlattening` + abort.
    st.begin_partial_commit([root]);
    st.compute_layout(gc, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 40.0);
    assert!(st.has_cached_layout(gc));
    st.abort_partial_commit();
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(!st.has_cached_layout(gc));

    // 2. Park the already-flagged hidden `parked_panel`, release it during `PartialFlattening`,
    // abort, and verify subsequent invalidation and clean re-layout of `panel` still work cleanly.
    st.begin_commit();
    st.reuse_slot(gc, 3);
    st.reuse_slot(mid, 2);
    st.reuse_slot(panel, 1);
    let _ = sync_branch(&mut st, 1, 0, root_s, &[panel], true);
    st.stage_park_slots(&[parked_panel, parked_leaf], |k| k == 0, |_| false);
    st.finish_flatten();
    st.commit_staged_park_slots(&[parked_panel, parked_leaf]);
    assert!(st.is_slot_parked(20, parked_panel));

    st.begin_partial_commit([root]);
    st.release_parked_slots([(20, parked_panel), (21, parked_leaf)]);
    st.abort_partial_commit();
    assert!(!st.is_slot_parked(20, parked_panel));

    st.compute_subtree_layout(gc, Size::MAX_CONTENT, def_leaf);
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(!st.has_cached_layout(gc));
    st.clear_box_written();
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert!(!st.has_any_box_written());
}
