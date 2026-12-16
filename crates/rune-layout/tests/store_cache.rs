//! Retained `LayoutStore` lifecycle, cache invalidation, key-0, compaction, parking, and style tests.

use rune_layout::{CacheOverflowPool, CompactCache, NO_OVERFLOW, compute_leaf_layout};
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

#[test]
fn width_drag_single_bucket_column_allocates_zero_overflow_pool() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
    leaf_s.set_width(percent(1.0));
    leaf_s.set_min_height(length(0.0));
    let mut ids = Vec::with_capacity(32);
    for k in 1..=32u64 {
        let m = st.begin_children();
        let (id, _) = st.sync_node(k, k as u32, leaf_s.clone(), Some(k), false, m, false);
        ids.push(id);
    }
    let rm = st.begin_children();
    for &id in &ids {
        st.push_child(id);
    }
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_width(percent(1.0));
    let (root, _) = st.sync_node(100, 0, root_s, None, false, rm, false);
    st.finish_flatten();

    let mut compute_size_calls = 0usize;
    for step in 0..=120u32 {
        let w = 800.0 + step as f32;
        st.compute_layout(
            root,
            Size::new(AvailableSpace::Definite(w), AvailableSpace::MaxContent),
            |inp, _, style| {
                if inp.run_mode == RunMode::ComputeSize {
                    compute_size_calls += 1;
                }
                compute_leaf_layout(inp, style, |_, _| {
                    let h = 16.0 + ((step % 5) as f32) * 4.0;
                    Size::new(0.0, h)
                })
            },
        );
        assert_eq!(
            st.storage_stats().cold_cache_bytes,
            0,
            "unexpected overflow allocation at width {w}",
        );
    }
    assert_eq!(compute_size_calls, 32 * 121);
}

#[test]
fn width_drag_preserves_horizontal_max_and_min_content_without_eviction() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
    leaf_s.set_flex_shrink(1.0);
    leaf_s.set_min_width(auto());
    let (leaf, _) = st.sync_node(1, 1, leaf_s, Some(1), false, m, false);
    let rm = st.begin_children();
    st.push_child(leaf);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Row);
    root_s.set_width(percent(1.0));
    let (root, _) = st.sync_node(2, 0, root_s, None, false, rm, false);
    st.finish_flatten();

    let mut max_calls = 0usize;
    let mut min_calls = 0usize;
    let mut def_calls = 0usize;
    for step in 0..100u32 {
        let w = 400.0 + step as f32;
        st.compute_layout(
            root,
            Size::new(AvailableSpace::Definite(w), AvailableSpace::MaxContent),
            |inp, _, style| {
                if inp.run_mode == RunMode::ComputeSize {
                    match inp.available_space.width {
                        AvailableSpace::MaxContent => max_calls += 1,
                        AvailableSpace::MinContent => min_calls += 1,
                        AvailableSpace::Definite(_) => def_calls += 1,
                    }
                }
                compute_leaf_layout(inp, style, |_, avail| match avail.width {
                    AvailableSpace::MaxContent => Size::new(600.0, 20.0),
                    AvailableSpace::MinContent => Size::new(80.0, 160.0),
                    AvailableSpace::Definite(dw) => {
                        Size::new(dw, (12_000.0 / dw.max(80.0)).ceil())
                    }
                })
            },
        );
        assert_eq!(st.box_layout(leaf).w, w);
    }
    assert_eq!(max_calls, 1, "MaxContent probe must execute once across 100 drag frames");
    assert_eq!(min_calls, 1, "MinContent probe must execute once across 100 drag frames");
    assert_eq!(def_calls, 100);
}

#[test]
fn unstretched_definite_width_probe_does_not_evict_max_content() {
    let mut pool = CacheOverflowPool::new();
    let mut cache = CompactCache::new();
    let mut ov = NO_OVERFLOW;

    let max_in = LayoutInput {
        run_mode: RunMode::ComputeSize,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Horizontal,
        known_dimensions: Size::NONE,
        known_dimensions_are_definite: Size::new(true, true),
        parent_size: Size::NONE,
        available_space: Size::MAX_CONTENT,
        vertical_margins_are_collapsible: Line::FALSE,
    };
    cache.store(&mut ov, &mut pool, &max_in, LayoutOutput::from_outer_size(Size::new(600.0, 20.0)));
    assert_eq!(ov, NO_OVERFLOW);

    for step in 0..32u32 {
        let w = 100.0 + step as f32;
        let def_in = LayoutInput {
            available_space: Size::new(AvailableSpace::Definite(w), AvailableSpace::MaxContent),
            ..max_in
        };
        cache.store(&mut ov, &mut pool, &def_in, LayoutOutput::from_outer_size(Size::new(w, 40.0)));
    }
    assert_ne!(ov, NO_OVERFLOW);
    assert_eq!(pool.live_count(), 1);
    assert_eq!(cache.get(ov, &pool, &max_in).expect("MaxContent retained").size, Size::new(600.0, 20.0));

    let first_def = LayoutInput {
        available_space: Size::new(AvailableSpace::Definite(100.0), AvailableSpace::MaxContent),
        ..max_in
    };
    let last_def = LayoutInput {
        available_space: Size::new(AvailableSpace::Definite(131.0), AvailableSpace::MaxContent),
        ..max_in
    };
    assert!(cache.get(ov, &pool, &first_def).is_none());
    assert_eq!(cache.get(ov, &pool, &last_def).expect("latest definite hit").size, Size::new(131.0, 40.0));
}

#[test]
fn negative_zero_matches_positive_zero_in_compact_cache() {
    let mut pool = CacheOverflowPool::new();
    let mut cache = CompactCache::new();
    let mut ov = NO_OVERFLOW;

    let neg_kd = LayoutInput {
        run_mode: RunMode::ComputeSize,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Vertical,
        known_dimensions: Size::new(Some(-0.0), None),
        known_dimensions_are_definite: Size::new(true, true),
        parent_size: Size::new(Some(-0.0), None),
        available_space: Size::new(AvailableSpace::Definite(100.0), AvailableSpace::MaxContent),
        vertical_margins_are_collapsible: Line::FALSE,
    };
    let pos_kd = LayoutInput {
        known_dimensions: Size::new(Some(0.0), None),
        parent_size: Size::new(Some(0.0), None),
        ..neg_kd
    };
    cache.store(&mut ov, &mut pool, &neg_kd, LayoutOutput::from_outer_size(Size::new(0.0, 12.0)));
    assert_eq!(cache.get(ov, &pool, &pos_kd).expect("±0.0 known hit").size, Size::new(0.0, 12.0));

    let neg_avail = LayoutInput {
        known_dimensions: Size::NONE,
        parent_size: Size::NONE,
        available_space: Size::new(AvailableSpace::Definite(-0.0), AvailableSpace::MaxContent),
        ..neg_kd
    };
    let pos_avail = LayoutInput {
        available_space: Size::new(AvailableSpace::Definite(0.0), AvailableSpace::MaxContent),
        ..neg_avail
    };
    cache.store(&mut ov, &mut pool, &neg_avail, LayoutOutput::from_outer_size(Size::new(8.0, 14.0)));
    assert_eq!(cache.get(ov, &pool, &pos_avail).expect("±0.0 avail hit").size, Size::new(8.0, 14.0));

    // In PerformLayout, `Some(±0.0)` must remain distinct from `None` + `Definite(±0.0)`.
    let final_kd_neg = LayoutInput {
        run_mode: RunMode::PerformLayout,
        axis: RequestedAxis::Both,
        known_dimensions: Size::new(Some(-0.0), Some(10.0)),
        parent_size: Size::NONE,
        available_space: Size::new(AvailableSpace::Definite(0.0), AvailableSpace::Definite(10.0)),
        ..neg_kd
    };
    let final_kd_pos = LayoutInput {
        known_dimensions: Size::new(Some(0.0), Some(10.0)),
        ..final_kd_neg
    };
    let final_avail_neg = LayoutInput {
        known_dimensions: Size::new(None, Some(10.0)),
        available_space: Size::new(AvailableSpace::Definite(-0.0), AvailableSpace::Definite(10.0)),
        ..final_kd_neg
    };
    let final_avail_pos = LayoutInput {
        available_space: Size::new(AvailableSpace::Definite(0.0), AvailableSpace::Definite(10.0)),
        ..final_avail_neg
    };
    cache.store(&mut ov, &mut pool, &final_kd_neg, LayoutOutput::from_outer_size(Size::new(0.0, 10.0)));
    assert!(cache.get(ov, &pool, &final_kd_pos).is_some());
    assert!(cache.get(ov, &pool, &final_avail_pos).is_none());
    assert!(cache.get(ov, &pool, &final_avail_neg).is_none());
}

#[test]
fn unconstrained_intrinsic_and_definite_probes_do_not_evict_each_other() {
    use AvailableSpace::{Definite, MaxContent, MinContent};
    let mut pool = CacheOverflowPool::new();
    let mut cache = CompactCache::new();
    let mut ov = NO_OVERFLOW;

    let probe = |w: AvailableSpace, h: AvailableSpace| LayoutInput {
        run_mode: RunMode::ComputeSize,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Horizontal,
        known_dimensions: Size::NONE,
        known_dimensions_are_definite: Size::new(true, true),
        parent_size: Size::NONE,
        available_space: Size::new(w, h),
        vertical_margins_are_collapsible: Line::FALSE,
    };

    let intrinsics = [
        (MaxContent, MaxContent, Size::new(100.0, 10.0)),
        (MaxContent, MinContent, Size::new(100.0, 20.0)),
        (MinContent, MaxContent, Size::new(30.0, 40.0)),
        (MinContent, MinContent, Size::new(30.0, 50.0)),
    ];
    for &(w, h, sz) in &intrinsics {
        cache.store(
            &mut ov,
            &mut pool,
            &probe(w, h),
            LayoutOutput::from_outer_size(sz),
        );
    }

    for step in 0..8u32 {
        let d = Definite(40.0 + step as f32 * 10.0);
        for (w, h) in [
            (d, MaxContent),
            (d, MinContent),
            (MaxContent, d),
            (MinContent, d),
            (d, d),
        ] {
            cache.store(
                &mut ov,
                &mut pool,
                &probe(w, h),
                LayoutOutput::from_outer_size(Size::new(50.0, 50.0)),
            );
        }
    }

    for &(w, h, expected) in &intrinsics {
        let got = cache
            .get(ov, &pool, &probe(w, h))
            .unwrap_or_else(|| panic!("intrinsic probe ({w:?}, {h:?}) was evicted"));
        assert_eq!(got.size, expected);
    }
}