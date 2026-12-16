//! Internal struct-budget `size_of` locks and style/storage invariant tests.

use core::mem::size_of;
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::prelude::*;
use crate::store::TestSlotMeta;
use crate::style::{TestBoxModelStyle, TestColdStyle};
use crate::{CompactCache, set_scratch_gauge_hook};

#[test]
fn hot_struct_size_budgets() {
    assert_eq!(size_of::<SlotId>(), 4);
    assert!(size_of::<TestSlotMeta>() <= 8, "SlotMeta = {}", size_of::<TestSlotMeta>());
    assert_eq!(size_of::<TestSlotMeta>(), 8);
    assert!(size_of::<LayoutStyle>() <= 48, "LayoutStyle = {}", size_of::<LayoutStyle>());
    assert!(size_of::<CompactCache>() <= 56, "CompactCache = {}", size_of::<CompactCache>());
    assert!(size_of::<BoxLayout>() <= 32, "BoxLayout = {}", size_of::<BoxLayout>());
    assert_eq!(size_of::<BoxLayout>(), 32);
    assert_eq!(size_of::<GridTrack>(), 12);
    assert_eq!(size_of::<GridPlacement>(), 4);
    assert!(size_of::<GridStyle>() <= 64, "GridStyle = {}", size_of::<GridStyle>());
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<LayoutStyle>(), 48);
        assert_eq!(size_of::<CompactCache>(), 56);
        assert!(size_of::<TestBoxModelStyle>() <= 96, "BoxModelStyle = {}", size_of::<TestBoxModelStyle>());
        assert!(size_of::<TestColdStyle>() <= 112, "ColdStyle = {}", size_of::<TestColdStyle>());
        assert!(size_of::<(TestBoxModelStyle, GridStyle)>() <= 160);
    }
}

#[test]
fn inline_style_zero_alloc_and_cold_collapse() {
    let mut s = LayoutStyle::rune_base(FlexDirection::Row);
    s.set_width(length(123.456));
    s.set_height(percent(0.5));
    s.set_padding_all(16.0);
    s.set_gap(8.0, 12.0);
    s.set_grow(2.0);
    s.set_min_width(length(0.0));
    s.set_max_height(length(511.75));
    assert!(s.is_inline_only());
    assert_eq!(s.heap_bytes(), 0);
    assert_eq!(s.flex_grow(), 2.0);
    assert_eq!(s.flex_shrink(), 1.0);
    assert_eq!(s.flex_basis(), Dimension::ZERO);

    // Non-f16 padding spills to cold, then collapses back when reset to exact f16.
    s.set_pad_left(12.345);
    assert!(!s.is_inline_only());
    assert_eq!(s.padding().left.value().to_bits(), 12.345f32.to_bits());
    s.set_pad_left(12.0);
    assert!(s.is_inline_only());
    assert_eq!(s.padding().left.value(), 12.0);

    // 512.25 requires 11 mantissa bits (f16 has 10), so it spills losslessly and collapses on reset.
    s.set_max_height(length(512.25));
    assert!(!s.is_inline_only());
    assert_eq!(s.max_size().height.value(), 512.25);
    s.set_max_height(length(512.0));
    assert!(s.is_inline_only());
}

#[test]
fn hidden_preserves_grid_and_block_without_cloning_cold() {
    let mut g = LayoutStyle::rune_base(FlexDirection::Row);
    g.set_auto_fit_columns(240.0);
    assert_eq!(g.display(), Display::Grid);
    assert!(matches!(
        g.grid_style().and_then(|gs| gs.cols.as_ref()),
        Some(TrackDef::AutoRepeat { mode: AutoRepeatMode::AutoFit, min_px, share })
            if *min_px == 240.0 && *share == 1.0
    ));
    let clone = g.clone();
    let mut seen = HashSet::new();
    let b1 = g.heap_bytes_dedup(&mut seen);
    let b2 = clone.heap_bytes_dedup(&mut seen);
    assert!(b1 > 0 && b2 == 0, "shared Rc must deduplicate");

    g.set_hidden(true);
    assert!(g.is_hidden());
    assert_eq!(g.display(), Display::None);
    // Toggling hidden does NOT detach the shared Rc.
    let mut seen2 = HashSet::new();
    assert!(g.heap_bytes_dedup(&mut seen2) > 0);
    assert_eq!(clone.heap_bytes_dedup(&mut seen2), 0);
    g.set_hidden(false);
    assert_eq!(g.display(), Display::Grid);

    let mut b = LayoutStyle::default();
    b.set_display(Display::Block);
    b.set_hidden(true);
    assert_eq!(b.display(), Display::None);
    b.set_hidden(false);
    assert_eq!(b.display(), Display::Block);

    let mut fr_st = LayoutStyle::default();
    fr_st.set_display(Display::FlowRoot);
    fr_st.set_hidden(true);
    fr_st.set_hidden(false);
    assert_eq!(fr_st.display(), Display::FlowRoot);
}

#[test]
fn scratch_gauge_hook_reports_bytes() {
    static LAST: AtomicUsize = AtomicUsize::new(usize::MAX);
    fn hook(bytes: usize) {
        LAST.store(bytes, Ordering::Relaxed);
    }
    set_scratch_gauge_hook(hook);
    let mut store = LayoutStore::new();
    store.begin_commit();
    let m = store.begin_children();
    let mut rs = LayoutStyle::rune_base(FlexDirection::Row);
    rs.set_size(Size { width: length(200.0), height: length(100.0) });
    let (root, _) = store.sync_node(1, 0, rs, None, false, m, false);
    store.finish_flatten();
    store.compute_layout(root, Size::new(AvailableSpace::Definite(200.0), AvailableSpace::Definite(100.0)), |inp, _, st| {
        crate::compute_leaf_layout(inp, st, |_, _| Size::ZERO)
    });
    assert_ne!(LAST.load(Ordering::Relaxed), usize::MAX);
}