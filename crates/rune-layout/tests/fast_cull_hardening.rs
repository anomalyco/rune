//! Regression tests for scroll-cull subtree cache scoping, pinned-row normalization, sizing and
//! overflow parity, and fail-closed non-finite bailouts in `cull`, `fast_row`, and `fast_col`.

use rune_layout::prelude::*;
use rune_layout::{ScrollCullResult, ScrollCullTarget, compute_leaf_layout};

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() <= 1e-2, "expected {b}, got {a} (diff {})", (a - b).abs());
}

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn fixed_style(w: f32, h: f32) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_size(Size::new(length(w), length(h)));
    s
}

fn add_node(
    st: &mut LayoutStore,
    key: u64,
    idx: u32,
    s: LayoutStyle,
    meas: Option<u64>,
    kids: &[SlotId],
) -> SlotId {
    let m = st.begin_children();
    for &k in kids {
        st.push_child(k);
    }
    st.sync_node(key, idx, s, meas, false, m, false).0
}

fn assert_cull_result_finite(r: ScrollCullResult) {
    assert!(
        r.viewport_h.is_finite()
            && r.list_top.is_finite()
            && r.content_h.is_finite()
            && r.scroll_y.is_finite()
            && r.mat_y0.is_finite()
            && r.mat_y1.is_finite(),
        "expected finite ScrollCullResult, got {r:?}",
    );
}

fn build_scroll_list(
    count: u32,
    row_w: f32,
    row_h: f32,
    list_style: LayoutStyle,
    mut row_mut: impl FnMut(u32, &mut LayoutStyle),
) -> (LayoutStore, SlotId, Vec<SlotId>) {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut rows = Vec::with_capacity(count as usize);
    for i in 0..count {
        let mut rs = fixed_style(row_w, row_h);
        row_mut(i, &mut rs);
        rows.push(add_node(&mut st, 100 + i as u64, 1 + i, rs, None, &[]));
    }
    let list = add_node(&mut st, 1, 0, list_style, None, &rows);
    st.finish_flatten();
    (st, list, rows)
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
fn uniform_row_grid_style() -> LayoutStyle {
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_size(Size::new(length(200.0), length(20.0)));
    gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
    gs.set_grid_rows(&[(10.0, 0.0), (10.0, 0.0)]);
    gs
}

#[cfg(feature = "css-grid")]
fn grid_cell_style() -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_align_self(Some(AlignSelf::START));
    s.set_justify_self(Some(JustifySelf::START));
    s
}

#[cfg(feature = "css-grid")]
fn sync_uniform_grid(
    store: &mut LayoutStore,
    base_key: u64,
    grid_key: u64,
    count: usize,
    gs: &LayoutStyle,
    cell_s: &LayoutStyle,
    dirty_idx: usize,
    dirty_hash: u64,
) -> (SlotId, Vec<SlotId>, bool) {
    let mut kids = Vec::with_capacity(count);
    let mut any_dirty = false;
    for i in 0..count {
        let m = store.begin_children();
        let h = if i == dirty_idx { dirty_hash } else { 1 };
        let k = base_key + i as u64;
        let (id, d) = store.sync_node(k, k as u32, cell_s.clone(), Some(h), false, m, false);
        any_dirty |= d;
        kids.push(id);
    }
    let gm = store.begin_children();
    for &c in &kids {
        store.push_child(c);
    }
    let (grid, gd) = store.sync_node(grid_key, grid_key as u32, gs.clone(), None, false, gm, any_dirty);
    (grid, kids, gd)
}

#[cfg(feature = "css-grid")]
#[test]
fn culled_row_cache_clear_scopes_uniform_grid_overflow() {
    let mut st = LayoutStore::new();
    let gs_sib = uniform_grid_256_style();
    let gs_row = uniform_row_grid_style();
    let cell_s = grid_cell_style();
    let row_s = fixed_style(200.0, 20.0);
    let leaf_s = fixed_style(40.0, 10.0);
    let mut list_s = fixed_style(200.0, 100.0);
    list_s.set_flex_direction(FlexDirection::Column);
    list_s.set_overflow(Overflow::Visible, Overflow::Scroll);
    let mut root_s = fixed_style(800.0, 400.0);
    root_s.set_align_items(AlignItems::FLEX_START);

    let sync_scene = |store: &mut LayoutStore, sib_c2: u64, inner_c0: u64, direct_c0: u64, row0_tag: u64| {
        store.begin_commit();
        let (sib_grid, sib_kids, sib_d) =
            sync_uniform_grid(store, 100, 2, 256, &gs_sib, &cell_s, 2, sib_c2);
        let (inner_grid, inner_kids, inner_d) =
            sync_uniform_grid(store, 2010, 2001, 4, &gs_row, &cell_s, 0, inner_c0);

        let mut rows = Vec::with_capacity(70);
        let mut direct_kids = Vec::new();
        let mut list_dirty = false;
        for i in 0..70u32 {
            let k = 1000 + i as u64;
            if i == 0 {
                let lm = store.begin_children();
                let (leaf, ld) = store.sync_node(2000, 2000, leaf_s.clone(), Some(row0_tag), false, lm, false);
                let rm = store.begin_children();
                store.push_child(leaf);
                let (row, rd) = store.sync_node(k, k as u32, row_s.clone(), None, false, rm, ld);
                list_dirty |= rd;
                rows.push(row);
            } else if i == 60 {
                let rm = store.begin_children();
                store.push_child(inner_grid);
                let (row, rd) = store.sync_node(k, k as u32, row_s.clone(), None, false, rm, inner_d);
                list_dirty |= rd;
                rows.push(row);
            } else if i == 61 {
                let (direct_grid, dk, dd) =
                    sync_uniform_grid(store, 2020, k, 4, &gs_row, &cell_s, 0, direct_c0);
                direct_kids = dk;
                list_dirty |= dd;
                rows.push(direct_grid);
            } else {
                let rm = store.begin_children();
                let (row, rd) = store.sync_node(k, k as u32, row_s.clone(), None, false, rm, false);
                list_dirty |= rd;
                rows.push(row);
            }
        }
        let lm = store.begin_children();
        for &r in &rows {
            store.push_child(r);
        }
        let (list, ld) = store.sync_node(3, 3, list_s.clone(), None, false, lm, list_dirty);

        let rm = store.begin_children();
        store.push_child(sib_grid);
        store.push_child(list);
        let (mut root, _) = store.sync_node(1, 0, root_s.clone(), None, false, rm, sib_d || ld);
        store.end_commit(&mut root, |_, _| {});
        (root, list, rows, sib_kids, inner_kids, direct_kids)
    };

    let run = |store: &mut LayoutStore, root: SlotId, sib_c2_sz: Size<f32>| {
        let mut measured_sib = Vec::new();
        let mut measured_inner = Vec::new();
        let mut measured_direct = Vec::new();
        store.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            let intrinsic = match ctx {
                Some(102) => sib_c2_sz,
                Some(c) if (100..356).contains(&c) => Size::new(4.0, 4.0),
                Some(c) if (2010..2014).contains(&c) || (2020..2024).contains(&c) => Size::new(10.0, 5.0),
                _ => Size::ZERO,
            };
            if let Some(c) = ctx {
                if (100..356).contains(&c) {
                    measured_sib.push(c - 100);
                } else if (2010..2014).contains(&c) {
                    measured_inner.push(c - 2010);
                } else if (2020..2024).contains(&c) {
                    measured_direct.push(c - 2020);
                }
            }
            compute_leaf_layout(inp, s, |_, _| intrinsic)
        });
        (measured_sib, measured_inner, measured_direct)
    };

    // Frame 1: warm full layout populates all three uniform grid caches.
    let (root, _list, rows, sib_kids, inner_kids, direct_kids) = sync_scene(&mut st, 1, 1, 1, 1);
    let (ms, mi, md) = run(&mut st, root, Size::new(4.0, 4.0));
    assert_eq!(ms.len(), 256);
    assert_eq!(mi, vec![0, 1, 2, 3]);
    assert_eq!(md, vec![0, 1, 2, 3]);
    assert!(st.has_cached_layout(rows[60]));
    assert!(st.has_cached_layout(rows[61]));

    // Clear selected clean cells' own caches without marking their parent uniform grids dirty so
    // any fallback from incremental to full-grid scan surfaces immediately in the measure log.
    for (i, &cell) in sib_kids.iter().enumerate() {
        if i != 2 {
            st.mark_dirty_and_ancestors(cell, []);
        }
    }
    st.mark_dirty_and_ancestors(inner_kids[1], []);
    st.mark_dirty_and_ancestors(direct_kids[1], []);

    // Frame 2: dirty only row 0 and run a culled pass on `list` (culling rows 60 and 61).
    let (root, list, rows, _, _, _) = sync_scene(&mut st, 1, 1, 1, 2);
    st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, list, 0.0, 0.0, false, vec![])]);
    let (ms, mi, md) = run(&mut st, root, Size::new(4.0, 4.0));
    let res = st.scroll_cull_targets()[0].result.expect("cull pass must run");
    assert!(res.culled_count >= 50, "expected >=50 culled, got {}", res.culled_count);
    assert!(ms.is_empty());
    assert!(mi.is_empty());
    assert!(md.is_empty());
    assert!(!st.has_cached_layout(rows[60]));
    assert!(!st.has_cached_layout(rows[61]));

    // Frame 3a: dirtying cell 2 of the unrelated 256-cell sibling grid stays incremental.
    let (root, _, _, sib_kids, _, _) = sync_scene(&mut st, 2, 1, 1, 2);
    let (ms, mi, md) = run(&mut st, root, Size::new(6.0, 5.0));
    assert_eq!(ms, vec![2], "sibling uniform grid must stay incremental after culling");
    assert!(mi.is_empty());
    assert!(md.is_empty());
    assert!(st.last_computed_nodes() <= 3, "expected <=3 computed nodes, got {}", st.last_computed_nodes());
    approx(st.box_layout(sib_kids[2]).w, 6.0);
    approx(st.box_layout(sib_kids[2]).h, 5.0);

    // Frame 3b: un-culling and dirtying cell 0 of both culled uniform grids overflows both to full scans.
    st.clear_scroll_cull_targets();
    let (root, _, _, _, _, _) = sync_scene(&mut st, 2, 2, 2, 2);
    let (ms, mi, md) = run(&mut st, root, Size::new(6.0, 5.0));
    assert!(ms.is_empty());
    assert_eq!(mi, vec![0, 1], "descendant uniform grid inside culled row must overflow");
    assert_eq!(md, vec![0, 1], "culled row uniform grid itself must overflow");
}

#[test]
fn scroll_cull_sorts_and_deduplicates_pinned_children() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut rows = Vec::with_capacity(100);
    for i in 0..100u32 {
        let leaf = add_node(&mut st, 1000 + i as u64, 1000 + i, fixed_style(80.0, 10.0), Some(1), &[]);
        rows.push(add_node(&mut st, 100 + i as u64, 1 + i, fixed_style(200.0, 20.0), None, &[leaf]));
    }
    let mut ls = fixed_style(200.0, 100.0);
    ls.set_flex_direction(FlexDirection::Column);
    ls.set_overflow(Overflow::Visible, Overflow::Scroll);
    let list = add_node(&mut st, 1, 0, ls, None, &rows);
    st.finish_flatten();

    // Unsorted with duplicates and length >= 15 to exercise multi-gap shell sort and dedup.
    let raw_pins = vec![95, 42, 88, 70, 42, 61, 95, 55, 79, 64, 51, 90, 73, 48, 83, 66, 58, 70];
    let expected_pins = vec![42, 48, 51, 55, 58, 61, 64, 66, 70, 73, 79, 83, 88, 90, 95];
    let mut target = ScrollCullTarget::new(list, list, 0.0, 0.0, false, raw_pins);
    assert_eq!(target.pinned_children, expected_pins);

    st.set_scroll_cull_targets(vec![target.clone()]);
    let mut measured = Vec::new();
    st.compute_layout(list, Size::MAX_CONTENT, |inp, ctx, s| {
        if let Some(c) = ctx
            && c >= 1000
        {
            measured.push((c - 1000) as u32);
        }
        compute_leaf_layout(inp, s, |_, _| Size::new(80.0, 10.0))
    });
    let res = st.scroll_cull_targets()[0].result.expect("cull result recorded");
    assert_eq!(res.culled_count, 100 - 11 - expected_pins.len() as u32);
    for &p in &expected_pins {
        assert!(measured.contains(&p), "pinned row {p} must be materialized");
    }
    assert!(!measured.contains(&43));
    assert!(!measured.contains(&99));

    // Direct mutation of public `pinned_children` is normalized again by `set_scroll_cull_targets`.
    target.pinned_children = vec![99, 50, 99, 30, 50];
    st.set_scroll_cull_targets(vec![target]);
    assert_eq!(st.scroll_cull_targets()[0].pinned_children, vec![30, 50, 99]);
    st.mark_dirty_and_ancestors(list, []);
    measured.clear();
    st.compute_layout(list, Size::MAX_CONTENT, |inp, ctx, s| {
        if let Some(c) = ctx
            && c >= 1000
        {
            measured.push((c - 1000) as u32);
        }
        compute_leaf_layout(inp, s, |_, _| Size::new(80.0, 10.0))
    });
    let res2 = st.scroll_cull_targets()[0].result.expect("second cull result recorded");
    assert_eq!(res2.culled_count, 100 - 11 - 3);
    assert!(measured.contains(&30));
    assert!(measured.contains(&50));
    assert!(measured.contains(&99));

    // Edge cases: empty, single element, and already-sorted with duplicates.
    assert_eq!(ScrollCullTarget::new(list, list, 0.0, 0.0, false, vec![]).pinned_children, vec![]);
    assert_eq!(ScrollCullTarget::new(list, list, 0.0, 0.0, false, vec![7]).pinned_children, vec![7]);
    assert_eq!(
        ScrollCullTarget::new(list, list, 0.0, 0.0, false, vec![12, 12, 34, 34]).pinned_children,
        vec![12, 34],
    );
}

#[test]
fn scroll_cull_matches_fast_col_sizing_and_overflow_contribution() {
    // (a) Zero-size and fully-negative-side culled rows match `compute_scrollable_overflow_contribution`.
    let make_ov = || {
        let mut ls = fixed_style(200.0, 100.0);
        ls.set_flex_direction(FlexDirection::Column);
        ls.set_overflow(Overflow::Visible, Overflow::Scroll);
        ls.set_align_items(AlignItems::FLEX_START);
        ls.set_padding_all(4.0);
        build_scroll_list(67, 120.0, 20.0, ls, |i, rs| {
            if i == 64 {
                rs.set_width(length(0.0));
                rs.set_margin_left(500.0);
            } else if i == 65 {
                rs.set_height(length(0.0));
                rs.set_margin_top(400.0);
            } else if i == 66 {
                rs.set_width(length(50.0));
                rs.set_margin_left(-200.0);
            }
        })
    };
    let (mut culled, c_list, _) = make_ov();
    let (mut plain, p_list, _) = make_ov();
    culled.set_scroll_cull_targets(vec![ScrollCullTarget::new(c_list, c_list, 0.0, 0.0, false, vec![])]);
    culled.compute_layout(c_list, Size::MAX_CONTENT, def_leaf);
    plain.compute_layout(p_list, Size::MAX_CONTENT, def_leaf);
    let cres = culled.scroll_cull_targets()[0].result.expect("overflow cull pass must run");
    assert!(cres.culled_count >= 50);
    assert_eq!(culled.content_size(c_list).width.to_bits(), plain.content_size(p_list).width.to_bits());
    assert_eq!(culled.content_size(c_list).height.to_bits(), plain.content_size(p_list).height.to_bits());
    approx(culled.content_size(c_list).width, 128.0);
    approx(culled.content_size(c_list).height, 1288.0);

    // (b) Non-finite / overflowing `scroll_y` and `overscan_viewports` yield finite `ScrollCullResult`.
    let mut base_ls = fixed_style(200.0, 100.0);
    base_ls.set_flex_direction(FlexDirection::Column);
    base_ls.set_overflow(Overflow::Visible, Overflow::Scroll);
    for (sy, ov, pin_bottom, exp_sy, exp_y0, exp_y1) in [
        (f32::NAN, f32::NAN, false, 0.0, 0.0, 200.0),
        (f32::INFINITY, f32::INFINITY, false, 0.0, 0.0, 200.0),
        (f32::NEG_INFINITY, f32::NEG_INFINITY, false, 0.0, 0.0, 200.0),
        (1.0e38, 1.0e38, false, 1.0e38, 0.0, f32::MAX),
        (f32::MAX, 0.0, false, f32::MAX, f32::MAX, f32::MAX),
        (f32::NAN, f32::INFINITY, true, 1300.0, 1200.0, 1500.0),
    ] {
        let (mut st, list, _) = build_scroll_list(70, 200.0, 20.0, base_ls.clone(), |_, _| {});
        st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, list, sy, ov, pin_bottom, vec![])]);
        st.compute_layout(list, Size::MAX_CONTENT, def_leaf);
        let r = st.scroll_cull_targets()[0].result.expect("sanitized cull target must run");
        assert_cull_result_finite(r);
        assert_eq!(r.scroll_y.to_bits(), exp_sy.to_bits(), "sy={sy} ov={ov} pin={pin_bottom}");
        assert_eq!(r.mat_y0.to_bits(), exp_y0.to_bits(), "sy={sy} ov={ov} pin={pin_bottom}");
        assert_eq!(r.mat_y1.to_bits(), exp_y1.to_bits(), "sy={sy} ov={ov} pin={pin_bottom}");
    }

    // (c) `known_dimensions` strictly smaller than `inset_sum` bails out on width and height.
    //     `set_order(1)` keeps the parent on the general Flexbox solver (instead of `fast_row`,
    //     which floors stretched cross height at `cpb_cross`) so the list receives exactly `20.0`.
    for (dir, vp_w, vp_h, lw, lh) in [
        (FlexDirection::Column, 20.0, 100.0, auto(), auto()),
        (FlexDirection::Row, 200.0, 20.0, length(200.0), auto()),
    ] {
        for (pad, expect_bail) in [(5.0, false), (15.0, true)] {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let mut rows = Vec::with_capacity(70);
            for i in 0..70u32 {
                rows.push(add_node(&mut st, 100 + i as u64, 10 + i, fixed_style(10.0, 20.0), None, &[]));
            }
            let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
            ls.set_width(lw);
            ls.set_height(lh);
            ls.set_padding_all(pad);
            ls.set_order(1);
            let list = add_node(&mut st, 2, 1, ls, None, &rows);
            let mut vps = fixed_style(vp_w, vp_h);
            vps.set_flex_direction(dir);
            vps.set_overflow(Overflow::Visible, Overflow::Scroll);
            let vp = add_node(&mut st, 1, 0, vps, None, &[list]);
            st.finish_flatten();
            st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, vp, 0.0, 0.0, false, vec![])]);
            st.compute_layout(vp, Size::MAX_CONTENT, def_leaf);
            assert_eq!(
                st.scroll_cull_targets()[0].result.is_none(),
                expect_bail,
                "dir={dir:?} pad={pad}",
            );
        }
    }

    // (d) Auto-height culled list ignores `min_height` under `ContentSize` (basis = 1400, not 2000),
    //     while applying `min_height` under `InherentSize` when laid out as root.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut rows = Vec::with_capacity(70);
    for i in 0..70u32 {
        rows.push(add_node(&mut st, 100 + i as u64, 10 + i, fixed_style(200.0, 20.0), None, &[]));
    }
    let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
    ls.set_width(length(200.0));
    ls.set_min_height(length(2000.0));
    ls.set_flex_grow(1.0);
    let list = add_node(&mut st, 2, 1, ls, None, &rows);
    let mut sib_s = fixed_style(200.0, 1000.0);
    sib_s.set_flex_grow(1.0);
    let sib = add_node(&mut st, 3, 2, sib_s, None, &[]);
    let mut vps = fixed_style(200.0, 5000.0);
    vps.set_flex_direction(FlexDirection::Column);
    vps.set_overflow(Overflow::Visible, Overflow::Scroll);
    let vp = add_node(&mut st, 1, 0, vps, None, &[list, sib]);
    st.finish_flatten();
    st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, vp, 0.0, 0.0, false, vec![])]);
    st.compute_layout(vp, Size::MAX_CONTENT, def_leaf);
    assert!(st.scroll_cull_targets()[0].result.is_some());
    approx(st.box_layout(list).h, 2700.0);
    approx(st.box_layout(sib).h, 2300.0);

    let mut inh_ls = LayoutStyle::rune_base(FlexDirection::Column);
    inh_ls.set_width(length(200.0));
    inh_ls.set_min_height(length(2000.0));
    inh_ls.set_overflow(Overflow::Visible, Overflow::Scroll);
    let (mut inh_st, inh_list, _) = build_scroll_list(70, 200.0, 20.0, inh_ls, |_, _| {});
    inh_st.set_scroll_cull_targets(vec![ScrollCullTarget::new(inh_list, inh_list, 0.0, 0.0, false, vec![])]);
    inh_st.compute_layout(inh_list, Size::MAX_CONTENT, def_leaf);
    let ir = inh_st.scroll_cull_targets()[0].result.expect("inherent auto-height cull must run");
    approx(inh_st.box_layout(inh_list).h, 2000.0);
    approx(ir.viewport_h, 2000.0);
}

#[test]
fn fast_row_and_fast_col_ignore_min_max_under_content_size_and_keep_inherent() {
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        let is_row = dir == FlexDirection::Row;
        let main_len = |b: BoxLayout| if is_row { b.w } else { b.h };
        let set_main = |s: &mut LayoutStyle, v: Dimension| {
            if is_row { s.set_width(v); } else { s.set_height(v); }
        };
        let set_cross = |s: &mut LayoutStyle, v: Dimension| {
            if is_row { s.set_height(v); } else { s.set_width(v); }
        };
        let set_min_main = |s: &mut LayoutStyle, v: LengthPercentageAuto| {
            if is_row { s.set_min_width(v); } else { s.set_min_height(v); }
        };
        let set_max_main = |s: &mut LayoutStyle, v: LengthPercentageAuto| {
            if is_row { s.set_max_width(v); } else { s.set_max_height(v); }
        };

        // ContentSize ignores `min_*`: flex basis is 40 (not 200), so 360 free splits 180/180 -> 220/280.
        let mut st = LayoutStore::new();
        st.begin_commit();
        let leaf = add_node(
            &mut st,
            4,
            3,
            if is_row { fixed_style(40.0, 20.0) } else { fixed_style(20.0, 40.0) },
            None,
            &[],
        );
        let mut inner_s = LayoutStyle::rune_base(dir);
        set_cross(&mut inner_s, length(20.0));
        set_min_main(&mut inner_s, length(200.0));
        inner_s.set_flex_grow(1.0);
        let inner = add_node(&mut st, 2, 1, inner_s, None, &[leaf]);
        let mut sib_s = LayoutStyle::rune_base(dir);
        set_main(&mut sib_s, length(100.0));
        set_cross(&mut sib_s, length(20.0));
        sib_s.set_flex_grow(1.0);
        let sib = add_node(&mut st, 3, 2, sib_s, None, &[]);
        let mut root_s = LayoutStyle::rune_base(dir);
        set_main(&mut root_s, length(500.0));
        set_cross(&mut root_s, length(20.0));
        let root = add_node(&mut st, 1, 0, root_s, None, &[inner, sib]);
        st.finish_flatten();
        st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
        approx(main_len(st.box_layout(inner)), 220.0);
        approx(main_len(st.box_layout(sib)), 280.0);

        // ContentSize ignores `max_*`: flex basis is 200 (not 80), so equal shrink in 100 yields 50/50.
        let mut st_sh = LayoutStore::new();
        st_sh.begin_commit();
        let leaf_sh = add_node(
            &mut st_sh,
            4,
            3,
            if is_row { fixed_style(200.0, 20.0) } else { fixed_style(20.0, 200.0) },
            None,
            &[],
        );
        let mut in_sh = LayoutStyle::rune_base(dir);
        set_cross(&mut in_sh, length(20.0));
        set_min_main(&mut in_sh, length(0.0));
        set_max_main(&mut in_sh, length(80.0));
        in_sh.set_flex_shrink(1.0);
        let inner_sh = add_node(&mut st_sh, 2, 1, in_sh, None, &[leaf_sh]);
        let mut sib_sh = LayoutStyle::rune_base(dir);
        set_main(&mut sib_sh, length(200.0));
        set_cross(&mut sib_sh, length(20.0));
        set_min_main(&mut sib_sh, length(0.0));
        sib_sh.set_flex_shrink(1.0);
        let sibling_sh = add_node(&mut st_sh, 3, 2, sib_sh, None, &[]);
        let mut root_sh = LayoutStyle::rune_base(dir);
        set_main(&mut root_sh, length(100.0));
        set_cross(&mut root_sh, length(20.0));
        let r_sh = add_node(&mut st_sh, 1, 0, root_sh, None, &[inner_sh, sibling_sh]);
        st_sh.finish_flatten();
        st_sh.compute_layout(r_sh, Size::MAX_CONTENT, def_leaf);
        approx(main_len(st_sh.box_layout(inner_sh)), 50.0);
        approx(main_len(st_sh.box_layout(sibling_sh)), 50.0);

        // InherentSize still honors `min_*` and `max_*` on standalone auto-main containers.
        for (mn, mx, expected) in [(Some(200.0), None, 200.0), (None, Some(25.0), 25.0)] {
            let mut ist = LayoutStore::new();
            ist.begin_commit();
            let c = add_node(
                &mut ist,
                2,
                1,
                if is_row { fixed_style(40.0, 20.0) } else { fixed_style(20.0, 40.0) },
                None,
                &[],
            );
            let mut rs = LayoutStyle::rune_base(dir);
            set_cross(&mut rs, length(20.0));
            if let Some(v) = mn { set_min_main(&mut rs, length(v)); }
            if let Some(v) = mx { set_max_main(&mut rs, length(v)); }
            let r = add_node(&mut ist, 1, 0, rs, None, &[c]);
            ist.finish_flatten();
            ist.compute_layout(r, Size::MAX_CONTENT, def_leaf);
            approx(main_len(ist.box_layout(r)), expected);
        }
    }
}

#[test]
fn non_finite_and_negative_insets_bail_out_of_cull_fast_row_and_fast_col() {
    // (a) `try_enter_culled_column` and `resolve_child_fixed` fail closed (`result.is_none()`).
    let base_cull = || {
        let mut ls = fixed_style(200.0, 100.0);
        ls.set_flex_direction(FlexDirection::Column);
        ls.set_overflow(Overflow::Visible, Overflow::Scroll);
        ls
    };
    let cull_cases: &[(&str, fn(&mut LayoutStyle, &mut LayoutStyle))] = &[
        ("neg pad", |l, _| l.set_pad_left(-1.0)),
        ("nan pad", |l, _| l.set_pad_top(f32::NAN)),
        ("inf pad", |l, _| l.set_pad_right(f32::INFINITY)),
        ("neg border", |l, _| l.set_border([0.0, 0.0, -2.0, 0.0])),
        ("nan border", |l, _| l.set_border([f32::NAN, 0.0, 0.0, 0.0])),
        ("inf border", |l, _| l.set_border([f32::INFINITY, 0.0, 0.0, 0.0])),
        ("nan list margin_top", |l, _| l.set_margin_top(f32::NAN)),
        ("inf list margin_top", |l, _| l.set_margin_top(f32::INFINITY)),
        ("nan min_width", |l, _| l.set_min_width(length(f32::NAN))),
        ("inf max_width", |l, _| l.set_max_width(length(f32::INFINITY))),
        ("neg_inf min_height", |l, _| l.set_min_height(length(f32::NEG_INFINITY))),
        ("nan max_height", |l, _| l.set_max_height(length(f32::NAN))),
        ("child nan margin", |_, c| c.set_margin_left(f32::NAN)),
        ("child inf margin", |_, c| c.set_margin_top(f32::INFINITY)),
        ("child nan min_width", |_, c| c.set_min_width(length(f32::NAN))),
        ("child inf max_width", |_, c| c.set_max_width(length(f32::INFINITY))),
    ];
    for &(label, mutate) in cull_cases {
        let mut ls = base_cull();
        let mut dummy = fixed_style(200.0, 20.0);
        mutate(&mut ls, &mut dummy);
        let (mut st, list, _) = build_scroll_list(70, 200.0, 20.0, ls, |i, rs| {
            if i == 5 {
                let mut dl = base_cull();
                mutate(&mut dl, rs);
            }
        });
        st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, list, 0.0, 0.0, false, vec![])]);
        st.compute_layout(list, Size::MAX_CONTENT, def_leaf);
        assert!(st.scroll_cull_targets()[0].result.is_none(), "cull must bail out for {label}");
    }

    // Nested viewport with non-finite `pad_top` -> non-finite `list_top` bails out.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let rows: Vec<_> = (0..70u32)
        .map(|i| add_node(&mut st, 100 + i as u64, 10 + i, fixed_style(100.0, 20.0), None, &[]))
        .collect();
    let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
    ls.set_width(length(100.0));
    let list = add_node(&mut st, 2, 1, ls, None, &rows);
    let mut vps = fixed_style(140.0, 100.0);
    vps.set_flex_direction(FlexDirection::Column);
    vps.set_pad_top(f32::NAN);
    vps.set_overflow(Overflow::Visible, Overflow::Scroll);
    let vp = add_node(&mut st, 1, 0, vps, None, &[list]);
    st.finish_flatten();
    st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, vp, 0.0, 0.0, false, vec![])]);
    st.compute_layout(vp, Size::MAX_CONTENT, def_leaf);
    assert!(st.scroll_cull_targets()[0].result.is_none(), "non-finite list_top must bail out");

    // Non-finite `known_dimensions.width` from stretched child with huge negative horizontal margin.
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let rows2: Vec<_> = (0..70u32)
        .map(|i| add_node(&mut st2, 100 + i as u64, 10 + i, fixed_style(20.0, 20.0), None, &[]))
        .collect();
    let mut ls2 = LayoutStyle::rune_base(FlexDirection::Column);
    ls2.set_margin_x(-1.0e38);
    let list2 = add_node(&mut st2, 2, 1, ls2, None, &rows2);
    let mut vps2 = fixed_style(2.0e38, 100.0);
    vps2.set_flex_direction(FlexDirection::Column);
    vps2.set_overflow(Overflow::Visible, Overflow::Scroll);
    let vp2 = add_node(&mut st2, 1, 0, vps2, None, &[list2]);
    st2.finish_flatten();
    st2.set_scroll_cull_targets(vec![ScrollCullTarget::new(list2, vp2, 0.0, 0.0, false, vec![])]);
    st2.compute_layout(vp2, Size::MAX_CONTENT, def_leaf);
    assert!(st2.scroll_cull_targets()[0].result.is_none(), "infinite known width must bail out");

    // (b) `fast_row` and `fast_col` bail out cleanly and match forced-fallback flex bit-for-bit.
    let fast_cases: &[(&str, fn(&mut LayoutStyle, &mut LayoutStyle))] = &[
        ("neg pad", |r, _| r.set_pad_left(-1.0)),
        ("nan pad", |r, _| r.set_pad_top(f32::NAN)),
        ("inf pad", |r, _| r.set_pad_right(f32::INFINITY)),
        ("neg border", |r, _| r.set_border([-1.0, 0.0, 0.0, 0.0])),
        ("nan border", |r, _| r.set_border([f32::NAN, 0.0, 0.0, 0.0])),
        ("nan gap", |r, _| r.set_gap(f32::NAN, f32::NAN)),
        ("inf gap", |r, _| r.set_gap(f32::INFINITY, f32::INFINITY)),
        ("nan min_w", |r, _| r.set_min_width(length(f32::NAN))),
        ("inf min_h", |r, _| r.set_min_height(length(f32::INFINITY))),
        ("nan max_w", |r, _| r.set_max_width(length(f32::NAN))),
        ("neg_inf max_h", |r, _| r.set_max_height(length(f32::NEG_INFINITY))),
        ("child nan min_w", |_, c| c.set_min_width(length(f32::NAN))),
        ("child inf min_h", |_, c| c.set_min_height(length(f32::INFINITY))),
        ("child nan max_w", |_, c| c.set_max_width(length(f32::NAN))),
        ("child neg_inf max_h", |_, c| c.set_max_height(length(f32::NEG_INFINITY))),
    ];
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        for &(label, mutate) in fast_cases {
            let build = |fallback: bool| {
                let mut s = LayoutStore::new();
                s.begin_commit();
                let mut rs = fixed_style(200.0, 100.0);
                rs.set_flex_direction(dir);
                let mut cs = fixed_style(40.0, 20.0);
                mutate(&mut rs, &mut cs);
                if fallback {
                    cs.set_order(1);
                }
                let child = add_node(&mut s, 2, 1, cs, None, &[]);
                let root = add_node(&mut s, 1, 0, rs, None, &[child]);
                s.finish_flatten();
                s.compute_layout(root, Size::MAX_CONTENT, def_leaf);
                (s.box_layout(root), s.box_layout(child))
            };
            let (fr, fc) = build(false);
            let (sr, sc) = build(true);
            assert!(fr.bit_eq(&sr), "{dir:?} {label}: root {fr:?} != {sr:?}");
            assert!(fc.bit_eq(&sc), "{dir:?} {label}: child {fc:?} != {sc:?}");
            assert!(fr.w.is_finite() && fr.h.is_finite(), "{dir:?} {label}: non-finite root {fr:?}");
        }

        // Huge negative cross margins must bail out before `step_fast_*` rather than panicking.
        for neg_m in [-1.0e38f32, -2.0e38f32] {
            let is_row = dir == FlexDirection::Row;
            let build = |fallback: bool| {
                let mut s = LayoutStore::new();
                s.begin_commit();
                let mut c0s = LayoutStyle::rune_base(FlexDirection::Row);
                let mut c1s = if is_row {
                    c0s.set_width(length(40.0));
                    c0s.set_margin_y(neg_m);
                    fixed_style(40.0, 2.0e38)
                } else {
                    c0s.set_height(length(40.0));
                    c0s.set_margin_x(neg_m);
                    fixed_style(2.0e38, 40.0)
                };
                if fallback {
                    c0s.set_order(1);
                    c1s.set_order(1);
                }
                let c0 = add_node(&mut s, 2, 1, c0s, None, &[]);
                let c1 = add_node(&mut s, 3, 2, c1s, None, &[]);
                let root = add_node(&mut s, 1, 0, LayoutStyle::rune_base(dir), None, &[c0, c1]);
                s.finish_flatten();
                s.compute_layout(root, Size::MAX_CONTENT, def_leaf);
                (s.box_layout(root), s.box_layout(c0), s.box_layout(c1))
            };
            let (fr, f0, f1) = build(false);
            let (sr, s0, s1) = build(true);
            assert!(fr.bit_eq(&sr), "{dir:?} neg_m={neg_m}: root {fr:?} != {sr:?}");
            assert!(f0.bit_eq(&s0), "{dir:?} neg_m={neg_m}: c0 {f0:?} != {s0:?}");
            assert!(f1.bit_eq(&s1), "{dir:?} neg_m={neg_m}: c1 {f1:?} != {s1:?}");
        }

        // Combined child size + margin summing past `f32::MAX` bails out cleanly with finite
        // coordinates under start alignment and bit-exact fallback parity under end alignment.
        for (cw, ch, ml, mt) in [(3.0e38f32, 20.0f32, 3.0e38f32, 0.0f32), (20.0, 3.0e38, 0.0, 3.0e38)] {
            for align in [AlignItems::FLEX_START, AlignItems::FLEX_END] {
                let build = |fallback: bool| {
                    let mut s = LayoutStore::new();
                    s.begin_commit();
                    let mut cs = fixed_style(cw, ch);
                    cs.set_margin_left(ml);
                    cs.set_margin_top(mt);
                    if fallback {
                        cs.set_order(1);
                    }
                    let child = add_node(&mut s, 2, 1, cs, None, &[]);
                    let mut rs = fixed_style(200.0, 100.0);
                    rs.set_flex_direction(dir);
                    rs.set_align_items(align);
                    let root = add_node(&mut s, 1, 0, rs, None, &[child]);
                    s.finish_flatten();
                    s.compute_layout(root, Size::MAX_CONTENT, def_leaf);
                    (s.box_layout(root), s.box_layout(child))
                };
                let (fr, fc) = build(false);
                let (sr, sc) = build(true);
                assert!(fr.bit_eq(&sr), "{dir:?} {align:?} ({cw},{ch}): root {fr:?} != {sr:?}");
                assert!(fc.bit_eq(&sc), "{dir:?} {align:?} ({cw},{ch}): child {fc:?} != {sc:?}");
                if align == AlignItems::FLEX_START {
                    assert!(
                        fc.x.is_finite() && fc.y.is_finite() && fc.w.is_finite() && fc.h.is_finite(),
                        "{dir:?} ({cw},{ch}): expected finite child BoxLayout, got {fc:?}",
                    );
                }
            }
        }
    }

    // Same combined `width + margin_left` overflow bails out of `cull` (and inset + margin
    // overflow when `cw + margin_h` is still finite).
    for (align, list_w, pad_l, row_w, row_ml) in [
        (AlignItems::FLEX_START, 200.0f32, 0.0f32, 3.0e38f32, 3.0e38f32),
        (AlignItems::FLEX_END, 200.0, 0.0, 3.0e38, 3.0e38),
        (AlignItems::FLEX_START, 3.0e38, 2.0e38, 1.0e38, 2.0e38),
    ] {
        let mut ls = base_cull();
        ls.set_width(length(list_w));
        ls.set_pad_left(pad_l);
        ls.set_align_items(align);
        let (mut st, list, rows) = build_scroll_list(70, 200.0, 20.0, ls, |i, rs| {
            if i == 5 {
                rs.set_width(length(row_w));
                rs.set_margin_left(row_ml);
            }
        });
        st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, list, 0.0, 0.0, false, vec![])]);
        st.compute_layout(list, Size::MAX_CONTENT, def_leaf);
        assert!(
            st.scroll_cull_targets()[0].result.is_none(),
            "cull must bail out for align={align:?} row_w={row_w} row_ml={row_ml}",
        );
        if align == AlignItems::FLEX_START && pad_l == 0.0 {
            let b = st.box_layout(rows[5]);
            assert!(
                b.x.is_finite() && b.y.is_finite() && b.w.is_finite() && b.h.is_finite(),
                "expected finite culled-bailout row BoxLayout, got {b:?}",
            );
        }
    }
}
