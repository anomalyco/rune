//! CSS Block / FlowRoot margin-collapsing and out-of-flow (`Position::Absolute`) tests.

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

fn approx(a: f32, b: f32) {
    assert!((a - b).abs() <= 1e-2, "expected {b}, got {a} (diff {})", (a - b).abs());
}

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

#[cfg(feature = "block-layout")]
#[test]
fn block_vertical_margin_collapsing_and_centering() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut a = LayoutStyle::default();
    a.set_display(Display::Block);
    a.set_size(Size::new(length(100.0), length(20.0)));
    a.set_margin_bottom(30.0);
    a.set_margin(Rect { left: auto(), right: auto(), top: length(0.0), bottom: length(30.0) });
    let (ca, _) = st.sync_node(2, 1, a, None, false, m, false);

    let m = st.begin_children();
    let mut b = LayoutStyle::default();
    b.set_display(Display::Block);
    b.set_size(Size::new(length(100.0), length(25.0)));
    b.set_margin_top(20.0);
    let (cb, _) = st.sync_node(3, 2, b, None, false, m, false);

    let rm = st.begin_children();
    st.push_child(ca);
    st.push_child(cb);
    let mut rs = LayoutStyle::default();
    rs.set_display(Display::FlowRoot);
    rs.set_width(length(300.0));
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // 30 and 20 collapse to 30 (not 50). `ca` centered in 300 -> x = 100.
    approx(st.box_layout(ca).x, 100.0);
    approx(st.box_layout(cb).y, 50.0);
    approx(st.box_layout(root).h, 75.0);
}

#[cfg(feature = "block-layout")]
#[test]
fn block_negative_margin_collapse_and_empty_through() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut a = LayoutStyle::default();
    a.set_display(Display::Block);
    a.set_size(Size::new(length(50.0), length(20.0)));
    a.set_margin_bottom(25.0);
    let (ca, _) = st.sync_node(2, 1, a, None, false, m, false);

    let m = st.begin_children();
    let mut empty = LayoutStyle::default();
    empty.set_display(Display::Block);
    empty.set_margin_top(10.0);
    empty.set_margin_bottom(-5.0);
    let (ce, _) = st.sync_node(3, 2, empty, None, false, m, false);

    let m = st.begin_children();
    let mut b = LayoutStyle::default();
    b.set_display(Display::Block);
    b.set_size(Size::new(length(50.0), length(20.0)));
    b.set_margin_top(-10.0);
    let (cb, _) = st.sync_node(4, 3, b, None, false, m, false);

    let rm = st.begin_children();
    st.push_child(ca);
    st.push_child(ce);
    st.push_child(cb);
    let mut rs = LayoutStyle::default();
    rs.set_display(Display::FlowRoot);
    rs.set_width(length(100.0));
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // max(+25, +10) = +25, min(-5, -10) = -10 -> 25 + (-10) = 15.
    approx(st.box_layout(cb).y, 35.0);
}

#[test]
fn absolute_insets_stretch_auto_margin_and_static_position() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    // 1. Stretched by left+right, top+bottom
    let m = st.begin_children();
    let mut s1 = LayoutStyle::rune_base(FlexDirection::Row);
    s1.set_absolute_inset(Rect { left: length(10.0), right: length(20.0), top: length(5.0), bottom: length(15.0) });
    let (c1, _) = st.sync_node(2, 1, s1, None, false, m, false);

    // 2. Centered via left:0 right:0 + auto margins
    let m = st.begin_children();
    let mut s2 = LayoutStyle::rune_base(FlexDirection::Row);
    s2.set_size(Size::new(length(60.0), length(40.0)));
    s2.set_absolute_inset(Rect { left: length(0.0), right: length(0.0), top: length(0.0), bottom: length(0.0) });
    s2.set_margin(Rect { left: auto(), right: auto(), top: auto(), bottom: auto() });
    let (c2, _) = st.sync_node(3, 2, s2, None, false, m, false);

    // 3. Static position fallback inside centered flex container
    let m = st.begin_children();
    let mut s3 = LayoutStyle::rune_base(FlexDirection::Row);
    s3.set_size(Size::new(length(40.0), length(20.0)));
    s3.set_position_absolute();
    let (c3, _) = st.sync_node(4, 3, s3, None, false, m, false);

    // 4. Right/bottom anchored with percent inset
    let m = st.begin_children();
    let mut s4 = LayoutStyle::rune_base(FlexDirection::Row);
    s4.set_size(Size::new(length(50.0), length(30.0)));
    s4.set_absolute_inset(Rect { left: auto(), right: percent(0.1), top: auto(), bottom: length(10.0) });
    let (c4, _) = st.sync_node(5, 4, s4, None, false, m, false);

    let rm = st.begin_children();
    for c in [c1, c2, c3, c4] { st.push_child(c); }
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_size(Size::new(length(200.0), length(100.0)));
    rs.set_justify_content(JustifyContent::CENTER);
    rs.set_align_items(AlignItems::CENTER);
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    let b1 = st.box_layout(c1);
    approx(b1.x, 10.0); approx(b1.y, 5.0); approx(b1.w, 170.0); approx(b1.h, 80.0);
    let b2 = st.box_layout(c2);
    approx(b2.x, 70.0); approx(b2.y, 30.0);
    let b3 = st.box_layout(c3);
    approx(b3.x, 80.0); approx(b3.y, 40.0);
    let b4 = st.box_layout(c4);
    approx(b4.x, 130.0); approx(b4.y, 60.0);
}

#[test]
fn absolute_bubbles_past_static_parent_to_relative_ancestor() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let mut abs = LayoutStyle::rune_base(FlexDirection::Row);
    abs.set_size(Size::new(length(20.0), length(20.0)));
    abs.set_absolute_inset(Rect { left: length(15.0), right: auto(), top: length(25.0), bottom: auto() });
    let (c_abs, _) = st.sync_node(3, 2, abs, None, false, m, false);

    let mm = st.begin_children();
    st.push_child(c_abs);
    let mut mid = LayoutStyle::default(); // Position::Static
    mid.set_size(Size::new(length(100.0), length(100.0)));
    let (c_mid, _) = st.sync_node(2, 1, mid, None, false, mm, false);

    let rm = st.begin_children();
    st.push_child(c_mid);
    let mut root_s = LayoutStyle::rune_base(FlexDirection::Row); // Position::Relative
    root_s.set_size(Size::new(length(300.0), length(200.0)));
    root_s.set_padding_all(50.0);
    let (root, _) = st.sync_node(1, 0, root_s, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    // Relative to root's padding box (border = 0), NOT mid at (50, 50).
    let b = st.box_layout(c_abs);
    approx(b.x, 15.0);
    approx(b.y, 25.0);
}

#[test]
fn oof_auto_width_clamps_before_final_layout_for_percent_descendants() {
    let run = |max_w: Option<f32>, label_w: f32| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let lm = st.begin_children();
        let mut ls = LayoutStyle::rune_base(FlexDirection::Row);
        ls.set_flex_shrink(1.0);
        ls.set_min_width(length(0.0));
        let (label, _) = st.sync_node(10, 10, ls, Some(1), false, lm, false);

        let cm = st.begin_children();
        st.push_child(label);
        let mut cs = LayoutStyle::rune_base(FlexDirection::Row);
        cs.set_flex_shrink(1.0);
        cs.set_min_width(length(0.0));
        let (content, _) = st.sync_node(9, 9, cs, None, false, cm, false);

        let sm = st.begin_children();
        let mut ss = LayoutStyle::rune_base(FlexDirection::Row);
        ss.set_size(Size::new(length(40.0), length(16.0)));
        let (shortcut, _) = st.sync_node(8, 8, ss, None, false, sm, false);

        let rm = st.begin_children();
        st.push_child(content);
        st.push_child(shortcut);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_height(length(28.0));
        let (item_row, _) = st.sync_node(7, 7, rs, None, false, rm, false);

        let vm = st.begin_children();
        st.push_child(item_row);
        let mut vs = LayoutStyle::rune_base(FlexDirection::Column);
        vs.set_width(percent(1.0));
        vs.set_flex_shrink(1.0);
        vs.set_min_height(length(0.0));
        vs.set_overflow(Overflow::Visible, Overflow::Scroll);
        let (scroll_vp, _) = st.sync_node(6, 6, vs, None, false, vm, false);

        let wm = st.begin_children();
        st.push_child(scroll_vp);
        let mut ws = LayoutStyle::rune_base(FlexDirection::Column);
        ws.set_width(percent(1.0));
        ws.set_flex_shrink(1.0);
        ws.set_min_height(length(0.0));
        let (scroll_wrap, _) = st.sync_node(5, 5, ws, None, false, wm, false);

        let om = st.begin_children();
        st.push_child(scroll_wrap);
        let mut os = LayoutStyle::rune_base(FlexDirection::Column);
        os.set_position_absolute();
        os.set_inset(Rect { left: length(16.0), top: length(40.0), right: auto(), bottom: auto() });
        os.set_min_width(length(160.0));
        if let Some(mw) = max_w {
            os.set_max_width(length(mw));
        }
        os.set_padding_all(4.0);
        let (overlay, _) = st.sync_node(2, 2, os, None, false, om, false);

        let root_m = st.begin_children();
        st.push_child(overlay);
        let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
        root_s.set_size(Size::new(length(900.0), length(400.0)));
        let (root, _) = st.sync_node(1, 0, root_s, None, false, root_m, false);
        st.finish_flatten();

        st.compute_layout(root, Size::new(AvailableSpace::Definite(900.0), AvailableSpace::Definite(400.0)), |inp, ctx, s| {
            compute_leaf_layout(inp, s, |_, _| if ctx == Some(10) { Size::new(label_w, 16.0) } else { Size::ZERO })
        });
        (
            st.box_layout(overlay),
            st.box_layout(scroll_wrap),
            st.box_layout(scroll_vp),
            st.box_layout(label),
            st.box_layout(shortcut),
        )
    };

    // Clamped at max_width(220): percent wrappers resolve to 212 pt and the label shrinks to 172 pt.
    let (ov, wrap, vp, lbl, sc) = run(Some(220.0), 500.0);
    approx(ov.w, 220.0);
    approx(wrap.w, 212.0);
    approx(vp.w, 212.0);
    approx(lbl.w, 172.0);
    approx(sc.x, 172.0);
    approx(sc.w, 40.0);

    // Unbounded: grows to full intrinsic content width (500 + 40 + 8 = 548 pt).
    let (ov, wrap, _, lbl, _) = run(None, 500.0);
    approx(ov.w, 548.0);
    approx(wrap.w, 540.0);
    approx(lbl.w, 500.0);

    // Short label: min_width(160) floors the overlay and percent wrapper resolves to 152 pt.
    let (ov, wrap, _, lbl, _) = run(Some(220.0), 30.0);
    approx(ov.w, 160.0);
    approx(wrap.w, 152.0);
    approx(lbl.w, 30.0);
}

#[test]
fn oof_padding_floors_clamped_size_over_smaller_max_size() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let lm = st.begin_children();
    let mut ls = LayoutStyle::rune_base(FlexDirection::Row);
    ls.set_size(Size::new(length(5.0), length(5.0)));
    let (leaf, _) = st.sync_node(3, 2, ls, None, false, lm, false);

    let om = st.begin_children();
    st.push_child(leaf);
    let mut os = LayoutStyle::rune_base(FlexDirection::Column);
    os.set_position_absolute();
    os.set_inset(Rect { left: length(0.0), top: length(0.0), right: auto(), bottom: auto() });
    os.set_padding_all(12.0);
    os.set_max_width(length(10.0));
    os.set_max_height(length(10.0));
    let (overlay, _) = st.sync_node(2, 1, os, None, false, om, false);

    let rm = st.begin_children();
    st.push_child(overlay);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Column);
    rs.set_size(Size::new(length(300.0), length(200.0)));
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::new(AvailableSpace::Definite(300.0), AvailableSpace::Definite(200.0)), def_leaf);
    approx(st.box_layout(overlay).w, 24.0);
    approx(st.box_layout(overlay).h, 24.0);
}
