//! Separate integration test binary verifying that `modify_cold` and
//! `modify_cold_preserve_display` latch `USED_CSS_GRID` and `USED_BLOCK_LAYOUT` when their closure
//! introduces Grid or Block/FlowRoot display modes in a fresh process.

#![cfg(any(feature = "css-grid", feature = "block-layout"))]

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

#[cfg(feature = "css-grid")]
#[test]
fn modify_cold_preserve_display_introduces_grid_and_registers_hook() {
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.modify_cold_preserve_display(|s| {
        s.display = Display::Grid;
        s.size = Size::new(length(180.0), length(40.0));
        s.grid_template_columns = vec![
            GridTemplateComponent::Single(GridTrack::fixed(60.0)),
            GridTemplateComponent::Single(GridTrack::fixed(120.0)),
        ];
    });

    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (c0, _) =
        st.sync_node(2, 1, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false);
    let m = st.begin_children();
    let (c1, _) =
        st.sync_node(3, 2, LayoutStyle::rune_base(FlexDirection::Row), None, false, m, false);
    let rm = st.begin_children();
    st.push_child(c0);
    st.push_child(c1);
    let (root, _) = st.sync_node(1, 0, gs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, _, s| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    });
    assert!((st.box_layout(c0).w - 60.0).abs() <= 1e-2);
    assert!((st.box_layout(c1).w - 120.0).abs() <= 1e-2);
}

#[cfg(feature = "block-layout")]
#[test]
fn modify_cold_introduces_flow_root_and_registers_hook() {
    let mut bs = LayoutStyle::default();
    bs.modify_cold(|s| {
        s.display = Display::FlowRoot;
        s.size = Size::new(length(150.0), auto());
    });
    let mut c = LayoutStyle::default();
    c.set_size(Size::new(length(50.0), length(25.0)));

    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (cc, _) = st.sync_node(2, 1, c, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(cc);
    let (root, _) = st.sync_node(1, 0, bs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, _, s| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    });
    assert!((st.box_layout(root).h - 25.0).abs() <= 1e-2);
}
