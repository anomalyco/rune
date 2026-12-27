use crate::geom::{AvailableSpace, Line, Size};
use crate::length::{Dimension, LengthPercentageAuto};
use crate::store::LayoutStore;
use crate::style::LayoutStyle;
use crate::types::{AlignItems, FlexDirection, LayoutInput, RequestedAxis, RunMode, SizingMode};

#[test]
fn compute_size_baseline_probe_does_not_overwrite_descendant_boxes() {
    let mut st = LayoutStore::with_capacity(8);
    st.begin_commit();

    let m_label = st.begin_children();
    let label_style = LayoutStyle::rune_base(FlexDirection::Row);
    let (label, _) = st.sync_node(1, 1, label_style, Some(1), false, m_label, false);

    let m_col = st.begin_children();
    st.push_child(label);
    let mut col_style = LayoutStyle::rune_base(FlexDirection::Column);
    col_style.set_flex_grow(1.0);
    col_style.set_flex_shrink(1.0);
    col_style.set_min_width(LengthPercentageAuto::length(0.0));
    let (col, _) = st.sync_node(2, 2, col_style, None, false, m_col, false);

    let m_note = st.begin_children();
    let mut note_style = LayoutStyle::rune_base(FlexDirection::Row);
    note_style.set_size(Size::new(Dimension::length(40.0), Dimension::length(16.0)));
    note_style.set_flex_shrink(0.0);
    let (note, _) = st.sync_node(3, 3, note_style, Some(2), false, m_note, false);

    let m_row = st.begin_children();
    st.push_child(col);
    st.push_child(note);
    let mut row_style = LayoutStyle::rune_base(FlexDirection::Row);
    row_style.set_align_items(AlignItems::BASELINE);
    let (row, _) = st.sync_node(4, 4, row_style, None, false, m_row, false);
    st.finish_flatten();

    let mut measure = |inp: LayoutInput, ctx: Option<usize>, s: &LayoutStyle| {
        let intrinsic = if ctx == Some(1) { Size::new(256.0, 16.0) } else { Size::new(40.0, 16.0) };
        crate::compute_leaf_layout(inp, s, |known, _| Size::new(
            known.width.unwrap_or(intrinsic.width),
            known.height.unwrap_or(intrinsic.height),
        ))
    };

    let make_input = |run_mode, width: f32| LayoutInput {
        run_mode,
        sizing_mode: SizingMode::ContentSize,
        axis: RequestedAxis::Both,
        known_dimensions: Size::new(Some(width), None),
        known_dimensions_are_definite: Size::new(true, false),
        parent_size: Size::NONE,
        available_space: Size::new(AvailableSpace::Definite(width), AvailableSpace::MaxContent),
        vertical_margins_are_collapsible: Line::FALSE,
    };

    let wide = make_input(RunMode::PerformLayout, 461.0);
    crate::solver::solve_with_input(&mut st, row, wide, Some(wide.available_space), &mut measure, false);
    assert_eq!(st.box_layout(col).w, 421.0);
    assert_eq!(st.box_layout(label).w, 421.0);

    let narrow_probe = make_input(RunMode::ComputeSize, 40.0);
    crate::solver::solve_with_input(&mut st, row, narrow_probe, None, &mut measure, false);
    assert_eq!(st.box_layout(col).w, 421.0);
    assert_eq!(st.box_layout(label).w, 421.0);

    crate::solver::solve_with_input(&mut st, row, wide, Some(wide.available_space), &mut measure, false);
    assert_eq!(st.box_layout(col).w, 421.0);
    assert_eq!(st.box_layout(label).w, 421.0);
}
