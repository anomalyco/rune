//! Regression tests for floating-point rounding tolerance in `FlexWrap` line breaking.

use rune_layout::prelude::*;
use rune_layout::compute_leaf_layout;

fn def_leaf(inp: LayoutInput, _ctx: Option<usize>, st: &LayoutStyle) -> LayoutOutput {
    compute_leaf_layout(inp, st, |_, _| Size::ZERO)
}

fn add_node(
    st: &mut LayoutStore,
    key: u64,
    idx: u32,
    style: LayoutStyle,
    kids: &[SlotId],
) -> SlotId {
    let m = st.begin_children();
    for &c in kids {
        st.push_child(c);
    }
    st.sync_node(key, idx, style, None, false, m, false).0
}

fn item_style(is_row: bool, main: f32, cross: f32) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    if is_row {
        s.set_size(Size::new(length(main), length(cross)));
    } else {
        s.set_size(Size::new(length(cross), length(main)));
    }
    s
}

#[test]
fn wrap_at_max_content_keeps_single_line_across_directions_and_padding() {
    // Concrete `f32` pair where `(a + b) + gap < a + (b + gap)` by 1 ULP, plus a padded case
    // where `(outer + inset) - inset` also loses 1 ULP.
    let a_main = 107.923294_f32;
    let b_main = 124.194603_f32;
    let gap = 8.0_f32;
    let exact_inner = (a_main + b_main) + gap;
    assert!(a_main + (b_main + gap) > exact_inner, "test inputs must exercise f32 non-associativity");

    for dir in [
        FlexDirection::Row,
        FlexDirection::RowReverse,
        FlexDirection::Column,
        FlexDirection::ColumnReverse,
    ] {
        let is_row = dir.is_row();
        for wrap in [FlexWrap::Wrap, FlexWrap::WrapReverse] {
            for pad in [0.0_f32, 10.0_f32] {
                let mut st = LayoutStore::new();
                st.begin_commit();
                let a = add_node(&mut st, 2, 1, item_style(is_row, a_main, 20.0), &[]);
                let b = add_node(&mut st, 3, 2, item_style(is_row, b_main, 20.0), &[]);
                let mut inner_s = LayoutStyle::rune_base(dir);
                inner_s.set_flex_wrap(wrap);
                if is_row {
                    inner_s.set_gap(gap, 4.0);
                } else {
                    inner_s.set_gap(4.0, gap);
                }
                if pad > 0.0 {
                    inner_s.set_padding_all(pad);
                }
                // Give the wrapping container its own exact max-content outer size (matching
                // how an outer flex parent lays out a shrink-to-fit wrapping child).
                let outer_main = exact_inner + pad * 2.0;
                if is_row {
                    inner_s.set_width(length(outer_main));
                } else {
                    inner_s.set_height(length(outer_main));
                }
                let root = add_node(&mut st, 1, 0, inner_s, &[a, b]);
                st.finish_flatten();

                st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
                let la = st.box_layout(a);
                let lb = st.box_layout(b);
                if is_row {
                    assert_eq!(la.y, lb.y, "{dir:?} {wrap:?} pad={pad} must stay on one line");
                } else {
                    assert_eq!(la.x, lb.x, "{dir:?} {wrap:?} pad={pad} must stay on one line");
                }
            }
        }
    }
    // Also exercise inset addition/subtraction round-trip loss where `(sum + pad*2) - pad*2 < sum`.
    let a_pad = 107.92328_f32;
    let b_pad = 124.194595_f32;
    let pad = 10.0_f32;
    let exact_pad_inner = (a_pad + b_pad) + gap;
    let outer_pad = exact_pad_inner + pad * 2.0;
    assert!(
        outer_pad - pad * 2.0 < exact_pad_inner,
        "test inputs must exercise f32 inset round-trip loss",
    );
    let mut st = LayoutStore::new();
    st.begin_commit();
    let a = add_node(&mut st, 2, 1, item_style(true, a_pad, 20.0), &[]);
    let b = add_node(&mut st, 3, 2, item_style(true, b_pad, 20.0), &[]);
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_flex_wrap(FlexWrap::Wrap);
    rs.set_gap(gap, 4.0);
    rs.set_padding_all(pad);
    rs.set_width(length(outer_pad));
    let root = add_node(&mut st, 1, 0, rs, &[a, b]);
    st.finish_flatten();
    st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
    assert_eq!(st.box_layout(a).y, st.box_layout(b).y, "padded row at max-content must stay on one line");
}

#[test]
fn wrap_still_breaks_when_narrower_by_visible_amount() {
    let a_main = 107.923294_f32;
    let b_main = 124.194603_f32;
    let gap = 8.0_f32;
    let exact_inner = (a_main + b_main) + gap;

    for deficit in [0.05_f32, 0.5_f32, 1.0_f32] {
        let mut st = LayoutStore::new();
        st.begin_commit();
        let a = add_node(&mut st, 2, 1, item_style(true, a_main, 20.0), &[]);
        let b = add_node(&mut st, 3, 2, item_style(true, b_main, 20.0), &[]);
        let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
        rs.set_flex_wrap(FlexWrap::Wrap);
        rs.set_gap(gap, 4.0);
        rs.set_width(length(exact_inner - deficit));
        let root = add_node(&mut st, 1, 0, rs, &[a, b]);
        st.finish_flatten();

        st.compute_layout(root, Size::MAX_CONTENT, def_leaf);
        let la = st.box_layout(a);
        let lb = st.box_layout(b);
        assert!(
            lb.y > la.y,
            "deficit {deficit} pt must wrap second item (a.y={}, b.y={})",
            la.y,
            lb.y,
        );
    }
}
