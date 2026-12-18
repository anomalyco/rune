//! Regression tests for scroll-container `MinContent` sizing and post-clamp height
//! re-measurement in column flex containers.

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

const PARA_IDX: u32 = 10;

fn approx(a: f32, b: f32) {
    assert!(
        (a - b).abs() <= 1e-2,
        "expected {b}, got {a} (diff {})",
        (a - b).abs()
    );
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

#[derive(Clone, Copy)]
enum WideKind {
    ScrollX,
    Unbreakable,
    ShortOnly,
}

struct BubbleNodes {
    root: SlotId,
    lane: SlotId,
    face: SlotId,
    md: SlotId,
    para: SlotId,
    scroll_x: Option<SlotId>,
    wide_inner: Option<SlotId>,
}

fn build_bubble(
    st: &mut LayoutStore,
    kind: WideKind,
    with_max_w: bool,
    wrap_in_outer: bool,
) -> BubbleNodes {
    let para = add_node(
        st,
        10,
        PARA_IDX,
        LayoutStyle::rune_base(FlexDirection::Row),
        Some(1),
        &[],
    );
    let mut body_kids = vec![para];
    let (scroll_x, wide_inner) = match kind {
        WideKind::ScrollX => {
            let inner = add_node(st, 12, 12, fixed_style(600.0, 40.0), None, &[]);
            let mut sx_s = LayoutStyle::rune_base(FlexDirection::Column);
            sx_s.set_width(percent(1.0));
            sx_s.set_overflow(Overflow::Scroll, Overflow::Hidden);
            let sx = add_node(st, 11, 11, sx_s, None, &[inner]);
            body_kids.push(sx);
            (Some(sx), Some(inner))
        }
        WideKind::Unbreakable => {
            let inner = add_node(st, 12, 12, fixed_style(600.0, 40.0), None, &[]);
            body_kids.push(inner);
            (None, Some(inner))
        }
        WideKind::ShortOnly => (None, None),
    };

    let mut body_s = LayoutStyle::rune_base(FlexDirection::Column);
    body_s.set_width(percent(1.0));
    body_s.set_flex_shrink(1.0);
    body_s.set_min_width(length(0.0));
    let item_body = add_node(st, 9, 9, body_s, None, &body_kids);

    let marker = add_node(st, 8, 8, fixed_style(20.0, 16.0), None, &[]);

    let mut row_s = LayoutStyle::rune_base(FlexDirection::Row);
    row_s.set_width(percent(1.0));
    let row = add_node(st, 7, 7, row_s, None, &[marker, item_body]);

    let mut md_s = LayoutStyle::rune_base(FlexDirection::Column);
    md_s.set_width(percent(1.0));
    let md = add_node(st, 6, 6, md_s, None, &[row]);

    let mut face_s = LayoutStyle::rune_base(FlexDirection::Column);
    if with_max_w {
        face_s.set_max_width(percent(1.0));
    }
    face_s.set_pad_left(12.0);
    face_s.set_pad_right(12.0);
    face_s.set_pad_top(8.0);
    face_s.set_pad_bottom(8.0);
    let face = add_node(st, 5, 5, face_s, None, &[md]);

    let mut lane_s = LayoutStyle::rune_base(FlexDirection::Column);
    lane_s.set_width(length(295.0));
    lane_s.set_align_items(AlignItems::END);
    let lane = add_node(st, 4, 4, lane_s, None, &[face]);

    let root = if wrap_in_outer {
        let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
        root_s.set_size(Size::new(length(295.0), length(600.0)));
        add_node(st, 1, 0, root_s, None, &[lane])
    } else {
        lane
    };

    BubbleNodes {
        root,
        lane,
        face,
        md,
        para,
        scroll_x,
        wide_inner,
    }
}

fn measure_bubble(
    short: bool,
) -> impl FnMut(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput {
    move |inp, ctx, st| {
        compute_leaf_layout(inp, st, |known, avail| {
            if ctx != Some(PARA_IDX as usize) {
                return Size::ZERO;
            }
            if short {
                return Size::new(60.0, 20.0);
            }
            let w = known.width.unwrap_or_else(|| match avail.width {
                AvailableSpace::MinContent => 40.0,
                AvailableSpace::MaxContent => 500.0,
                AvailableSpace::Definite(dw) => dw.clamp(40.0, 500.0),
            });
            let h = known
                .height
                .unwrap_or_else(|| (10_000.0 / w.max(40.0)).ceil());
            Size::new(w, h)
        })
    }
}

#[test]
fn scroll_x_in_clamped_column_bubble_keeps_wrapped_height() {
    for (with_max_w, wrap_in_outer) in [(true, false), (true, true), (false, false)] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let n = build_bubble(&mut st, WideKind::ScrollX, with_max_w, wrap_in_outer);
        st.finish_flatten();

        st.compute_layout(n.root, Size::MAX_CONTENT, measure_bubble(false));
        let lane = st.box_layout(n.lane);
        let face = st.box_layout(n.face);
        let md = st.box_layout(n.md);
        let para = st.box_layout(n.para);
        let sx = st.box_layout(n.scroll_x.unwrap());
        let inner = st.box_layout(n.wide_inner.unwrap());

        assert!(face.w <= 295.0, "max_w={with_max_w} outer={wrap_in_outer}");
        approx(face.w, 295.0);
        approx(para.w, 251.0);
        approx(para.h, 40.0);
        assert!(
            face.h >= md.h + 16.0,
            "max_w={with_max_w} outer={wrap_in_outer}: face.h={} md.h={}",
            face.h,
            md.h
        );
        approx(face.h, 96.0);
        approx(lane.h, 96.0);
        approx(sx.w, 251.0);
        approx(inner.w, 600.0);
    }
}

#[test]
fn unbreakable_wide_child_in_clamped_column_bubble_remeasures_height() {
    for wrap_in_outer in [false, true] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let n = build_bubble(&mut st, WideKind::Unbreakable, true, wrap_in_outer);
        st.finish_flatten();

        st.compute_layout(n.root, Size::MAX_CONTENT, measure_bubble(false));
        let lane = st.box_layout(n.lane);
        let face = st.box_layout(n.face);
        let md = st.box_layout(n.md);
        let para = st.box_layout(n.para);

        assert!(face.w <= 295.0, "outer={wrap_in_outer}");
        approx(face.w, 295.0);
        approx(para.w, 251.0);
        approx(para.h, 40.0);
        assert!(
            face.h >= md.h + 16.0,
            "outer={wrap_in_outer}: face.h={} md.h={}",
            face.h,
            md.h
        );
        approx(face.h, 96.0);
        approx(lane.h, 96.0);
    }
}

#[test]
fn short_bubble_shrink_wraps_and_scroll_min_content_respects_insets() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let n = build_bubble(&mut st, WideKind::ShortOnly, true, false);
    st.finish_flatten();
    st.compute_layout(n.root, Size::MAX_CONTENT, measure_bubble(true));
    let face = st.box_layout(n.face);
    approx(face.w, 104.0);
    approx(face.h, 36.0);
    approx(face.x, 191.0);

    let run_scroll = |ov_y: Overflow, avail: Size<AvailableSpace>| {
        let mut s = LayoutStore::new();
        s.begin_commit();
        let inner = add_node(&mut s, 3, 2, fixed_style(600.0, 40.0), None, &[]);
        let mut sc_s = LayoutStyle::rune_base(FlexDirection::Column);
        sc_s.set_padding_all(4.0);
        sc_s.set_border([1.0, 1.0, 1.0, 1.0]);
        sc_s.set_overflow(Overflow::Scroll, ov_y);
        sc_s.set_scrollbar_width(12.0);
        let sc = add_node(&mut s, 2, 1, sc_s, None, &[inner]);
        let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
        root_s.set_align_items(AlignItems::FLEX_START);
        let root = add_node(&mut s, 1, 0, root_s, None, &[sc]);
        s.finish_flatten();
        s.compute_layout(root, avail, def_leaf);
        s.box_layout(sc)
    };

    let min_x = run_scroll(
        Overflow::Scroll,
        Size::new(AvailableSpace::MinContent, AvailableSpace::MaxContent),
    );
    approx(min_x.w, 22.0);
    approx(min_x.h, 62.0);

    let min_x_no_vgutter = run_scroll(
        Overflow::Hidden,
        Size::new(AvailableSpace::MinContent, AvailableSpace::MaxContent),
    );
    approx(min_x_no_vgutter.w, 10.0);

    let max_both = run_scroll(Overflow::Scroll, Size::MAX_CONTENT);
    approx(max_both.w, 622.0);

    let min_y = run_scroll(
        Overflow::Scroll,
        Size::new(AvailableSpace::MaxContent, AvailableSpace::MinContent),
    );
    approx(min_y.w, 622.0);
    approx(min_y.h, 22.0);
}

#[test]
fn remeasured_column_preserves_zero_basis_sibling_content_height() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let para = add_node(
        &mut st,
        10,
        PARA_IDX,
        LayoutStyle::rune_base(FlexDirection::Row),
        Some(1),
        &[],
    );
    let wide = add_node(&mut st, 12, 12, fixed_style(600.0, 40.0), None, &[]);
    let mut body_s = LayoutStyle::rune_base(FlexDirection::Column);
    body_s.set_width(percent(1.0));
    body_s.set_flex_shrink(1.0);
    body_s.set_min_width(length(0.0));
    let body = add_node(&mut st, 9, 9, body_s, None, &[para, wide]);
    let marker = add_node(&mut st, 8, 8, fixed_style(20.0, 16.0), None, &[]);
    let mut row_s = LayoutStyle::rune_base(FlexDirection::Row);
    row_s.set_width(percent(1.0));
    let row = add_node(&mut st, 7, 7, row_s, None, &[marker, body]);
    let mut md_s = LayoutStyle::rune_base(FlexDirection::Column);
    md_s.set_width(percent(1.0));
    let md = add_node(&mut st, 6, 6, md_s, None, &[row]);
    let mut face_s = LayoutStyle::rune_base(FlexDirection::Column);
    face_s.set_max_width(percent(1.0));
    face_s.set_pad_left(12.0);
    face_s.set_pad_right(12.0);
    face_s.set_pad_top(8.0);
    face_s.set_pad_bottom(8.0);
    let face = add_node(&mut st, 5, 5, face_s, None, &[md]);

    let sib_leaf = add_node(&mut st, 21, 21, fixed_style(50.0, 20.0), None, &[]);
    let mut sib_s = LayoutStyle::rune_base(FlexDirection::Column);
    sib_s.set_flex_basis(length(0.0));
    sib_s.set_flex_grow(1.0);
    sib_s.set_flex_shrink(1.0);
    sib_s.set_min_height(length(0.0));
    let sib = add_node(&mut st, 20, 20, sib_s, None, &[sib_leaf]);

    let mut lane_s = LayoutStyle::rune_base(FlexDirection::Column);
    lane_s.set_width(length(295.0));
    lane_s.set_align_items(AlignItems::END);
    let lane = add_node(&mut st, 4, 4, lane_s, None, &[face, sib]);
    st.finish_flatten();

    st.compute_layout(lane, Size::MAX_CONTENT, measure_bubble(false));
    approx(st.box_layout(face).h, 96.0);
    approx(st.box_layout(sib).h, 20.0);
    approx(st.box_layout(lane).h, 116.0);
}
