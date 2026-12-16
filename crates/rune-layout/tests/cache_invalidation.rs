//! Integration tests for [`CompactCache`] key disambiguation, `NaN` first-baseline parity,
//! pre-mutated slot dirty propagation, and scoped uniform-grid cache invalidation.

use rune_layout::prelude::*;
use rune_layout::types::Baselines;
use rune_layout::{CacheOverflowPool, CompactCache, NO_OVERFLOW, compute_leaf_layout};

fn base_input(run_mode: RunMode) -> LayoutInput {
    LayoutInput {
        run_mode,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Both,
        known_dimensions: Size::NONE,
        known_dimensions_are_definite: Size::new(true, true),
        parent_size: Size::NONE,
        available_space: Size::MAX_CONTENT,
        vertical_margins_are_collapsible: Line::FALSE,
    }
}

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::new(10.0, 10.0))
}

#[cfg(feature = "css-grid")]
fn uniform_grid_style() -> LayoutStyle {
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_size(Size::new(length(200.0), length(100.0)));
    gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
    gs.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
    gs
}

#[cfg(feature = "css-grid")]
fn grid_cell_style() -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_align_self(Some(AlignSelf::START));
    s.set_justify_self(Some(JustifySelf::START));
    s
}

#[test]
fn compact_cache_disambiguates_known_vs_negative_avail_non_finite_and_signed_parent_sizes() {
    use AvailableSpace::{Definite, MaxContent, MinContent};

    assert!(core::mem::size_of::<CompactCache>() <= 56);
    #[cfg(target_pointer_width = "64")]
    assert_eq!(core::mem::size_of::<CompactCache>(), 56);

    let mut pool = CacheOverflowPool::new();
    let mut cache = CompactCache::new();
    let mut ov = NO_OVERFLOW;

    // 1. PerformLayout keeps `Some(v)` distinct from `None + Definite(±v)` and `Some(-v)`.
    let kd_pos = LayoutInput {
        known_dimensions: Size::new(Some(40.0), Some(20.0)),
        ..base_input(RunMode::PerformLayout)
    };
    let kd_pos_sz = Size::new(1.0, 1.0);
    cache.store(&mut ov, &mut pool, &kd_pos, LayoutOutput::from_outer_size(kd_pos_sz));
    assert_eq!(cache.get(ov, &pool, &kd_pos).expect("exact known hit").size, kd_pos_sz);

    let distinct_from_kd_pos = [
        (Size::new(None, Some(20.0)), Size::new(Definite(-40.0), MaxContent)),
        (Size::new(None, Some(20.0)), Size::new(Definite(40.0), MaxContent)),
        (Size::new(Some(-40.0), Some(20.0)), Size::MAX_CONTENT),
        (Size::new(Some(40.0), None), Size::new(MaxContent, Definite(-20.0))),
        (Size::new(Some(40.0), None), Size::new(MaxContent, Definite(20.0))),
        (Size::new(Some(40.0), Some(-20.0)), Size::MAX_CONTENT),
        (Size::NONE, Size::new(Definite(-40.0), Definite(-20.0))),
    ];
    for (kd, avs) in distinct_from_kd_pos {
        let probe = LayoutInput { known_dimensions: kd, available_space: avs, ..kd_pos };
        assert!(
            cache.get(ov, &pool, &probe).is_none(),
            "unexpected collision for kd={kd:?}, avs={avs:?}",
        );
    }

    let neg_avail = LayoutInput {
        known_dimensions: Size::new(None, Some(20.0)),
        available_space: Size::new(Definite(-40.0), MaxContent),
        ..kd_pos
    };
    let neg_avail_sz = Size::new(2.0, 2.0);
    cache.store(&mut ov, &mut pool, &neg_avail, LayoutOutput::from_outer_size(neg_avail_sz));
    assert_eq!(cache.get(ov, &pool, &neg_avail).expect("neg avail hit").size, neg_avail_sz);
    assert!(cache.get(ov, &pool, &kd_pos).is_none());
    let pos_avail = LayoutInput {
        available_space: Size::new(Definite(40.0), MaxContent),
        ..neg_avail
    };
    assert!(cache.get(ov, &pool, &pos_avail).is_none());

    // 2. Non-finite `known_dimensions` / `available_space` states never alias canonical tags.
    let axis_states = [
        (None, MaxContent),
        (None, MinContent),
        (None, Definite(f32::INFINITY)),
        (None, Definite(f32::NEG_INFINITY)),
        (None, Definite(f32::NAN)),
        (Some(f32::INFINITY), MaxContent),
        (Some(f32::NEG_INFINITY), MaxContent),
        (Some(f32::NAN), MaxContent),
    ];
    for run_mode in [RunMode::PerformLayout, RunMode::ComputeSize] {
        for (i, &(kw, aw)) in axis_states.iter().enumerate() {
            let _ = cache.clear(&mut ov, &mut pool);
            let stored = LayoutInput {
                known_dimensions: Size::new(kw, None),
                available_space: Size::new(aw, MaxContent),
                ..base_input(run_mode)
            };
            let out_sz = Size::new((i + 10) as f32, 3.0);
            cache.store(&mut ov, &mut pool, &stored, LayoutOutput::from_outer_size(out_sz));
            assert_eq!(cache.get(ov, &pool, &stored).expect("self hit").size, out_sz);
            for (j, &(okw, oaw)) in axis_states.iter().enumerate() {
                if i == j {
                    continue;
                }
                let other = LayoutInput {
                    known_dimensions: Size::new(okw, None),
                    available_space: Size::new(oaw, MaxContent),
                    ..stored
                };
                assert!(
                    cache.get(ov, &pool, &other).is_none(),
                    "run_mode={run_mode:?}: ({kw:?},{aw:?}) collided with ({okw:?},{oaw:?})",
                );
            }
        }
    }

    // Distinct NaN payloads (including payloads matching internal sentinel bits) stay canonical.
    let nan_payloads = [
        f32::from_bits(0x7FC0_0001),
        f32::from_bits(0x7FC0_0002),
        f32::from_bits(0x7FC0_0003),
        f32::from_bits(0x7FC0_0004),
        f32::from_bits(0xFFC0_1234),
    ];
    let _ = cache.clear(&mut ov, &mut pool);
    let av_nan = LayoutInput {
        available_space: Size::new(Definite(f32::NAN), MaxContent),
        ..base_input(RunMode::PerformLayout)
    };
    cache.store(&mut ov, &mut pool, &av_nan, LayoutOutput::from_outer_size(Size::new(7.0, 7.0)));
    for payload in nan_payloads {
        let same_nan = LayoutInput { available_space: Size::new(Definite(payload), MaxContent), ..av_nan };
        assert_eq!(cache.get(ov, &pool, &same_nan).expect("canonical NaN hit").size, Size::new(7.0, 7.0));
        let kd_nan = LayoutInput { known_dimensions: Size::new(Some(payload), None), ..av_nan };
        assert!(cache.get(ov, &pool, &kd_nan).is_none());
    }
    assert!(cache.get(ov, &pool, &base_input(RunMode::PerformLayout)).is_none());
    assert!(
        cache
            .get(ov, &pool, &LayoutInput { available_space: Size::new(MinContent, MaxContent), ..av_nan })
            .is_none()
    );

    // 3. `parent_size` disambiguates `None`, `±Inf`, `NaN`, `±0.0`, positive finite, and bypasses
    //    negative finite values without colliding; `PerformLayout` bypass drops stale final
    //    entries (including across modes) while preserving `ComputeSize` entries.
    let parent_states = [
        None,
        Some(f32::INFINITY),
        Some(f32::NEG_INFINITY),
        Some(f32::NAN),
        Some(0.0),
        Some(10.0),
    ];
    for run_mode in [RunMode::PerformLayout, RunMode::ComputeSize] {
        for (i, &pw) in parent_states.iter().enumerate() {
            let _ = cache.clear(&mut ov, &mut pool);
            let stored = LayoutInput { parent_size: Size::new(pw, Some(10.0)), ..base_input(run_mode) };
            let out_sz = Size::new((i + 20) as f32, 4.0);
            cache.store(&mut ov, &mut pool, &stored, LayoutOutput::from_outer_size(out_sz));
            assert_eq!(cache.get(ov, &pool, &stored).expect("parent self hit").size, out_sz);
            for (j, &opw) in parent_states.iter().enumerate() {
                if i == j {
                    continue;
                }
                let other = LayoutInput { parent_size: Size::new(opw, Some(10.0)), ..stored };
                assert!(
                    cache.get(ov, &pool, &other).is_none(),
                    "run_mode={run_mode:?}: parent {pw:?} collided with {opw:?}",
                );
            }
        }

        let _ = cache.clear(&mut ov, &mut pool);
        let p_zero_pos = LayoutInput { parent_size: Size::new(Some(0.0), Some(0.0)), ..base_input(run_mode) };
        let p_zero_neg = LayoutInput { parent_size: Size::new(Some(-0.0), Some(-0.0)), ..p_zero_pos };
        cache.store(&mut ov, &mut pool, &p_zero_pos, LayoutOutput::from_outer_size(Size::new(9.0, 9.0)));
        assert_eq!(cache.get(ov, &pool, &p_zero_neg).expect("±0.0 parent hit").size, Size::new(9.0, 9.0));

        let _ = cache.clear(&mut ov, &mut pool);
        let p_nan = LayoutInput { parent_size: Size::new(Some(f32::NAN), None), ..base_input(run_mode) };
        cache.store(&mut ov, &mut pool, &p_nan, LayoutOutput::from_outer_size(Size::new(11.0, 11.0)));
        for payload in nan_payloads {
            let probe = LayoutInput { parent_size: Size::new(Some(payload), None), ..p_nan };
            assert_eq!(cache.get(ov, &pool, &probe).expect("parent NaN hit").size, Size::new(11.0, 11.0));
        }

        let _ = cache.clear(&mut ov, &mut pool);
        let p_pos = LayoutInput { parent_size: Size::new(Some(10.0), Some(10.0)), ..base_input(run_mode) };
        let p_pos_sz = Size::new(10.0, 5.0);
        let p_pos_out = if run_mode == RunMode::PerformLayout {
            LayoutOutput::from_sizes_and_baselines(
                p_pos_sz,
                Rect { left: -2.0, top: 0.0, right: 10.0, bottom: 5.0 },
                Baselines::from_first(Some(4.0)),
            )
        } else {
            LayoutOutput::from_outer_size(p_pos_sz)
        };
        cache.store(&mut ov, &mut pool, &p_pos, p_pos_out);

        let p_neg_10 = LayoutInput { parent_size: Size::new(Some(-10.0), Some(10.0)), ..p_pos };
        let p_neg_20 = LayoutInput { parent_size: Size::new(Some(-20.0), Some(10.0)), ..p_pos };
        let p_neg_h = LayoutInput { parent_size: Size::new(Some(10.0), Some(-10.0)), ..p_pos };
        assert!(cache.get(ov, &pool, &p_neg_10).is_none());
        assert!(cache.get(ov, &pool, &p_neg_h).is_none());

        cache.store(&mut ov, &mut pool, &p_neg_10, LayoutOutput::from_outer_size(Size::new(99.0, 1.0)));
        cache.store(&mut ov, &mut pool, &p_neg_20, LayoutOutput::from_outer_size(Size::new(88.0, 1.0)));
        assert!(cache.get(ov, &pool, &p_neg_10).is_none());
        assert!(cache.get(ov, &pool, &p_neg_20).is_none());
        if run_mode == RunMode::PerformLayout {
            assert!(cache.get(ov, &pool, &p_pos).is_none(), "negative PerformLayout must drop stale final entry");
            assert!(cache.is_empty());
            assert_eq!(pool.live_count(), 0);
        } else {
            assert_eq!(cache.get(ov, &pool, &p_pos).expect("positive ComputeSize preserved").size, p_pos_sz);
        }
    }

    // Negative `ComputeSize` preserves a cached `PerformLayout` entry; cross-mode negative
    // `PerformLayout` still drops it while preserving the cached `ComputeSize` entry in `m0`.
    let _ = cache.clear(&mut ov, &mut pool);
    let p_pos_fin = LayoutInput { parent_size: Size::new(Some(10.0), Some(10.0)), ..base_input(RunMode::PerformLayout) };
    let p_pos_meas = LayoutInput { parent_size: Size::new(Some(10.0), Some(10.0)), ..base_input(RunMode::ComputeSize) };
    cache.store(&mut ov, &mut pool, &p_pos_fin, LayoutOutput::from_outer_size(Size::new(10.0, 5.0)));
    cache.store(&mut ov, &mut pool, &p_pos_meas, LayoutOutput::from_outer_size(Size::new(10.0, 5.0)));
    let p_neg_meas = LayoutInput { parent_size: Size::new(Some(-10.0), Some(10.0)), ..p_pos_meas };
    cache.store(&mut ov, &mut pool, &p_neg_meas, LayoutOutput::from_outer_size(Size::new(77.0, 1.0)));
    assert_eq!(cache.get(ov, &pool, &p_pos_fin).expect("final kept after negative measure").size, Size::new(10.0, 5.0));
    let p_neg_other_mode = LayoutInput {
        sizing_mode: SizingMode::InherentSize,
        parent_size: Size::new(Some(-10.0), Some(10.0)),
        ..p_pos_fin
    };
    cache.store(&mut ov, &mut pool, &p_neg_other_mode, LayoutOutput::from_outer_size(Size::new(66.0, 1.0)));
    assert!(cache.get(ov, &pool, &p_pos_fin).is_none(), "cross-mode negative PerformLayout must drop final");
    assert_eq!(cache.get(ov, &pool, &p_pos_meas).expect("measure kept after negative PerformLayout").size, Size::new(10.0, 5.0));

    // 4. `Some(NaN)` first baseline stores normally with canonical `None` sentinel so overflow
    //    metadata is preserved while `get` / `final_first_baseline` return `None`.
    let _ = cache.clear(&mut ov, &mut pool);
    let fin = base_input(RunMode::PerformLayout);
    let cold_rect = Rect { left: -2.0, top: 0.0, right: 80.0, bottom: 40.0 };
    let nan_cold_out = LayoutOutput::from_sizes_and_baselines(
        Size::new(30.0, 15.0),
        cold_rect,
        Baselines::from_first(Some(f32::from_bits(0xFFC0_0007))),
    );
    cache.store(&mut ov, &mut pool, &fin, nan_cold_out);
    assert!(!cache.is_empty());
    assert_eq!(pool.live_count(), 1);
    assert_eq!(cache.final_first_baseline(), None);
    let hit = cache.get(ov, &pool, &fin).expect("Some(NaN) baseline entry must remain cached");
    assert_eq!(hit.size, Size::new(30.0, 15.0));
    assert_eq!(hit.scrollable_overflow_rect, cold_rect);
    assert_eq!(hit.baselines.first, None);

    let nan_inline_out = LayoutOutput::from_sizes_and_baselines(
        Size::new(30.0, 15.0),
        Rect::ZERO,
        Baselines::from_first(Some(f32::NAN)),
    );
    cache.store(&mut ov, &mut pool, &fin, nan_inline_out);
    assert!(!cache.is_empty());
    assert_eq!(pool.live_count(), 0);
    let hit_inline = cache.get(ov, &pool, &fin).expect("inline Some(NaN) hit");
    assert_eq!(hit_inline.baselines.first, None);
    assert_eq!(hit_inline.scrollable_overflow_rect, Rect::ZERO);
}

#[test]
fn negative_parent_size_recomputes_child_boxes_and_nan_baseline_keeps_content_size() {
    use AvailableSpace::Definite;

    // `positive -> negative -> positive` `parent_size` must never leave stale child boxes from
    // the negative pass behind a cached final entry from the first positive pass.
    let mut st = LayoutStore::new();
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Row);
    root_s.set_size(Size::new(percent(1.0), length(40.0)));
    let mut child_s = LayoutStyle::rune_base(FlexDirection::Row);
    child_s.set_size(Size::new(percent(0.5), length(20.0)));

    st.begin_commit();
    let cm = st.begin_children();
    let (child, cd) = st.sync_node(2, 1, child_s, None, false, cm, false);
    let rm = st.begin_children();
    st.push_child(child);
    let (mut root, _) = st.sync_node(1, 0, root_s, None, false, rm, cd);
    st.end_commit(&mut root, |_, _| {});

    st.compute_layout(root, Size::new(Definite(100.0), Definite(40.0)), def_leaf);
    assert_eq!(st.box_layout(child).w, 50.0);
    assert!(st.has_cached_layout(root));

    st.compute_layout(root, Size::new(Definite(-100.0), Definite(40.0)), def_leaf);
    assert_eq!(st.box_layout(child).w, 0.0);
    assert!(!st.has_cached_layout(root));

    st.compute_layout(root, Size::new(Definite(100.0), Definite(40.0)), def_leaf);
    assert_eq!(st.box_layout(child).w, 50.0);

    // `Some(NaN)` first baseline from a leaf preserves `content_size()` overflow metadata and
    // yields `None` on both cold and warm passes so the parent's `first_baseline` matches.
    let mut bst = LayoutStore::new();
    let parent_s = LayoutStyle::rune_base(FlexDirection::Column);
    let mut item_s = LayoutStyle::rune_base(FlexDirection::Row);
    item_s.set_size(Size::new(length(20.0), length(10.0)));

    bst.begin_commit();
    let m1 = bst.begin_children();
    let (leaf, d1) = bst.sync_node(11, 1, item_s.clone(), Some(1), false, m1, false);
    let m2 = bst.begin_children();
    let (sib, d2) = bst.sync_node(12, 2, item_s, None, false, m2, false);
    let pm = bst.begin_children();
    bst.push_child(leaf);
    bst.push_child(sib);
    let (mut parent, _) = bst.sync_node(10, 0, parent_s, None, false, pm, d1 || d2);
    bst.end_commit(&mut parent, |_, _| {});

    let run_parent = |store: &mut LayoutStore| {
        let mut calls = 0usize;
        store.compute_layout(parent, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(1) {
                calls += 1;
                LayoutOutput::from_sizes_and_baselines(
                    Size::new(20.0, 10.0),
                    Rect { left: 0.0, top: 0.0, right: 85.0, bottom: 42.0 },
                    Baselines::from_first(Some(f32::from_bits(0xFFC0_0007))),
                )
            } else {
                def_leaf(inp, ctx, s)
            }
        });
        calls
    };
    assert!(run_parent(&mut bst) >= 1);
    assert!(bst.has_cached_layout(leaf));
    assert_eq!(bst.content_size(leaf), Size::new(85.0, 42.0));
    assert_eq!(bst.first_baseline(leaf), None);
    let cold_parent_bl = bst.first_baseline(parent);
    assert_eq!(cold_parent_bl, Some(10.0));

    bst.mark_dirty_and_ancestors(sib, [parent]);
    assert_eq!(run_parent(&mut bst), 0, "leaf must hit cache on warm pass");
    assert_eq!(bst.first_baseline(parent), cold_parent_bl, "cold vs warm baseline parity");
    assert_eq!(bst.content_size(leaf), Size::new(85.0, 42.0));
}

#[cfg(feature = "css-grid")]
#[test]
fn pre_mutated_slot_without_ancestors_propagates_dirty_on_next_commit_in_flex_and_uniform_grid() {
    // Flex container: pre-mutating leaf without ancestors propagates dirty on the next commit.
    let mut st = LayoutStore::new();
    let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
    leaf_s.set_size(Size::new(length(40.0), length(20.0)));
    let root_s = LayoutStyle::rune_base(FlexDirection::Row);

    st.begin_commit();
    let lm = st.begin_children();
    let (leaf, ld) = st.sync_node(1, 1, leaf_s.clone(), None, false, lm, false);
    let rm = st.begin_children();
    st.push_child(leaf);
    let (mut root, _) = st.sync_node(2, 0, root_s.clone(), None, false, rm, ld);
    st.end_commit(&mut root, |_, _| {});

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.box_layout(root).w, 40.0);

    let mut wider = leaf_s;
    wider.set_width(length(95.0));
    st.set_style_and_mark_ancestors(leaf, wider.clone(), []);
    assert!(!st.has_cached_layout(leaf));
    assert!(st.has_cached_layout(root));
    assert!(!st.can_reuse(1, leaf));

    st.begin_commit();
    let lm = st.begin_children();
    let (leaf2, leaf_dirty) = st.sync_node(1, 1, wider.clone(), None, false, lm, false);
    assert_eq!(leaf2, leaf);
    assert!(leaf_dirty);
    let rm = st.begin_children();
    st.push_child(leaf2);
    let (mut root2, root_dirty) = st.sync_node(2, 0, root_s.clone(), None, false, rm, leaf_dirty);
    assert_eq!(root2, root);
    assert!(root_dirty);
    st.end_commit(&mut root2, |_, _| {});

    st.compute_layout(root2, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.box_layout(leaf2).w, 95.0);
    assert_eq!(st.box_layout(root2).w, 95.0);

    // Repopulating `leaf`'s cache via a subtree solve between `set_style_and_mark_ancestors(..., [])`
    // and `sync_node` must still propagate dirty to `root`, then clear on reconciliation.
    let mut wider2 = wider;
    wider2.set_width(length(130.0));
    st.set_style_and_mark_ancestors(leaf2, wider2.clone(), []);
    st.compute_subtree_layout(leaf2, Size::MAX_CONTENT, def_leaf);
    assert!(st.has_cached_layout(leaf2), "subtree solve repopulated leaf cache");
    assert!(st.has_cached_layout(root2));
    assert_eq!(st.box_layout(root2).w, 95.0);

    st.begin_commit();
    let lm = st.begin_children();
    let (leaf3, leaf_dirty3) = st.sync_node(1, 1, wider2.clone(), None, false, lm, false);
    assert_eq!(leaf3, leaf2);
    assert!(leaf_dirty3);
    let rm = st.begin_children();
    st.push_child(leaf3);
    let (root3, root_dirty3) = st.sync_node(2, 0, root_s.clone(), None, false, rm, leaf_dirty3);
    assert_eq!(root3, root2);
    assert!(root_dirty3);
    st.finish_flatten();

    st.compute_layout(root3, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.box_layout(leaf3).w, 130.0);
    assert_eq!(st.box_layout(root3).w, 130.0);

    st.begin_commit();
    let lm = st.begin_children();
    let (_, leaf_dirty4) = st.sync_node(1, 1, wider2, None, false, lm, false);
    let rm = st.begin_children();
    st.push_child(leaf3);
    let (mut root4, root_dirty4) = st.sync_node(2, 0, root_s, None, false, rm, leaf_dirty4);
    assert!(!leaf_dirty4 && !root_dirty4, "stale-ancestor flag must clear after reconciliation");
    st.end_commit(&mut root4, |_, _| {});
    st.compute_layout(root4, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.last_computed_nodes(), 0);

    // Uniform grid: pre-mutating cell 2 without ancestors marks only cell 2 dirty on next commit,
    // while unmutated empty-cache cell 1 stays clean (both directly and after a subtree solve
    // repopulates cell 2's cache).
    let mut gst = LayoutStore::new();
    let mut base_cell = grid_cell_style();
    base_cell.set_size(Size::new(length(20.0), length(10.0)));
    let gs = uniform_grid_style();

    let sync_grid = |store: &mut LayoutStore, c2_style: &LayoutStyle| {
        store.begin_commit();
        let mut kids = Vec::with_capacity(4);
        let mut any_dirty = false;
        let mut dirties = [false; 4];
        for i in 0..4usize {
            let m = store.begin_children();
            let s = if i == 2 { c2_style.clone() } else { base_cell.clone() };
            let (id, d) = store.sync_node((i + 10) as u64, (i + 1) as u32, s, Some(1), false, m, false);
            dirties[i] = d;
            any_dirty |= d;
            kids.push(id);
        }
        let gm = store.begin_children();
        for &c in &kids {
            store.push_child(c);
        }
        let (mut grid, grid_dirty) = store.sync_node(100, 0, gs.clone(), None, false, gm, any_dirty);
        store.end_commit(&mut grid, |_, _| {});
        (grid, kids, dirties, grid_dirty)
    };

    let (grid, kids, _, _) = sync_grid(&mut gst, &base_cell);
    gst.compute_layout(grid, Size::MAX_CONTENT, def_leaf);
    assert_eq!(gst.box_layout(kids[2]).w, 20.0);
    gst.mark_dirty_and_ancestors(kids[1], []);
    assert!(!gst.has_cached_layout(kids[1]));

    let mut grown = grid_cell_style();
    grown.set_size(Size::new(length(70.0), length(30.0)));
    gst.set_style_and_mark_ancestors(kids[2], grown.clone(), []);

    let (grid2, kids2, dirties, grid_dirty) = sync_grid(&mut gst, &grown);
    assert_eq!(grid2, grid);
    assert_eq!(dirties, [false, false, true, false]);
    assert!(grid_dirty);

    let mut measured = Vec::new();
    gst.compute_layout(grid2, Size::MAX_CONTENT, |inp, ctx, s| {
        if let Some(c) = ctx {
            measured.push(c - 1);
        }
        compute_leaf_layout(inp, s, |_, _| Size::new(20.0, 10.0))
    });
    assert_eq!(measured, vec![2]);
    assert_eq!(gst.box_layout(kids2[2]).w, 70.0);
    assert_eq!(gst.box_layout(kids2[2]).h, 30.0);

    // Repopulating cell 2's cache via a subtree solve still marks only cell 2 dirty on sync;
    // `compute_subtree_layout` also overflows ancestor `grid2` so uncached cell 1 and dirty
    // cell 2 are measured while warm cells 0 and 3 remain cached.
    let mut grown2 = grid_cell_style();
    grown2.set_size(Size::new(length(85.0), length(35.0)));
    gst.set_style_and_mark_ancestors(kids2[2], grown2.clone(), []);
    gst.compute_subtree_layout(kids2[2], Size::MAX_CONTENT, def_leaf);
    assert!(gst.has_cached_layout(kids2[2]), "subtree solve repopulated cell cache");

    let (grid3, kids3, dirties3, grid_dirty3) = sync_grid(&mut gst, &grown2);
    assert_eq!(grid3, grid2);
    assert_eq!(dirties3, [false, false, true, false]);
    assert!(grid_dirty3);

    measured.clear();
    gst.compute_layout(grid3, Size::MAX_CONTENT, |inp, ctx, s| {
        if let Some(c) = ctx {
            measured.push(c - 1);
        }
        compute_leaf_layout(inp, s, |_, _| Size::new(20.0, 10.0))
    });
    assert_eq!(measured, vec![1, 2]);
    assert_eq!(gst.box_layout(kids3[2]).w, 85.0);
    assert_eq!(gst.box_layout(kids3[2]).h, 35.0);

    // Unmutated `Display::None` descendant with an empty cache does not spuriously re-dirty.
    let mut hst = LayoutStore::new();
    let mut hidden_s = LayoutStyle::rune_base(FlexDirection::Row);
    hidden_s.set_hidden(true);
    let hleaf_s = base_cell;
    let sync_hidden = |store: &mut LayoutStore| {
        store.begin_commit();
        let lm = store.begin_children();
        let (hl, hld) = store.sync_node(201, 1, hleaf_s.clone(), None, false, lm, false);
        let pm = store.begin_children();
        store.push_child(hl);
        let (mut hp, hpd) = store.sync_node(200, 0, hidden_s.clone(), None, false, pm, hld);
        store.end_commit(&mut hp, |_, _| {});
        (hp, hl, hld, hpd)
    };
    let (hp, hl, _, _) = sync_hidden(&mut hst);
    hst.compute_layout(hp, Size::MAX_CONTENT, def_leaf);
    assert!(!hst.has_cached_layout(hl));
    let (hp2, _, hld, hpd) = sync_hidden(&mut hst);
    assert!(!hld && !hpd);
    hst.compute_layout(hp2, Size::MAX_CONTENT, def_leaf);
    assert_eq!(hst.last_computed_nodes(), 0);
}

#[cfg(feature = "css-grid")]
fn uniform_grid_256_style() -> LayoutStyle {
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_size(Size::new(length(160.0), length(160.0)));
    gs.set_grid_columns(&[(10.0, 0.0); 16]);
    gs.set_grid_rows(&[(10.0, 0.0); 16]);
    gs
}

#[cfg(feature = "css-grid")]
#[test]
fn unrelated_hidden_subtree_and_subtree_layout_preserve_sibling_uniform_grid_incremental_fast_path() {
    let mut st = LayoutStore::new();
    let gs_big = uniform_grid_256_style();
    let gs_small = uniform_grid_style();
    let cell_s = grid_cell_style();
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Row);
    root_s.set_size(Size::new(length(800.0), length(400.0)));
    root_s.set_align_items(AlignItems::FLEX_START);
    let mut pane_s = LayoutStyle::rune_base(FlexDirection::Row);
    pane_s.set_size(Size::new(length(200.0), length(100.0)));

    let sync_scene = |store: &mut LayoutStore, c2_hash: u64, o0_hash: u64, panel_hidden: bool| {
        store.begin_commit();

        let build_grid = |store: &mut LayoutStore,
                          base_key: u64,
                          grid_key: u64,
                          count: usize,
                          gs: &LayoutStyle,
                          dirty_idx: usize,
                          dirty_hash: u64| {
            let mut kids = Vec::with_capacity(count);
            let mut any_dirty = false;
            for i in 0..count {
                let m = store.begin_children();
                let h = if i == dirty_idx { dirty_hash } else { 1 };
                let (id, d) = store.sync_node(
                    base_key + i as u64,
                    (base_key as u32) + i as u32,
                    cell_s.clone(),
                    Some(h),
                    false,
                    m,
                    false,
                );
                any_dirty |= d;
                kids.push(id);
            }
            let gm = store.begin_children();
            for &c in &kids {
                store.push_child(c);
            }
            let (grid, gd) = store.sync_node(grid_key, grid_key as u32, gs.clone(), None, false, gm, any_dirty);
            (grid, kids, gd)
        };

        let (grid, g_kids, gd) = build_grid(store, 10, 300, 256, &gs_big, 2, c2_hash);
        let (other_grid, o_kids, od) = build_grid(store, 310, 320, 4, &gs_small, 0, o0_hash);
        let (hidden_grid, _h_kids, hd) = build_grid(store, 330, 340, 4, &gs_small, 0, 1);

        let om = store.begin_children();
        store.push_child(other_grid);
        let (other_pane, opd) = store.sync_node(321, 321, pane_s.clone(), None, false, om, od);

        let pm = store.begin_children();
        store.push_child(hidden_grid);
        let mut hidden_pane_s = pane_s.clone();
        if panel_hidden {
            hidden_pane_s.set_hidden(true);
        }
        let (panel, pd) = store.sync_node(341, 341, hidden_pane_s, None, false, pm, hd);

        let rm = store.begin_children();
        store.push_child(grid);
        store.push_child(other_pane);
        store.push_child(panel);
        let (mut root, _) = store.sync_node(1, 0, root_s.clone(), None, false, rm, gd || opd || pd);
        store.end_commit(&mut root, |_, _| {});
        (root, g_kids, other_pane, other_grid, o_kids, hidden_grid)
    };

    let run = |store: &mut LayoutStore, root: SlotId, c2_size: Size<f32>| {
        let mut measured_grid = Vec::new();
        let mut measured_other = Vec::new();
        store.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            let intrinsic = if ctx == Some(12) {
                c2_size
            } else if ctx.is_some_and(|c| (10..266).contains(&c)) {
                Size::new(4.0, 4.0)
            } else {
                Size::new(20.0, 10.0)
            };
            if let Some(c) = ctx {
                if (10..266).contains(&c) {
                    measured_grid.push(c - 10);
                } else if (310..314).contains(&c) {
                    measured_other.push(c - 310);
                }
            }
            compute_leaf_layout(inp, s, |_, _| intrinsic)
        });
        (measured_grid, measured_other)
    };

    let (root, g_kids, other_pane, other_grid, o_kids, hidden_grid) = sync_scene(&mut st, 1, 1, false);
    let (mg, mo) = run(&mut st, root, Size::new(4.0, 4.0));
    assert_eq!(mg.len(), 256);
    assert_eq!(mo, vec![0, 1, 2, 3]);

    // Clear the 255 clean cells' own caches without touching `grid` so any fallback to a full
    // uniform-grid scan surfaces immediately in `measured_grid` and `last_computed_nodes()`.
    for (i, &cell) in g_kids.iter().enumerate() {
        if i != 2 {
            st.mark_dirty_and_ancestors(cell, []);
        }
    }

    // 1. Hiding an unrelated sibling subtree (containing its own uniform grid) leaves `grid` intact.
    let (root, _, _, _, _, _) = sync_scene(&mut st, 1, 1, true);
    let (mg, mo) = run(&mut st, root, Size::new(4.0, 4.0));
    assert!(mg.is_empty());
    assert!(mo.is_empty());
    assert_eq!(st.box_layout(hidden_grid), BoxLayout::ZERO);

    let (root, _, _, _, _, _) = sync_scene(&mut st, 2, 1, true);
    let (mg, mo) = run(&mut st, root, Size::new(6.0, 5.0));
    assert_eq!(mg, vec![2], "sibling uniform grid must stay incremental after unrelated hide");
    assert!(mo.is_empty());
    assert!(st.last_computed_nodes() <= 3, "expected <= 3 computed nodes, got {}", st.last_computed_nodes());
    assert_eq!(st.box_layout(g_kids[2]).w, 6.0);
    assert_eq!(st.box_layout(g_kids[2]).h, 5.0);

    // 2. Real `compute_subtree_layout` on sibling `other_pane` overflows `other_grid` inside it
    //    without overflowing the unrelated 256-cell sibling `grid`.
    st.mark_dirty_and_ancestors(o_kids[1], []);
    st.compute_subtree_layout(other_pane, Size::MAX_CONTENT, def_leaf);

    let (root, _, _, _, _, _) = sync_scene(&mut st, 2, 2, true);
    let (mg, mo) = run(&mut st, root, Size::new(6.0, 5.0));
    assert!(mg.is_empty());
    assert_eq!(mo, vec![0, 1], "descendant uniform grid inside subroot must overflow to full scan");

    let (root, _, _, _, _, _) = sync_scene(&mut st, 3, 2, true);
    let (mg, mo) = run(&mut st, root, Size::new(7.0, 6.0));
    assert_eq!(mg, vec![2], "sibling 256-cell grid must stay incremental after compute_subtree_layout");
    assert!(mo.is_empty());
    assert!(st.last_computed_nodes() <= 3, "expected <= 3 computed nodes, got {}", st.last_computed_nodes());
    assert_eq!(st.box_layout(g_kids[2]).w, 7.0);
    assert_eq!(st.box_layout(g_kids[2]).h, 6.0);

    // 3. Pin -> `compute_subtree_layout` -> `restore_style_after_subtree` on `other_grid` drops
    //    `other_grid`'s own uniform-grid cache entry without overflowing sibling `grid`.
    st.set_style_and_mark_ancestors(other_grid, gs_small.clone(), []);
    st.compute_subtree_layout(other_grid, Size::MAX_CONTENT, def_leaf);
    st.restore_style_after_subtree(other_grid, gs_small.clone());
    st.mark_dirty_and_ancestors(o_kids[1], []);

    let (root, _, _, _, _, _) = sync_scene(&mut st, 3, 2, true);
    let (mg, mo) = run(&mut st, root, Size::new(7.0, 6.0));
    assert!(mg.is_empty());
    assert_eq!(mo, vec![1], "restored uniform grid must drop its own uniform-grid cache entry");

    let (root, _, _, _, _, _) = sync_scene(&mut st, 4, 2, true);
    let (mg, mo) = run(&mut st, root, Size::new(8.0, 7.0));
    assert_eq!(mg, vec![2], "sibling 256-cell grid must stay incremental after pin/solve/restore");
    assert!(mo.is_empty());
    assert!(st.last_computed_nodes() <= 3, "expected <= 3 computed nodes, got {}", st.last_computed_nodes());
    assert_eq!(st.box_layout(g_kids[2]).w, 8.0);
    assert_eq!(st.box_layout(g_kids[2]).h, 7.0);

    // 4. `compute_subtree_layout` on a descendant inside an ancestor uniform grid still overflows
    //    that ancestor grid so it cannot retain stale overflow/baseline summaries.
    let mut ast = LayoutStore::new();
    let mut sub_pane_s = grid_cell_style();
    sub_pane_s.set_size(Size::new(length(40.0), length(20.0)));
    let mut sub_leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
    sub_leaf_s.set_size(Size::new(length(10.0), length(10.0)));
    let sync_anc = |store: &mut LayoutStore, a2_hash: u64| {
        store.begin_commit();
        let lm = store.begin_children();
        let (sl, sld) = store.sync_node(50, 50, sub_leaf_s.clone(), None, false, lm, false);
        let pm = store.begin_children();
        store.push_child(sl);
        let (sp, spd) = store.sync_node(51, 51, sub_pane_s.clone(), None, false, pm, sld);
        let m1 = store.begin_children();
        let (a1, d1) = store.sync_node(52, 1, cell_s.clone(), Some(1), false, m1, false);
        let m2 = store.begin_children();
        let (a2, d2) = store.sync_node(53, 2, cell_s.clone(), Some(a2_hash), false, m2, false);
        let m3 = store.begin_children();
        let (a3, d3) = store.sync_node(54, 3, cell_s.clone(), Some(1), false, m3, false);
        let gm = store.begin_children();
        for c in [sp, a1, a2, a3] {
            store.push_child(c);
        }
        let (mut ag, _) = store.sync_node(55, 0, gs_small.clone(), None, false, gm, spd || d1 || d2 || d3);
        store.end_commit(&mut ag, |_, _| {});
        (ag, sp, a1)
    };
    let (ag, sp, a1) = sync_anc(&mut ast, 1);
    ast.compute_layout(ag, Size::MAX_CONTENT, def_leaf);
    ast.mark_dirty_and_ancestors(a1, []);
    ast.compute_subtree_layout(sp, Size::MAX_CONTENT, def_leaf);

    let (ag, _, _) = sync_anc(&mut ast, 2);
    let mut anc_measured = Vec::new();
    ast.compute_layout(ag, Size::MAX_CONTENT, |inp, ctx, s| {
        if let Some(c) = ctx {
            anc_measured.push(c);
        }
        def_leaf(inp, ctx, s)
    });
    assert_eq!(anc_measured, vec![1, 2], "ancestor uniform grid must overflow after inner subtree solve");
}

#[cfg(feature = "css-grid")]
#[test]
fn subtree_layout_partial_flatten_avoids_sibling_grid_and_invalidates_ancestor_and_nested() {
    let mut st = LayoutStore::new();
    let gs_sib = uniform_grid_256_style();
    let gs_inner = uniform_grid_style();
    let mut gs_anc = LayoutStyle::rune_base(FlexDirection::Row);
    gs_anc.set_size(Size::new(length(400.0), length(200.0)));
    gs_anc.set_grid_columns(&[(200.0, 0.0), (200.0, 0.0)]);
    gs_anc.set_grid_rows(&[(100.0, 0.0), (100.0, 0.0)]);
    let cell_s = grid_cell_style();
    let mut pane_s = LayoutStyle::rune_base(FlexDirection::Row);
    pane_s.set_size(Size::new(length(200.0), length(100.0)));
    let mut wrap_s = grid_cell_style();
    wrap_s.set_size(Size::new(length(200.0), length(100.0)));
    wrap_s.set_align_items(AlignItems::FLEX_START);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Row);
    root_s.set_size(Size::new(length(800.0), length(400.0)));
    root_s.set_align_items(AlignItems::FLEX_START);

    let sync_grid = |store: &mut LayoutStore,
                     base: u64,
                     grid_key: u64,
                     count: usize,
                     gs: &LayoutStyle,
                     dirty_idx: usize,
                     dirty_hash: u64| {
        let mut kids = Vec::with_capacity(count);
        let mut any_dirty = false;
        for i in 0..count {
            let m = store.begin_children();
            let h = if i == dirty_idx { dirty_hash } else { 1 };
            let k = base + i as u64;
            let (id, d) = store.sync_node(k, k as u32, cell_s.clone(), Some(h), false, m, false);
            any_dirty |= d;
            kids.push(id);
        }
        let gm = store.begin_children();
        for &c in &kids {
            store.push_child(c);
        }
        let (grid, gd) =
            store.sync_node(grid_key, grid_key as u32, gs.clone(), None, false, gm, any_dirty);
        (grid, kids, gd)
    };

    let sync_sub_pane = |store: &mut LayoutStore, i0_hash: u64| {
        let (inner_grid, i_kids, id) = sync_grid(store, 400, 410, 4, &gs_inner, 0, i0_hash);
        let pm = store.begin_children();
        store.push_child(inner_grid);
        let (sub_pane, pd) = store.sync_node(411, 411, pane_s.clone(), None, false, pm, id);
        (sub_pane, i_kids, pd)
    };

    let finish_scene = |store: &mut LayoutStore,
                        mut sub_pane: SlotId,
                        sub_dirty: bool,
                        solo: SlotId,
                        solo_dirty: bool,
                        sib_hash: Option<u64>,
                        a2_hash: u64| {
        let wm = store.begin_children();
        store.push_child(sub_pane);
        let (mid_wrap, wd) =
            store.sync_node(412, 412, wrap_s.clone(), None, false, wm, sub_dirty);
        let m1 = store.begin_children();
        let (mut a1, d1) = store.sync_node(421, 421, cell_s.clone(), Some(1), false, m1, false);
        let m2 = store.begin_children();
        let (a2, d2) = store.sync_node(422, 422, cell_s.clone(), Some(a2_hash), false, m2, false);
        let m3 = store.begin_children();
        let (a3, d3) = store.sync_node(423, 423, cell_s.clone(), Some(1), false, m3, false);
        let am = store.begin_children();
        for c in [mid_wrap, a1, a2, a3] {
            store.push_child(c);
        }
        let (anc_grid, ad) =
            store.sync_node(430, 430, gs_anc.clone(), None, false, am, wd || d1 || d2 || d3);
        let sib = sib_hash.map(|h| sync_grid(store, 10, 300, 256, &gs_sib, 2, h));
        let rm = store.begin_children();
        let mut root_dirty = ad || solo_dirty;
        let mut sib_kids = Vec::new();
        if let Some((sg, sk, sd)) = sib {
            store.push_child(sg);
            root_dirty |= sd;
            sib_kids = sk;
        }
        store.push_child(anc_grid);
        store.push_child(solo);
        let (mut root, _) = store.sync_node(1, 0, root_s.clone(), None, false, rm, root_dirty);
        store.end_commit(&mut root, |ni, slot| {
            if ni == 411 {
                sub_pane = slot;
            } else if ni == 421 {
                a1 = slot;
            }
        });
        (root, sub_pane, sib_kids, a1)
    };

    let run = |store: &mut LayoutStore, root: SlotId| {
        let (mut sib, mut anc, mut inner) = (Vec::new(), Vec::new(), Vec::new());
        store.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if let Some(c) = ctx {
                if (10..266).contains(&c) {
                    sib.push(c - 10);
                } else if (421..=423).contains(&c) {
                    anc.push(c - 420);
                } else if (400..404).contains(&c) {
                    inner.push(c - 400);
                }
            }
            let intrinsic = if ctx.is_some_and(|c| (10..266).contains(&c)) {
                Size::new(4.0, 4.0)
            } else {
                Size::new(10.0, 10.0)
            };
            compute_leaf_layout(inp, s, |_, _| intrinsic)
        });
        (sib, anc, inner)
    };

    // Commit 1: warm the 256-cell sibling grid, ancestor grid, and nested inner grid.
    st.begin_commit();
    let sm = st.begin_children();
    let (solo, solo_d) = st.sync_node(500, 500, cell_s.clone(), Some(1), false, sm, false);
    let (sub_pane, i_kids, sub_d) = sync_sub_pane(&mut st, 1);
    let (root, _, sib_kids, a1) = finish_scene(&mut st, sub_pane, sub_d, solo, solo_d, Some(1), 1);
    let (ms, ma, mi) = run(&mut st, root);
    assert_eq!(ms.len(), 256);
    assert_eq!(ma, vec![1, 2, 3]);
    assert_eq!(mi, vec![0, 1, 2, 3]);

    for (i, &cell) in sib_kids.iter().enumerate() {
        if i != 2 {
            st.mark_dirty_and_ancestors(cell, []);
        }
    }
    st.mark_dirty_and_ancestors(a1, []);
    st.mark_dirty_and_ancestors(i_kids[1], []);

    // Commit 2: partial flattening with `curr_children` cleared while the unvisited 256-cell
    // sibling grid and ancestor grid retain stale child offsets from commit 1.
    st.begin_commit();
    let sm = st.begin_children();
    let (solo, solo_d) = st.sync_node(500, 500, cell_s.clone(), Some(1), false, sm, false);
    st.compute_subtree_layout(solo, Size::MAX_CONTENT, def_leaf);

    let (sub_pane, _, sub_d) = sync_sub_pane(&mut st, 1);
    st.compute_subtree_layout(sub_pane, Size::MAX_CONTENT, def_leaf);

    let (root, _, _, _) = finish_scene(&mut st, sub_pane, sub_d, solo, solo_d, Some(2), 2);
    let (ms, ma, mi) = run(&mut st, root);
    assert_eq!(ms, vec![2], "sibling 256-cell grid must stay incremental");
    assert!(
        st.last_computed_nodes() <= 16,
        "expected <= 16 computed nodes, got {}",
        st.last_computed_nodes(),
    );
    assert_eq!(ma, vec![1, 2], "ancestor uniform grid must overflow across unvisited parent links");
    assert!(mi.is_empty());

    // Commit 3: dirtying one cell inside `inner_grid` confirms the nested grid also overflowed.
    st.begin_commit();
    let sm = st.begin_children();
    let (solo, solo_d) = st.sync_node(500, 500, cell_s.clone(), Some(1), false, sm, false);
    let (sub_pane, _, sub_d) = sync_sub_pane(&mut st, 2);
    let (root, _, _, _) = finish_scene(&mut st, sub_pane, sub_d, solo, solo_d, Some(2), 2);
    let (ms, ma, mi) = run(&mut st, root);
    assert!(ms.is_empty());
    assert!(ma.is_empty());
    assert_eq!(mi, vec![0, 1], "nested uniform grid inside subroot must overflow to full scan");

    // Commit 4: drop the 256-cell sibling grid to trigger slot compaction and verify remapped
    // parent links still invalidate the ancestor uniform grid.
    st.begin_commit();
    let sm = st.begin_children();
    let (solo, solo_d) = st.sync_node(500, 500, cell_s.clone(), Some(1), false, sm, false);
    let (sub_pane, _, sub_d) = sync_sub_pane(&mut st, 2);
    let (root, sub_pane, _, a1) = finish_scene(&mut st, sub_pane, sub_d, solo, solo_d, None, 3);
    assert_eq!(st.live_count(), 13);
    assert!(st.storage_stats().slot_capacity <= 64);
    let _ = run(&mut st, root);
    st.mark_dirty_and_ancestors(a1, []);
    st.compute_subtree_layout(sub_pane, Size::MAX_CONTENT, def_leaf);

    st.begin_commit();
    let sm = st.begin_children();
    let (solo, solo_d) = st.sync_node(500, 500, cell_s.clone(), Some(1), false, sm, false);
    let (sub_pane, _, sub_d) = sync_sub_pane(&mut st, 2);
    let (root, _, _, _) = finish_scene(&mut st, sub_pane, sub_d, solo, solo_d, None, 4);
    let (_, ma, _) = run(&mut st, root);
    assert_eq!(ma, vec![1, 2], "remapped parent link must still overflow ancestor uniform grid");
}
