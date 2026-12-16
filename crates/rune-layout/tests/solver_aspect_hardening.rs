//! Integration tests for aspect-ratio transfer, block auto-width alignment, and non-finite guards.

#![cfg(feature = "block-layout")]

use std::sync::atomic::{AtomicUsize, Ordering};

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;
#[cfg(feature = "css-grid")]
use rune_layout::types::{Baselines, CollapsibleMarginSet};

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() <= 1e-2, "expected {b}, got {a} (diff {})", (a - b).abs());
}

fn assert_box_finite(b: BoxLayout) {
    assert!(
        b.x.is_finite()
            && b.y.is_finite()
            && b.w.is_finite()
            && b.h.is_finite()
            && b.inset.iter().all(|v| v.is_finite()),
        "expected finite BoxLayout, got {b:?}",
    );
}

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn add_leaf(st: &mut LayoutStore, key: u64, node_idx: u32, style: LayoutStyle) -> SlotId {
    let m = st.begin_children();
    st.sync_node(key, node_idx, style, None, false, m, false).0
}

fn add_node(
    st: &mut LayoutStore,
    key: u64,
    node_idx: u32,
    style: LayoutStyle,
    children: &[SlotId],
) -> SlotId {
    let m = st.begin_children();
    for &c in children {
        st.push_child(c);
    }
    st.sync_node(key, node_idx, style, None, false, m, false).0
}

fn apply_asymmetric_pb(s: &mut LayoutStyle) {
    // Horizontal pb = 15 + 15 + 5 + 5 = 40; vertical pb = 4 + 4 + 3 + 3 = 14.
    s.set_pad_left(15.0);
    s.set_pad_right(15.0);
    s.set_pad_top(4.0);
    s.set_pad_bottom(4.0);
    s.set_border([3.0, 5.0, 3.0, 5.0]);
}

#[cfg(feature = "css-grid")]
#[test]
fn stretched_block_and_grid_containers_transfer_aspect_ratio_in_border_and_content_box() {
    let mut st = LayoutStore::new();
    st.begin_commit();

    let l1 = add_leaf(&mut st, 10, 10, LayoutStyle::default());
    let mut blk_bb_s = LayoutStyle::default();
    blk_bb_s.set_display(Display::Block);
    blk_bb_s.set_box_sizing(BoxSizing::BorderBox);
    blk_bb_s.set_aspect_ratio(Some(2.0));
    apply_asymmetric_pb(&mut blk_bb_s);
    let blk_bb = add_node(&mut st, 2, 1, blk_bb_s, &[l1]);

    let l2 = add_leaf(&mut st, 11, 11, LayoutStyle::default());
    let mut blk_cb_s = LayoutStyle::default();
    blk_cb_s.set_display(Display::Block);
    blk_cb_s.set_box_sizing(BoxSizing::ContentBox);
    blk_cb_s.set_aspect_ratio(Some(2.0));
    apply_asymmetric_pb(&mut blk_cb_s);
    let blk_cb = add_node(&mut st, 3, 2, blk_cb_s, &[l2]);

    let l3 = add_leaf(&mut st, 12, 12, LayoutStyle::default());
    let mut grid_bb_s = LayoutStyle::default();
    grid_bb_s.set_equal_columns(1);
    grid_bb_s.set_box_sizing(BoxSizing::BorderBox);
    grid_bb_s.set_aspect_ratio(Some(2.0));
    apply_asymmetric_pb(&mut grid_bb_s);
    let grid_bb = add_node(&mut st, 4, 3, grid_bb_s, &[l3]);

    let l4 = add_leaf(&mut st, 13, 13, LayoutStyle::default());
    let mut grid_cb_s = LayoutStyle::default();
    grid_cb_s.set_equal_columns(1);
    grid_cb_s.set_box_sizing(BoxSizing::ContentBox);
    grid_cb_s.set_aspect_ratio(Some(2.0));
    apply_asymmetric_pb(&mut grid_cb_s);
    let grid_cb = add_node(&mut st, 5, 4, grid_cb_s, &[l4]);

    let mut root_s = LayoutStyle::default();
    root_s.set_display(Display::FlowRoot);
    root_s.set_width(length(240.0));
    let root = add_node(&mut st, 1, 0, root_s, &[blk_bb, blk_cb, grid_bb, grid_cb]);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);

    // Border-box: 240 / 2 = 120.
    approx(st.box_layout(blk_bb).w, 240.0);
    approx(st.box_layout(blk_bb).h, 120.0);
    approx(st.box_layout(grid_bb).w, 240.0);
    approx(st.box_layout(grid_bb).h, 120.0);

    // Content-box: content width = 240 - 40 = 200 -> content height = 100 -> outer height = 114.
    approx(st.box_layout(blk_cb).w, 240.0);
    approx(st.box_layout(blk_cb).h, 114.0);
    approx(st.box_layout(grid_cb).w, 240.0);
    approx(st.box_layout(grid_cb).h, 114.0);

    // Leaf under InherentSize transfers `known_dimensions` (not stale `style.width`) in content-box space.
    let mut leaf_s = LayoutStyle::default();
    leaf_s.set_box_sizing(BoxSizing::ContentBox);
    leaf_s.set_width(length(80.0));
    leaf_s.set_aspect_ratio(Some(2.0));
    apply_asymmetric_pb(&mut leaf_s);
    let out = compute_leaf_layout(
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::InherentSize,
            axis: RequestedAxis::Both,
            known_dimensions: Size::new(Some(240.0), None),
            known_dimensions_are_definite: Size::new(true, false),
            parent_size: Size::new(Some(240.0), None),
            available_space: Size::MAX_CONTENT,
            vertical_margins_are_collapsible: Line::FALSE,
        },
        &leaf_s,
        |_, _| Size::ZERO,
    );
    approx(out.size.width, 240.0);
    approx(out.size.height, 114.0);

    // When known width is smaller than horizontal padding+border, content-box basis clamps to 0.
    let small = compute_leaf_layout(
        LayoutInput {
            run_mode: RunMode::PerformLayout,
            sizing_mode: SizingMode::InherentSize,
            axis: RequestedAxis::Both,
            known_dimensions: Size::new(Some(20.0), None),
            known_dimensions_are_definite: Size::new(true, false),
            parent_size: Size::new(Some(20.0), None),
            available_space: Size::MAX_CONTENT,
            vertical_margins_are_collapsible: Line::FALSE,
        },
        &leaf_s,
        |_, _| Size::ZERO,
    );
    approx(small.size.width, 40.0);
    approx(small.size.height, 14.0);
}

#[test]
fn oof_inset_stretched_aspect_ratio_transfers_post_clamp_and_respects_content_box() {
    let mut st = LayoutStore::new();
    st.begin_commit();

    // 1. Border-box: inset-stretched 360px clamped to max_width 200 before transfer -> 200x100.
    let mut s1 = LayoutStyle::default();
    s1.set_absolute_inset(Rect { left: length(20.0), right: length(20.0), top: length(10.0), bottom: auto() });
    s1.set_max_width(length(200.0));
    s1.set_max_height(length(500.0));
    s1.set_aspect_ratio(Some(2.0));
    let c1 = add_leaf(&mut st, 2, 1, s1);

    // 2. Border-box: inset-stretched 20px floored by horizontal padding 80 before transfer -> 80x40.
    let mut s2 = LayoutStyle::default();
    s2.set_absolute_inset(Rect { left: length(190.0), right: length(190.0), top: length(10.0), bottom: auto() });
    s2.set_pad_left(40.0);
    s2.set_pad_right(40.0);
    s2.set_pad_top(5.0);
    s2.set_pad_bottom(5.0);
    s2.set_aspect_ratio(Some(2.0));
    let c2 = add_leaf(&mut st, 3, 2, s2);

    // 3. Content-box: horizontal inset-stretch 360px, max_width 200 (outer 240), pb=(40, 14) -> 240x114.
    let mut s3 = LayoutStyle::default();
    s3.set_box_sizing(BoxSizing::ContentBox);
    s3.set_absolute_inset(Rect { left: length(20.0), right: length(20.0), top: length(15.0), bottom: auto() });
    apply_asymmetric_pb(&mut s3);
    s3.set_max_width(length(200.0));
    s3.set_max_height(length(500.0));
    s3.set_aspect_ratio(Some(2.0));
    let c3 = add_leaf(&mut st, 4, 3, s3);

    // 4. Content-box: vertical inset-stretch 360px, max_height 100 (outer 140), pb=(20, 40) -> 220x140.
    let mut s4 = LayoutStyle::default();
    s4.set_box_sizing(BoxSizing::ContentBox);
    s4.set_absolute_inset(Rect { left: length(10.0), right: auto(), top: length(20.0), bottom: length(20.0) });
    s4.set_pad_left(10.0);
    s4.set_pad_right(10.0);
    s4.set_pad_top(20.0);
    s4.set_pad_bottom(20.0);
    s4.set_max_width(length(500.0));
    s4.set_max_height(length(100.0));
    s4.set_aspect_ratio(Some(2.0));
    let c4 = add_leaf(&mut st, 5, 4, s4);

    let mut root_s = LayoutStyle::default();
    root_s.set_display(Display::FlowRoot);
    root_s.set_position(Position::Relative);
    root_s.set_size(Size::new(length(400.0), length(400.0)));
    let root = add_node(&mut st, 1, 0, root_s, &[c1, c2, c3, c4]);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);

    let b1 = st.box_layout(c1);
    approx(b1.w, 200.0);
    approx(b1.h, 100.0);
    approx(b1.x, 20.0);
    approx(b1.y, 10.0);

    let b2 = st.box_layout(c2);
    approx(b2.w, 80.0);
    approx(b2.h, 40.0);

    let b3 = st.box_layout(c3);
    approx(b3.w, 240.0);
    approx(b3.h, 114.0);

    let b4 = st.box_layout(c4);
    approx(b4.w, 220.0);
    approx(b4.h, 140.0);
}

#[test]
fn auto_width_block_centers_early_narrow_children_and_translates_nested_oof() {
    let mut st = LayoutStore::new();
    st.begin_commit();

    // Nested static-positioned OOF inside an early narrow static block, plus a probe leaf and wide overflow leaf.
    let mut oof_s = LayoutStyle::default();
    oof_s.set_position_absolute();
    oof_s.set_size(Size::new(length(20.0), length(10.0)));
    let nested_oof = add_leaf(&mut st, 10, 10, oof_s);

    let pm = st.begin_children();
    let mut probe_s = LayoutStyle::default();
    probe_s.set_size(Size::new(length(40.0), length(10.0)));
    let (probe, _) = st.sync_node(11, 11, probe_s, Some(1), false, pm, false);

    let mut ov_s = LayoutStyle::default();
    ov_s.set_display(Display::Block);
    ov_s.set_size(Size::new(length(250.0), length(10.0)));
    let ov_leaf = add_leaf(&mut st, 12, 12, ov_s);

    let mut narrow_s = LayoutStyle::default();
    narrow_s.set_display(Display::Block);
    narrow_s.set_size(Size::new(length(80.0), length(30.0)));
    narrow_s.set_margin(Rect { left: auto(), right: auto(), top: length(0.0), bottom: length(0.0) });
    let narrow = add_node(&mut st, 2, 1, narrow_s, &[nested_oof, probe, ov_leaf]);

    let mut right_s = LayoutStyle::default();
    right_s.set_display(Display::Block);
    right_s.set_size(Size::new(length(60.0), length(20.0)));
    right_s.set_margin(Rect { left: auto(), right: length(10.0), top: length(0.0), bottom: length(0.0) });
    let right_child = add_leaf(&mut st, 3, 2, right_s);

    let mut wide_s = LayoutStyle::default();
    wide_s.set_display(Display::Block);
    wide_s.set_size(Size::new(length(300.0), length(20.0)));
    let wide = add_leaf(&mut st, 4, 3, wide_s);

    let mut root_s = LayoutStyle::default();
    root_s.set_display(Display::FlowRoot);
    root_s.set_position(Position::Relative);
    root_s.set_padding_all(10.0);
    let root = add_node(&mut st, 1, 0, root_s, &[narrow, right_child, wide]);
    st.finish_flatten();

    let probe_calls = AtomicUsize::new(0);
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        if ctx == Some(11) {
            probe_calls.fetch_add(1, Ordering::Relaxed);
        }
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    });

    // Inner width resolves to 300 (outer 320 with 10px padding on each side).
    approx(st.box_layout(root).w, 320.0);
    approx(st.box_layout(narrow).x, 120.0);
    approx(st.box_layout(nested_oof).x, 120.0);
    approx(st.box_layout(nested_oof).y, 10.0);
    approx(st.box_layout(right_child).x, 240.0);
    approx(st.box_layout(wide).x, 10.0);
    // Shifted narrow child's 250px overflow reaches 120 + 250 = 370.
    approx(st.content_size(root).width, 370.0);
    assert_eq!(probe_calls.load(Ordering::Relaxed), 1, "deferred alignment must not re-layout children");

    // Incremental widening triggers shift after an unchanged initial `set_box_layout`, marking box written.
    let mut st2 = LayoutStore::new();
    st2.begin_commit();
    let mut a_s = LayoutStyle::default();
    a_s.set_display(Display::Block);
    a_s.set_size(Size::new(length(80.0), length(20.0)));
    a_s.set_margin(Rect { left: auto(), right: auto(), top: length(0.0), bottom: length(0.0) });
    let a = add_leaf(&mut st2, 2, 1, a_s);

    let mut b_s = LayoutStyle::default();
    b_s.set_display(Display::Block);
    b_s.set_size(Size::new(length(80.0), length(20.0)));
    let b = add_leaf(&mut st2, 3, 2, b_s.clone());

    let mut r2_s = LayoutStyle::default();
    r2_s.set_display(Display::FlowRoot);
    let r2 = add_node(&mut st2, 1, 0, r2_s, &[a, b]);
    st2.finish_flatten();

    st2.compute_layout(r2, Size::MAX_CONTENT, def_leaf);
    approx(st2.box_layout(a).x, 0.0);
    st2.clear_box_written();
    assert!(!st2.is_box_written(a));

    b_s.set_width(length(280.0));
    st2.set_style_and_mark_ancestors(b, b_s, [r2]);
    st2.compute_layout(r2, Size::MAX_CONTENT, def_leaf);
    approx(st2.box_layout(a).x, 100.0);
    assert!(st2.is_box_written(a), "shifting a deferred child must mark its box written");

    // LegacyCenter/LegacyRight respect auto-width min_width, and `max_width` clamps trailing centered children back.
    for (ta, expected_x) in [(TextAlign::LegacyCenter, 70.0), (TextAlign::LegacyRight, 140.0)] {
        let mut st3 = LayoutStore::new();
        st3.begin_commit();
        let mut k_s = LayoutStyle::default();
        k_s.set_display(Display::Block);
        k_s.set_size(Size::new(length(60.0), length(20.0)));
        let k = add_leaf(&mut st3, 2, 1, k_s);

        let mut mr_s = LayoutStyle::default();
        mr_s.set_display(Display::Block);
        mr_s.set_size(Size::new(length(60.0), length(20.0)));
        mr_s.set_margin(Rect { left: length(10.0), right: auto(), top: length(0.0), bottom: length(0.0) });
        let mr = add_leaf(&mut st3, 3, 2, mr_s);

        let mut r3_s = LayoutStyle::default();
        r3_s.set_display(Display::FlowRoot);
        r3_s.set_min_width(length(200.0));
        r3_s.set_text_align(ta);
        let r3 = add_node(&mut st3, 1, 0, r3_s, &[k, mr]);
        st3.finish_flatten();
        st3.compute_layout(r3, Size::MAX_CONTENT, def_leaf);
        approx(st3.box_layout(k).x, expected_x);
        approx(st3.box_layout(mr).x, 10.0);
    }

    // `max_width` below the widest child shifts both early and late centered children to the clamped center.
    let mut st4 = LayoutStore::new();
    st4.begin_commit();
    let mut c_auto = LayoutStyle::default();
    c_auto.set_display(Display::Block);
    c_auto.set_size(Size::new(length(80.0), length(20.0)));
    c_auto.set_margin(Rect { left: auto(), right: auto(), top: length(0.0), bottom: length(0.0) });
    let early = add_leaf(&mut st4, 2, 1, c_auto.clone());
    let mut w_s = LayoutStyle::default();
    w_s.set_display(Display::Block);
    w_s.set_size(Size::new(length(300.0), length(20.0)));
    let mid = add_leaf(&mut st4, 3, 2, w_s);
    let late = add_leaf(&mut st4, 4, 3, c_auto);
    let mut r4_s = LayoutStyle::default();
    r4_s.set_display(Display::FlowRoot);
    r4_s.set_max_width(length(200.0));
    let r4 = add_node(&mut st4, 1, 0, r4_s, &[early, mid, late]);
    st4.finish_flatten();
    st4.compute_layout(r4, Size::MAX_CONTENT, def_leaf);
    approx(st4.box_layout(early).x, 60.0);
    approx(st4.box_layout(late).x, 60.0);

    // RTL vertical scrollbar reserves `content_inset.left` in block layout.
    let mut st5 = LayoutStore::new();
    st5.begin_commit();
    let mut rtl_c_s = LayoutStyle::default();
    rtl_c_s.set_display(Display::Block);
    rtl_c_s.set_size(Size::new(length(50.0), length(20.0)));
    let rtl_c = add_leaf(&mut st5, 2, 1, rtl_c_s);
    let mut r5_s = LayoutStyle::default();
    r5_s.set_display(Display::FlowRoot);
    r5_s.set_width(length(200.0));
    r5_s.set_overflow(Overflow::Visible, Overflow::Scroll);
    r5_s.set_scrollbar_width(12.0);
    r5_s.set_direction(Direction::Rtl);
    let r5 = add_node(&mut st5, 1, 0, r5_s, &[rtl_c]);
    st5.finish_flatten();
    st5.compute_layout(r5, Size::MAX_CONTENT, def_leaf);
    approx(st5.box_layout(rtl_c).x, 12.0);
}

#[cfg(feature = "css-grid")]
#[test]
fn non_finite_constraints_margins_and_extreme_aspect_ratios_stay_finite() {
    assert_eq!(CollapsibleMarginSet::from_margin(f32::NAN), CollapsibleMarginSet::ZERO);
    assert_eq!(CollapsibleMarginSet::from_margin(f32::INFINITY), CollapsibleMarginSet::ZERO);
    assert_eq!(CollapsibleMarginSet::from_margin(f32::NEG_INFINITY), CollapsibleMarginSet::ZERO);
    let pos = CollapsibleMarginSet::from_margin(12.0);
    assert_eq!(pos.collapse_with_margin(f32::INFINITY), pos);
    assert_eq!(pos.collapse_with_margin(f32::NAN), pos);
    let neg = CollapsibleMarginSet::from_margin(-8.0);
    assert_eq!(neg.collapse_with_margin(f32::NEG_INFINITY), neg);

    for avail_w in [
        AvailableSpace::Definite(f32::NAN),
        AvailableSpace::Definite(f32::INFINITY),
        AvailableSpace::Definite(f32::NEG_INFINITY),
        AvailableSpace::MaxContent,
    ] {
        let mut st = LayoutStore::new();
        st.begin_commit();

        let mut blk_s = LayoutStyle::default();
        blk_s.set_display(Display::Block);
        blk_s.set_position(Position::Relative);
        blk_s.set_margin(Rect {
            left: length(f32::NAN),
            right: length(f32::INFINITY),
            top: length(f32::NEG_INFINITY),
            bottom: length(f32::NAN),
        });
        blk_s.set_inset(Rect {
            left: length(f32::NAN),
            right: length(f32::INFINITY),
            top: length(f32::NEG_INFINITY),
            bottom: auto(),
        });
        blk_s.set_min_width(length(f32::INFINITY));
        blk_s.set_max_width(length(f32::NAN));
        blk_s.set_width(length(1e25));
        blk_s.set_aspect_ratio(Some(1e-20));
        blk_s.set_padding_all(f32::NAN);
        blk_s.set_border([f32::INFINITY, f32::NAN, f32::NEG_INFINITY, 2.0]);
        blk_s.set_scrollbar_width(f32::NAN);
        let blk = add_leaf(&mut st, 2, 1, blk_s);

        let mut blk2_s = LayoutStyle::default();
        blk2_s.set_display(Display::Block);
        blk2_s.set_height(length(1e25));
        blk2_s.set_aspect_ratio(Some(1e20));
        let blk2 = add_leaf(&mut st, 3, 2, blk2_s);

        let mut oof_s = LayoutStyle::default();
        oof_s.set_absolute_inset(Rect {
            left: length(f32::NAN),
            right: length(f32::INFINITY),
            top: length(f32::NEG_INFINITY),
            bottom: length(f32::NAN),
        });
        oof_s.set_margin(Rect {
            left: length(f32::INFINITY),
            right: auto(),
            top: length(f32::NAN),
            bottom: length(f32::NEG_INFINITY),
        });
        oof_s.set_padding_all(f32::INFINITY);
        oof_s.set_border([f32::NAN, 1.0, f32::INFINITY, f32::NEG_INFINITY]);
        oof_s.set_scrollbar_width(f32::INFINITY);
        oof_s.set_width(length(1e25));
        oof_s.set_aspect_ratio(Some(1e-20));
        let oof = add_leaf(&mut st, 4, 3, oof_s);

        let mut oof_stretch_s = LayoutStyle::default();
        oof_stretch_s.set_absolute_inset(Rect {
            left: length(0.0),
            right: length(0.0),
            top: length(0.0),
            bottom: auto(),
        });
        oof_stretch_s.set_aspect_ratio(Some(f32::MIN_POSITIVE));
        let oof_stretch = add_leaf(&mut st, 5, 4, oof_stretch_s);

        let bm = st.begin_children();
        let (bad_leaf, _) = st.sync_node(6, 5, LayoutStyle::default(), Some(1), false, bm, false);

        let gc = add_leaf(&mut st, 20, 20, LayoutStyle::default());
        let mut grid_s = LayoutStyle::default();
        grid_s.set_equal_columns(1);
        grid_s.set_width(length(1e25));
        grid_s.set_aspect_ratio(Some(1e-20));
        grid_s.set_min_width(length(f32::INFINITY));
        grid_s.set_max_width(length(f32::NAN));
        let grid = add_node(&mut st, 7, 6, grid_s, &[gc]);

        let mut root_s = LayoutStyle::default();
        root_s.set_display(Display::FlowRoot);
        root_s.set_position(Position::Relative);
        root_s.set_padding_all(f32::INFINITY);
        root_s.set_border([f32::NAN, f32::INFINITY, 0.0, f32::NEG_INFINITY]);
        root_s.set_margin_x(f32::NAN);
        root_s.set_scrollbar_width(f32::NEG_INFINITY);
        root_s.set_min_width(length(f32::NAN));
        root_s.set_max_width(length(f32::INFINITY));
        root_s.set_width(length(f32::NAN));
        root_s.set_height(length(f32::INFINITY));
        let root = add_node(&mut st, 1, 0, root_s, &[blk, blk2, oof, oof_stretch, bad_leaf, grid]);
        st.finish_flatten();

        st.compute_layout(root, Size::new(avail_w, AvailableSpace::Definite(f32::NAN)), |inp, ctx, s| {
            if ctx == Some(5) {
                let mut out = compute_leaf_layout(inp, s, |_, _| Size::new(f32::NAN, f32::INFINITY));
                out.baselines = Baselines::from_first(Some(f32::NAN));
                out
            } else {
                compute_leaf_layout(inp, s, |_, _| Size::ZERO)
            }
        });

        for slot in [root, blk, blk2, oof, oof_stretch, bad_leaf, grid, gc] {
            assert_box_finite(st.box_layout(slot));
        }
    }

    // Flex child with extreme aspect ratio stays finite without overflowing either transfer axis.
    let mut st_f = LayoutStore::new();
    st_f.begin_commit();
    let mut f_w = LayoutStyle::rune_base(FlexDirection::Row);
    f_w.set_width(length(1e25));
    f_w.set_aspect_ratio(Some(1e-20));
    let fw = add_leaf(&mut st_f, 2, 1, f_w);
    let mut f_h = LayoutStyle::rune_base(FlexDirection::Row);
    f_h.set_height(length(1e25));
    f_h.set_aspect_ratio(Some(1e20));
    let fh = add_leaf(&mut st_f, 3, 2, f_h);
    let rf = add_node(&mut st_f, 1, 0, LayoutStyle::rune_base(FlexDirection::Row), &[fw, fh]);
    st_f.finish_flatten();
    st_f.compute_layout(rf, Size::MAX_CONTENT, def_leaf);
    assert_box_finite(st_f.box_layout(rf));
    assert_box_finite(st_f.box_layout(fw));
    assert_box_finite(st_f.box_layout(fh));

    // Direct `compute_leaf_layout` guards both `InherentSize` and `ContentSize` extreme ratios and bad measure output.
    for sizing_mode in [SizingMode::InherentSize, SizingMode::ContentSize] {
        let mut ls = LayoutStyle::default();
        ls.set_aspect_ratio(Some(1e-20));
        ls.set_padding_all(f32::NAN);
        ls.set_border([f32::INFINITY; 4]);
        ls.set_scrollbar_width(f32::NAN);
        let out = compute_leaf_layout(
            LayoutInput {
                run_mode: RunMode::PerformLayout,
                sizing_mode,
                axis: RequestedAxis::Both,
                known_dimensions: Size::new(Some(1e25), None),
                known_dimensions_are_definite: Size::new(true, false),
                parent_size: Size::new(Some(f32::INFINITY), Some(f32::NAN)),
                available_space: Size::new(AvailableSpace::Definite(f32::NAN), AvailableSpace::MaxContent),
                vertical_margins_are_collapsible: Line::TRUE,
            },
            &ls,
            |_, _| Size::new(f32::NAN, f32::NEG_INFINITY),
        );
        assert!(out.size.width.is_finite() && out.size.height.is_finite());
        assert!(
            out.scrollable_overflow_rect.left.is_finite()
                && out.scrollable_overflow_rect.right.is_finite()
                && out.scrollable_overflow_rect.top.is_finite()
                && out.scrollable_overflow_rect.bottom.is_finite()
        );
    }
}

#[test]
fn oof_aspect_transfer_floors_min_max_by_padding_border_before_transfer() {
    let mut st = LayoutStore::new();
    st.begin_commit();

    // 1. Border-box: max-width (40) < horizontal padding (80) floors to 80 before transferring
    //    max-height through ratio 2 -> 80x40 (not 80x20).
    let mut s_w = LayoutStyle::default();
    s_w.set_box_sizing(BoxSizing::BorderBox);
    s_w.set_absolute_inset(Rect { left: length(20.0), right: length(20.0), top: length(10.0), bottom: auto() });
    s_w.set_pad_left(40.0);
    s_w.set_pad_right(40.0);
    s_w.set_max_width(length(40.0));
    s_w.set_aspect_ratio(Some(2.0));
    let c_w = add_leaf(&mut st, 2, 1, s_w);

    // 2. Symmetric border-box height case: max-height (40) < vertical padding (80) floors to 80
    //    before transferring max-width through ratio 2 -> 160x80 (not 80x80).
    let mut s_h = LayoutStyle::default();
    s_h.set_box_sizing(BoxSizing::BorderBox);
    s_h.set_absolute_inset(Rect { left: length(10.0), right: auto(), top: length(20.0), bottom: length(20.0) });
    s_h.set_pad_top(40.0);
    s_h.set_pad_bottom(40.0);
    s_h.set_max_height(length(40.0));
    s_h.set_aspect_ratio(Some(2.0));
    let c_h = add_leaf(&mut st, 3, 2, s_h);

    // 3. Border-box min/max both below combined padding + border (60 + 20 = 80) -> 80x40.
    let mut s_min = LayoutStyle::default();
    s_min.set_box_sizing(BoxSizing::BorderBox);
    s_min.set_absolute_inset(Rect { left: length(190.0), right: length(190.0), top: length(10.0), bottom: auto() });
    s_min.set_pad_left(30.0);
    s_min.set_pad_right(30.0);
    s_min.set_border([0.0, 10.0, 0.0, 10.0]);
    s_min.set_min_width(length(10.0));
    s_min.set_max_width(length(40.0));
    s_min.set_aspect_ratio(Some(2.0));
    let c_min = add_leaf(&mut st, 4, 3, s_min);

    // 4. Content-box: max-width (40) stays in content space (no border-box pb floor applied before
    //    transfer), giving content 40x20 + pb (80, 14) = 120x34.
    let mut s_cb = LayoutStyle::default();
    s_cb.set_box_sizing(BoxSizing::ContentBox);
    s_cb.set_absolute_inset(Rect { left: length(20.0), right: length(20.0), top: length(10.0), bottom: auto() });
    s_cb.set_pad_left(40.0);
    s_cb.set_pad_right(40.0);
    s_cb.set_pad_top(7.0);
    s_cb.set_pad_bottom(7.0);
    s_cb.set_max_width(length(40.0));
    s_cb.set_aspect_ratio(Some(2.0));
    let c_cb = add_leaf(&mut st, 5, 4, s_cb);

    // 5. Content-box: negative max-width floors to 0 in content space -> pb (80, 14).
    let mut s_cb_neg = LayoutStyle::default();
    s_cb_neg.set_box_sizing(BoxSizing::ContentBox);
    s_cb_neg.set_absolute_inset(Rect { left: length(20.0), right: length(20.0), top: length(10.0), bottom: auto() });
    s_cb_neg.set_pad_left(40.0);
    s_cb_neg.set_pad_right(40.0);
    s_cb_neg.set_pad_top(7.0);
    s_cb_neg.set_pad_bottom(7.0);
    s_cb_neg.set_max_width(length(-10.0));
    s_cb_neg.set_aspect_ratio(Some(2.0));
    let c_cb_neg = add_leaf(&mut st, 6, 5, s_cb_neg);

    let mut root_s = LayoutStyle::default();
    root_s.set_display(Display::FlowRoot);
    root_s.set_position(Position::Relative);
    root_s.set_size(Size::new(length(400.0), length(400.0)));
    let root = add_node(&mut st, 1, 0, root_s, &[c_w, c_h, c_min, c_cb, c_cb_neg]);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);

    let bw = st.box_layout(c_w);
    approx(bw.w, 80.0);
    approx(bw.h, 40.0);

    let bh = st.box_layout(c_h);
    approx(bh.w, 160.0);
    approx(bh.h, 80.0);

    let bmin = st.box_layout(c_min);
    approx(bmin.w, 80.0);
    approx(bmin.h, 40.0);

    let bcb = st.box_layout(c_cb);
    approx(bcb.w, 120.0);
    approx(bcb.h, 34.0);

    let bcb_neg = st.box_layout(c_cb_neg);
    approx(bcb_neg.w, 80.0);
    approx(bcb_neg.h, 14.0);
}

#[test]
fn box_layout_insets_saturate_overflow_and_sanitize_non_finite_root_edges() {
    // Two finite `f32::MAX` edges saturate to `f32::MAX` rather than overflowing to `Inf`.
    let mut l_max = Layout::new();
    l_max.padding = Rect { left: f32::MAX, right: f32::MAX, top: f32::MAX, bottom: f32::MAX };
    l_max.border = Rect { left: f32::MAX, right: f32::MAX, top: f32::MAX, bottom: f32::MAX };
    let bl_max = BoxLayout::from_layout(&l_max);
    assert_box_finite(bl_max);
    assert_eq!(bl_max.inset, [f32::MAX; 4]);

    // Non-finite and negative edges sanitize to `0.0` per side before summing.
    let mut l_bad = Layout::new();
    l_bad.padding = Rect { left: f32::NAN, right: f32::NEG_INFINITY, top: f32::INFINITY, bottom: -5.0 };
    l_bad.border = Rect { left: 2.0, right: f32::INFINITY, top: f32::NAN, bottom: 3.0 };
    let bl_bad = BoxLayout::from_layout(&l_bad);
    assert_box_finite(bl_bad);
    assert_eq!(bl_bad.inset, [2.0, 0.0, 0.0, 3.0]);

    // End-to-end root, block child, and OOF child with `f32::MAX` padding + border stay finite.
    let mut st_max = LayoutStore::new();
    st_max.begin_commit();
    let mut blk_s = LayoutStyle::default();
    blk_s.set_display(Display::Block);
    blk_s.set_padding_all(f32::MAX);
    blk_s.set_border([f32::MAX; 4]);
    let blk = add_leaf(&mut st_max, 2, 1, blk_s);

    let mut oof_s = LayoutStyle::default();
    oof_s.set_position_absolute();
    oof_s.set_padding_all(f32::MAX);
    oof_s.set_border([f32::MAX; 4]);
    let oof = add_leaf(&mut st_max, 3, 2, oof_s);

    let mut root_max_s = LayoutStyle::default();
    root_max_s.set_display(Display::FlowRoot);
    root_max_s.set_position(Position::Relative);
    root_max_s.set_padding_all(f32::MAX);
    root_max_s.set_border([f32::MAX; 4]);
    let root_max = add_node(&mut st_max, 1, 0, root_max_s, &[blk, oof]);
    st_max.finish_flatten();

    st_max.compute_layout(root_max, Size::MAX_CONTENT, def_leaf);
    for slot in [root_max, blk, oof] {
        let b = st_max.box_layout(slot);
        assert_box_finite(b);
        assert_eq!(b.inset, [f32::MAX; 4]);
    }

    // Root layout with `NaN` padding and border produces finite `BoxLayout.inset` under both
    // definite and `MaxContent` viewport sizes.
    for avail in [
        Size::new(AvailableSpace::Definite(200.0), AvailableSpace::Definite(120.0)),
        Size::MAX_CONTENT,
    ] {
        let mut st_nan = LayoutStore::new();
        st_nan.begin_commit();
        let mut root_s = LayoutStyle::default();
        root_s.set_padding_all(f32::NAN);
        root_s.set_border([f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 2.0]);
        let root = add_leaf(&mut st_nan, 1, 0, root_s);
        st_nan.finish_flatten();
        st_nan.compute_layout(root, avail, def_leaf);
        let rb = st_nan.box_layout(root);
        assert_box_finite(rb);
        assert_eq!(rb.inset, [2.0, 0.0, 0.0, 0.0]);

        let mut st_all_nan = LayoutStore::new();
        st_all_nan.begin_commit();
        let mut root_all_s = LayoutStyle::default();
        root_all_s.set_padding_all(f32::NAN);
        root_all_s.set_border([f32::NAN; 4]);
        let root_all = add_leaf(&mut st_all_nan, 1, 0, root_all_s);
        st_all_nan.finish_flatten();
        st_all_nan.compute_layout(root_all, avail, def_leaf);
        let rb_all = st_all_nan.box_layout(root_all);
        assert_box_finite(rb_all);
        assert_eq!(rb_all.inset, [0.0; 4]);
    }
}
