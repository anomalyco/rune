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

fn uniform_grid_style() -> LayoutStyle {
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_size(Size::new(length(200.0), length(100.0)));
    gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
    gs.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
    gs
}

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
    //    negative finite values without colliding or evicting positive entries.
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
        cache.store(&mut ov, &mut pool, &p_pos, LayoutOutput::from_outer_size(p_pos_sz));

        let p_neg_10 = LayoutInput { parent_size: Size::new(Some(-10.0), Some(10.0)), ..p_pos };
        let p_neg_20 = LayoutInput { parent_size: Size::new(Some(-20.0), Some(10.0)), ..p_pos };
        let p_neg_h = LayoutInput { parent_size: Size::new(Some(10.0), Some(-10.0)), ..p_pos };
        assert!(cache.get(ov, &pool, &p_neg_10).is_none());
        assert!(cache.get(ov, &pool, &p_neg_h).is_none());

        cache.store(&mut ov, &mut pool, &p_neg_10, LayoutOutput::from_outer_size(Size::new(99.0, 1.0)));
        cache.store(&mut ov, &mut pool, &p_neg_20, LayoutOutput::from_outer_size(Size::new(88.0, 1.0)));
        assert!(cache.get(ov, &pool, &p_neg_10).is_none());
        assert!(cache.get(ov, &pool, &p_neg_20).is_none());
        assert_eq!(cache.get(ov, &pool, &p_pos).expect("positive entry preserved").size, p_pos_sz);
    }

    // 4. `Some(NaN)` first baseline bypasses PerformLayout caching for cold-vs-warm parity.
    let _ = cache.clear(&mut ov, &mut pool);
    let fin = base_input(RunMode::PerformLayout);
    let cold_ok = LayoutOutput::from_sizes_and_baselines(
        Size::new(30.0, 15.0),
        Rect { left: -2.0, top: 0.0, right: 30.0, bottom: 15.0 },
        Baselines::from_first(Some(12.0)),
    );
    cache.store(&mut ov, &mut pool, &fin, cold_ok);
    assert_eq!(pool.live_count(), 1);

    let nan_out = LayoutOutput::from_sizes_and_baselines(
        Size::new(30.0, 15.0),
        Rect::ZERO,
        Baselines::from_first(Some(f32::from_bits(0xFFC0_0007))),
    );
    let other_mode = LayoutInput { sizing_mode: SizingMode::InherentSize, ..fin };
    cache.store(&mut ov, &mut pool, &other_mode, nan_out.clone());
    assert!(cache.get(ov, &pool, &other_mode).is_none());
    assert_eq!(cache.get(ov, &pool, &fin).expect("other mode kept").baselines.first, Some(12.0));

    cache.store(&mut ov, &mut pool, &fin, nan_out);
    assert!(cache.get(ov, &pool, &fin).is_none());
    assert!(cache.is_empty());
    assert_eq!(pool.live_count(), 0);
}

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
    let (leaf2, leaf_dirty) = st.sync_node(1, 1, wider, None, false, lm, false);
    assert_eq!(leaf2, leaf);
    assert!(leaf_dirty);
    let rm = st.begin_children();
    st.push_child(leaf2);
    let (mut root2, root_dirty) = st.sync_node(2, 0, root_s, None, false, rm, leaf_dirty);
    assert_eq!(root2, root);
    assert!(root_dirty);
    st.end_commit(&mut root2, |_, _| {});

    st.compute_layout(root2, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.box_layout(leaf2).w, 95.0);
    assert_eq!(st.box_layout(root2).w, 95.0);

    // Uniform grid: pre-mutating cell 2 without ancestors marks only cell 2 dirty on next commit,
    // while cell 1 (empty cache due to `Some(NaN)` first baseline, `was_mutated == false`) stays clean.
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
    gst.compute_layout(grid, Size::MAX_CONTENT, |inp, ctx, s| {
        let mut out = compute_leaf_layout(inp, s, |_, _| Size::new(20.0, 10.0));
        if ctx == Some(2) {
            out.baselines = Baselines::from_first(Some(f32::NAN));
        }
        out
    });
    assert_eq!(gst.box_layout(kids[2]).w, 20.0);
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
        let mut out = compute_leaf_layout(inp, s, |_, _| Size::new(20.0, 10.0));
        if let Some(c) = ctx {
            measured.push(c - 1);
            if c == 2 {
                out.baselines = Baselines::from_first(Some(f32::NAN));
            }
        }
        out
    });
    assert_eq!(measured, vec![2]);
    assert_eq!(gst.box_layout(kids2[2]).w, 70.0);
    assert_eq!(gst.box_layout(kids2[2]).h, 30.0);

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

#[test]
fn unrelated_hidden_subtree_and_subtree_style_restore_preserve_sibling_uniform_grid_incremental_fast_path() {
    let mut st = LayoutStore::new();
    let gs = uniform_grid_style();
    let cell_s = grid_cell_style();
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Row);
    root_s.set_size(Size::new(length(800.0), length(200.0)));
    root_s.set_align_items(AlignItems::FLEX_START);

    let sync_scene = |store: &mut LayoutStore, c2_hash: u64, panel_hidden: bool| {
        store.begin_commit();

        let build_grid = |store: &mut LayoutStore, base_key: u64, base_ctx: u32, grid_key: u64, hash_2: u64| {
            let mut kids = Vec::with_capacity(4);
            let mut any_dirty = false;
            for i in 0..4usize {
                let m = store.begin_children();
                let h = if i == 2 { hash_2 } else { 1 };
                let (id, d) = store.sync_node(
                    base_key + i as u64,
                    base_ctx + i as u32,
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

        let (grid, g_kids, gd) = build_grid(store, 10, 10, 100, c2_hash);
        let (other_grid, o_kids, od) = build_grid(store, 20, 20, 200, 1);
        let (hidden_grid, _h_kids, hd) = build_grid(store, 30, 30, 300, 1);

        let pm = store.begin_children();
        store.push_child(hidden_grid);
        let mut panel_s = LayoutStyle::rune_base(FlexDirection::Row);
        panel_s.set_size(Size::new(length(200.0), length(100.0)));
        if panel_hidden {
            panel_s.set_hidden(true);
        }
        let (panel, pd) = store.sync_node(400, 400, panel_s, None, false, pm, hd);

        let rm = store.begin_children();
        store.push_child(grid);
        store.push_child(other_grid);
        store.push_child(panel);
        let (mut root, _) = store.sync_node(1, 0, root_s.clone(), None, false, rm, gd || od || pd);
        store.end_commit(&mut root, |_, _| {});
        (root, grid, g_kids, other_grid, o_kids, hidden_grid)
    };

    let run = |store: &mut LayoutStore, root: SlotId, c2_size: Size<f32>| {
        let mut measured_grid = Vec::new();
        let mut measured_other = Vec::new();
        store.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            let intrinsic = if ctx == Some(12) { c2_size } else { Size::new(20.0, 10.0) };
            let mut out = compute_leaf_layout(inp, s, |_, _| intrinsic);
            if let Some(c) = ctx {
                // Cell 1 of each grid uses a `Some(NaN)` first baseline so its `CompactCache` stays
                // empty: a full uniform scan re-measures cell 1, while the incremental path skips it.
                if (10..14).contains(&c) {
                    measured_grid.push(c - 10);
                    if c == 11 {
                        out.baselines = Baselines::from_first(Some(f32::NAN));
                    }
                } else if (20..24).contains(&c) {
                    measured_other.push(c - 20);
                    if c == 21 {
                        out.baselines = Baselines::from_first(Some(f32::NAN));
                    }
                }
            }
            out
        });
        (measured_grid, measured_other)
    };

    let (root, _, g_kids, other_grid, _, hidden_grid) = sync_scene(&mut st, 1, false);
    let (mg, mo) = run(&mut st, root, Size::new(20.0, 10.0));
    assert_eq!(mg, vec![0, 1, 2, 3]);
    assert_eq!(mo, vec![0, 1, 2, 3]);

    // Hiding an unrelated sibling subtree (containing its own uniform grid) must clear only that
    // subtree and leave `grid`'s uniform-grid cache intact.
    let (root, _, _, _, _, _) = sync_scene(&mut st, 1, true);
    let (mg, mo) = run(&mut st, root, Size::new(20.0, 10.0));
    assert!(mg.is_empty());
    assert!(mo.is_empty());
    assert_eq!(st.box_layout(hidden_grid), BoxLayout::ZERO);

    let (root, _, _, _, _, _) = sync_scene(&mut st, 2, true);
    let (mg, mo) = run(&mut st, root, Size::new(30.0, 12.0));
    assert_eq!(mg, vec![2], "sibling uniform grid must stay incremental after unrelated hide");
    assert!(mo.is_empty());
    assert_eq!(st.box_layout(g_kids[2]).w, 30.0);
    assert_eq!(st.box_layout(g_kids[2]).h, 12.0);

    // Restoring style after a subtree layout on `other_grid` must drop `other_grid`'s uniform-grid
    // cache entry (re-measuring its uncached cell 1) without evicting sibling `grid`.
    st.restore_style_after_subtree(other_grid, gs.clone());
    let (root, _, _, _, _, _) = sync_scene(&mut st, 3, true);
    let (mg, mo) = run(&mut st, root, Size::new(40.0, 14.0));
    assert_eq!(mg, vec![2], "sibling uniform grid must stay incremental after restore_style_after_subtree");
    assert_eq!(mo, vec![1], "restored uniform grid must drop its own uniform-grid cache entry");
    assert_eq!(st.box_layout(g_kids[2]).w, 40.0);
    assert_eq!(st.box_layout(g_kids[2]).h, 14.0);
}
