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

fn build_unbreakable_face(
    st: &mut LayoutStore,
    flex_shrink: f32,
    min_height: Option<f32>,
) -> SlotId {
    let para = add_node(
        st,
        10,
        PARA_IDX,
        LayoutStyle::rune_base(FlexDirection::Row),
        Some(1),
        &[],
    );
    let wide = add_node(st, 12, 12, fixed_style(600.0, 40.0), None, &[]);
    let mut body_s = LayoutStyle::rune_base(FlexDirection::Column);
    body_s.set_width(percent(1.0));
    body_s.set_flex_shrink(1.0);
    body_s.set_min_width(length(0.0));
    let body = add_node(st, 9, 9, body_s, None, &[para, wide]);
    let marker = add_node(st, 8, 8, fixed_style(20.0, 16.0), None, &[]);
    let mut row_s = LayoutStyle::rune_base(FlexDirection::Row);
    row_s.set_width(percent(1.0));
    let row = add_node(st, 7, 7, row_s, None, &[marker, body]);
    let mut md_s = LayoutStyle::rune_base(FlexDirection::Column);
    md_s.set_width(percent(1.0));
    let md = add_node(st, 6, 6, md_s, None, &[row]);
    let mut face_s = LayoutStyle::rune_base(FlexDirection::Column);
    face_s.set_max_width(percent(1.0));
    face_s.set_flex_shrink(flex_shrink);
    if let Some(mh) = min_height {
        face_s.set_min_height(length(mh));
    }
    face_s.set_pad_left(12.0);
    face_s.set_pad_right(12.0);
    face_s.set_pad_top(8.0);
    face_s.set_pad_bottom(8.0);
    add_node(st, 5, 5, face_s, None, &[md])
}

#[test]
fn overflow_hidden_preserves_min_content_size() {
    let run_ov = |ov_x: Overflow, ov_y: Overflow, avail: Size<AvailableSpace>| {
        let mut s = LayoutStore::new();
        s.begin_commit();
        let inner = add_node(&mut s, 3, 2, fixed_style(600.0, 40.0), None, &[]);
        let mut sc_s = LayoutStyle::rune_base(FlexDirection::Column);
        sc_s.set_padding_all(4.0);
        sc_s.set_border([1.0, 1.0, 1.0, 1.0]);
        sc_s.set_overflow(ov_x, ov_y);
        sc_s.set_scrollbar_width(12.0);
        let sc = add_node(&mut s, 2, 1, sc_s, None, &[inner]);
        let mut root_s = LayoutStyle::rune_base(FlexDirection::Column);
        root_s.set_align_items(AlignItems::FLEX_START);
        let root = add_node(&mut s, 1, 0, root_s, None, &[sc]);
        s.finish_flatten();
        s.compute_layout(root, avail, def_leaf);
        s.box_layout(sc)
    };

    let hidden_x = run_ov(
        Overflow::Hidden,
        Overflow::Hidden,
        Size::new(AvailableSpace::MinContent, AvailableSpace::MaxContent),
    );
    approx(hidden_x.w, 610.0);
    approx(hidden_x.h, 50.0);

    let hidden_y = run_ov(
        Overflow::Hidden,
        Overflow::Hidden,
        Size::new(AvailableSpace::MaxContent, AvailableSpace::MinContent),
    );
    approx(hidden_y.w, 610.0);
    approx(hidden_y.h, 50.0);

    let scroll_y_min_x = run_ov(
        Overflow::Hidden,
        Overflow::Scroll,
        Size::new(AvailableSpace::MinContent, AvailableSpace::MaxContent),
    );
    approx(scroll_y_min_x.w, 622.0);
    approx(scroll_y_min_x.h, 50.0);

    let scroll_y_min_y = run_ov(
        Overflow::Hidden,
        Overflow::Scroll,
        Size::new(AvailableSpace::MaxContent, AvailableSpace::MinContent),
    );
    approx(scroll_y_min_y.w, 622.0);
    approx(scroll_y_min_y.h, 10.0);
}

#[test]
fn no_extra_remeasure_probe_when_cross_width_matches_or_fits_max_width() {
    let run_leaf = |raw_w: f32| {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
        leaf_s.set_max_width(length(200.0));
        let leaf = add_node(&mut st, 2, 1, leaf_s, Some(1), &[]);
        let mut lane_s = LayoutStyle::rune_base(FlexDirection::Column);
        lane_s.set_size(Size::new(length(300.0), length(200.0)));
        lane_s.set_align_items(AlignItems::END);
        let lane = add_node(&mut st, 1, 0, lane_s, None, &[leaf]);
        st.finish_flatten();

        let mut compute_probes = 0usize;
        let mut clamped_main_probes = 0usize;
        st.compute_layout(lane, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(1) && inp.run_mode == RunMode::ComputeSize {
                compute_probes += 1;
                if inp.known_dimensions.width.is_some() {
                    clamped_main_probes += 1;
                }
            }
            compute_leaf_layout(inp, s, |known, _| {
                if ctx != Some(1) {
                    return Size::ZERO;
                }
                Size::new(
                    known.width.unwrap_or(raw_w),
                    if known.width.is_some() { 80.0 } else { 20.0 },
                )
            })
        });
        (compute_probes, clamped_main_probes, st.box_layout(leaf))
    };

    for raw_w in [150.0, 200.0] {
        let (probes, clamped, bx) = run_leaf(raw_w);
        assert!(
            probes <= 2,
            "raw_w={raw_w}: expected <= 2 probes, got {probes}"
        );
        assert_eq!(
            clamped, 0,
            "raw_w={raw_w}: unexpected clamped main re-measure"
        );
        approx(bx.w, raw_w);
        approx(bx.h, 20.0);
    }

    let (_, clamped_over, bx_over) = run_leaf(250.0);
    assert!(clamped_over > 0);
    approx(bx_over.w, 200.0);
    approx(bx_over.h, 80.0);

    let run_container = |wide_w: f32| {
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
        let wide = add_node(&mut st, 12, 12, fixed_style(wide_w, 40.0), None, &[]);
        let mut body_s = LayoutStyle::rune_base(FlexDirection::Column);
        body_s.set_width(percent(1.0));
        body_s.set_flex_shrink(1.0);
        body_s.set_min_width(length(0.0));
        let body = add_node(&mut st, 9, 9, body_s, None, &[para, wide]);
        let marker = add_node(&mut st, 8, 8, fixed_style(20.0, 16.0), None, &[]);
        let mut row_s = LayoutStyle::rune_base(FlexDirection::Row);
        row_s.set_width(percent(1.0));
        let row = add_node(&mut st, 7, 7, row_s, None, &[marker, body]);
        let mut face_s = LayoutStyle::rune_base(FlexDirection::Column);
        face_s.set_max_width(percent(1.0));
        face_s.set_pad_left(12.0);
        face_s.set_pad_right(12.0);
        face_s.set_pad_top(8.0);
        face_s.set_pad_bottom(8.0);
        let face = add_node(&mut st, 5, 5, face_s, None, &[row]);
        let mut lane_s = LayoutStyle::rune_base(FlexDirection::Column);
        lane_s.set_width(length(295.0));
        lane_s.set_align_items(AlignItems::END);
        let lane = add_node(&mut st, 4, 4, lane_s, None, &[face]);
        st.finish_flatten();

        let mut probes = 0usize;
        st.compute_layout(lane, Size::MAX_CONTENT, |inp, ctx, s| {
            if ctx == Some(PARA_IDX as usize) && inp.run_mode == RunMode::ComputeSize {
                probes += 1;
            }
            compute_leaf_layout(inp, s, |_, _| {
                if ctx == Some(PARA_IDX as usize) {
                    Size::new(40.0, 20.0)
                } else {
                    Size::ZERO
                }
            })
        });
        (probes, st.box_layout(face))
    };

    let (probes_under, _) = run_container(200.0);
    let (probes_exact, face_exact) = run_container(251.0);
    approx(face_exact.w, 295.0);
    assert_eq!(probes_exact, probes_under);
}

#[test]
fn remeasured_column_updates_unstretched_aspect_ratio_sibling_width() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut face_s = LayoutStyle::rune_base(FlexDirection::Row);
    face_s.set_max_width(length(200.0));
    let face = add_node(&mut st, 2, 1, face_s, Some(1), &[]);

    let mut sib_s = LayoutStyle::rune_base(FlexDirection::Row);
    sib_s.set_flex_basis(length(0.0));
    sib_s.set_flex_grow(1.0);
    sib_s.set_flex_shrink(1.0);
    sib_s.set_min_height(length(0.0));
    sib_s.set_aspect_ratio(Some(0.5));
    let sib = add_node(&mut st, 3, 2, sib_s, Some(1), &[]);

    let mut lane_s = LayoutStyle::rune_base(FlexDirection::Column);
    lane_s.set_size(Size::new(length(295.0), length(200.0)));
    lane_s.set_align_items(AlignItems::END);
    let lane = add_node(&mut st, 1, 0, lane_s, None, &[face, sib]);
    st.finish_flatten();

    st.compute_layout(lane, Size::MAX_CONTENT, |inp, ctx, s| {
        compute_leaf_layout(inp, s, |known, _| {
            if ctx != Some(1) {
                return Size::ZERO;
            }
            if let Some(w) = known.width {
                Size::new(w, 80.0)
            } else {
                Size::new(400.0, 20.0)
            }
        })
    });

    let fl = st.box_layout(face);
    let sl = st.box_layout(sib);
    approx(fl.w, 200.0);
    approx(fl.h, 80.0);
    approx(sl.h, 120.0);
    approx(sl.w, 60.0);
    approx(sl.x, 235.0);
}

#[test]
fn remeasured_shrinkable_child_keeps_new_content_minimum_height() {
    // Container with `min-height: auto` and `flex-shrink: 1` must keep its wrapped 96 px minimum
    // rather than shrinking to the stale pre-clamp 73 px minimum or container height.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let face = build_unbreakable_face(&mut st, 1.0, None);
    let mut lane_s = LayoutStyle::rune_base(FlexDirection::Column);
    lane_s.set_size(Size::new(length(295.0), length(60.0)));
    lane_s.set_align_items(AlignItems::END);
    let lane = add_node(&mut st, 4, 4, lane_s, None, &[face]);
    st.finish_flatten();
    st.compute_layout(lane, Size::MAX_CONTENT, measure_bubble(false));
    approx(st.box_layout(face).h, 96.0);

    // Explicit `min-height: 0` still permits shrinking.
    let mut st_zero = LayoutStore::new();
    st_zero.begin_commit();
    let face_zero = build_unbreakable_face(&mut st_zero, 1.0, Some(0.0));
    let mut lane_zero_s = LayoutStyle::rune_base(FlexDirection::Column);
    lane_zero_s.set_size(Size::new(length(295.0), length(60.0)));
    lane_zero_s.set_align_items(AlignItems::END);
    let lane_zero = add_node(&mut st_zero, 4, 4, lane_zero_s, None, &[face_zero]);
    st_zero.finish_flatten();
    st_zero.compute_layout(lane_zero, Size::MAX_CONTENT, measure_bubble(false));
    approx(st_zero.box_layout(face_zero).h, 60.0);

    // Leaf whose initial `resolved_minimum_main_size` was deferred (`NaN`) uses its clamped
    // `MinContent` height (80 px when fixed, or 30 px when `MinContent < MaxContent`).
    for (lane_h, min_h, expected_h) in [(100.0, 80.0, 80.0), (70.0, 30.0, 30.0)] {
        let mut lst = LayoutStore::new();
        lst.begin_commit();
        let mut leaf_s = LayoutStyle::rune_base(FlexDirection::Row);
        leaf_s.set_max_width(length(200.0));
        leaf_s.set_flex_shrink(1.0);
        let leaf = add_node(&mut lst, 2, 1, leaf_s, Some(1), &[]);
        let sib = add_node(&mut lst, 3, 2, fixed_style(50.0, 50.0), None, &[]);
        let mut ls = LayoutStyle::rune_base(FlexDirection::Column);
        ls.set_size(Size::new(length(300.0), length(lane_h)));
        ls.set_align_items(AlignItems::END);
        let root = add_node(&mut lst, 1, 0, ls, None, &[leaf, sib]);
        lst.finish_flatten();
        lst.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
            compute_leaf_layout(inp, s, |known, avail| {
                if ctx != Some(1) {
                    return Size::ZERO;
                }
                let w = known.width.unwrap_or(400.0);
                let h = if known.width.is_some() {
                    if avail.height == AvailableSpace::MinContent {
                        min_h
                    } else {
                        80.0
                    }
                } else {
                    20.0
                };
                Size::new(w, h)
            })
        });
        approx(lst.box_layout(leaf).h, expected_h);
    }
}

#[test]
fn auto_height_column_clamps_non_shrinking_column_reverse_child_max_height() {
    for avail in [
        Size::MAX_CONTENT,
        Size::new(
            AvailableSpace::Definite(300.0),
            AvailableSpace::Definite(400.0),
        ),
    ] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let content = add_node(&mut st, 3, 2, fixed_style(100.0, 600.0), None, &[]);
        let mut child_s = LayoutStyle::rune_base(FlexDirection::ColumnReverse);
        child_s.set_flex_shrink(0.0);
        child_s.set_max_height(length(100.0));
        let child = add_node(&mut st, 2, 1, child_s, None, &[content]);
        let mut parent_s = LayoutStyle::rune_base(FlexDirection::Column);
        parent_s.set_width(length(300.0));
        let parent = add_node(&mut st, 1, 0, parent_s, None, &[child]);
        st.finish_flatten();

        st.compute_layout(parent, avail, def_leaf);
        approx(st.box_layout(child).h, 100.0);
        approx(st.box_layout(parent).h, 100.0);
    }
}

#[test]
fn auto_main_flex_clamps_non_shrinking_fast_path_child_max_main() {
    for avail in [
        Size::MAX_CONTENT,
        Size::new(
            AvailableSpace::Definite(300.0),
            AvailableSpace::Definite(400.0),
        ),
    ] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let content = add_node(&mut st, 3, 2, fixed_style(100.0, 600.0), None, &[]);
        let mut child_s = LayoutStyle::rune_base(FlexDirection::Column);
        child_s.set_flex_shrink(0.0);
        child_s.set_max_height(length(100.0));
        let child = add_node(&mut st, 2, 1, child_s, None, &[content]);
        let mut parent_s = LayoutStyle::rune_base(FlexDirection::Column);
        parent_s.set_width(length(300.0));
        let parent = add_node(&mut st, 1, 0, parent_s, None, &[child]);
        st.finish_flatten();

        st.compute_layout(parent, avail, def_leaf);
        approx(st.box_layout(child).h, 100.0);
        approx(st.box_layout(parent).h, 100.0);
    }

    for child_dir in [FlexDirection::Row, FlexDirection::ColumnReverse] {
        for avail in [
            Size::MAX_CONTENT,
            Size::new(
                AvailableSpace::Definite(400.0),
                AvailableSpace::Definite(300.0),
            ),
        ] {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let content = add_node(&mut st, 3, 2, fixed_style(600.0, 100.0), None, &[]);
            let mut child_s = LayoutStyle::rune_base(child_dir);
            child_s.set_flex_shrink(0.0);
            child_s.set_max_width(length(100.0));
            let child = add_node(&mut st, 2, 1, child_s, None, &[content]);
            let mut parent_s = LayoutStyle::rune_base(FlexDirection::Row);
            parent_s.set_height(length(300.0));
            let parent = add_node(&mut st, 1, 0, parent_s, None, &[child]);
            st.finish_flatten();

            st.compute_layout(parent, avail, def_leaf);
            approx(st.box_layout(child).w, 100.0);
            approx(st.box_layout(parent).w, 100.0);
        }
    }
}

#[test]
fn auto_height_column_clamps_content_basis_preferred_height_and_margin_floor() {
    let measure_tall = |inp: LayoutInput, ctx: Option<usize>, s: &LayoutStyle| {
        compute_leaf_layout(inp, s, |known, _| {
            if ctx != Some(1) {
                return Size::ZERO;
            }
            Size::new(known.width.unwrap_or(100.0), known.height.unwrap_or(600.0))
        })
    };

    let avails = [
        Size::MAX_CONTENT,
        Size::new(
            AvailableSpace::Definite(300.0),
            AvailableSpace::Definite(400.0),
        ),
    ];

    for pref_h in [50.0, 200.0, 600.0] {
        for avail in avails {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let mut child_s = LayoutStyle::rune_base(FlexDirection::Row);
            child_s.set_flex_basis(Dimension::content());
            child_s.set_flex_shrink(0.0);
            child_s.set_height(length(pref_h));
            child_s.set_max_height(length(100.0));
            let child = add_node(&mut st, 2, 1, child_s, Some(1), &[]);
            let mut parent_s = LayoutStyle::rune_base(FlexDirection::Column);
            parent_s.set_width(length(300.0));
            let parent = add_node(&mut st, 1, 0, parent_s, None, &[child]);
            st.finish_flatten();

            st.compute_layout(parent, avail, measure_tall);
            approx(st.box_layout(child).h, 100.0);
            approx(st.box_layout(parent).h, 100.0);
        }
    }

    // Indefinite-basis padding+border floor applies before margins (pb=24 > max=10, margin=16 -> 40).
    for avail in avails {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut child_s = LayoutStyle::rune_base(FlexDirection::Row);
        child_s.set_flex_basis(Dimension::content());
        child_s.set_flex_shrink(0.0);
        child_s.set_height(length(200.0));
        child_s.set_max_height(length(10.0));
        child_s.set_pad_top(12.0);
        child_s.set_pad_bottom(12.0);
        child_s.set_margin_top(8.0);
        child_s.set_margin_bottom(8.0);
        let child = add_node(&mut st, 2, 1, child_s, Some(1), &[]);
        let mut parent_s = LayoutStyle::rune_base(FlexDirection::Column);
        parent_s.set_width(length(300.0));
        let parent = add_node(&mut st, 1, 0, parent_s, None, &[child]);
        st.finish_flatten();

        st.compute_layout(parent, avail, measure_tall);
        approx(st.box_layout(child).h, 24.0);
        approx(st.box_layout(parent).h, 40.0);
    }
}

#[test]
fn nested_scroll_viewport_preserves_explicit_min_height_in_parent_column() {
    let run = |basis: f32, min_h: LengthPercentageAuto| -> (f32, f32, f32) {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let content = add_node(&mut st, 5, 4, fixed_style(270.0, 1440.0), None, &[]);
        let mut list_s = LayoutStyle::rune_base(FlexDirection::Column);
        list_s.set_flex_grow(1.0);
        list_s.set_flex_shrink(1.0);
        list_s.set_flex_basis(length(basis));
        list_s.set_min_height(min_h);
        list_s.set_overflow(Overflow::Hidden, Overflow::Scroll);
        let list = add_node(&mut st, 4, 3, list_s, None, &[content]);
        let header = add_node(&mut st, 3, 2, fixed_style(270.0, 42.0), None, &[]);
        let mut pane_s = LayoutStyle::rune_base(FlexDirection::Column);
        pane_s.set_flex_grow(1.0);
        pane_s.set_flex_shrink(1.0);
        pane_s.set_flex_basis(length(0.0));
        let pane = add_node(&mut st, 2, 1, pane_s, None, &[header, list]);
        let toolbar = add_node(&mut st, 6, 5, fixed_style(270.0, 130.0), None, &[]);
        let mut panel_s = LayoutStyle::rune_base(FlexDirection::Column);
        panel_s.set_size(Size::new(length(270.0), length(177.0)));
        panel_s.set_overflow(Overflow::Hidden, Overflow::Scroll);
        let panel = add_node(&mut st, 1, 0, panel_s, None, &[toolbar, pane]);
        st.finish_flatten();

        let avail = Size::new(
            AvailableSpace::Definite(270.0),
            AvailableSpace::Definite(177.0),
        );
        st.compute_layout(panel, avail, def_leaf);
        (st.box_layout(panel).h, st.box_layout(pane).h, st.box_layout(list).h)
    };

    for (basis, exp_pane, exp_list) in [
        (0.0, 114.0, 72.0),
        (36.0, 114.0, 72.0),
        (72.0, 114.0, 72.0),
        (90.0, 132.0, 90.0),
    ] {
        let (panel_h, pane_h, list_h) = run(basis, length(72.0));
        approx(panel_h, 177.0);
        approx(pane_h, exp_pane);
        approx(list_h, exp_list);
    }

    // Automatic (`auto`) and explicit zero minimums keep scrollable content excluded.
    for min_h in [auto(), length(0.0)] {
        let (panel_h, pane_h, list_h) = run(0.0, min_h);
        approx(panel_h, 177.0);
        approx(pane_h, 47.0);
        approx(list_h, 5.0);
    }
}

#[test]
fn scroll_container_explicit_min_row_max_content_content_box_and_min_over_max() {
    fn run_col(configure: impl FnOnce(&mut LayoutStyle)) -> (f32, f32) {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let tall = add_node(&mut st, 3, 2, fixed_style(200.0, 1440.0), None, &[]);
        let mut sc_s = LayoutStyle::rune_base(FlexDirection::Column);
        sc_s.set_flex_grow(1.0);
        sc_s.set_flex_shrink(1.0);
        sc_s.set_flex_basis(length(0.0));
        sc_s.set_overflow(Overflow::Hidden, Overflow::Scroll);
        configure(&mut sc_s);
        let sc = add_node(&mut st, 2, 1, sc_s, None, &[tall]);
        let mut col_s = LayoutStyle::rune_base(FlexDirection::Column);
        col_s.set_width(length(200.0));
        let col = add_node(&mut st, 1, 0, col_s, None, &[sc]);
        st.finish_flatten();

        st.compute_layout(col, Size::MAX_CONTENT, def_leaf);
        (st.box_layout(col).h, st.box_layout(sc).h)
    }

    for ov in [Overflow::Scroll, Overflow::Hidden] {
        for avail in [Size::MIN_CONTENT, Size::MAX_CONTENT] {
            let mut st = LayoutStore::new();
            st.begin_commit();
            let wide = add_node(&mut st, 3, 2, fixed_style(1440.0, 40.0), None, &[]);
            let mut sc_s = LayoutStyle::rune_base(FlexDirection::Row);
            sc_s.set_flex_grow(1.0);
            sc_s.set_flex_shrink(1.0);
            sc_s.set_flex_basis(length(0.0));
            sc_s.set_min_width(length(72.0));
            sc_s.set_overflow(ov, Overflow::Visible);
            let sc = add_node(&mut st, 2, 1, sc_s, None, &[wide]);
            let lead = add_node(&mut st, 4, 3, fixed_style(42.0, 40.0), None, &[]);
            let row = add_node(
                &mut st,
                1,
                0,
                LayoutStyle::rune_base(FlexDirection::Row),
                None,
                &[lead, sc],
            );
            st.finish_flatten();

            st.compute_layout(row, avail, def_leaf);
            approx(st.box_layout(row).w, 114.0);
            approx(st.box_layout(sc).w, 72.0);
        }
    }

    // `Size::MAX_CONTENT` spot-checks: `ContentBox` includes padding; `min_height > max_height` wins.
    let (cb_col, cb_sc) = run_col(|s| {
        s.set_box_sizing(BoxSizing::ContentBox);
        s.set_pad_top(10.0);
        s.set_pad_bottom(6.0);
        s.set_min_height(length(72.0));
    });
    approx(cb_col, 88.0);
    approx(cb_sc, 88.0);

    let (cl_col, cl_sc) = run_col(|s| {
        s.set_min_height(length(100.0));
        s.set_max_height(length(40.0));
    });
    approx(cl_col, 100.0);
    approx(cl_sc, 100.0);
}
