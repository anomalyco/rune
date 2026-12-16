//! Separate integration test binary verifying that unhiding a hidden Block container created via
//! `LayoutStyle::set_display` lazily installs `BLOCK_LAYOUT_HOOK` via `USED_BLOCK_LAYOUT` in a
//! fresh process.

#![cfg(feature = "block-layout")]

use rune_layout::compute_leaf_layout;
use rune_layout::prelude::*;

#[test]
fn hidden_block_unhide_lazily_registers_hook() {
    let mut a = LayoutStyle::default();
    a.set_display(Display::Block);
    a.set_size(Size::new(length(80.0), length(30.0)));

    let mut b = LayoutStyle::default();
    b.set_display(Display::Block);
    b.set_size(Size::new(length(100.0), length(40.0)));

    let mut rs = LayoutStyle::default();
    rs.set_display(Display::Block);
    rs.set_size(Size::new(length(200.0), auto()));
    rs.set_hidden(true);
    assert!(rs.is_hidden());
    rs.set_hidden(false);
    assert_eq!(rs.display(), Display::Block);

    let mut st = LayoutStore::new();
    st.begin_commit();
    let m = st.begin_children();
    let (ca, _) = st.sync_node(2, 1, a, None, false, m, false);
    let m = st.begin_children();
    let (cb, _) = st.sync_node(3, 2, b, None, false, m, false);
    let rm = st.begin_children();
    st.push_child(ca);
    st.push_child(cb);
    let (root, _) = st.sync_node(1, 0, rs, None, false, rm, false);
    st.finish_flatten();

    st.compute_layout(root, Size::MAX_CONTENT, |inp, _, s| {
        compute_leaf_layout(inp, s, |_, _| Size::ZERO)
    });
    assert!((st.box_layout(ca).y - 0.0).abs() <= 1e-2);
    assert!((st.box_layout(cb).y - 30.0).abs() <= 1e-2);
    assert!((st.box_layout(root).h - 70.0).abs() <= 1e-2);
}
