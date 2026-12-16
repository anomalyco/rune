//! CSS Flexbox solver integration tests.

use rune_layout::prelude::*;
use rune_layout::{ScrollCullTarget, compute_leaf_layout};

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

#[test]
fn row_and_col_fast_paths_with_gap_and_padding() {
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m = store.begin_children();
    let (a, _) = store.sync_node(2, 1, fixed_style(50.0, 20.0), None, false, m, false);
    let m2 = store.begin_children();
    let (b, _) = store.sync_node(3, 2, fixed_style(70.0, 30.0), None, false, m2, false);
    let rm = store.begin_children();
    store.push_child(a);
    store.push_child(b);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_padding_all(10.0);
    rs.set_gap(8.0, 4.0);
    rs.set_align_items(AlignItems::CENTER);
    let (root, _) = store.sync_node(1, 0, rs, None, false, rm, false);
    store.finish_flatten();

    store.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let rl = store.box_layout(root);
    let al = store.box_layout(a);
    let bl = store.box_layout(b);
    approx(rl.w, 10.0 + 50.0 + 8.0 + 70.0 + 10.0);
    approx(rl.h, 10.0 + 30.0 + 10.0);
    approx(al.x, 10.0);
    approx(al.y, 15.0);
    approx(bl.x, 68.0);
    approx(bl.y, 10.0);
    assert_eq!(rl.inset, [10.0, 10.0, 10.0, 10.0]);
}

#[test]
fn grow_shrink_and_freeze_loop_clamp() {
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m = store.begin_children();
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
    s1.set_grow(1.0);
    s1.set_max_width(length(80.0));
    s1.set_height(length(20.0));
    let (c1, _) = store.sync_node(2, 1, s1, None, false, m, false);

    let m = store.begin_children();
    let mut s2 = LayoutStyle::rune_base(FlexDirection::Row);
    s2.set_grow(1.0);
    s2.set_height(length(20.0));
    let (c2, _) = store.sync_node(3, 2, s2, None, false, m, false);

    let rm = store.begin_children();
    store.push_child(c1);
    store.push_child(c2);
    let (root, _) = store.sync_node(1, 0, fixed_style(300.0, 40.0), None, false, rm, false);
    store.finish_flatten();

    store.compute_layout(root, Size::new(AvailableSpace::Definite(300.0), AvailableSpace::Definite(40.0)), def_leaf);
    approx(store.box_layout(c1).w, 80.0);
    approx(store.box_layout(c2).w, 220.0);
    approx(store.box_layout(c2).x, 80.0);

    // Shrink test: two 200px items with shrink 1 and min-width 0 inside 300px -> 150px each.
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let mut kids = Vec::new();
    for k in 0..2u64 {
        let m = st2.begin_children();
        let mut s = fixed_style(200.0, 20.0);
        s.set_flex_shrink(1.0);
        s.set_min_width(length(0.0));
        kids.push(st2.sync_node(k + 2, (k + 1) as u32, s, None, false, m, false).0);
    }
    let rm = st2.begin_children();
    for &c in &kids { st2.push_child(c); }
    let (r, _) = st2.sync_node(1, 0, fixed_style(300.0, 20.0), None, false, rm, false);
    st2.finish_flatten();
    st2.compute_layout(r, Size::MAX_CONTENT, def_leaf);
    approx(st2.box_layout(kids[0]).w, 150.0);
    approx(st2.box_layout(kids[1]).w, 150.0);
}

#[test]
fn flex_wrap_and_align_content_and_order() {
    let mut store = LayoutStore::new();
    store.begin_commit();
    let mut kids = Vec::new();
    let orders = [2, 0, 1];
    for (i, &ord) in orders.iter().enumerate() {
        let m = store.begin_children();
        let mut s = fixed_style(60.0, 20.0);
        s.set_order(ord);
        kids.push(store.sync_node(i as u64 + 2, i as u32 + 1, s, None, false, m, false).0);
    }
    let rm = store.begin_children();
    for &c in &kids { store.push_child(c); }
    let mut rs = fixed_style(130.0, 100.0);
    rs.set_flex_wrap(FlexWrap::Wrap);
    rs.set_gap(10.0, 5.0);
    rs.set_align_content(AlignContent::SPACE_BETWEEN);
    let (root, _) = store.sync_node(1, 0, rs, None, false, rm, false);
    store.finish_flatten();

    store.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // Order: kids[1] (0), kids[2] (1) on line 0; kids[0] (2) wraps to line 1 at bottom (100 - 20 = 80).
    approx(store.box_layout(kids[1]).x, 0.0);
    approx(store.box_layout(kids[1]).y, 0.0);
    approx(store.box_layout(kids[2]).x, 70.0);
    approx(store.box_layout(kids[2]).y, 0.0);
    approx(store.box_layout(kids[0]).x, 0.0);
    approx(store.box_layout(kids[0]).y, 80.0);
}

#[test]
fn flex_reverse_and_justify_content() {
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m = store.begin_children();
    let (a, _) = store.sync_node(2, 1, fixed_style(40.0, 10.0), None, false, m, false);
    let m = store.begin_children();
    let (b, _) = store.sync_node(3, 2, fixed_style(60.0, 10.0), None, false, m, false);
    let rm = store.begin_children();
    store.push_child(a);
    store.push_child(b);
    let mut rs = fixed_style(200.0, 20.0);
    rs.set_flex_direction(FlexDirection::RowReverse);
    rs.set_justify_content(JustifyContent::SPACE_BETWEEN);
    let (root, _) = store.sync_node(1, 0, rs, None, false, rm, false);
    store.finish_flatten();

    store.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(store.box_layout(b).x, 0.0);
    approx(store.box_layout(a).x, 160.0);
}

#[test]
fn flex_baseline_alignment_and_contain_suppression() {
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m = store.begin_children();
    let (a, _) = store.sync_node(2, 1, fixed_style(40.0, 30.0), Some(1), false, m, false);
    let m = store.begin_children();
    let (b, _) = store.sync_node(3, 2, fixed_style(40.0, 20.0), Some(2), false, m, false);
    let rm = store.begin_children();
    store.push_child(a);
    store.push_child(b);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_align_items(AlignItems::BASELINE);
    let (root, _) = store.sync_node(1, 0, rs, None, false, rm, false);
    store.finish_flatten();

    store.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, st| {
        let mut out = compute_leaf_layout(inp, st, |_, _| Size::ZERO);
        out.baselines.first = match ctx {
            Some(1) => Some(24.0),
            Some(2) => Some(10.0),
            _ => None,
        };
        out
    });
    // `b` shifts down by 24 - 10 = 14 so both baselines sit at y = 24.
    approx(store.box_layout(a).y, 0.0);
    approx(store.box_layout(b).y, 14.0);
    approx(store.box_layout(root).h, 34.0);
    approx(store.first_baseline(root).unwrap(), 24.0);

    // Contain::LAYOUT suppresses reported baseline.
    let mut rs2 = store.style(root).clone();
    rs2.set_contain(Contain::LAYOUT);
    store.set_style_and_mark_ancestors(root, rs2, []);
    store.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, st| {
        let mut out = compute_leaf_layout(inp, st, |_, _| Size::ZERO);
        out.baselines.first = match ctx { Some(1) => Some(24.0), Some(2) => Some(10.0), _ => None };
        out
    });
    assert_eq!(store.first_baseline(root), None);
}

#[test]
fn aspect_ratio_post_clamp_and_fit_content_row_and_whole_rows() {
    // Aspect ratio 2:1 with width 400 clamped to max_width 100 -> height 50 (not 200).
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_width(length(400.0));
    s.set_max_width(length(100.0));
    s.set_aspect_ratio(Some(2.0));
    let (leaf, _) = st.sync_node(2, 1, s, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(leaf);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
    root_s.set_align_items(AlignItems::FLEX_START);
    let (root, _) = st.sync_node(1, 0, root_s, None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(leaf).w, 100.0);
    approx(st.box_layout(leaf).h, 50.0);

    // whole_rows rounds fractional child heights.
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let m = st2.begin_children();
    let (c, _) = st2.sync_node(2, 1, fixed_style(50.0, 10.6), None, false, m, false);
    let rm = st2.begin_children();
    st2.push_child(c);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
    rs.set_whole_rows();
    let (r, _) = st2.sync_node(1, 0, rs, None, false, rm, false);
    st2.finish_flatten();
    st2.compute_layout(r, Size::MAX_CONTENT, def_leaf);
    approx(st2.box_layout(c).h, 11.0);
    approx(st2.box_layout(r).h, 11.0);
}

#[test]
fn fit_content_row_clamps_shrinkable_child_to_available_width() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut child_s = LayoutStyle::rune_base(FlexDirection::Row);
    child_s.set_flex_shrink(1.0);
    child_s.set_min_width(length(0.0));
    let (leaf, _) = st.sync_node(3, 2, child_s, Some(1), false, m, false);
    let rm = st.begin_children();
    st.push_child(leaf);
    let row_s = LayoutStyle::rune_base(FlexDirection::Row);
    let (row, _) = st.sync_node(2, 1, row_s, None, false, rm, false);
    let root_m = st.begin_children();
    st.push_child(row);
    let mut col_s = fixed_style(120.0, 100.0);
    col_s.set_flex_direction(FlexDirection::Column);
    col_s.set_align_items(AlignItems::FLEX_START);
    let (root, _) = st.sync_node(1, 0, col_s, None, false, root_m, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |_, avail| {
            if ctx == Some(2) {
                match avail.width {
                    AvailableSpace::MinContent => Size::new(30.0, 20.0),
                    AvailableSpace::MaxContent => Size::new(300.0, 20.0),
                    AvailableSpace::Definite(w) => Size::new(w.min(300.0), 20.0),
                }
            } else {
                Size::ZERO
            }
        })
    });
    approx(st.box_layout(row).w, 120.0);
    approx(st.box_layout(leaf).w, 120.0);
}

#[test]
fn scroll_cull_defers_offscreen_rows() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut rows = Vec::new();
    for i in 0..100u32 {
        let lm = st.begin_children();
        let (inner, _) = st.sync_node(1000 + i as u64, 200 + i, fixed_style(80.0, 10.0), Some(i as u64 + 1), false, lm, false);
        let rm = st.begin_children();
        st.push_child(inner);
        let (row, _) = st.sync_node(100 + i as u64, 1 + i, fixed_style(200.0, 20.0), None, false, rm, false);
        rows.push(row);
    }
    let root_m = st.begin_children();
    for &r in &rows { st.push_child(r); }
    let mut ls = fixed_style(200.0, 100.0);
    ls.set_flex_direction(FlexDirection::Column);
    ls.set_overflow(Overflow::Visible, Overflow::Scroll);
    let (list, _) = st.sync_node(1, 0, ls, None, false, root_m, false);
    st.finish_flatten();

    st.set_scroll_cull_targets(vec![ScrollCullTarget::new(list, list, 0.0, 0.5, false, vec![99])]);
    let mut measured = 0usize;
    st.compute_layout(list, Size::MAX_CONTENT, |inp, ctx, s| {
        if ctx.is_some() { measured += 1; }
        compute_leaf_layout(inp, s, |_, _| Size::new(80.0, 10.0))
    });
    let res = st.scroll_cull_targets()[0].result.expect("cull result recorded");
    assert!(res.culled_count >= 80, "expected >=80 culled, got {}", res.culled_count);
    assert!(measured < 20, "expected <20 measured, got {measured}");
    approx(st.box_layout(rows[50]).y, 1000.0);
}

#[test]
fn content_box_and_hidden_child() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut cb = fixed_style(100.0, 40.0);
    cb.set_box_sizing(BoxSizing::ContentBox);
    cb.set_padding_all(10.0);
    let (c1, _) = st.sync_node(2, 1, cb, None, false, m, false);
    let m = st.begin_children();
    let mut hid = fixed_style(500.0, 500.0);
    hid.set_hidden(true);
    let (c2, _) = st.sync_node(3, 2, hid, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c1);
    st.push_child(c2);
    let (root, _) = st.sync_node(1, 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(c1).w, 120.0);
    approx(st.box_layout(c1).h, 60.0);
    approx(st.box_layout(c2).w, 0.0);
    approx(st.box_layout(root).w, 120.0);
}
#[test]
fn flex_auto_margins_wrap_reverse_column_reverse_and_rtl() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut c1s = fixed_style(40.0, 20.0);
    c1s.set_margin(Rect { left: auto(), right: auto(), top: auto(), bottom: auto() });
    let (c1, _) = st.sync_node(2, 1, c1s, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c1);
    let (root, _) = st.sync_node(1, 0, fixed_style(200.0, 100.0), None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    approx(st.box_layout(c1).x, 80.0);
    approx(st.box_layout(c1).y, 40.0);

    // ColumnReverse
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let m = st2.begin_children();
    let (a, _) = st2.sync_node(2, 1, fixed_style(20.0, 30.0), None, false, m, false);
    let m = st2.begin_children();
    let (b, _) = st2.sync_node(3, 2, fixed_style(20.0, 40.0), None, false, m, false);
    let rm = st2.begin_children();
    st2.push_child(a);
    st2.push_child(b);
    let mut rs = fixed_style(50.0, 100.0);
    rs.set_flex_direction(FlexDirection::ColumnReverse);
    let (r, _) = st2.sync_node(1, 0, rs, None, false, rm, false);
    st2.finish_flatten();
    st2.compute_layout(r, Size::MAX_CONTENT, def_leaf);
    approx(st2.box_layout(a).y, 70.0);
    approx(st2.box_layout(b).y, 30.0);

    // WrapReverse
    let mut st3 = LayoutStore::new();
    st3.begin_commit();
    let m = st3.begin_children();
    let (a, _) = st3.sync_node(2, 1, fixed_style(60.0, 20.0), None, false, m, false);
    let m = st3.begin_children();
    let (b, _) = st3.sync_node(3, 2, fixed_style(60.0, 20.0), None, false, m, false);
    let rm = st3.begin_children();
    st3.push_child(a);
    st3.push_child(b);
    let mut rs = fixed_style(100.0, 100.0);
    rs.set_flex_wrap(FlexWrap::WrapReverse);
    rs.set_align_content(AlignContent::FLEX_START);
    let (r, _) = st3.sync_node(1, 0, rs, None, false, rm, false);
    st3.finish_flatten();
    st3.compute_layout(r, Size::MAX_CONTENT, def_leaf);
    approx(st3.box_layout(a).y, 80.0);
    approx(st3.box_layout(b).y, 60.0);

    // RTL row + relative inset
    let mut st4 = LayoutStore::new();
    st4.begin_commit();
    let m = st4.begin_children();
    let mut s = fixed_style(50.0, 20.0);
    s.set_inset(Rect { left: auto(), right: length(5.0), top: length(3.0), bottom: auto() });
    let (a, _) = st4.sync_node(2, 1, s, None, false, m, false);
    let rm = st4.begin_children();
    st4.push_child(a);
    let mut rs = fixed_style(200.0, 40.0);
    rs.set_direction(Direction::Rtl);
    let (r, _) = st4.sync_node(1, 0, rs, None, false, rm, false);
    st4.finish_flatten();
    st4.compute_layout(r, Size::MAX_CONTENT, def_leaf);
    approx(st4.box_layout(a).x, 145.0);
    approx(st4.box_layout(a).y, 3.0);
}