//! Regression tests for growing row items with an explicit preferred width under definite
//! available space, and for re-measuring stretched container children in auto-width columns.

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

const SAMPLE_IDX: u32 = 10;
const REPLY_IDX: u32 = 11;

fn approx(a: f32, b: f32, label: &str) {
    assert!((a - b).abs() <= 1e-2, "{label}: expected {b}, got {a}");
}

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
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

fn shrink_style(dir: FlexDirection) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(dir);
    s.set_flex_shrink(1.0);
    s.set_min_width(length(0.0));
    s
}

fn wrap_measure(
    sample_one_line_w: f32,
    reply_w: f32,
    line_h: f32,
) -> impl FnMut(LayoutInput, Option<usize>, &LayoutStyle) -> LayoutOutput {
    move |inp, ctx, st| {
        compute_leaf_layout(inp, st, |known, avail| match ctx {
            Some(c) if c == SAMPLE_IDX as usize => {
                let limit = known.width.or(match avail.width {
                    AvailableSpace::Definite(w) => Some(w.max(0.0)),
                    AvailableSpace::MinContent => Some(0.0),
                    AvailableSpace::MaxContent => None,
                });
                let lines = match limit {
                    Some(w) if w + 1e-3 < sample_one_line_w => 2.0,
                    _ => 1.0,
                };
                Size::new(
                    known.width.unwrap_or_else(|| limit.map_or(sample_one_line_w, |w| w.min(sample_one_line_w))),
                    known.height.unwrap_or(lines * line_h),
                )
            }
            Some(c) if c == REPLY_IDX as usize => {
                Size::new(known.width.unwrap_or(reply_w), known.height.unwrap_or(line_h))
            }
            _ => Size::ZERO,
        })
    }
}

fn run_quote_bubble(
    child_w: Option<f32>,
    sample_w: f32,
    reply_w: f32,
    viewport_w: f32,
    wrap_in_outer: bool,
) -> (BoxLayout, BoxLayout, BoxLayout) {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut sample_s = LayoutStyle::rune_base(FlexDirection::Row);
    sample_s.set_width(percent(1.0));
    let sample = add_node(&mut st, 6, SAMPLE_IDX, sample_s, Some(1), &[]);

    let mut lines_s = LayoutStyle::rune_base(FlexDirection::Column);
    if let Some(w) = child_w {
        lines_s.set_width(length(w));
    }
    lines_s.set_grow(1.0);
    lines_s.set_min_width(length(0.0));
    let lines = add_node(&mut st, 5, 5, lines_s, None, &[sample]);

    let quote = add_node(&mut st, 4, 4, shrink_style(FlexDirection::Row), None, &[lines]);
    let reply = add_node(
        &mut st,
        3,
        REPLY_IDX,
        LayoutStyle::rune_base(FlexDirection::Row),
        Some(2),
        &[],
    );
    let bubble = add_node(
        &mut st,
        2,
        2,
        shrink_style(FlexDirection::Column),
        None,
        &[quote, reply],
    );
    let root = if wrap_in_outer {
        let mut outer_col_s = shrink_style(FlexDirection::Column);
        outer_col_s.set_align_items(AlignItems::FLEX_START);
        let outer_col = add_node(&mut st, 1, 1, outer_col_s, None, &[bubble]);
        let mut root_s = LayoutStyle::rune_base(FlexDirection::Row);
        root_s.set_size(Size::new(length(viewport_w), length(400.0)));
        add_node(&mut st, 0, 0, root_s, None, &[outer_col])
    } else {
        bubble
    };
    st.finish_flatten();

    let avail = Size::new(AvailableSpace::Definite(viewport_w), AvailableSpace::Definite(400.0));
    st.compute_layout(root, avail, wrap_measure(sample_w, reply_w, 16.0));
    (st.box_layout(bubble), st.box_layout(quote), st.box_layout(reply))
}

#[test]
fn growing_row_child_keeps_explicit_width_in_content_sized_column() {
    let (bubble, quote, reply) = run_quote_bubble(Some(180.0), 120.0, 26.0, 620.0, true);
    approx(bubble.w, 180.0, "bubble width preserves growing child width");
    approx(quote.w, 180.0, "quote width");
    approx(quote.h, 16.0, "sample fits on one line at 180");
    approx(bubble.h, reply.y + reply.h, "no empty space below reply");
    approx(bubble.h, 32.0, "bubble height is two single lines");
}

#[test]
fn auto_width_column_remeasures_row_stretched_by_wider_sibling() {
    for wrap_in_outer in [true, false] {
        // Explicit width (180) already fits sample (120).
        let (b, q, r) = run_quote_bubble(Some(180.0), 120.0, 220.0, 620.0, wrap_in_outer);
        approx(b.w, 220.0, "w=180 bubble width");
        approx(q.h, 16.0, "w=180 quote height");
        approx(b.h, r.y + r.h, "w=180 no trailing gap");
        approx(b.h, 32.0, "w=180 bubble height");

        // Explicit width (80) wraps sample (120) to 2 lines, then sibling (220) stretches it to 1.
        let (b, q, r) = run_quote_bubble(Some(80.0), 120.0, 220.0, 620.0, wrap_in_outer);
        approx(b.w, 220.0, "w=80 bubble width");
        approx(q.h, 16.0, "w=80 quote remeasured to 1 line");
        approx(b.h, r.y + r.h, "w=80 no trailing gap");
        approx(b.h, 32.0, "w=80 bubble height");

        // No explicit width (basis 0) wraps sample at 0, then sibling (220) stretches it to 1.
        let (b, q, r) = run_quote_bubble(None, 120.0, 220.0, 620.0, wrap_in_outer);
        approx(b.w, 220.0, "w=auto bubble width");
        approx(q.h, 16.0, "w=auto quote remeasured to 1 line");
        approx(b.h, r.y + r.h, "w=auto no trailing gap");
        approx(b.h, 32.0, "w=auto bubble height");
    }
}

#[test]
fn auto_width_column_remeasures_single_row_stretched_by_min_width() {
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut sample_s = LayoutStyle::rune_base(FlexDirection::Row);
    sample_s.set_width(percent(1.0));
    let sample = add_node(&mut st, 4, SAMPLE_IDX, sample_s, Some(1), &[]);
    let mut lines_s = LayoutStyle::rune_base(FlexDirection::Column);
    lines_s.set_grow(1.0);
    lines_s.set_min_width(length(0.0));
    let lines = add_node(&mut st, 3, 3, lines_s, None, &[sample]);
    let quote = add_node(&mut st, 2, 2, shrink_style(FlexDirection::Row), None, &[lines]);
    let mut col_s = LayoutStyle::rune_base(FlexDirection::Column);
    col_s.set_min_width(length(200.0));
    let col = add_node(&mut st, 1, 1, col_s, None, &[quote]);
    let mut outer_s = LayoutStyle::rune_base(FlexDirection::Column);
    outer_s.set_size(Size::new(length(400.0), length(400.0)));
    outer_s.set_align_items(AlignItems::FLEX_START);
    let outer = add_node(&mut st, 0, 0, outer_s, None, &[col]);
    st.finish_flatten();

    let avail = Size::new(AvailableSpace::Definite(400.0), AvailableSpace::Definite(400.0));
    st.compute_layout(outer, avail, wrap_measure(120.0, 0.0, 16.0));
    approx(st.box_layout(col).w, 200.0, "col min_width");
    approx(st.box_layout(quote).h, 16.0, "quote stretched to 200");
    approx(st.box_layout(col).h, 16.0, "col height matches stretched quote");
}

#[test]
fn growing_row_preferred_width_respects_bounds_and_exclusions() {
    let run_row = |avail_w: f32, configure: fn(&mut LayoutStyle)| -> f32 {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let mut child_s = LayoutStyle::rune_base(FlexDirection::Column);
        child_s.set_width(length(180.0));
        child_s.set_height(length(20.0));
        child_s.set_grow(1.0);
        child_s.set_min_width(length(0.0));
        configure(&mut child_s);
        let child = add_node(&mut st, 2, 2, child_s, None, &[]);
        let row = add_node(&mut st, 1, 1, LayoutStyle::rune_base(FlexDirection::Row), None, &[child]);
        st.finish_flatten();
        st.compute_layout(
            row,
            Size::new(AvailableSpace::Definite(avail_w), AvailableSpace::Definite(200.0)),
            def_leaf,
        );
        st.box_layout(row).w
    };

    // Narrower definite available space caps the preferred-width expansion.
    approx(run_row(100.0, |_| {}), 100.0, "capped by avail_main");
    // Explicit max_width clamps preferred width.
    approx(run_row(400.0, |s| s.set_max_width(length(120.0))), 120.0, "clamped by max_width");
    // Explicit min_width beats max_width and narrower avail_main.
    approx(
        run_row(100.0, |s| {
            s.set_min_width(length(150.0));
            s.set_max_width(length(120.0));
        }),
        150.0,
        "min_width wins",
    );
    // Non-growable item with flex-basis: 0 stays capped at flex-basis (0).
    approx(run_row(400.0, |s| s.set_flex_grow(0.0)), 0.0, "flex_grow 0 stays at basis");
    // Scroll container keeps flex-basis + explicit min_width.
    approx(
        run_row(400.0, |s| s.set_overflow(Overflow::Scroll, Overflow::Hidden)),
        0.0,
        "scroll container stays at basis",
    );

    // Column item's explicit height must not inflate an auto-height column beyond flex-basis 0.
    let mut st = LayoutStore::new();
    st.begin_commit();
    let mut child_s = LayoutStyle::rune_base(FlexDirection::Column);
    child_s.set_width(length(40.0));
    child_s.set_height(length(180.0));
    child_s.set_grow(1.0);
    child_s.set_min_height(length(0.0));
    let child = add_node(&mut st, 2, 2, child_s, None, &[]);
    let col = add_node(&mut st, 1, 1, LayoutStyle::rune_base(FlexDirection::Column), None, &[child]);
    st.finish_flatten();
    st.compute_layout(
        col,
        Size::new(AvailableSpace::Definite(200.0), AvailableSpace::Definite(400.0)),
        def_leaf,
    );
    approx(st.box_layout(col).h, 0.0, "auto-height column ignores growing child height");
}
