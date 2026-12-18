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
