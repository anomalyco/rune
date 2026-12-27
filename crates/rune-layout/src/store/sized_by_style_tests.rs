//! Tests for retaining `ComputeSize` caches when a `sized_by_style` leaf's measure hash changes.

use crate::compute_leaf_layout;
use crate::length::{Dimension, LengthPercentageAuto};
use crate::prelude::*;
use crate::types::{AlignItems, Overflow, RunMode};

fn fixed_leaf_style(w: f32, h: f32) -> LayoutStyle {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_size(Size::new(length(w), length(h)));
    s.set_min_width(LengthPercentageAuto::length(0.0));
    s.set_min_height(LengthPercentageAuto::length(0.0));
    s
}

#[test]
fn is_leaf_sized_by_style_checks_definite_bounds_and_baseline() {
    let ok = fixed_leaf_style(80.0, 24.0);
    assert!(ok.is_leaf_sized_by_style());

    let mut clipped_auto_min = LayoutStyle::rune_base(FlexDirection::Row);
    clipped_auto_min.set_size(Size::new(length(80.0), length(24.0)));
    clipped_auto_min.set_min_width(LengthPercentageAuto::AUTO);
    clipped_auto_min.set_min_height(LengthPercentageAuto::AUTO);
    clipped_auto_min.set_overflow(Overflow::Hidden, Overflow::Hidden);
    assert!(clipped_auto_min.is_leaf_sized_by_style());

    let mut visible_auto_min = clipped_auto_min.clone();
    visible_auto_min.set_overflow(Overflow::Visible, Overflow::Visible);
    assert!(!visible_auto_min.is_leaf_sized_by_style());

    let mut pct = ok.clone();
    pct.set_width(percent(1.0));
    assert!(!pct.is_leaf_sized_by_style());

    let mut zero = ok.clone();
    zero.set_height(length(0.0));
    assert!(!zero.is_leaf_sized_by_style());

    let mut aspect = ok.clone();
    aspect.set_aspect_ratio(Some(1.5));
    assert!(!aspect.is_leaf_sized_by_style());

    let mut baseline = ok.clone();
    baseline.set_align_self(Some(AlignItems::BASELINE));
    assert!(!baseline.is_leaf_sized_by_style());

    let mut content_basis = ok;
    content_basis.set_flex_basis(Dimension::CONTENT);
    assert!(!content_basis.is_leaf_sized_by_style());
}

#[test]
fn sized_by_style_leaf_reruns_perform_layout_with_unchanged_box() {
    let mut st = LayoutStore::new();
    let leaf_style = fixed_leaf_style(60.0, 20.0);
    let mut row_style = LayoutStyle::rune_base(FlexDirection::Row);
    row_style.set_size(Size::new(length(200.0), length(40.0)));

    st.begin_commit();
    let cm = st.begin_children();
    let (leaf, ld) = st.sync_node(2, 1, leaf_style.clone(), Some(1), false, cm, false);
    let pm = st.begin_children();
    st.push_child(leaf);
    let (root, _) = st.sync_node(1, 0, row_style.clone(), None, false, pm, ld);
    st.finish_flatten();

    let mut perform_calls = 0usize;
    st.compute_layout(root, Size::MAX_CONTENT, |inp, ctx, s| {
        if ctx.is_some() && inp.run_mode == RunMode::PerformLayout {
            perform_calls += 1;
        }
        compute_leaf_layout(inp, s, |_, _| Size::new(10.0, 10.0))
    });
    assert_eq!(perform_calls, 1);

    // Change only the leaf's measure hash: PerformLayout must still run so text-layout side
    // effects refresh, while the resolved outer box stays 60x20.
    st.begin_commit();
    let cm = st.begin_children();
    let (leaf2, ld2) = st.sync_node(2, 1, leaf_style, Some(2), false, cm, false);
    let pm = st.begin_children();
    st.push_child(leaf2);
    let (root2, _) = st.sync_node(1, 0, row_style, None, false, pm, ld2);
    st.finish_flatten();
    assert_eq!((leaf, root), (leaf2, root2));

    st.compute_layout(root2, Size::MAX_CONTENT, |inp, ctx, s| {
        if ctx.is_some() && inp.run_mode == RunMode::PerformLayout {
            perform_calls += 1;
        }
        compute_leaf_layout(inp, s, |_, _| Size::new(45.0, 12.0))
    });
    assert_eq!(perform_calls, 2);
    let b = st.boxes[leaf2.0 as usize];
    assert_eq!((b.w, b.h), (60.0, 20.0));
}
