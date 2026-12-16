//! Retained `LayoutStore` lifecycle, cache invalidation, key-0, compaction, parking, and style tests.

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::new(10.0, 10.0))
}

#[test]
fn cache_hits_dirty_propagation_and_key_zero_recycling() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut ls = LayoutStyle::rune_base(FlexDirection::Row);
    ls.set_size(Size::new(length(40.0), length(20.0)));
    let (c0, d0) = st.sync_node(0, 1, ls.clone(), Some(7), false, m, false);
    assert!(d0);
    let rm = st.begin_children();
    st.push_child(c0);
    let (root, _) = st.sync_node(1, 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, rm, d0);
    st.finish_flatten();
    assert_eq!(st.live_count(), 2);
    assert!(st.mounted_style(0, c0).is_some());

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.last_computed_nodes(), 2);
    // Warm re-layout computes 0 nodes.
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.last_computed_nodes(), 0);

    // Clear box_written, dirty leaf, recompute.
    st.clear_box_written();
    assert!(!st.is_box_written(c0));
    ls.set_width(length(80.0));
    st.set_style_and_mark_ancestors(c0, ls, [root]);
    assert!(st.is_box_written(c0));
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.box_layout(root).w, 80.0);

    // Unmount key 0, confirm zero_key_slot does not false-match freed slot.
    st.begin_commit();
    let rm = st.begin_children();
    let (root2, _) = st.sync_node_hinted(1, Some(root), 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, rm, false);
    st.finish_flatten();
    assert_eq!(root2, root);
    assert_eq!(st.live_count(), 1);
    assert!(st.mounted_style(0, c0).is_none());
    assert!(!st.can_reuse(0, c0));
}

#[test]
fn parking_snapshot_and_splice_preserves_warm_cache() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_size(Size::new(length(55.0), length(25.0)));
    s.set_padding_all(4.0);
    let (leaf, _) = st.sync_node(10, 0, s.clone(), None, false, m, false);
    st.finish_flatten();
    st.compute_layout(leaf, Size::MAX_CONTENT, def_leaf);
    let snap = st.snapshot_parked_slot(leaf);

    // Unmount
    st.begin_commit();
    st.finish_flatten();
    assert_eq!(st.live_count(), 0);

    // Splice back warm
    st.begin_commit();
    let mut nodes = [(10u64, SlotId(0))];
    let (spliced, dirty) = st.splice_parked_subtree(
        &mut nodes,
        0,
        &[s],
        &[],
        &[0],
        &[],
        Some(&[snap]),
        |n| n.0,
        |n| n.1,
        |n, id| n.1 = id,
    );
    st.finish_flatten();
    assert!(!dirty);
    assert_eq!(st.box_layout(spliced).w, 55.0);
    assert_eq!(st.box_layout(spliced).inset, [4.0, 4.0, 4.0, 4.0]);
}

#[test]
fn compaction_trim_and_style_roundtrip() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut ids = Vec::new();
    for k in 1..=200u64 {
        let m = st.begin_children();
        ids.push(st.sync_node(k, k as u32, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false).0);
    }
    let rm = st.begin_children();
    for &id in &ids { st.push_child(id); }
    let _ = st.sync_node(999, 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, rm, false);
    st.finish_flatten();
    assert_eq!(st.live_count(), 201);

    // Drop almost everything -> compaction remaps root.
    st.begin_commit();
    let rm = st.begin_children();
    let (mut root, _) = st.sync_node(999, 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, rm, false);
    let mut remapped = 0usize;
    st.end_commit(&mut root, |_, _| remapped += 1);
    assert_eq!(st.live_count(), 1);
    assert!(remapped >= 1);
    st.trim(true, Some(&mut root), |_, _| {});
    let stats = st.storage_stats();
    assert_eq!(stats.live_nodes, 1);
    assert!(stats.slot_capacity <= 8);

    // Style roundtrip including order, scrollbar_width, auto_fill, grid_row, aspect_ratio.
    let mut full = Style::DEFAULT;
    full.display = Display::Grid;
    full.position = Position::Fixed;
    full.order = -7;
    full.scrollbar_width = 14.5;
    full.aspect_ratio = Some(16.0 / 9.0);
    full.box_sizing = BoxSizing::ContentBox;
    full.direction = Direction::Rtl;
    full.grid_column = Line::new(line(1), span(3));
    full.grid_auto_rows = vec![GridTrack::fixed(32.0)];
    full.grid_template_columns = vec![repeat(RepetitionCount::AutoFill, vec![GridTrack::from_min_share(120.0, 1.0)])];
    let compact = LayoutStyle::from_style(full.clone());
    assert_eq!(compact.to_style(), full);
    assert!(compact.eq_style(&full));
}
#[test]
fn subtree_layout_rekey_reuse_and_take_box_placement() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut inner_s = LayoutStyle::rune_base(FlexDirection::Row);
    inner_s.set_size(Size::new(length(30.0), length(15.0)));
    let (inner, _) = st.sync_node(3, 2, inner_s, None, false, m, false);
    let pm = st.begin_children();
    st.push_child(inner);
    let mut pane_s = LayoutStyle::rune_base(FlexDirection::Row);
    pane_s.set_size(Size::new(length(100.0), length(60.0)));
    let (pane, _) = st.sync_node(2, 1, pane_s.clone(), None, false, pm, false);
    let rm = st.begin_children();
    st.push_child(pane);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Row);
    root_s.set_padding_all(20.0);
    let (mut root, _) = st.sync_node(1, 0, root_s.clone(), None, false, rm, false);
    st.end_commit(&mut root, |_, _| {});

    st.compute_layout_with_parent_independent_measure(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.box_layout(pane).x, 20.0);
    assert_eq!(st.box_layout(pane).y, 20.0);

    // Subtree layout preserves pane's parent-space origin (20, 20).
    let mut new_inner = LayoutStyle::rune_base(FlexDirection::Row);
    new_inner.set_size(Size::new(length(50.0), length(25.0)));
    st.set_style_and_mark_ancestors(inner, new_inner, [pane]);
    st.compute_subtree_layout(pane, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.box_layout(pane).x, 20.0);
    assert_eq!(st.box_layout(pane).y, 20.0);
    assert_eq!(st.box_layout(inner).w, 50.0);
    st.restore_style_after_subtree(pane, pane_s);

    // Reuse & rekey batch on next commit.
    st.end_commit(&mut root, |_, _| {});
    st.begin_commit();
    st.rekey_and_reuse_batch([(2, 20, pane, 1), (3, 30, inner, 2)].into_iter());
    let rm = st.begin_children();
    st.push_child(pane);
    let (r2, _) = st.sync_node(1, 0, root_s, None, false, rm, false);
    st.finish_flatten();
    assert_eq!(r2, root);
    assert!(st.mounted_style(20, pane).is_some());
    assert!(st.mounted_style(2, pane).is_none());
    st.mark_all_dirty();
    assert!(!st.has_cached_layout(pane));
    st.trim_in_place(true);

    // take_box_placement inline + cold (grid preserved on inner).
    let mut g = LayoutStyle::rune_base(FlexDirection::Row);
    g.set_size(Size::new(length(200.0), length(100.0)));
    g.set_equal_columns(2);
    g.set_hidden(true);
    let outer = g.take_box_placement();
    assert_eq!(outer.display(), Display::None);
    assert_eq!(outer.size().width, Dimension::length(200.0));
    assert_eq!(g.display(), Display::Grid);
    assert_eq!(g.flex_grow(), 1.0);
    assert_eq!(g.flex_basis(), Dimension::ZERO);
}