//! Separate integration test binary verifying that unhiding an initially-hidden Grid created via
//! `LayoutStyle::from_style` registers `CSS_GRID_HOOK` in a fresh process (P1 #10).

#![cfg(feature = "css-grid")]

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

#[test]
fn p1_10_initially_hidden_grid_registers_hook_on_unhide() {
    let mut raw = Style::DEFAULT;
    raw.display = Display::None;
    raw.size = Size::new(length(200.0), length(60.0));
    raw.grid_template_columns = vec![
        GridTemplateComponent::Single(GridTrack::fixed(80.0)),
        GridTemplateComponent::Single(GridTrack::fixed(120.0)),
    ];
    let mut gs = LayoutStyle::from_style(raw);
    assert!(gs.is_hidden());

    gs.set_hidden(false);
    assert_eq!(gs.display(), Display::Grid);

    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (c0, _) = st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false);
    let m = st.begin_children();
    let (c1, _) = st.sync_node(3, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, _, s| compute_leaf_layout(inp, s, |_, _| Size::ZERO));
    assert!((st.box_layout(c0).w - 80.0).abs() <= 1e-2);
    assert!((st.box_layout(c1).w - 120.0).abs() <= 1e-2);
}