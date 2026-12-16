//! Regression tests covering all 10 P1 correctness/complexity fixes and 7 P2 parity/reliability fixes.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};

use rune_layout::prelude::*;
use rune_layout::{ScrollCullTarget, compute_leaf_layout};

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() <= 1e-2, "expected {b}, got {a} (diff {})", (a - b).abs());
}

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn fixed(w: f32, h: f32) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_size(Size::new(length(w), length(h)));
    s
}

// P1 #1: Hiding and restoring a nested container must not return stale zero-sized grandchildren.
#[test]
fn p1_01_hide_show_clears_descendant_caches_and_restores_grandchildren() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (gc, _) = st.sync_node(4, 3, fixed(40.0, 20.0), None, false, m, false);
    let m = st.begin_children();
    st.push_child(gc);
    let (mid, _) = st.sync_node(3, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false);
    let m = st.begin_children();
    st.push_child(mid);
    let mut panel_s = LayoutStyle::rune_base(FlexDirection::Row);
    panel_s.set_padding_all(5.0);
    let (panel, _) = st.sync_node(2, 1, panel_s.clone(), None, false, m, false);
    let rm = st.begin_children();
    st.push_child(panel);
    let (root, _) = st.sync_node(1, 0, fixed(200.0, 200.0), None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 40.0);
    assert!(st.has_cached_layout(mid));

    // Hide panel -> clears boxes AND caches of mid and gc.
    let mut hidden = panel_s.clone();
    hidden.set_hidden(true);
    st.set_style_and_mark_ancestors(panel, hidden, [root]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 0.0);
    assert!(!st.has_cached_layout(mid), "descendant cache must be cleared on hide");
    assert!(!st.has_cached_layout(gc), "grandchild cache must be cleared on hide");

    // Unhide panel -> grandchild must restore to 40x20, not stay 0x0 from stale cache.
    st.set_style_and_mark_ancestors(panel, panel_s, [root]);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(gc).w, 40.0);
    approx(st.box_layout(gc).h, 20.0);
    approx(st.box_layout(panel).w, 50.0);
}

// P1 #2: Flex OOF collection runs with linear O(N) cursor even with large child counts & CSS `order`.
#[test]
fn p1_02_flex_linear_oof_collection_preserves_order_and_scales() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut kids = Vec::new();
    const N: u32 = 2000;
    for i in 0..N {
        let mut s = fixed(10.0, 10.0);
        let child_m = if i == N - 1 {
            s.set_position(Position::Static);
            s.set_order(-1);
            let am = st.begin_children();
            let mut abs = fixed(7.0, 9.0);
            abs.set_absolute_inset(Rect { left: length(3.0), right: auto(), top: length(4.0), bottom: auto() });
            let (a, _) = st.sync_node(99_999, N + 10, abs, None, false, am, false);
            let cm = st.begin_children();
            st.push_child(a);
            cm
        } else {
            st.begin_children()
        };
        kids.push(st.sync_node(i as u64 + 2, i + 1, s, None, false, child_m, false).0);
    }
    let rm = st.begin_children();
    for &c in &kids { st.push_child(c); }
    let (root, _) = st.sync_node(1, 0, fixed(500.0, 100.0), None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // Locate the reordered item at x=0 and verify its absolute grandchild was resolved against root.
    approx(st.box_layout(kids[(N - 1) as usize]).x, 0.0);
    let gc_node = st.child_ids(kids[(N - 1) as usize]).next().unwrap();
    let gc_box = st.box_layout(SlotId::from_node(gc_node));
    approx(gc_box.x, 3.0);
    approx(gc_box.y, 4.0);
    approx(gc_box.w, 7.0);
}

// P1 #3: Grid max-content maximizes tracks and measures intrinsic children in `minmax(0, 1fr)`.
#[cfg(feature = "css-grid")]
#[test]
fn p1_03_grid_minmax_zero_fr_measures_intrinsic_child_and_maximizes() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (c, _) = st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), Some(1), false, m, false);
    let m = st.begin_children();
    let (c2, _) = st.sync_node(3, 2, fixed(10.0, 10.0), None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c);
    st.push_child(c2);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    // minmax(0, 1fr) + minmax(50, 150) under MaxContent -> 200px + 150px = 350px!
    gs.set_grid_column_tracks(&[
        GridTrack::from_min_share(0.0, 1.0),
        GridTrack::minmax(GridTrack::fixed(50.0), GridTrack::fixed(150.0)),
    ]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, _| if ctx == Some(1) { Size::new(200.0, 20.0) } else { Size::ZERO })
    });
    approx(st.box_layout(c).w, 200.0);
    approx(st.box_layout(root).w, 350.0);
}

// P1 #4: Nonuniform explicit rows `[20px, 40px]` + uniform implicit `30px` must bail out of uniform fast path.
#[cfg(feature = "css-grid")]
#[test]
fn p1_04_uniform_grid_bails_out_on_nonuniform_explicit_tracks() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut kids = Vec::new();
    for i in 0..3u64 {
        let m = st.begin_children();
        kids.push(st.sync_node(i + 2, i as u32 + 1, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false).0);
    }
    let rm = st.begin_children();
    for &c in &kids { st.push_child(c); }
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_grid_columns(&[(100.0, 0.0)]);
    gs.set_grid_rows(&[(20.0, 0.0), (40.0, 0.0)]);
    gs.set_grid_auto_rows(&[GridTrack::fixed(30.0)]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(kids[0]).h, 20.0);
    approx(st.box_layout(kids[1]).y, 20.0);
    approx(st.box_layout(kids[1]).h, 40.0);
    approx(st.box_layout(kids[2]).y, 60.0);
    approx(st.box_layout(kids[2]).h, 30.0);
}

// P1 #5: Uniform grid forwards child cell `oof_candidates` upward and disables incremental cache.
#[cfg(feature = "css-grid")]
#[test]
fn p1_05_uniform_grid_propagates_nested_oof_candidates() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let am = st.begin_children();
    let mut abs = fixed(12.0, 14.0);
    abs.set_absolute_inset(Rect { left: length(5.0), right: auto(), top: length(6.0), bottom: auto() });
    let (abs_slot, _) = st.sync_node(10, 3, abs, None, false, am, false);
    let cm = st.begin_children();
    st.push_child(abs_slot);
    let cell_s = LayoutStyle::default(); // Position::Static so abs_slot bubbles up to uniform grid!
    let (cell, _) = st.sync_node(2, 1, cell_s, None, false, cm, false);
    let gm = st.begin_children();
    st.push_child(cell);
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row); // Position::Relative CB
    gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
    gs.set_grid_rows(&[(50.0, 0.0)]);
    let (grid, _) = st.sync_node(1, 0, gs, None, false, gm, false);
    st.finish_flatten();

    st.compute_layout(grid, Size::MAX_CONTENT, def_leaf);
    let ab = st.box_layout(abs_slot);
    approx(ab.x, 5.0);
    approx(ab.y, 6.0);
    approx(ab.w, 12.0);
    approx(ab.h, 14.0);
}

// P1 #6: Nested `Position::Fixed` inside `Position::Absolute` bubbles to root containing block.
#[test]
fn p1_06_fixed_inside_absolute_reaches_root_containing_block() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let fm = st.begin_children();
    let mut fix = fixed(20.0, 10.0);
    fix.set_position(Position::Fixed);
    fix.set_inset(Rect { left: auto(), right: length(10.0), top: auto(), bottom: length(15.0) });
    let (fix_s, _) = st.sync_node(4, 3, fix, None, false, fm, false);
    let am = st.begin_children();
    st.push_child(fix_s);
    let mut abs = fixed(80.0, 60.0);
    abs.set_absolute_inset(Rect { left: length(20.0), right: auto(), top: length(20.0), bottom: auto() });
    let (abs_s, _) = st.sync_node(3, 2, abs, None, false, am, false);
    let mm = st.begin_children();
    st.push_child(abs_s);
    let mut mid = fixed(150.0, 120.0);
    mid.set_position(Position::Relative);
    let (mid_s, _) = st.sync_node(2, 1, mid, None, false, mm, false);
    let rm = st.begin_children();
    st.push_child(mid_s);
    let (root, _) = st.sync_node(1, 0, fixed(400.0, 300.0), None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let fb = st.box_layout(fix_s);
    // Relative to root (400x300), not abs (80x60) or mid (150x120)!
    approx(fb.x, 370.0);
    approx(fb.y, 275.0);

    // Also verify root -> abs -> fixed (resolves directly inside root's OOF loop).
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let fm = st2.begin_children();
    let mut f2 = fixed(10.0, 10.0);
    f2.set_position(Position::Fixed);
    f2.set_inset(Rect { left: auto(), right: length(5.0), top: auto(), bottom: length(5.0) });
    let (fs2, _) = st2.sync_node(3, 2, f2, None, false, fm, false);
    let am = st2.begin_children();
    st2.push_child(fs2);
    let mut a2 = fixed(40.0, 40.0);
    a2.set_absolute_inset(Rect { left: length(10.0), right: auto(), top: length(10.0), bottom: auto() });
    let (as2, _) = st2.sync_node(2, 1, a2, None, false, am, false);
    let rm = st2.begin_children();
    st2.push_child(as2);
    let (r2, _) = st2.sync_node(1, 0, fixed(200.0, 100.0), None, false, rm, false);
    st2.finish_flatten();
    st2.compute_layout(r2, Size::MAX_CONTENT, def_leaf);
    approx(st2.box_layout(fs2).x, 185.0);
    approx(st2.box_layout(fs2).y, 85.0);
}

// P1 #7: OOF grid-area child with `GridPlacement::Span` (`set_grid_place(1, 1, 0, 1)`).
#[cfg(feature = "css-grid")]
#[test]
fn p1_07_oof_grid_area_resolves_span() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut oof = LayoutStyle::rune_base(FlexDirection::Row);
    oof.set_absolute_inset(Rect { left: length(0.0), right: length(0.0), top: length(0.0), bottom: length(0.0) });
    oof.set_grid_place(1, 1, 0, 1);
    let (abs_c, _) = st.sync_node(2, 1, oof, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(abs_c);
    let mut gs = fixed(300.0, 100.0);
    gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0), (100.0, 0.0)]);
    gs.set_grid_rows(&[(40.0, 0.0), (60.0, 0.0)]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let b = st.box_layout(abs_c);
    approx(b.x, 100.0);
    approx(b.w, 100.0);
    approx(b.y, 0.0);
    approx(b.h, 40.0);
}

// P1 #8: Scroll culling rejects conflicting flex-basis / relative inset and records actual `list_top`.
#[test]
fn p1_08_scroll_cull_rejects_unsupported_and_computes_list_top() {
    // (a) Conflicting flex-basis must bail out of culling.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut rows = Vec::new();
    for i in 0..70u32 {
        let m = st.begin_children();
        let mut s = fixed(100.0, 20.0);
        if i == 10 { s.set_flex_basis(length(40.0)); }
        rows.push(st.sync_node(i as u64 + 10, i + 2, s, None, false, m, false).0);
    }
    let rm = st.begin_children();
    for &r in &rows { st.push_child(r); }
    let mut ls = fixed(100.0, 80.0);
    ls.set_flex_direction(FlexDirection::Column);
    ls.set_overflow(Overflow::Visible, Overflow::Scroll);
    let (list, _) = st.sync_node(1, 0, ls, None, false, rm, false);
    st.finish_flatten();
    st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, list, 0.0, 0.0, false, vec![])]);
    st.compute_layout(list, Size::MAX_CONTENT, def_leaf);
    assert!(st.scroll_cull_targets()[0].result.is_none(), "conflicting flex-basis must bail out");
    approx(st.box_layout(rows[10]).h, 40.0);

    // (b) Relative inset must bail out.
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let mut rows = Vec::new();
    for i in 0..70u32 {
        let m = st2.begin_children();
        let mut s = fixed(100.0, 20.0);
        if i == 5 { s.set_inset(Rect { left: length(7.0), right: auto(), top: auto(), bottom: auto() }); }
        rows.push(st2.sync_node(i as u64 + 10, i + 2, s, None, false, m, false).0);
    }
    let rm = st2.begin_children();
    for &r in &rows { st2.push_child(r); }
    let mut ls = fixed(100.0, 80.0);
    ls.set_flex_direction(FlexDirection::Column);
    ls.set_overflow(Overflow::Visible, Overflow::Scroll);
    let (list, _) = st2.sync_node(1, 0, ls, None, false, rm, false);
    st2.finish_flatten();
    st2.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, list, 0.0, 0.0, false, vec![])]);
    st2.compute_layout(list, Size::MAX_CONTENT, def_leaf);
    assert!(st2.scroll_cull_targets()[0].result.is_none(), "relative inset must bail out");

    // (c) Nested list inside padded viewport records list_top = vp_top_inset + list_margin_top.
    let mut st3 = LayoutStore::new();
    st3.begin_commit();
    let mut rows = Vec::new();
    for i in 0..70u32 {
        let m = st3.begin_children();
        rows.push(st3.sync_node(i as u64 + 10, i + 2, fixed(100.0, 20.0), None, false, m, false).0);
    }
    let lm = st3.begin_children();
    for &r in &rows { st3.push_child(r); }
    let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
    ls.set_width(length(100.0));
    ls.set_margin_top(12.0);
    let (list, _) = st3.sync_node(2, 1, ls, None, false, lm, false);
    let vm = st3.begin_children();
    st3.push_child(list);
    let mut vp_s = fixed(140.0, 100.0);
    vp_s.set_flex_direction(FlexDirection::Column);
    vp_s.set_pad_top(18.0);
    vp_s.set_overflow(Overflow::Visible, Overflow::Scroll);
    let (vp, _) = st3.sync_node(1, 0, vp_s, None, false, vm, false);
    st3.finish_flatten();
    st3.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, vp, 0.0, 1.0, false, vec![])]);
    st3.compute_layout(vp, Size::MAX_CONTENT, def_leaf);
    let res = st3.scroll_cull_targets()[0].result.expect("nested cull should run");
    approx(res.list_top, 30.0);
}

// P1 #9: Block child with `BoxSizing::ContentBox` adds padding + border to raw width/height.
#[cfg(feature = "block-layout")]
#[test]
fn p1_09_block_content_box_child_adds_padding_and_border() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut c = fixed(100.0, 40.0);
    c.set_display(Display::Block);
    c.set_box_sizing(BoxSizing::ContentBox);
    c.set_padding_all(10.0);
    c.set_border([2.0, 3.0, 4.0, 5.0]);
    let (child, _) = st.sync_node(2, 1, c, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(child);
    let mut rs = LayoutStyle::default();
    rs.set_display(Display::FlowRoot);
    rs.set_width(length(300.0));
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(child).w, 128.0);
    approx(st.box_layout(child).h, 66.0);
}

// P2 #1: fast_row / fast_col handle SelfEnd and export the baseline participant's baseline.
#[test]
fn p2_01_fast_row_col_self_end_and_baseline_participant() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut s0 = fixed(30.0, 20.0);
    s0.set_align_self(Some(AlignSelf::SELF_END));
    let (c0, _) = st.sync_node(2, 1, s0, Some(1), false, m, false);
    let m = st.begin_children();
    let mut s1 = fixed(30.0, 20.0);
    s1.set_align_self(Some(AlignSelf::BASELINE));
    let (c1, _) = st.sync_node(3, 2, s1, Some(2), false, m, false);
    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    let (root, _) = st.sync_node(1, 0, fixed(100.0, 60.0), None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        let mut out = compute_leaf_layout(inp, s, |_, _| Size::ZERO);
        out.baselines.first = match ctx { Some(1) => Some(18.0), Some(2) => Some(11.0), _ => None };
        out
    });
    approx(st.box_layout(c0).y, 40.0); // SelfEnd in 60px -> 40
    approx(st.box_layout(c1).y, 0.0);
    // Single baseline participant c1 (baseline 11) must be exported instead of c0 (40 + 18 = 58).
    approx(st.first_baseline(root).unwrap(), 11.0);

    // fast_col with SelfEnd aligns child to the right edge.
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let m = st2.begin_children();
    let mut sc = fixed(25.0, 15.0);
    sc.set_align_self(Some(AlignSelf::SELF_END));
    let (cc, _) = st2.sync_node(2, 1, sc, None, false, m, false);
    let rm = st2.begin_children();
    st2.push_child(cc);
    let mut cs = fixed(100.0, 50.0);
    cs.set_flex_direction(FlexDirection::Column);
    let (rc, _) = st2.sync_node(1, 0, cs, None, false, rm, false);
    st2.finish_flatten();
    st2.compute_layout(rc, Size::MAX_CONTENT, def_leaf);
    approx(st2.box_layout(cc).x, 75.0);
}

// P2 #2: Fractional flex-grow factors do not double-subtract gap.
#[test]
fn p2_02_fractional_flex_grow_no_double_gap_subtraction() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut kids = Vec::new();
    for i in 0..2u64 {
        let m = st.begin_children();
        let mut s = LayoutStyle::rune_base(FlexDirection::Row);
        s.set_grow(0.25);
        s.set_height(length(10.0));
        kids.push(st.sync_node(i + 2, i as u32 + 1, s, None, false, m, false).0);
    }
    let rm = st.begin_children();
    for &c in &kids { st.push_child(c); }
    let mut rs = fixed(100.0, 20.0);
    rs.set_gap(10.0, 0.0);
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(kids[0]).w, 22.5);
    approx(st.box_layout(kids[1]).w, 22.5);
}

// P2 #3: Uniform grid recomputes overflow bounds cleanly when a cell shrinks.
#[cfg(feature = "css-grid")]
#[test]
fn p2_03_uniform_grid_shrink_recomputes_overflow_bounds() {
    let mut st = LayoutStore::new();
    let build = |st: &mut LayoutStore, big: bool| {
        st.begin_commit();
        let m = st.begin_children();
        let mut s0 = fixed(if big { 250.0 } else { 40.0 }, if big { 180.0 } else { 20.0 });
        s0.set_align_self(Some(AlignSelf::START));
        s0.set_justify_self(Some(JustifySelf::START));
        let (c0, d0) = st.sync_node(2, 1, s0, None, false, m, false);
        let m = st.begin_children();
        let mut s1 = fixed(30.0, 15.0);
        s1.set_align_self(Some(AlignSelf::START));
        s1.set_justify_self(Some(JustifySelf::START));
        let (c1, d1) = st.sync_node(3, 2, s1, None, false, m, false);
        let rm = st.begin_children();
        st.push_child(c0);
        st.push_child(c1);
        let mut gs = fixed(200.0, 100.0);
        gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
        gs.set_grid_rows(&[(50.0, 0.0)]);
        gs.set_overflow(Overflow::Scroll, Overflow::Scroll);
        let (root, _) = st.sync_node(1, 0, gs, None, false, rm, d0 || d1);
        st.finish_flatten();
        root
    };
    let root = build(&mut st, true);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.content_size(root).width, 250.0);
    approx(st.content_size(root).height, 180.0);

    let root = build(&mut st, false);
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // Cell 1 is at x=100..130, y=0..15; cell 0 is at x=0..40, y=0..20.
    approx(st.content_size(root).width, 130.0);
    approx(st.content_size(root).height, 20.0);
}

// P2 #4: `DetailedGridInfo` item lines are 1-based.
#[cfg(feature = "css-grid")]
#[test]
fn p2_04_detailed_grid_info_item_lines_are_one_based() {
    let mut st = LayoutStore::new();
    st.set_retain_grid_info(true);
    st.begin_commit();
    let m = st.begin_children();
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_grid_place(0, 1, 0, 2);
    let (c, _) = st.sync_node(2, 1, s, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c);
    let mut gs = fixed(200.0, 100.0);
    gs.set_grid_columns(&[(100.0, 0.0), (100.0, 0.0)]);
    gs.set_grid_rows(&[(40.0, 0.0), (60.0, 0.0)]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let info = st.detailed_grid_info(root).unwrap();
    assert_eq!(info.items[0], DetailedGridItemsInfo { row_start: 1, row_end: 3, column_start: 1, column_end: 2 });
}

// P2 #5: `auto-fit` collapses ONLY empty tracks inside the auto-repeat range (preserves implicit tracks).
#[cfg(feature = "css-grid")]
#[test]
fn p2_05_auto_fit_preserves_empty_implicit_tracks() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut s0 = LayoutStyle::rune_base(FlexDirection::Row);
    s0.set_height(length(20.0));
    s0.set_grid_column(Line::new(line(1), line(2)));
    let (c0, _) = st.sync_node(2, 1, s0, None, false, m, false);
    // Explicit auto-fit in 400px with min 200px creates 2 explicit tracks (0..2).
    // Placing c1 at line 5 (col index 4) creates implicit tracks 2, 3 (empty!), 4 (occupied).
    let m = st.begin_children();
    let mut s1 = fixed(10.0, 20.0);
    s1.set_grid_column(Line::new(line(5), line(6)));
    let (c1, _) = st.sync_node(3, 2, s1, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    let mut gs = fixed(400.0, 50.0);
    gs.set_auto_fit_columns(200.0);
    gs.set_grid_auto_columns(&[GridTrack::fixed(50.0)]);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // Explicit col 1 collapsed, implicit cols 2 & 3 (50px each) stay!
    // c0 takes 200px (or remaining after 3*50=150 -> 250px), so c1 starts at c0.w + 100 >= 300.
    approx(st.box_layout(c0).w, 250.0);
    approx(st.box_layout(c1).x, 350.0);
}

// P2 #6: Empty `FlowRoot` leaves must NOT collapse margins through themselves.
#[cfg(feature = "block-layout")]
#[test]
fn p2_06_empty_flow_root_leaf_does_not_collapse_through() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut fr_leaf = LayoutStyle::default();
    fr_leaf.set_display(Display::FlowRoot);
    fr_leaf.set_margin_top(20.0);
    fr_leaf.set_margin_bottom(30.0);
    let (c_fr, _) = st.sync_node(2, 1, fr_leaf, None, false, m, false);
    let m = st.begin_children();
    let mut b = fixed(50.0, 10.0);
    b.set_display(Display::Block);
    b.set_margin_top(10.0);
    let (cb, _) = st.sync_node(3, 2, b, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c_fr);
    st.push_child(cb);
    let mut rs = LayoutStyle::default();
    rs.set_display(Display::FlowRoot);
    rs.set_width(length(100.0));
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // Without collapse-through: c_fr sits at y=20 (h=0), max(30, 10)=30 -> cb sits at y=50 (not 30!).
    approx(st.box_layout(c_fr).y, 20.0);
    approx(st.box_layout(cb).y, 50.0);
}

// P2 #7: Caught panic inside measure callback leaves store scratch clean for subsequent layouts.
#[test]
fn p2_07_caught_measure_panic_recovers_cleanly() {
    static SHOULD_PANIC: AtomicBool = AtomicBool::new(true);
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (leaf, _) = st.sync_node(3, 2, LayoutStyle::rune_base(FlexDirection::Row), Some(1), false, m, false);
    let m = st.begin_children();
    st.push_child(leaf);
    let (mid, _) = st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Column), None, false, m, false);
    let rm = st.begin_children();
    st.push_child(mid);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_padding_all(4.0);
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    let caught = catch_unwind(AssertUnwindSafe(|| {
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(2) && SHOULD_PANIC.load(Ordering::Relaxed) {
                panic!("simulated measure panic");
            }
            compute_leaf_layout(inp, s, |_, _| Size::new(25.0, 15.0))
        });
    }));
    assert!(caught.is_err());

    SHOULD_PANIC.store(false, Ordering::Relaxed);
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, _| if ctx == Some(2) { Size::new(25.0, 15.0) } else { Size::ZERO })
    });
    approx(st.box_layout(leaf).w, 25.0);
    approx(st.box_layout(root).w, 33.0);
    approx(st.box_layout(root).h, 23.0);
}