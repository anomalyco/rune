//! Separate integration test binary verifying that `set_grid_auto_columns` sets `USED_CSS_GRID`
//! even before `take_box_placement` promotes a hidden style with auto tracks to `Display::Grid` in
//! a fresh process.

#![cfg(feature = "css-grid")]

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

#[test]
fn auto_grid_tracks_promoted_by_take_box_placement_lazily_registers_hook() {
    let mut gs = LayoutStyle::rune_base(FlexDirection::Row);
    gs.set_grid_auto_columns(&[GridTrack::fixed(75.0)]);
    gs.set_grid_auto_flow(GridAutoFlow::Column);
    gs.set_hidden(true);
    let outer = gs.take_box_placement();
    assert_eq!(outer.display(), Display::None);
    assert_eq!(gs.display(), Display::Grid);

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
    assert!((st.box_layout(c0).w - 75.0).abs() <= 1e-2);
    assert!((st.box_layout(c1).w - 75.0).abs() <= 1e-2);
}
