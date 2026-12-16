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

#[test]
fn auto_cross_nowrap_and_wrap_do_not_stretch_child_to_ancestor_available_space() {
    // Auto-height Row (`NoWrap` and `Wrap`) must not pre-fill `known_dimensions.height` from
    // ancestor `available_space.height` during `Horizontal` probes.
    for wrap in [FlexWrap::NoWrap, FlexWrap::Wrap] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let cm = st.begin_children();
        let (child, _) =
            st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), Some(1), false, cm, false);
        let rm = st.begin_children();
        st.push_child(child);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(length(800.0));
        rs.set_flex_wrap(wrap);
        let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
        st.finish_flatten();

        let mut horiz_probes = 0usize;
        st.compute_layout(
            root,
            Size::new(AvailableSpace::Definite(800.0), AvailableSpace::Definite(600.0)),
            |inp, ctx, s| {
                if ctx == Some(1)
                    && inp.run_mode == RunMode::ComputeSize
                    && inp.axis == RequestedAxis::Horizontal
                {
                    assert_eq!(
                        inp.known_dimensions.height, None,
                        "auto-cross {wrap:?} must not pre-fill known height",
                    );
                    horiz_probes += 1;
                }
                compute_leaf_layout(inp, s, |_, _| Size::new(120.0, 20.0))
            },
        );
        assert!(horiz_probes >= 1);
        approx(st.box_layout(child).w, 120.0);
        approx(st.box_layout(child).h, 20.0);
        approx(st.box_layout(root).h, 20.0);
    }

    // Multi-line `Wrap` with a definite cross height also keeps `known_dimensions.height` unset
    // on the `Horizontal` basis probe, and `MaxContent` auto-width exercises container-main sizing.
    for (wrap, root_w, root_h, avail_w) in [
        (FlexWrap::Wrap, length(800.0), length(600.0), AvailableSpace::Definite(800.0)),
        (FlexWrap::NoWrap, auto(), auto(), AvailableSpace::MaxContent),
    ] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let cm = st.begin_children();
        let (child, _) =
            st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), Some(1), false, cm, false);
        let rm = st.begin_children();
        st.push_child(child);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_width(root_w);
        rs.set_height(root_h);
        rs.set_flex_wrap(wrap);
        let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
        st.finish_flatten();

        let mut horiz_probes = 0usize;
        st.compute_layout(root, Size::new(avail_w, AvailableSpace::Definite(600.0)), |inp, ctx, s| {
            if ctx == Some(1)
                && inp.run_mode == RunMode::ComputeSize
                && inp.axis == RequestedAxis::Horizontal
            {
                assert_eq!(inp.known_dimensions.height, None);
                horiz_probes += 1;
            }
            compute_leaf_layout(inp, s, |_, _| Size::new(120.0, 20.0))
        });
        assert!(horiz_probes >= 1);
    }

    // Auto-height `Row` inside a viewport `Column` under vertical resize `600 -> 620` triggers 0
    // re-measures on children's `Horizontal` probes.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let lm = st.begin_children();
    let (leaf, _) =
        st.sync_node(3, 2, LayoutStyle::rune_base(FlexDirection::Row), Some(1), false, lm, false);
    let rm = st.begin_children();
    st.push_child(leaf);
    let mut row_s = LayoutStyle::rune_base(FlexDirection::Row);
    row_s.set_width(length(800.0));
    let (row, _) = st.sync_node(2, 1, row_s, None, false, rm, false);
    let cm = st.begin_children();
    st.push_child(row);
    let mut col_s = LayoutStyle::rune_base(FlexDirection::Column);
    col_s.set_width(length(800.0));
    col_s.set_height(percent(1.0));
    let (root, _) = st.sync_node(1, 0, col_s, None, false, cm, false);
    st.finish_flatten();

    let mut horiz_probes = 0usize;
    let run = |st: &mut LayoutStore, h: f32, count: &mut usize| {
        st.compute_layout(
            root,
            Size::new(AvailableSpace::Definite(800.0), AvailableSpace::Definite(h)),
            |inp, ctx, s| {
                if ctx == Some(2)
                    && inp.run_mode == RunMode::ComputeSize
                    && inp.axis == RequestedAxis::Horizontal
                {
                    assert_ne!(inp.known_dimensions.height, Some(h));
                    *count += 1;
                }
                compute_leaf_layout(inp, s, |_, _| Size::new(120.0, 20.0))
            },
        );
    };
    run(&mut st, 600.0, &mut horiz_probes);
    assert!(horiz_probes >= 1);
    horiz_probes = 0;
    run(&mut st, 620.0, &mut horiz_probes);
    assert_eq!(horiz_probes, 0, "vertical resize 600 -> 620 must not re-measure Horizontal probes");
    approx(st.box_layout(row).h, 20.0);
    approx(st.box_layout(leaf).h, 20.0);
}

#[test]
fn fast_col_auto_width_ignores_percent_min_max_and_matches_compute_size() {
    let build = |force_fallback: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mk = |mut s: LayoutStyle| {
            if force_fallback {
                s.set_order(1);
            }
            s
        };
        let m = st.begin_children();
        let (a, _) = st.sync_node(2, 1, mk(fixed_style(200.0, 20.0)), None, false, m, false);
        let m = st.begin_children();
        let mut bs = fixed_style(50.0, 20.0);
        bs.set_min_width(percent(1.5));
        let (b, _) = st.sync_node(3, 2, mk(bs), None, false, m, false);
        let m = st.begin_children();
        let mut cs = fixed_style(80.0, 20.0);
        cs.set_max_width(percent(0.1));
        let (c, _) = st.sync_node(4, 3, mk(cs), None, false, m, false);
        let m = st.begin_children();
        let mut ds = LayoutStyle::rune_base(FlexDirection::Row);
        ds.set_height(length(2.0));
        ds.set_min_width(percent(2.0));
        let (d, _) = st.sync_node(5, 4, mk(ds), None, false, m, false);
        let rm = st.begin_children();
        for id in [a, b, c, d] {
            st.push_child(id);
        }
        let (col, _) =
            st.sync_node(1, 0, LayoutStyle::rune_base(FlexDirection::Column), None, false, rm, false);
        st.finish_flatten();
        (st, col, [a, b, c, d])
    };

    let (mut fast, f_col, f_kids) = build(false);
    let (mut slow, s_col, s_kids) = build(true);
    fast.compute_layout(f_col, Size::MAX_CONTENT, def_leaf);
    slow.compute_layout(s_col, Size::MAX_CONTENT, def_leaf);

    assert_eq!(fast.box_layout(f_kids[0]).w.to_bits(), 200.0f32.to_bits());
    assert_eq!(fast.box_layout(f_kids[1]).w.to_bits(), 50.0f32.to_bits());
    assert_eq!(fast.box_layout(f_kids[2]).w.to_bits(), 80.0f32.to_bits());
    assert_eq!(fast.box_layout(f_kids[3]).w.to_bits(), 200.0f32.to_bits());
    assert_eq!(fast.box_layout(f_col).w.to_bits(), 200.0f32.to_bits());
    assert!(fast.box_layout(f_col).bit_eq(&slow.box_layout(s_col)));
    for (fk, sk) in f_kids.into_iter().zip(s_kids) {
        assert!(fast.box_layout(fk).bit_eq(&slow.box_layout(sk)));
    }
    assert_eq!(fast.content_size(f_col), slow.content_size(s_col));
    assert_eq!(fast.first_baseline(f_col).map(f32::to_bits), slow.first_baseline(s_col).map(f32::to_bits));

    // Confirm `ComputeSize` probed by a shrink-wrapping parent matches `200.0`.
    let mut wrap_st = LayoutStore::new();
    wrap_st.begin_commit();
    let m = wrap_st.begin_children();
    let (a, _) = wrap_st.sync_node(3, 2, fixed_style(200.0, 20.0), None, false, m, false);
    let m = wrap_st.begin_children();
    let mut bs = fixed_style(50.0, 20.0);
    bs.set_min_width(percent(1.5));
    let (b, _) = wrap_st.sync_node(4, 3, bs, None, false, m, false);
    let cm = wrap_st.begin_children();
    wrap_st.push_child(a);
    wrap_st.push_child(b);
    let (col, _) =
        wrap_st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Column), None, false, cm, false);
    let rm = wrap_st.begin_children();
    wrap_st.push_child(col);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_align_items(AlignItems::FLEX_START);
    let (root, _) = wrap_st.sync_node(1, 0, rs, None, false, rm, false);
    wrap_st.finish_flatten();
    wrap_st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(wrap_st.box_layout(col).w.to_bits(), 200.0f32.to_bits());
    assert_eq!(wrap_st.box_layout(root).w.to_bits(), 200.0f32.to_bits());
}

#[test]
fn fast_row_and_col_handle_stretched_bordered_hidden_scrollbar_and_non_leaf_children() {
    let build = |dir: FlexDirection, auto_cross: bool, force_fallback: bool| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let is_row = dir == FlexDirection::Row;
        let mk = |mut s: LayoutStyle| {
            if force_fallback {
                s.set_order(1);
            }
            s
        };

        // dom_k = 0: leading Display::None container with a nested grandchild.
        let hgm = st.begin_children();
        let (hidden_gc, _) = st.sync_node(21, 21, fixed_style(50.0, 50.0), None, false, hgm, false);
        let hm = st.begin_children();
        st.push_child(hidden_gc);
        let mut hs = fixed_style(999.0, 999.0);
        hs.set_margin_x(99.0);
        hs.set_hidden(true);
        let (hidden, _) = st.sync_node(2, 2, hs, None, false, hm, false);

        // dom_k = 1 (active_k = 0): unmeasured empty stretched divider.
        let dm = st.begin_children();
        let mut ds = LayoutStyle::rune_base(FlexDirection::Row);
        ds.set_padding_all(1.0);
        if is_row {
            ds.set_width(length(2.0));
            ds.set_margin_y(4.0);
        } else {
            ds.set_height(length(2.0));
            ds.set_margin_x(4.0);
        }
        let (divider, _) = st.sync_node(3, 3, mk(ds), None, false, dm, false);

        // dom_k = 2 (active_k = 1): 1px-bordered, margined, fixed-size static non-leaf container
        // holding a measured leaf plus static- and edge-anchored `Position::Absolute` grandchildren.
        let ilm = st.begin_children();
        let (inner_leaf, _) =
            st.sync_node(10, 10, fixed_style(20.0, 10.0), Some(10), false, ilm, false);
        let asm = st.begin_children();
        let mut abs_static_s = fixed_style(12.0, 8.0);
        abs_static_s.set_position_absolute();
        let (abs_static, _) = st.sync_node(11, 11, abs_static_s, None, false, asm, false);
        let aam = st.begin_children();
        let mut abs_anch_s = fixed_style(10.0, 10.0);
        abs_anch_s.set_absolute_inset(Rect {
            left: auto(),
            right: length(5.0),
            top: auto(),
            bottom: length(7.0),
        });
        let (abs_anch, _) = st.sync_node(12, 12, abs_anch_s, None, false, aam, false);
        let bm = st.begin_children();
        for id in [inner_leaf, abs_static, abs_anch] {
            st.push_child(id);
        }
        let mut bs = fixed_style(80.0, 40.0);
        bs.set_position(Position::Static);
        bs.set_border([1.0, 1.0, 1.0, 1.0]);
        bs.set_padding_all(4.0);
        bs.set_margin(Rect { left: length(3.0), right: length(5.0), top: length(2.0), bottom: length(6.0) });
        bs.set_flex_basis(length(if is_row { 80.0 } else { 40.0 }));
        let (box_child, _) = st.sync_node(4, 4, mk(bs), None, false, bm, false);

        // dom_k = 3 (active_k = 2): scrollable leaf with `safe baseline` alignment.
        let blm = st.begin_children();
        let mut bls = fixed_style(60.0, 30.0);
        bls.set_align_self(Some(AlignSelf::safe(AlignItemsKeyword::Baseline)));
        bls.set_overflow(Overflow::Visible, Overflow::Scroll);
        bls.set_scrollbar_width(12.0);
        let (base_leaf, _) = st.sync_node(5, 5, mk(bls), Some(5), false, blm, false);

        let rm = st.begin_children();
        for id in [hidden, divider, box_child, base_leaf] {
            st.push_child(id);
        }
        let mut rs = LayoutStyle::rune_base(dir);
        rs.set_padding_all(6.0);
        rs.set_border([2.0, 2.0, 2.0, 2.0]);
        rs.set_gap(8.0, 10.0);
        rs.set_overflow(Overflow::Scroll, Overflow::Scroll);
        rs.set_scrollbar_width(12.0);
        rs.set_justify_content(JustifyContent::SPACE_BETWEEN);
        match (is_row, auto_cross) {
            (true, false) => rs.set_size(Size::new(length(320.0), length(120.0))),
            (true, true) => rs.set_width(length(320.0)),
            (false, false) => rs.set_size(Size::new(length(200.0), length(240.0))),
            (false, true) => rs.set_height(length(240.0)),
        }
        let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
        st.finish_flatten();
        (st, root, [root, hidden, hidden_gc, divider, box_child, inner_leaf, abs_static, abs_anch, base_leaf])
    };

    for dir in [FlexDirection::Row, FlexDirection::Column] {
        for auto_cross in [false, true] {
            let (mut fast, f_root, f_ids) = build(dir, auto_cross, false);
            let (mut slow, s_root, s_ids) = build(dir, auto_cross, true);
            let run = |st: &mut LayoutStore, root: SlotId, inner_calls: &mut usize| {
                st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
                    if ctx == Some(10) {
                        *inner_calls += 1;
                    }
                    let mut out = compute_leaf_layout(inp, s, |_, _| Size::ZERO);
                    if ctx == Some(5) {
                        out.baselines.first = Some(17.0);
                    }
                    out
                });
            };
            let mut fast_inner = 0usize;
            let mut slow_inner = 0usize;
            run(&mut fast, f_root, &mut fast_inner);
            run(&mut slow, s_root, &mut slow_inner);
            assert!(fast_inner >= 1);
            assert!(fast.box_layout(f_ids[1]).bit_eq(&BoxLayout::ZERO));
            assert!(fast.box_layout(f_ids[2]).bit_eq(&BoxLayout::ZERO));
            assert!(!fast.has_cached_layout(f_ids[2]));
            for (fid, sid) in f_ids.into_iter().zip(s_ids) {
                assert!(fast.box_layout(fid).bit_eq(&slow.box_layout(sid)), "{dir:?} auto_cross={auto_cross}");
            }
            assert_eq!(fast.content_size(f_root).width.to_bits(), slow.content_size(s_root).width.to_bits());
            assert_eq!(fast.content_size(f_root).height.to_bits(), slow.content_size(s_root).height.to_bits());
            assert_eq!(fast.first_baseline(f_root).map(f32::to_bits), slow.first_baseline(s_root).map(f32::to_bits));
            if dir == FlexDirection::Row {
                assert_eq!(fast.first_baseline(f_root).unwrap().to_bits(), 25.0f32.to_bits());
            } else {
                assert_eq!(fast.first_baseline(f_root).unwrap().to_bits(), 10.0f32.to_bits());
            }

            // Warm-cache re-layout after clearing only `root`: child container hits `CompactCache`.
            fast_inner = 0;
            fast.clear_slot_cache(f_root);
            run(&mut fast, f_root, &mut fast_inner);
            assert_eq!(fast_inner, 0, "warm child container must hit CompactCache");
            assert_eq!(fast.last_computed_nodes(), 1);
            for (fid, sid) in f_ids.into_iter().zip(s_ids) {
                assert!(fast.box_layout(fid).bit_eq(&slow.box_layout(sid)));
            }
        }
    }

    // Two `safe baseline` siblings must bail out of `fast_row` and align baselines identically.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut s0 = fixed_style(40.0, 30.0);
    s0.set_align_self(Some(AlignSelf::safe(AlignItemsKeyword::Baseline)));
    let (a, _) = st.sync_node(2, 1, s0, Some(1), false, m, false);
    let m = st.begin_children();
    let mut s1 = fixed_style(40.0, 20.0);
    s1.set_align_self(Some(AlignSelf::safe(AlignItemsKeyword::Baseline)));
    let (b, _) = st.sync_node(3, 2, s1, Some(2), false, m, false);
    let rm = st.begin_children();
    st.push_child(a);
    st.push_child(b);
    let (root, _) = st.sync_node(1, 0, LayoutStyle::rune_base(FlexDirection::Row), None, false, rm, false);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        let mut out = compute_leaf_layout(inp, s, |_, _| Size::ZERO);
        out.baselines.first = match ctx { Some(1) => Some(24.0), Some(2) => Some(10.0), _ => None };
        out
    });
    assert_eq!(st.box_layout(a).y.to_bits(), 0.0f32.to_bits());
    assert_eq!(st.box_layout(b).y.to_bits(), 14.0f32.to_bits());
    assert_eq!(st.first_baseline(root).unwrap().to_bits(), 24.0f32.to_bits());
}

fn add_node(st: &mut LayoutStore, key: u64, idx: u32, s: LayoutStyle, meas: Option<u64>, kids: &[SlotId]) -> SlotId {
    let m = st.begin_children();
    for &k in kids { st.push_child(k); }
    st.sync_node(key, idx, s, meas, false, m, false).0
}

#[test]
fn fast_path_auto_main_conflicting_min_max_matches_full_solver() {
    let build = |dir: FlexDirection, min_px: Option<f32>, max_px: Option<f32>, fallback: bool| {
        let (mut st, is_row) = (LayoutStore::new(), dir == FlexDirection::Row);
        st.begin_commit();
        let mut cs = if is_row { fixed_style(100.0, 20.0) } else { fixed_style(20.0, 100.0) };
        if let Some(mn) = min_px { if is_row { cs.set_min_width(length(mn)); } else { cs.set_min_height(length(mn)); } }
        if let Some(mx) = max_px { if is_row { cs.set_max_width(length(mx)); } else { cs.set_max_height(length(mx)); } }
        if fallback { cs.set_order(1); }
        let child = add_node(&mut st, 2, 1, cs, None, &[]);
        let mut rs = LayoutStyle::rune_base(dir);
        rs.set_justify_content(JustifyContent::CENTER);
        let root = add_node(&mut st, 1, 0, rs, None, &[child]);
        st.finish_flatten();
        (st, root, child)
    };
    let avails = [Size::new(AvailableSpace::Definite(400.0), AvailableSpace::Definite(400.0)), Size::MAX_CONTENT];
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        let is_row = dir == FlexDirection::Row;
        for (mn, mx, exp_r, exp_c) in [(None, Some(50.0f32), 100.0f32, 50.0f32), (Some(120.0), None, 120.0, 120.0)] {
            for avail in avails {
                let (mut fast, fr, fc) = build(dir, mn, mx, false);
                let (mut slow, sr, sc) = build(dir, mn, mx, true);
                fast.compute_layout(fr, avail, def_leaf);
                slow.compute_layout(sr, avail, def_leaf);
                let (frl, fcl) = (fast.box_layout(fr), fast.box_layout(fc));
                assert!(frl.bit_eq(&slow.box_layout(sr)), "{dir:?} {mn:?}/{mx:?} {avail:?}");
                assert!(fcl.bit_eq(&slow.box_layout(sc)), "{dir:?} {mn:?}/{mx:?} {avail:?}");
                let (rm, cm) = if is_row { (frl.w, fcl.w) } else { (frl.h, fcl.h) };
                assert_eq!((rm.to_bits(), cm.to_bits()), (exp_r.to_bits(), exp_c.to_bits()));
            }
        }
    }
}

#[test]
fn indefinite_cross_and_intrinsic_keywords_do_not_prefill_stretch() {
    let measure_var = |inp: LayoutInput, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |_, av| {
            Size::new(if av.width == AvailableSpace::MinContent { 60.0 } else { 120.0 }, 20.0)
        })
    };
    // Auto/intrinsic-height `Row` inside auto-height `Column` gets an indefinite `cross_parent`
    // and must not prefill `known_dimensions.height` on `Horizontal` probes.
    for mid_h in [auto(), min_content(), max_content()] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut ls = LayoutStyle::rune_base(FlexDirection::Row);
        ls.set_flex_grow(1.0);
        ls.set_flex_shrink(1.0);
        let leaf = add_node(&mut st, 3, 2, ls, Some(1), &[]);
        let mut ms = LayoutStyle::rune_base(FlexDirection::Row);
        ms.set_height(mid_h);
        let mid = add_node(&mut st, 2, 1, ms, None, &[leaf]);
        let outer = add_node(&mut st, 1, 0, LayoutStyle::rune_base(FlexDirection::Column), None, &[mid]);
        st.finish_flatten();
        let mut saw_indef = 0usize;
        st.compute_layout(outer, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(2) && inp.run_mode == RunMode::ComputeSize && inp.axis == RequestedAxis::Horizontal {
                assert_eq!(inp.known_dimensions.height, None, "indefinite cross_parent for {mid_h:?}");
                saw_indef += usize::from(inp.available_space.height.is_definite());
            }
            measure_var(inp, s)
        });
        assert!(saw_indef >= 1, "expected probe with indefinite cross_parent for {mid_h:?}");
    }
    // Intrinsic cross-size keywords must not prefill from a definite container cross size; `auto` does.
    for (child_h, exp_known, exp_h) in [
        (min_content(), None, 20.0f32),
        (max_content(), None, 20.0),
        (fit_content(length(80.0)), None, 20.0),
        (auto(), Some(200.0), 200.0),
    ] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut ls = LayoutStyle::rune_base(FlexDirection::Row);
        ls.set_height(child_h);
        ls.set_flex_grow(1.0);
        ls.set_flex_shrink(1.0);
        let leaf = add_node(&mut st, 2, 1, ls, Some(1), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_height(length(200.0));
        let root = add_node(&mut st, 1, 0, rs, None, &[leaf]);
        st.finish_flatten();
        let mut probes = 0usize;
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(1) && inp.run_mode == RunMode::ComputeSize && inp.axis == RequestedAxis::Horizontal {
                assert_eq!(inp.known_dimensions.height, exp_known, "child_h={child_h:?}");
                probes += 1;
            }
            measure_var(inp, s)
        });
        assert!(probes >= 1);
        assert_eq!(st.box_layout(leaf).h.to_bits(), exp_h.to_bits());
    }
}

#[test]
fn safety_modified_stretch_matches_between_fast_and_full_solver() {
    let build = |dir: FlexDirection, safety: AlignmentSafety, auto_cross: bool, fallback: bool| {
        let (mut st, is_row) = (LayoutStore::new(), dir == FlexDirection::Row);
        st.begin_commit();
        let mk = |mut s: LayoutStyle| { if fallback { s.set_order(1); } s };
        let mut sa = LayoutStyle::rune_base(FlexDirection::Row);
        if is_row { sa.set_width(length(40.0)); } else { sa.set_height(length(40.0)); }
        sa.set_align_self(Some(AlignSelf { keyword: AlignItemsKeyword::Stretch, safety }));
        let a = add_node(&mut st, 2, 1, mk(sa), None, &[]);
        let sb = if is_row { fixed_style(40.0, 80.0) } else { fixed_style(80.0, 40.0) };
        let b = add_node(&mut st, 3, 2, mk(sb), None, &[]);
        let mut rs = LayoutStyle::rune_base(dir);
        let cross = if auto_cross { auto() } else { length(80.0) };
        rs.set_size(if is_row { Size::new(length(200.0), cross) } else { Size::new(cross, length(200.0)) });
        let root = add_node(&mut st, 1, 0, rs, None, &[a, b]);
        st.finish_flatten();
        (st, root, a, b)
    };
    for dir in [FlexDirection::Row, FlexDirection::Column] {
        for safety in [AlignmentSafety::Safe, AlignmentSafety::Unsafe] {
            for auto_cross in [false, true] {
                let (mut fast, fr, fa, fb) = build(dir, safety, auto_cross, false);
                let (mut slow, sr, sa, sb) = build(dir, safety, auto_cross, true);
                fast.compute_layout(fr, Size::MAX_CONTENT, def_leaf);
                slow.compute_layout(sr, Size::MAX_CONTENT, def_leaf);
                assert!(fast.box_layout(fr).bit_eq(&slow.box_layout(sr)));
                assert!(fast.box_layout(fa).bit_eq(&slow.box_layout(sa)));
                assert!(fast.box_layout(fb).bit_eq(&slow.box_layout(sb)));
                let ac = if dir == FlexDirection::Row { fast.box_layout(fa).h } else { fast.box_layout(fa).w };
                assert_eq!(ac.to_bits(), 80.0f32.to_bits());
            }
        }
    }
}

#[test]
fn safe_baseline_overflow_clamps_to_start_edge() {
    let safe_b = Some(AlignSelf::safe(AlignItemsKeyword::Baseline));
    let unsafe_b = Some(AlignSelf { keyword: AlignItemsKeyword::Baseline, safety: AlignmentSafety::Unsafe });
    let aligned = |w: f32, h: f32, a: Option<AlignSelf>| { let mut s = fixed_style(w, h); s.set_align_self(a); s };
    // Constrained 30px line: 20px child shifted down 14px would reach 34px -> safe falls back to 0.
    for dir in [FlexDirection::Row, FlexDirection::RowReverse] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let a = add_node(&mut st, 2, 1, aligned(40.0, 30.0, safe_b), Some(1), &[]);
        let b = add_node(&mut st, 3, 2, aligned(40.0, 20.0, safe_b), Some(2), &[]);
        let c = add_node(&mut st, 4, 3, aligned(40.0, 20.0, unsafe_b), Some(3), &[]);
        let mut rs = LayoutStyle::rune_base(dir);
        rs.set_height(length(30.0));
        let root = add_node(&mut st, 1, 0, rs, None, &[a, b, c]);
        st.finish_flatten();
        st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            let mut out = compute_leaf_layout(inp, s, |_, _| Size::ZERO);
            out.baselines.first = match ctx { Some(1) => Some(24.0), Some(2 | 3) => Some(10.0), _ => None };
            out
        });
        assert_eq!(st.box_layout(a).y.to_bits(), 0.0f32.to_bits());
        assert_eq!(st.box_layout(b).y.to_bits(), 0.0f32.to_bits(), "{dir:?} safe child must clamp");
        assert_eq!(st.box_layout(c).y.to_bits(), 14.0f32.to_bits(), "{dir:?} unsafe child keeps shift");
    }
    // WrapReverse negative baseline shift overflows start edge -> safe falls back to 0.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let a = add_node(&mut st, 2, 1, aligned(40.0, 10.0, safe_b), Some(1), &[]);
    let b = add_node(&mut st, 3, 2, aligned(40.0, 20.0, safe_b), Some(2), &[]);
    let c = add_node(&mut st, 4, 3, aligned(40.0, 10.0, Some(AlignSelf::BASELINE)), Some(3), &[]);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_flex_wrap(FlexWrap::WrapReverse);
    let root = add_node(&mut st, 1, 0, rs, None, &[a, b, c]);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        let mut out = compute_leaf_layout(inp, s, |_, _| Size::ZERO);
        out.baselines.first = match ctx { Some(1 | 3) => Some(30.0), Some(2) => Some(25.0), _ => None };
        out
    });
    assert_eq!(st.box_layout(a).y.to_bits(), 0.0f32.to_bits());
    assert_eq!(st.box_layout(b).y.to_bits(), 0.0f32.to_bits());
    assert_eq!(st.box_layout(c).y.to_bits(), (-5.0f32).to_bits());
    // Column LTR and RTL (reversed cross start) with overflowing and fitting `safe baseline` items.
    for (text_dir, exp_wide_x, exp_narrow_x) in [(Direction::Ltr, 0.0f32, 0.0f32), (Direction::Rtl, -10.0, 10.0)] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let wide = add_node(&mut st, 2, 1, aligned(40.0, 20.0, safe_b), None, &[]);
        let narrow = add_node(&mut st, 3, 2, aligned(20.0, 20.0, safe_b), None, &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
        rs.set_width(length(30.0));
        rs.set_direction(text_dir);
        let root = add_node(&mut st, 1, 0, rs, None, &[wide, narrow]);
        st.finish_flatten();
        st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
        assert_eq!(st.box_layout(wide).x.to_bits(), exp_wide_x.to_bits(), "{text_dir:?}");
        assert_eq!(st.box_layout(narrow).x.to_bits(), exp_narrow_x.to_bits(), "{text_dir:?}");
    }
}