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

fn build_centered_clamped_tree(
    row_style: LayoutStyle,
    nested_inner: bool,
) -> (LayoutStore, SlotId, SlotId, Option<SlotId>, SlotId) {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut leaf_style = LayoutStyle::rune_base(FlexDirection::Column);
    leaf_style.set_width(percent(1.0));
    let lm = st.begin_children();
    let (leaf, _) = st.sync_node(3, 2, leaf_style, Some(1), false, lm, false);

    let (inner, row_child) = if nested_inner {
        let mut is = LayoutStyle::rune_base(FlexDirection::Column);
        is.set_width(percent(1.0));
        let im = st.begin_children();
        st.push_child(leaf);
        let (in_slot, _) = st.sync_node(4, 3, is, None, false, im, true);
        (Some(in_slot), in_slot)
    } else {
        (None, leaf)
    };

    let rm = st.begin_children();
    st.push_child(row_child);
    let (row, _) = st.sync_node(2, 1, row_style, None, false, rm, true);

    let mut root_style = LayoutStyle::rune_base(FlexDirection::Column);
    root_style.set_width(percent(1.0));
    root_style.set_height(length(600.0));
    root_style.set_align_items(AlignItems::CENTER);
    let tm = st.begin_children();
    st.push_child(row);
    let (root, _) = st.sync_node(1, 0, root_style, None, false, tm, true);
    st.finish_flatten();
    (st, root, row, inner, leaf)
}

fn solve_clamped(
    st: &mut LayoutStore,
    root: SlotId,
    room_w: AvailableSpace,
    wrap_at: f32,
) -> usize {
    let mut measures = 0usize;
    st.compute_layout_with_parent_independent_measure(
        root,
        Size::new(room_w, AvailableSpace::Definite(600.0)),
        |inp, ctx, style| {
            compute_leaf_layout(inp, style, |_, avail| {
                if ctx == Some(2) {
                    measures += 1;
                }
                let h = match avail.width {
                    AvailableSpace::Definite(w) if w < wrap_at => 48.0,
                    _ => 24.0,
                };
                Size::new(60.0, h)
            })
        },
    );
    measures
}

fn assert_matches_fresh(
    st: &LayoutStore,
    slots: &[SlotId],
    row_style: &LayoutStyle,
    nested_inner: bool,
    room_w: AvailableSpace,
    wrap_at: f32,
    label: &str,
) {
    let (mut fresh, f_root, f_row, f_inner, f_leaf) =
        build_centered_clamped_tree(row_style.clone(), nested_inner);
    solve_clamped(&mut fresh, f_root, room_w, wrap_at);
    let mut fresh_slots = vec![f_root, f_row];
    if let Some(fi) = f_inner {
        fresh_slots.push(fi);
    }
    fresh_slots.push(f_leaf);
    assert_eq!(slots.len(), fresh_slots.len());
    for (&got_id, &want_id) in slots.iter().zip(fresh_slots.iter()) {
        assert!(
            st.box_layout(got_id).bit_eq(&fresh.box_layout(want_id)),
            "{label}: slot {got_id:?} mismatch got={:?} want={:?}",
            st.box_layout(got_id),
            fresh.box_layout(want_id),
        );
    }
}

#[test]
fn clamped_percent_max_w_hits_cache_and_avoids_collisions() {
    use AvailableSpace::{Definite, MaxContent};

    // 1. `w_full().max_w(720)`: hits across 900 -> 800 -> 720, misses across 600 <-> 800 and MaxContent -> 800.
    let mut s720 = LayoutStyle::rune_base(FlexDirection::Column);
    s720.set_width(percent(1.0));
    s720.set_max_width(length(720.0));
    let (mut st, root, row, _, leaf) = build_centered_clamped_tree(s720.clone(), false);
    let slots = [root, row, leaf];

    // `MaxContent` supplies `parent_size.width = None` and must never collide with clamped `Some(720.0)`.
    solve_clamped(&mut st, root, MaxContent, 650.0);
    assert_eq!(st.box_layout(row).w, 60.0);
    assert_matches_fresh(&st, &slots, &s720, false, MaxContent, 650.0, "w720 MaxContent");

    assert!(solve_clamped(&mut st, root, Definite(900.0), 650.0) > 0);
    assert_eq!(st.box_layout(row).w, 720.0);
    assert_matches_fresh(&st, &slots, &s720, false, Definite(900.0), 650.0, "w720 900");

    for w in [800.0, 720.0] {
        let m = solve_clamped(&mut st, root, Definite(w), 650.0);
        assert_eq!(st.last_computed_nodes(), 1, "w720 {w}: only root should recompute");
        assert_eq!(m, 0, "w720 {w}: leaf must not re-measure on clamped cache hit");
        assert_eq!(st.box_layout(row).w, 720.0);
        assert_matches_fresh(&st, &slots, &s720, false, Definite(w), 650.0, "w720 clamped");
    }

    assert!(solve_clamped(&mut st, root, Definite(600.0), 650.0) > 0);
    assert!(st.last_computed_nodes() >= 2, "w720 600 must miss clamped cache");
    assert_eq!(st.box_layout(row).w, 600.0);
    assert_eq!(st.box_layout(row).h, 48.0);
    assert_matches_fresh(&st, &slots, &s720, false, Definite(600.0), 650.0, "w720 600");

    assert!(solve_clamped(&mut st, root, Definite(800.0), 650.0) > 0);
    assert!(st.last_computed_nodes() >= 2, "w720 600->800 must not hit 600 entry");
    assert_eq!(st.box_layout(row).w, 720.0);
    assert_eq!(st.box_layout(row).h, 24.0);
    assert_matches_fresh(&st, &slots, &s720, false, Definite(800.0), 650.0, "w720 600->800");

    assert!(solve_clamped(&mut st, root, Definite(600.0), 650.0) > 0);
    assert!(st.last_computed_nodes() >= 2, "w720 800->600 must not hit 720 entry");
    assert_eq!(st.box_layout(row).w, 600.0);
    assert_matches_fresh(&st, &slots, &s720, false, Definite(600.0), 650.0, "w720 800->600");

    // 2. `Percent(0.5).max_w(300)` (threshold 600) and `Percent(0.3).max_w(100)` (non-exact ratio).
    for (p, max_w, hits, below, wrap_at, expected_below) in [
        (0.5, 300.0, [900.0, 800.0, 600.0], 500.0, 280.0, 250.0),
        (0.3, 100.0, [500.0, 400.0, 334.0], 300.0, 95.0, 90.0),
    ] {
        let mut sp = LayoutStyle::rune_base(FlexDirection::Column);
        sp.set_width(percent(p));
        sp.set_max_width(length(max_w));
        let (mut st, root, row, _, leaf) = build_centered_clamped_tree(sp.clone(), false);
        let slots = [root, row, leaf];
        solve_clamped(&mut st, root, Definite(hits[0]), wrap_at);
        for w in &hits[1..] {
            let m = solve_clamped(&mut st, root, Definite(*w), wrap_at);
            assert_eq!(st.last_computed_nodes(), 1, "p={p} max={max_w} w={w}");
            assert_eq!(m, 0);
            assert_matches_fresh(&st, &slots, &sp, false, Definite(*w), wrap_at, "ratio hit");
        }
        solve_clamped(&mut st, root, Definite(below), wrap_at);
        assert!(st.last_computed_nodes() >= 2, "p={p} below={below} must miss");
        assert!((st.box_layout(row).w - expected_below).abs() < 1e-3);
        assert_matches_fresh(&st, &slots, &sp, false, Definite(below), wrap_at, "ratio below");
        solve_clamped(&mut st, root, Definite(hits[1]), wrap_at);
        assert!(st.last_computed_nodes() >= 2, "p={p} below->above must miss");
        assert_matches_fresh(&st, &slots, &sp, false, Definite(hits[1]), wrap_at, "ratio return");
    }

    // 3. Non-f16 `max_w(721)` (spilled to `OV_MAX_W`) and `ContentBox` both stay sound and hit.
    let mut s721 = LayoutStyle::rune_base(FlexDirection::Column);
    s721.set_width(percent(1.0));
    s721.set_max_width(length(721.0));
    let (mut st, root, row, _, leaf) = build_centered_clamped_tree(s721.clone(), false);
    solve_clamped(&mut st, root, Definite(900.0), 650.0);
    assert_eq!(solve_clamped(&mut st, root, Definite(721.0), 650.0), 0);
    assert_eq!(st.last_computed_nodes(), 1);
    assert_eq!(st.box_layout(row).w, 721.0);
    assert_matches_fresh(&st, &[root, row, leaf], &s721, false, Definite(721.0), 650.0, "ov max_w");

    let mut cb = LayoutStyle::rune_base(FlexDirection::Column);
    cb.set_width(percent(1.0));
    cb.set_max_width(length(720.0));
    cb.set_box_sizing(BoxSizing::ContentBox);
    cb.set_padding_all(10.0);
    let (mut st, root, row, _, leaf) = build_centered_clamped_tree(cb.clone(), false);
    solve_clamped(&mut st, root, Definite(900.0), 650.0);
    assert_eq!(solve_clamped(&mut st, root, Definite(800.0), 650.0), 0);
    assert_eq!(st.last_computed_nodes(), 1);
    assert_eq!(st.box_layout(row).w, 740.0);
    solve_clamped(&mut st, root, Definite(600.0), 650.0);
    assert_eq!(st.box_layout(row).w, 620.0);
    assert_matches_fresh(&st, &[root, row, leaf], &cb, false, Definite(600.0), 650.0, "content-box");

    // 4. Nested subtree inside `col().w_full().center()` is skipped completely on 1000 -> 800.
    let (mut st, root, row, inner, leaf) = build_centered_clamped_tree(s720.clone(), true);
    let inner = inner.expect("nested inner");
    let slots = [root, row, inner, leaf];
    solve_clamped(&mut st, root, Definite(1000.0), 650.0);
    assert_eq!(st.box_layout(row).x, 140.0);
    assert_eq!(solve_clamped(&mut st, root, Definite(800.0), 650.0), 0);
    assert_eq!(st.last_computed_nodes(), 1, "entire nested subtree must skip compute");
    assert_eq!(st.box_layout(row).x, 40.0);
    assert_matches_fresh(&st, &slots, &s720, true, Definite(800.0), 650.0, "nested 1000->800");
}

#[test]
fn clamped_percent_max_w_recomputes_when_other_parent_width_percent_fields_exist() {
    use AvailableSpace::Definite;

    let base = Style {
        flex_direction: FlexDirection::Column,
        flex_shrink: 0.0,
        size: Size { width: Dimension::percent(1.0), height: Dimension::AUTO },
        max_size: Size {
            width: LengthPercentageAuto::length(720.0),
            height: LengthPercentageAuto::AUTO,
        },
        ..Style::DEFAULT
    };

    let cases: [(&str, LayoutStyle); 7] = [
        (
            "inline pct pad-left",
            LayoutStyle::from(&Style {
                padding: Rect { left: LengthPercentage::percent(0.0625), ..base.padding },
                ..base.clone()
            }),
        ),
        (
            "cold pct pad-left",
            LayoutStyle::from(&Style {
                padding: Rect { left: LengthPercentage::percent(0.05), ..base.padding },
                ..base.clone()
            }),
        ),
        (
            "pct pad-top",
            LayoutStyle::from(&Style {
                padding: Rect { top: LengthPercentage::percent(0.0625), ..base.padding },
                ..base.clone()
            }),
        ),
        (
            "pct margin-left",
            LayoutStyle::from(&Style {
                margin: Rect { left: LengthPercentageAuto::percent(0.0625), ..base.margin },
                ..base.clone()
            }),
        ),
        (
            "pct border-left",
            LayoutStyle::from(&Style {
                border: Rect { left: LengthPercentage::percent(0.0625), ..base.border },
                ..base.clone()
            }),
        ),
        (
            "pct min-width",
            LayoutStyle::from(&Style {
                min_size: Size {
                    width: LengthPercentageAuto::percent(0.9),
                    height: LengthPercentageAuto::AUTO,
                },
                ..base.clone()
            }),
        ),
        (
            "min-width > max-width",
            LayoutStyle::from(&Style {
                min_size: Size {
                    width: LengthPercentageAuto::length(700.0),
                    height: LengthPercentageAuto::AUTO,
                },
                ..base.clone()
            }),
        ),
    ];

    for (label, style) in cases {
        let (mut st, root, row, _, leaf) = build_centered_clamped_tree(style.clone(), false);
        solve_clamped(&mut st, root, Definite(900.0), 650.0);
        solve_clamped(&mut st, root, Definite(800.0), 650.0);
        assert!(st.last_computed_nodes() >= 2, "{label}: must recompute row when parent_w changes");
        assert_matches_fresh(&st, &[root, row, leaf], &style, false, Definite(800.0), 650.0, label);
    }
}
