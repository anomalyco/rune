//! Internal struct-budget `size_of` locks and style/storage invariant tests.

use core::mem::size_of;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::prelude::*;
use crate::store::TestSlotMeta;
use crate::style::{TestBoxModelStyle, TestColdStyle};
use crate::{CompactCache, set_scratch_gauge_hook};

#[test]
fn hot_struct_size_budgets() {
    assert_eq!(size_of::<SlotId>(), 4);
    assert!(size_of::<TestSlotMeta>() <= 8, "SlotMeta = {}", size_of::<TestSlotMeta>());
    assert_eq!(size_of::<TestSlotMeta>(), 8);
    assert!(size_of::<LayoutStyle>() <= 48, "LayoutStyle = {}", size_of::<LayoutStyle>());
    assert!(size_of::<CompactCache>() <= 56, "CompactCache = {}", size_of::<CompactCache>());
    assert!(size_of::<BoxLayout>() <= 32, "BoxLayout = {}", size_of::<BoxLayout>());
    assert_eq!(size_of::<BoxLayout>(), 32);
    assert!(
        size_of::<crate::solver::FramePhase>() <= 8,
        "FramePhase = {}",
        size_of::<crate::solver::FramePhase>(),
    );
    assert!(
        size_of::<crate::solver::SolveFrame>() <= 96,
        "SolveFrame = {}",
        size_of::<crate::solver::SolveFrame>(),
    );
    assert_eq!(size_of::<GridTrack>(), 12);
    assert_eq!(size_of::<GridPlacement>(), 4);
    assert!(size_of::<GridStyle>() <= 64, "GridStyle = {}", size_of::<GridStyle>());
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<LayoutStyle>(), 48);
        assert_eq!(size_of::<CompactCache>(), 56);
        assert!(size_of::<TestBoxModelStyle>() <= 96, "BoxModelStyle = {}", size_of::<TestBoxModelStyle>());
        assert!(size_of::<TestColdStyle>() <= 112, "ColdStyle = {}", size_of::<TestColdStyle>());
        assert!(size_of::<(TestBoxModelStyle, GridStyle)>() <= 160);
    }
}

#[test]
fn inline_style_zero_alloc_and_cold_collapse() {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_width(length(123.456));
    s.set_height(percent(0.5));
    s.set_padding_all(16.0);
    s.set_gap(8.0, 12.0);
    s.set_grow(2.0);
    s.set_min_width(length(0.0));
    s.set_max_height(length(511.75));
    assert!(s.is_inline_only());
    assert_eq!(s.heap_bytes(), 0);
    assert_eq!(s.flex_grow(), 2.0);
    assert_eq!(s.flex_shrink(), 1.0);
    assert_eq!(s.flex_basis(), Dimension::ZERO);

    // Non-f16 padding spills to cold, then collapses back when reset to exact f16.
    s.set_pad_left(12.345);
    assert!(!s.is_inline_only());
    assert_eq!(s.padding().left.value().to_bits(), 12.345f32.to_bits());
    s.set_pad_left(12.0);
    assert!(s.is_inline_only());
    assert_eq!(s.padding().left.value(), 12.0);

    // 512.25 requires 11 mantissa bits (f16 has 10), so it spills losslessly and collapses on reset.
    s.set_max_height(length(512.25));
    assert!(!s.is_inline_only());
    assert_eq!(s.max_size().height.value(), 512.25);
    s.set_max_height(length(512.0));
    assert!(s.is_inline_only());
}

#[test]
fn hidden_preserves_grid_and_block_without_cloning_cold() {
    let mut g = LayoutStyle::rune_base(FlexDirection::Row);
    g.set_auto_fit_columns(240.0);
    assert_eq!(g.display(), Display::Grid);
    assert!(matches!(
        g.grid_style().and_then(|gs| gs.cols.as_ref()),
        Some(TrackDef::AutoRepeat { mode: AutoRepeatMode::AutoFit, min_px, share })
            if *min_px == 240.0 && *share == 1.0
    ));
    let clone = g.clone();
    let mut seen = HashSet::new();
    let b1 = g.heap_bytes_dedup(&mut seen);
    let b2 = clone.heap_bytes_dedup(&mut seen);
    assert!(b1 > 0 && b2 == 0, "shared Rc must deduplicate");

    g.set_hidden(true);
    assert!(g.is_hidden());
    assert_eq!(g.display(), Display::None);
    // Toggling hidden does NOT detach the shared Rc.
    let mut seen2 = HashSet::new();
    assert!(g.heap_bytes_dedup(&mut seen2) > 0);
    assert_eq!(clone.heap_bytes_dedup(&mut seen2), 0);
    g.set_hidden(false);
    assert_eq!(g.display(), Display::Grid);

    let mut b = LayoutStyle::default();
    b.set_display(Display::Block);
    b.set_hidden(true);
    assert_eq!(b.display(), Display::None);
    b.set_hidden(false);
    assert_eq!(b.display(), Display::Block);

    let mut fr_st = LayoutStyle::default();
    fr_st.set_display(Display::FlowRoot);
    fr_st.set_hidden(true);
    fr_st.set_hidden(false);
    assert_eq!(fr_st.display(), Display::FlowRoot);
}

#[test]
fn scratch_gauge_hook_reports_bytes() {
    static LAST: AtomicUsize = AtomicUsize::new(usize::MAX);
    fn hook(bytes: usize) {
        LAST.store(bytes, Ordering::Relaxed);
    }
    set_scratch_gauge_hook(hook);
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m = store.begin_children();
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_size(Size { width: length(200.0), height: length(100.0) });
    let (root, _) = store.sync_node(1, 0, rs, None, false, m, false);
    store.finish_flatten();
    store.compute_layout(root, Size::new(AvailableSpace::Definite(200.0), AvailableSpace::Definite(100.0)), |inp, _, st| {
        crate::compute_leaf_layout(inp, st, |_, _| Size::ZERO)
    });
    assert_ne!(LAST.load(Ordering::Relaxed), usize::MAX);
}

#[cfg(feature = "css-grid")]
#[test]
fn css_grid_reuses_scratch_arenas_and_preserves_geometry() {
    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() <= 1e-2, "expected {b}, got {a}");
    }
    fn add_leaf(st: &mut LayoutStore, key: &mut u64, s: LayoutStyle) -> SlotId {
        let k = *key;
        *key += 1;
        let m = st.begin_children();
        st.sync_node(k, k as u32, s, None, false, m, false).0
    }
    fn add_box(st: &mut LayoutStore, key: &mut u64, s: LayoutStyle, kids: &[SlotId]) -> SlotId {
        let k = *key;
        *key += 1;
        let m = st.begin_children();
        for &c in kids {
            st.push_child(c);
        }
        st.sync_node(k, k as u32, s, None, false, m, false).0
    }
    fn zero_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
        crate::compute_leaf_layout(inp, st, |_, _| Size::ZERO)
    }
    fn leaf_h(h: f32) -> LayoutStyle {
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_height(length(h));
        s
    }

    let mut store = LayoutStore::new();
    let mut key = 1u64;
    store.begin_commit();

    // Explicit fixed + fr tracks with column gap (bypasses uniform fast path).
    let exp_kids = [
        add_leaf(&mut store, &mut key, leaf_h(30.0)),
        add_leaf(&mut store, &mut key, leaf_h(30.0)),
        add_leaf(&mut store, &mut key, leaf_h(30.0)),
    ];
    let mut gs_exp = LayoutStyle::rune_base(FlexDirection::Row);
    gs_exp.set_width(length(420.0));
    gs_exp.set_grid_columns(&[(100.0, 0.0), (0.0, 1.0), (0.0, 2.0)]);
    gs_exp.set_gap(10.0, 0.0);
    let g_exp = add_box(&mut store, &mut key, gs_exp, &exp_kids);

    // auto-fit collapsing trailing empty tracks (3 tracks, 1 occupied -> 600 px).
    let fit_kid = add_leaf(&mut store, &mut key, leaf_h(40.0));
    let mut gs_fit = LayoutStyle::rune_base(FlexDirection::Row);
    gs_fit.set_width(length(600.0));
    gs_fit.set_auto_fit_columns(200.0);
    let g_fit = add_box(&mut store, &mut key, gs_fit, &[fit_kid]);

    // auto-fit spanning past 64 tracks (66 tracks; cols 0 and 64 occupied, rest collapse).
    let mut fw0_s = leaf_h(20.0);
    fw0_s.set_grid_place(0, 1, 0, 1);
    let fit_w0 = add_leaf(&mut store, &mut key, fw0_s);
    let mut fw1_s = leaf_h(20.0);
    fw1_s.set_grid_place(64, 1, 0, 1);
    let fit_w1 = add_leaf(&mut store, &mut key, fw1_s);
    let mut gs_fit_wide = LayoutStyle::rune_base(FlexDirection::Row);
    gs_fit_wide.set_width(length(660.0));
    gs_fit_wide.set_auto_fit_columns(10.0);
    let g_fit_wide = add_box(&mut store, &mut key, gs_fit_wide, &[fit_w0, fit_w1]);

    // auto-fill preserving empty tracks (3 tracks, 1 occupied -> 200 px).
    let fill_kid = add_leaf(&mut store, &mut key, leaf_h(40.0));
    let mut gs_fill = LayoutStyle::rune_base(FlexDirection::Row);
    gs_fill.set_width(length(600.0));
    gs_fill.set_auto_fill_columns(200.0);
    let g_fill = add_box(&mut store, &mut key, gs_fill, &[fill_kid]);

    // Row-flow grid with implicit auto_rows/auto_columns and locked-row/col/both-axis items.
    let im_auto = add_leaf(&mut store, &mut key, LayoutStyle::rune_base(FlexDirection::Row));
    let mut s_r1a = LayoutStyle::rune_base(FlexDirection::Row);
    s_r1a.set_grid_row(Line::new(line(2), GridPlacement::Auto));
    let im_r1a = add_leaf(&mut store, &mut key, s_r1a);
    let mut s_r2 = LayoutStyle::rune_base(FlexDirection::Row);
    s_r2.set_grid_row(Line::new(line(3), GridPlacement::Auto));
    let im_r2 = add_leaf(&mut store, &mut key, s_r2);
    let mut s_c1 = LayoutStyle::rune_base(FlexDirection::Row);
    s_c1.set_grid_column(Line::new(line(2), GridPlacement::Auto));
    let im_c1 = add_leaf(&mut store, &mut key, s_c1);
    let mut s_c2 = LayoutStyle::rune_base(FlexDirection::Row);
    s_c2.set_grid_column(Line::new(line(3), GridPlacement::Auto));
    let im_c2 = add_leaf(&mut store, &mut key, s_c2);
    let mut s_r1b = LayoutStyle::rune_base(FlexDirection::Row);
    s_r1b.set_grid_row(Line::new(line(2), GridPlacement::Auto));
    let im_r1b = add_leaf(&mut store, &mut key, s_r1b);
    let mut s_both = LayoutStyle::rune_base(FlexDirection::Row);
    s_both.set_grid_place(1, 1, 2, 1);
    let im_both = add_leaf(&mut store, &mut key, s_both);
    let mut gs_impl = LayoutStyle::rune_base(FlexDirection::Row);
    gs_impl.set_width(length(200.0));
    gs_impl.set_equal_columns(2);
    gs_impl.set_grid_rows(&[(40.0, 0.0)]);
    gs_impl.set_grid_auto_rows(&[GridTrack::fixed(25.0), GridTrack::fixed(35.0)]);
    gs_impl.set_grid_auto_columns(&[GridTrack::fixed(80.0)]);
    let g_impl = add_box(
        &mut store,
        &mut key,
        gs_impl,
        &[im_auto, im_r1a, im_r2, im_c1, im_c2, im_r1b, im_both],
    );

    // Column-flow grid with empty explicit columns, cycling auto_columns, and locked-axis items.
    let mut s_cc1 = LayoutStyle::rune_base(FlexDirection::Row);
    s_cc1.set_grid_column(Line::new(line(2), GridPlacement::Auto));
    let co_c1 = add_leaf(&mut store, &mut key, s_cc1);
    let mut s_cr1 = LayoutStyle::rune_base(FlexDirection::Row);
    s_cr1.set_grid_row(Line::new(line(2), GridPlacement::Auto));
    let co_r1 = add_leaf(&mut store, &mut key, s_cr1);
    let co_auto = add_leaf(&mut store, &mut key, LayoutStyle::rune_base(FlexDirection::Row));
    let mut gs_col = LayoutStyle::rune_base(FlexDirection::Row);
    gs_col.set_grid_rows(&[(50.0, 0.0), (50.0, 0.0)]);
    gs_col.set_grid_auto_columns(&[GridTrack::fixed(80.0), GridTrack::fixed(120.0)]);
    gs_col.set_grid_auto_flow(GridAutoFlow::Column);
    let g_col = add_box(&mut store, &mut key, gs_col, &[co_c1, co_r1, co_auto]);

    let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
    rs.set_align_items(AlignItems::FLEX_START);
    let root = add_box(&mut store, &mut key, rs, &[g_exp, g_fit, g_fit_wide, g_fill, g_impl, g_col]);
    store.finish_flatten();

    let tracked = [
        exp_kids[0], exp_kids[1], exp_kids[2], fit_kid, fit_w0, fit_w1, fill_kid, im_auto, im_r1a,
        im_r2, im_c1, im_c2, im_r1b, im_both, co_c1, co_r1, co_auto,
    ];

    store.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    approx(store.box_layout(exp_kids[0]).w, 100.0);
    approx(store.box_layout(exp_kids[1]).x, 110.0);
    approx(store.box_layout(exp_kids[1]).w, 100.0);
    approx(store.box_layout(exp_kids[2]).x, 220.0);
    approx(store.box_layout(exp_kids[2]).w, 200.0);
    approx(store.box_layout(fit_kid).w, 600.0);
    approx(store.box_layout(fit_w0).x, 0.0);
    approx(store.box_layout(fit_w0).w, 330.0);
    approx(store.box_layout(fit_w1).x, 330.0);
    approx(store.box_layout(fit_w1).w, 330.0);
    approx(store.box_layout(fill_kid).w, 200.0);
    let check_rect = |id: SlotId, x: f32, y: f32, w: f32, h: f32| {
        let b = store.box_layout(id);
        approx(b.x, x);
        approx(b.y, y);
        approx(b.w, w);
        approx(b.h, h);
    };
    check_rect(im_auto, 0.0, 0.0, 60.0, 40.0);
    check_rect(im_r1a, 0.0, 40.0, 60.0, 25.0);
    check_rect(im_r2, 0.0, 65.0, 60.0, 35.0);
    check_rect(im_c1, 60.0, 0.0, 60.0, 40.0);
    check_rect(im_c2, 120.0, 0.0, 80.0, 40.0);
    check_rect(im_r1b, 60.0, 40.0, 60.0, 25.0);
    check_rect(im_both, 60.0, 65.0, 60.0, 35.0);
    check_rect(co_c1, 80.0, 0.0, 120.0, 50.0);
    check_rect(co_r1, 0.0, 50.0, 80.0, 50.0);
    check_rect(co_auto, 80.0, 50.0, 120.0, 50.0);

    let baseline: [BoxLayout; 17] = tracked.map(|id| store.box_layout(id));
    let defs_ptr = store.scratch.grid_defs.as_ptr();
    let defs_cap = store.scratch.grid_defs.capacity();
    let cursors_ptr = store.scratch.grid_cursors.as_ptr();
    let cursors_cap = store.scratch.grid_cursors.capacity();
    assert!(defs_cap >= 7, "grid_defs should retain capacity across passes");
    assert!(cursors_cap >= 3, "grid_cursors should retain capacity across passes");
    assert!(store.scratch.grid_defs.is_empty());
    assert!(store.scratch.grid_cursors.is_empty());
    let min_bytes = defs_cap * size_of::<(Option<(i32, i32)>, Option<(i32, i32)>)>()
        + cursors_cap * size_of::<usize>();
    assert!(store.scratch.heap_bytes() >= min_bytes);

    for _ in 0..3 {
        store.mark_all_dirty();
        store.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
        assert!(store.last_computed_nodes() > 0);
        for (id, expected) in tracked.iter().zip(baseline.iter()) {
            assert!(store.box_layout(*id).bit_eq(expected));
        }
        assert_eq!(store.scratch.grid_defs.as_ptr(), defs_ptr);
        assert_eq!(store.scratch.grid_defs.capacity(), defs_cap);
        assert_eq!(store.scratch.grid_cursors.as_ptr(), cursors_ptr);
        assert_eq!(store.scratch.grid_cursors.capacity(), cursors_cap);
        assert!(store.scratch.grid_defs.is_empty());
        assert!(store.scratch.grid_cursors.is_empty());
    }

    // Active trim keeps warm allocations within the hysteresis floor, then drops them once quiet.
    store.trim_in_place(false);
    assert_eq!(store.scratch.grid_defs.capacity(), defs_cap);
    assert_eq!(store.scratch.grid_cursors.capacity(), cursors_cap);
    store.trim_in_place(false);
    assert_eq!(store.scratch.grid_defs.capacity(), 0);
    assert_eq!(store.scratch.grid_cursors.capacity(), 0);

    // Re-solve after trimming matches baseline geometry, and idle-rest trim releases immediately.
    store.mark_all_dirty();
    store.compute_layout(root, Size::MAX_CONTENT, zero_leaf);
    for (id, expected) in tracked.iter().zip(baseline.iter()) {
        assert!(store.box_layout(*id).bit_eq(expected));
    }
    assert!(store.scratch.grid_defs.capacity() >= 7);
    assert!(store.scratch.grid_cursors.capacity() >= 3);
    store.trim_in_place(true);
    assert_eq!(store.scratch.grid_defs.capacity(), 0);
    assert_eq!(store.scratch.grid_cursors.capacity(), 0);
    assert_eq!(store.scratch.heap_bytes(), 0);
}

fn approx_eq(a: f32, b: f32) {
    assert!((a - b).abs() <= 1e-2, "expected {b}, got {a}");
}

fn push_leaf(st: &mut LayoutStore, key: u64, idx: u32, s: LayoutStyle) -> SlotId {
    let m = st.begin_children();
    st.sync_node(key, idx, s, None, false, m, false).0
}

fn push_box(st: &mut LayoutStore, key: u64, idx: u32, s: LayoutStyle, kids: &[SlotId]) -> SlotId {
    let m = st.begin_children();
    for &c in kids {
        st.push_child(c);
    }
    st.sync_node(key, idx, s, None, false, m, false).0
}

fn zero_measure(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    crate::compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn sample_orders(n: usize) -> Vec<i32> {
    const PATTERN: [i32; 8] = [3, i32::MIN, 0, -5, 0, i32::MAX, -1, 3];
    (0..n).map(|i| PATTERN[(i * 3 + 1) % PATTERN.len()]).collect()
}

fn expected_stable_order(orders: &[i32]) -> Vec<usize> {
    let mut idxs: Vec<usize> = (0..orders.len()).collect();
    idxs.sort_by_key(|&i| orders[i]);
    idxs
}

#[test]
fn flex_order_keys_stack_and_scratch_reuse_and_stability() {
    let run_flex = |orders: &[i32]| -> (LayoutStore, SlotId, Vec<SlotId>) {
        let mut store = LayoutStore::new();
        store.begin_commit();
        let mut kids = Vec::with_capacity(orders.len());
        for (i, &ord) in orders.iter().enumerate() {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_size(Size::new(length(10.0), length(20.0)));
            s.set_order(ord);
            kids.push(push_leaf(&mut store, i as u64 + 2, i as u32 + 1, s));
        }
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_size(Size::new(length(orders.len() as f32 * 10.0), length(20.0)));
        let root = push_box(&mut store, 1, 0, rs, &kids);
        store.finish_flatten();
        store.compute_layout(root, Size::MAX_CONTENT, zero_measure);
        let expected = expected_stable_order(orders);
        for (pos, &orig) in expected.iter().enumerate() {
            let b = store.box_layout(kids[orig]);
            approx_eq(b.x, pos as f32 * 10.0);
            approx_eq(b.y, 0.0);
            approx_eq(b.w, 10.0);
        }
        (store, root, kids)
    };

    // Up to 32 unsorted items stay strictly on the stack.
    for n in [16usize, 32] {
        let orders = sample_orders(n);
        let (store, _, _) = run_flex(&orders);
        assert_eq!(store.scratch.order_keys.capacity(), 0);
        assert_eq!(store.scratch.peak_order_keys, 0);
        assert!(store.scratch.order_keys.is_empty());
    }

    // More than 32 already-sorted non-zero orders skip sorting entirely.
    let sorted_orders: Vec<i32> = (-20..20).collect();
    let (sorted_store, _, _) = run_flex(&sorted_orders);
    assert_eq!(sorted_store.scratch.order_keys.capacity(), 0);
    assert_eq!(sorted_store.scratch.peak_order_keys, 0);

    // 40 unsorted items spill into `SolverScratch::order_keys`, reuse it, and honor trim hysteresis.
    let orders = sample_orders(40);
    let (mut store, root, kids) = run_flex(&orders);
    let baseline: Vec<BoxLayout> = kids.iter().map(|&id| store.box_layout(id)).collect();
    let ptr = store.scratch.order_keys.as_ptr();
    let cap = store.scratch.order_keys.capacity();
    assert!(cap >= 40);
    assert_eq!(store.scratch.peak_order_keys, 40);
    assert!(store.scratch.order_keys.is_empty());
    assert!(store.scratch.heap_bytes() >= cap * size_of::<(u64, u32)>());

    for _ in 0..3 {
        store.mark_all_dirty();
        store.compute_layout(root, Size::MAX_CONTENT, zero_measure);
        assert!(store.last_computed_nodes() > 0);
        for (&id, exp) in kids.iter().zip(baseline.iter()) {
            assert!(store.box_layout(id).bit_eq(exp));
        }
        assert_eq!(store.scratch.order_keys.as_ptr(), ptr);
        assert_eq!(store.scratch.order_keys.capacity(), cap);
        assert!(store.scratch.order_keys.is_empty());
    }

    store.trim_in_place(false);
    assert_eq!(store.scratch.order_keys.capacity(), cap);
    assert_eq!(store.scratch.peak_order_keys, 0);
    store.trim_in_place(false);
    assert_eq!(store.scratch.order_keys.capacity(), 0);

    store.mark_all_dirty();
    store.compute_layout(root, Size::MAX_CONTENT, zero_measure);
    for (&id, exp) in kids.iter().zip(baseline.iter()) {
        assert!(store.box_layout(id).bit_eq(exp));
    }
    assert!(store.scratch.order_keys.capacity() >= 40);
    store.trim_in_place(true);
    assert_eq!(store.scratch.order_keys.capacity(), 0);
    assert_eq!(store.scratch.heap_bytes(), 0);
}

#[cfg(feature = "css-grid")]
#[test]
fn grid_order_keys_stack_and_scratch_reuse_and_stability() {
    const COL_X: [f32; 4] = [0.0, 10.0, 30.0, 60.0];
    const COL_W: [f32; 4] = [10.0, 20.0, 30.0, 40.0];

    let run_grid = |orders: &[i32]| -> (LayoutStore, SlotId, Vec<SlotId>) {
        let mut store = LayoutStore::new();
        store.begin_commit();
        let mut kids = Vec::with_capacity(orders.len());
        for (i, &ord) in orders.iter().enumerate() {
            let mut s = LayoutStyle::rune_base(FlexDirection::Row);
            s.set_order(ord);
            kids.push(push_leaf(&mut store, i as u64 + 2, i as u32 + 1, s));
        }
        let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
        gs.set_width(length(100.0));
        // Unequal fixed columns keep the grid on the general auto-placement solver.
        gs.set_grid_columns(&[(10.0, 0.0), (20.0, 0.0), (30.0, 0.0), (40.0, 0.0)]);
        gs.set_grid_auto_rows(&[GridTrack::fixed(15.0)]);
        let root = push_box(&mut store, 1, 0, gs, &kids);
        store.finish_flatten();
        store.compute_layout(root, Size::MAX_CONTENT, zero_measure);
        let expected = expected_stable_order(orders);
        for (pos, &orig) in expected.iter().enumerate() {
            let b = store.box_layout(kids[orig]);
            approx_eq(b.x, COL_X[pos % 4]);
            approx_eq(b.y, (pos / 4) as f32 * 15.0);
            approx_eq(b.w, COL_W[pos % 4]);
            approx_eq(b.h, 15.0);
        }
        (store, root, kids)
    };

    let (small_store, _, _) = run_grid(&sample_orders(32));
    assert_eq!(small_store.scratch.order_keys.capacity(), 0);
    assert_eq!(small_store.scratch.peak_order_keys, 0);

    let (mut store, root, kids) = run_grid(&sample_orders(40));
    let baseline: Vec<BoxLayout> = kids.iter().map(|&id| store.box_layout(id)).collect();
    let ptr = store.scratch.order_keys.as_ptr();
    let cap = store.scratch.order_keys.capacity();
    assert!(cap >= 40);
    assert_eq!(store.scratch.peak_order_keys, 40);
    assert!(store.scratch.order_keys.is_empty());

    for _ in 0..3 {
        store.mark_all_dirty();
        store.compute_layout(root, Size::MAX_CONTENT, zero_measure);
        for (&id, exp) in kids.iter().zip(baseline.iter()) {
            assert!(store.box_layout(id).bit_eq(exp));
        }
        assert_eq!(store.scratch.order_keys.as_ptr(), ptr);
        assert_eq!(store.scratch.order_keys.capacity(), cap);
        assert!(store.scratch.order_keys.is_empty());
    }

    store.trim_in_place(false);
    assert_eq!(store.scratch.order_keys.capacity(), cap);
    store.trim_in_place(false);
    assert_eq!(store.scratch.order_keys.capacity(), 0);

    store.mark_all_dirty();
    store.compute_layout(root, Size::MAX_CONTENT, zero_measure);
    assert!(store.scratch.order_keys.capacity() >= 40);
    store.trim_in_place(true);
    assert_eq!(store.scratch.order_keys.capacity(), 0);
    assert_eq!(store.scratch.heap_bytes(), 0);
}

#[test]
fn occupancy_ensure_widens_in_place_across_word_boundaries() {
    fn verify(occ: &crate::grid::Occupancy<'_>, expected: &HashSet<(usize, usize)>, stride: usize, rows: usize) {
        assert_eq!(occ.stride(), stride);
        assert_eq!(occ.rows(), rows);
        let total_bits = stride * rows;
        let expected_words = total_bits.div_ceil(64);
        assert_eq!(occ.bits().len(), expected_words);
        for r in 0..rows {
            for c in 0..stride {
                let idx = r * stride + c;
                let bit = (occ.bits()[idx >> 6] & (1u64 << (idx & 63))) != 0;
                let want = expected.contains(&(r, c));
                assert_eq!(bit, want, "bit mismatch at ({r}, {c}) for stride={stride}");
                assert_eq!(!occ.is_free(c, c + 1, r, r + 1), want);
            }
        }
        for idx in total_bits..(expected_words * 64) {
            assert_eq!(
                occ.bits()[idx >> 6] & (1u64 << (idx & 63)),
                0,
                "stale padding bit {idx} for stride={stride}"
            );
        }
    }

    // Pre-sized backing buffer: widening 8 -> 16 -> 64 -> 128 across rows 0..20 never reallocates.
    let mut bits = Vec::with_capacity((128 * 20usize).div_ceil(64));
    let ptr = bits.as_ptr();
    let cap = bits.capacity();
    {
        let mut occ = crate::grid::Occupancy::new(&mut bits, 8, 20);
        let mut expected = HashSet::new();
        for r in 0..20 {
            for c in 0..8 {
                if (r * 7 + c * 3) % 5 == 0 || (r == 0 && c == 7) || (c == 0 && r % 2 == 1) {
                    occ.mark(c, c + 1, r, r + 1);
                    expected.insert((r, c));
                }
            }
        }
        verify(&occ, &expected, 8, 20);
        assert_eq!(occ.bits().as_ptr(), ptr);

        for (prev, next) in [(8usize, 16usize), (16, 64), (64, 128)] {
            occ.ensure(next, 20);
            assert_eq!(occ.bits().as_ptr(), ptr);
            verify(&occ, &expected, next, 20);
            for r in [0usize, 1, 7, 13, 19] {
                for c in [prev, (prev + next) / 2, next - 1, 63, 64] {
                    if c < next && (r + c) % 2 == 0 {
                        occ.mark(c, c + 1, r, r + 1);
                        expected.insert((r, c));
                    }
                }
            }
            verify(&occ, &expected, next, 20);
        }

        // Smaller or equal requests are no-ops.
        occ.ensure(64, 10);
        occ.ensure(128, 20);
        assert_eq!(occ.bits().as_ptr(), ptr);
        verify(&occ, &expected, 128, 20);
    }
    assert_eq!(bits.as_ptr(), ptr);
    assert_eq!(bits.capacity(), cap);

    // Non-power-of-two strides growing from empty, including simultaneous stride + row growth.
    let mut grown = Vec::new();
    let mut occ = crate::grid::Occupancy::new(&mut grown, 3, 20);
    let mut expected = HashSet::new();
    for r in 0..20 {
        for c in 0..3 {
            if (r + c * 2) % 3 != 1 {
                occ.mark(c, c + 1, r, r + 1);
                expected.insert((r, c));
            }
        }
    }
    for (need_c, need_r, want_c, want_r) in [(4usize, 20usize, 6usize, 20usize), (13, 20, 13, 20), (65, 20, 65, 20), (130, 25, 130, 25)] {
        occ.ensure(need_c, need_r);
        verify(&occ, &expected, want_c, want_r);
        occ.mark(want_c - 1, want_c, want_r - 1, want_r);
        expected.insert((want_r - 1, want_c - 1));
    }
    verify(&occ, &expected, 130, 25);

    // Same-word widening (1 word -> 1 word) and zero-row widening.
    let mut small = Vec::new();
    let mut occ = crate::grid::Occupancy::new(&mut small, 2, 4);
    occ.mark(0, 2, 0, 4);
    let all_eight: HashSet<(usize, usize)> = (0..4).flat_map(|r| (0..2).map(move |c| (r, c))).collect();
    occ.ensure(4, 4);
    verify(&occ, &all_eight, 4, 4);

    let mut empty = Vec::new();
    let mut occ = crate::grid::Occupancy::new(&mut empty, 2, 0);
    occ.ensure(8, 3);
    verify(&occ, &HashSet::new(), 8, 3);
}

#[cfg(feature = "css-grid")]
#[test]
fn detailed_grid_info_reuses_allocations_and_clears_stale_fields() {
    let mut store = LayoutStore::new();
    store.set_retain_grid_info(true);

    // Pass 1: negative + explicit (auto-fit with collapsed tracks) + positive implicit tracks.
    store.begin_commit();
    let mut s0 = LayoutStyle::rune_base(FlexDirection::Row);
    s0.set_grid_column(Line::new(span(1), line(1)));
    s0.set_grid_row(Line::new(span(1), line(1)));
    let c0 = push_leaf(&mut store, 10, 1, s0);

    let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
    s1.set_grid_column(Line::new(line(1), GridPlacement::Auto));
    s1.set_grid_row(Line::new(line(1), GridPlacement::Auto));
    let c1 = push_leaf(&mut store, 11, 2, s1);

    let mut s2 = LayoutStyle::rune_base(FlexDirection::Row);
    s2.set_grid_column(Line::new(line(8), GridPlacement::Auto));
    s2.set_grid_row(Line::new(line(7), GridPlacement::Auto));
    let c2 = push_leaf(&mut store, 12, 3, s2);

    let mut s3 = LayoutStyle::rune_base(FlexDirection::Row);
    s3.set_grid_column(Line::new(line(2), GridPlacement::Auto));
    s3.set_grid_row(Line::new(line(2), GridPlacement::Auto));
    let c3 = push_leaf(&mut store, 13, 4, s3);

    let mut gs1 = LayoutStyle::rune_base(FlexDirection::Row);
    gs1.set_size(Size::new(length(600.0), length(500.0)));
    gs1.set_auto_fit_columns(100.0);
    gs1.set_auto_fit_rows(100.0);
    gs1.set_grid_auto_columns(&[GridTrack::fixed(50.0)]);
    gs1.set_grid_auto_rows(&[GridTrack::fixed(25.0)]);
    let root = push_box(&mut store, 1, 0, gs1, &[c0, c1, c2, c3]);
    store.finish_flatten();
    store.compute_layout(root, Size::MAX_CONTENT, zero_measure);

    let first = store.detailed_grid_info(root).expect("pass 1 grid info");
    assert_eq!(first.columns.negative_implicit_tracks, 1);
    assert_eq!(first.columns.explicit_tracks, 6);
    assert_eq!(first.columns.positive_implicit_tracks, 2);
    assert_eq!(first.columns.positions.len(), 9);
    assert_eq!(first.columns.collapsed_tracks, [3..4, 4..5, 5..6, 6..7]);
    assert_eq!(first.rows.negative_implicit_tracks, 1);
    assert_eq!(first.rows.explicit_tracks, 5);
    assert_eq!(first.rows.positive_implicit_tracks, 2);
    assert_eq!(first.rows.positions.len(), 8);
    assert_eq!(first.rows.collapsed_tracks, [3..4, 4..5, 5..6]);
    assert_eq!(first.items.len(), 4);

    let box_ptr = core::ptr::from_ref(first);
    let col_pos_ptr = first.columns.positions.as_ptr();
    let col_col_ptr = first.columns.collapsed_tracks.as_ptr();
    let row_pos_ptr = first.rows.positions.as_ptr();
    let row_col_ptr = first.rows.collapsed_tracks.as_ptr();
    let items_ptr = first.items.as_ptr();
    let first_snapshot = first.clone();

    // Pass 2: dirty re-solve with identical shape reuses every buffer and matches output.
    store.mark_all_dirty();
    store.compute_layout(root, Size::MAX_CONTENT, zero_measure);
    let second = store.detailed_grid_info(root).expect("pass 2 grid info");
    assert_eq!(core::ptr::from_ref(second), box_ptr);
    assert_eq!(second.columns.positions.as_ptr(), col_pos_ptr);
    assert_eq!(second.columns.collapsed_tracks.as_ptr(), col_col_ptr);
    assert_eq!(second.rows.positions.as_ptr(), row_pos_ptr);
    assert_eq!(second.rows.collapsed_tracks.as_ptr(), row_col_ptr);
    assert_eq!(second.items.as_ptr(), items_ptr);
    assert_eq!(*second, first_snapshot);

    // Pass 3: shrink grid; all existing allocations stay in place and zero stale fields remain.
    store.begin_commit();
    let c_small = push_leaf(&mut store, 10, 1, LayoutStyle::rune_base(FlexDirection::Row));
    let mut gs2 = LayoutStyle::rune_base(FlexDirection::Row);
    gs2.set_width(length(100.0));
    gs2.set_grid_columns(&[(40.0, 0.0), (60.0, 0.0)]);
    gs2.set_grid_rows(&[(30.0, 0.0)]);
    let root2 = push_box(&mut store, 1, 0, gs2, &[c_small]);
    assert_eq!(root2, root);
    store.finish_flatten();
    store.compute_layout(root, Size::MAX_CONTENT, zero_measure);

    let shrunk = store.detailed_grid_info(root).expect("pass 3 grid info");
    assert_eq!(core::ptr::from_ref(shrunk), box_ptr);
    assert_eq!(shrunk.columns.positions.as_ptr(), col_pos_ptr);
    assert_eq!(shrunk.columns.collapsed_tracks.as_ptr(), col_col_ptr);
    assert_eq!(shrunk.rows.positions.as_ptr(), row_pos_ptr);
    assert_eq!(shrunk.rows.collapsed_tracks.as_ptr(), row_col_ptr);
    assert_eq!(shrunk.items.as_ptr(), items_ptr);
    assert_eq!(shrunk.columns.negative_implicit_tracks, 0);
    assert_eq!(shrunk.columns.explicit_tracks, 2);
    assert_eq!(shrunk.columns.positive_implicit_tracks, 0);
    assert_eq!(shrunk.columns.positions, [Line { start: 0.0, end: 40.0 }, Line { start: 40.0, end: 100.0 }]);
    assert!(shrunk.columns.collapsed_tracks.is_empty());
    assert_eq!(shrunk.rows.negative_implicit_tracks, 0);
    assert_eq!(shrunk.rows.explicit_tracks, 1);
    assert_eq!(shrunk.rows.positive_implicit_tracks, 0);
    assert_eq!(shrunk.rows.positions, [Line { start: 0.0, end: 30.0 }]);
    assert!(shrunk.rows.collapsed_tracks.is_empty());
    assert_eq!(shrunk.items, [DetailedGridItemsInfo { row_start: 1, row_end: 2, column_start: 1, column_end: 2 }]);

    // Pass 4: an existing `DetailedLayoutInfo::None` slot is upgraded cleanly to `Grid`.
    store.grid_infos.insert(root.0 as u64, DetailedLayoutInfo::None);
    store.mark_all_dirty();
    store.compute_layout(root, Size::MAX_CONTENT, zero_measure);
    let upgraded = store.detailed_grid_info(root).expect("pass 4 grid info");
    assert_eq!(upgraded.columns.explicit_tracks, 2);
    assert_eq!(upgraded.items.len(), 1);
}

#[test]
fn hidden_cleared_bit_skips_walk_without_allocating_hidden_stack() {
    let mut st = LayoutStore::new();
    let leaf = |inp, _ctx: Option<usize>, s: &LayoutStyle| {
        crate::compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    };
    let mut gc_s = LayoutStyle::rune_base(FlexDirection::Row);
    gc_s.set_size(Size::new(length(40.0), length(20.0)));
    let mut panel_s = LayoutStyle::rune_base(FlexDirection::Row);
    panel_s.set_size(Size::new(length(100.0), length(60.0)));
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(300.0), length(200.0)));

    st.begin_commit();
    let m = st.begin_children();
    let (gc, _) = st.sync_node(3, 2, gc_s, None, false, m, false);
    let m = st.begin_children();
    st.push_child(gc);
    let (panel, _) = st.sync_node(2, 1, panel_s.clone(), None, false, m, true);
    let m = st.begin_children();
    st.push_child(panel);
    let (root, _) = st.sync_node(1, 0, root_s, None, false, m, true);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    let mut hidden_s = panel_s;
    hidden_s.set_hidden(true);
    st.set_style_and_mark_ancestors(panel, hidden_s.clone(), [root]);
    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    assert!(st.meta[panel.0 as usize].is_hidden_cleared());
    assert!(!st.meta[gc.0 as usize].is_hidden_cleared());

    // Dropping `hidden_stack` proves the repeat relayout exits in O(1) before pushing `panel`.
    st.scratch.hidden_stack = Vec::new();
    st.clear_box_written();
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    assert_eq!(st.scratch.hidden_stack.capacity(), 0);
    assert!(!st.has_any_box_written());

    // Solving a descendant directly invalidates the enclosing `HIDDEN_CLEARED_BIT`.
    st.compute_subtree_layout(gc, Size::MAX_CONTENT, leaf);
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(st.meta[panel.0 as usize].is_hidden_cleared());

    // Aborting a partial commit conservatively clears all `HIDDEN_CLEARED_BIT` flags and resets
    // `hidden_cleared_count` to `0`, including for untouched flagged slots and `PartialSlotUndo`.
    assert_eq!(st.hidden_cleared_count(), 1);
    st.begin_partial_commit([root, panel]);
    st.abort_partial_commit();
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 0);

    // Solving a hidden root during `PartialFlattening` does not set the bit; the next normal solve
    // re-flags it.
    st.begin_partial_commit([root]);
    st.compute_layout(panel, Size::MAX_CONTENT, leaf);
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 0);
    st.abort_partial_commit();
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 0);

    // Solving a descendant directly during `PartialFlattening` and aborting keeps `panel` cleared
    // (bit 0) so the next root layout clears `gc` and restores `hidden_cleared_count` to `1`.
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    assert_eq!(st.hidden_cleared_count(), 1);
    st.begin_partial_commit([root]);
    st.compute_subtree_layout(gc, Size::MAX_CONTENT, leaf);
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 0);
    st.abort_partial_commit();
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 0);
    st.clear_slot_cache(root);
    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    assert!(st.box_layout(gc).bit_eq(&BoxLayout::ZERO));
    assert!(st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 1);

    // Releasing a flagged parked hidden slot during `PartialFlattening` and aborting leaves
    // `hidden_cleared_count` exact at `0` with no underflow on subsequent clears.
    let mut parked_s = hidden_s.clone();
    parked_s.set_hidden(true);
    let mut root_s2 = LayoutStyle::rune_base(FlexDirection::Column);
    root_s2.set_size(Size::new(length(300.0), length(200.0)));
    st.begin_commit();
    st.reuse_slot(gc, 2);
    st.reuse_slot(panel, 1);
    let m = st.begin_children();
    let (parked_h, _) = st.sync_node(20, 3, parked_s, None, false, m, false);
    let m = st.begin_children();
    st.push_child(panel);
    st.push_child(parked_h);
    let _ = st.sync_node(1, 0, root_s2.clone(), None, false, m, true);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    assert_eq!(st.hidden_cleared_count(), 2);

    st.begin_commit();
    st.reuse_slot(gc, 2);
    st.reuse_slot(panel, 1);
    let m = st.begin_children();
    st.push_child(panel);
    let _ = st.sync_node(1, 0, root_s2, None, false, m, true);
    st.stage_park_slots(&[parked_h], |_| true, |_| false);
    st.finish_flatten();
    st.commit_staged_park_slots(&[parked_h]);
    assert!(st.meta[parked_h.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 2);

    st.begin_partial_commit([root]);
    st.release_parked_slots([(20, parked_h)]);
    assert_eq!(st.hidden_cleared_count(), 1);
    st.abort_partial_commit();
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    assert!(!st.meta[parked_h.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 0);

    // Root-level `commit_root_layout` writing non-zero inset also clears `HIDDEN_CLEARED_BIT`.
    hidden_s.set_padding_all(6.0);
    st.set_style_and_mark_ancestors(panel, hidden_s, [root]);
    st.compute_layout(panel, Size::MAX_CONTENT, leaf);
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 0);
}

#[test]
fn abort_full_commit_does_not_restore_stale_hidden_cleared_bit() {
    let mut st = LayoutStore::new();
    let leaf = |inp, _ctx: Option<usize>, s: &LayoutStyle| crate::compute_leaf_layout(inp, s, |_, _| Size::ZERO);
    let mut child_s = LayoutStyle::rune_base(FlexDirection::Row);
    child_s.set_size(Size::new(length(40.0), length(20.0)));
    let mut panel_s = LayoutStyle::rune_base(FlexDirection::Column);
    panel_s.set_size(Size::new(length(120.0), length(60.0)));
    let mut hidden_s = panel_s.clone();
    hidden_s.set_hidden(true);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(300.0), length(200.0)));

    st.begin_commit();
    let m = st.begin_children();
    let (panel, _) = st.sync_node(2, 1, hidden_s, None, false, m, false);
    let m = st.begin_children();
    st.push_child(panel);
    let (root, _) = st.sync_node(1, 0, root_s.clone(), None, false, m, true);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    assert!(st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 1);

    // Showing `panel` drops `hidden_cleared_count` to `0`; aborting must not restore a stale bit.
    let sync_shown = |st: &mut LayoutStore| {
        st.begin_commit();
        let m = st.begin_children();
        let (child, _) = st.sync_node(3, 2, child_s.clone(), None, false, m, false);
        let m = st.begin_children();
        st.push_child(child);
        let _ = st.sync_node(2, 1, panel_s.clone(), None, false, m, true);
        let m = st.begin_children();
        st.push_child(panel);
        let _ = st.sync_node(1, 0, root_s.clone(), None, false, m, true);
        child
    };
    sync_shown(&mut st);
    assert_eq!(st.hidden_cleared_count(), 0);
    st.abort_full_commit();
    assert!(!st.meta[panel.0 as usize].is_hidden_cleared());
    assert_eq!(st.hidden_cleared_count(), 0);

    let child = sync_shown(&mut st);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, leaf);
    assert_eq!((st.box_layout(panel).w, st.box_layout(child).h, st.hidden_cleared_count()), (120.0, 20.0, 0));
}
#[test]
fn frame_stacks_unwind_restores_buffers_and_cold_only_partial_abort() {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::AtomicBool;

    static PANIC_NOW: AtomicBool = AtomicBool::new(true);
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
    leaf_s.set_size(Size::new(length(40.0), length(20.0)));
    let m = st.begin_children();
    let (leaf, _) = st.sync_node(10, 10, leaf_s, Some(1), false, m, false);
    let mut col_s = LayoutStyle::rune_base(FlexDirection::Column);
    col_s.set_size(Size::new(length(80.0), length(40.0)));
    let m = st.begin_children();
    st.push_child(leaf);
    let (col, _) = st.sync_node(11, 11, col_s, None, false, m, false);
    let mut row_s = LayoutStyle::rune_base(FlexDirection::Row);
    row_s.set_size(Size::new(length(120.0), length(60.0)));
    let m = st.begin_children();
    st.push_child(col);
    let (row, _) = st.sync_node(12, 12, row_s, None, false, m, false);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_size(Size::new(length(200.0), length(100.0)));
    root_s.set_padding_all(10.0);
    let m = st.begin_children();
    st.push_child(row);
    let (root, _) = st.sync_node(1, 0, root_s.clone(), None, false, m, false);
    st.finish_flatten();

    PANIC_NOW.store(true, Ordering::Relaxed);
    let res = catch_unwind(AssertUnwindSafe(|| {
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(10) && PANIC_NOW.load(Ordering::Relaxed) {
                panic!("simulated unwind inside nested fast_col/fast_row");
            }
            crate::compute_leaf_layout(inp, s, |_, _| Size::ZERO)
        });
    }));
    assert!(res.is_err());
    // ActiveSolve::drop must restore the FrameStacks allocation and clear all side-stacks.
    assert!(st.scratch.frames.work.capacity() > 0);
    assert!(st.scratch.frames.work.is_empty());
    assert!(st.scratch.frames.fast_col.is_empty());
    assert!(st.scratch.frames.fast_row.is_empty());
    assert!(st.scratch.frames.flex.is_empty());
    assert!(st.scratch.frames.oof.is_empty());
    assert!(st.scratch.heap_bytes() > 0);

    PANIC_NOW.store(false, Ordering::Relaxed);
    st.compute_layout(root, Size::MAX_CONTENT, |inp, _ctx, s| {
        crate::compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    });
    assert_eq!((st.box_layout(leaf).w, st.box_layout(leaf).h), (40.0, 20.0));
    assert!(st.storage_stats().cold_aux_bytes >= st.scratch.heap_bytes());

    // `root` is 200x100 with padding 10 and a 120x60 child -> overflow_rect != size -> ColdOnly.
    let saved_ov = st.cache_overflow[root.0 as usize];
    assert_ne!(saved_ov, crate::NO_OVERFLOW);
    assert_ne!(saved_ov & (1u32 << 31), 0);
    assert_eq!(st.cache_overflows.entries.len(), 0);
    let saved_content = st.content_size(root);
    let saved_live = st.cache_overflows.live_count();

    // Partial-commit mutation followed by abort must restore the ColdOnly handle & payload.
    st.begin_partial_commit([root]);
    let mut dirty_s = root_s;
    dirty_s.set_padding_all(4.0);
    let m = st.begin_children();
    st.push_child(row);
    let _ = st.sync_node(1, 0, dirty_s, None, false, m, false);
    assert_eq!(st.cache_overflow[root.0 as usize], crate::NO_OVERFLOW);
    st.abort_partial_commit();
    assert_eq!(st.cache_overflow[root.0 as usize], saved_ov);
    assert_eq!(st.cache_overflows.live_count(), saved_live);
    assert_eq!(st.content_size(root), saved_content);

    st.trim_in_place(true);
    assert_eq!(st.scratch.heap_bytes(), 0);
}
