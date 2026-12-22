use std::rc::Rc;

use rune_layout::CompactStyle;

use super::{GridMeasureUndo, measure_grid_children};
use crate::el::virtual_list::{GridFullRow, RowKey, VirtualList};
use crate::runtime::HashMap;

fn reference_measure_grid<'a>(
    v: &mut VirtualList,
    items: impl Iterator<Item = (Option<&'a str>, f32, bool)>,
) {
    let mut row_max: HashMap<usize, f32> = HashMap::default();
    for (key, h, no_anchor) in items {
        if let Some(key) = key {
            if let Some(idx) = v.index_of(key) {
                let r = v.row_of_item(idx);
                let entry = row_max.entry(r).or_insert(0.0);
                *entry = entry.max(h);
            }
            v.set_no_anchor(key, no_anchor);
        }
    }
    for (r, h) in row_max {
        v.set_row_height(r, h);
    }
}

fn assert_grid_parity(actual: &VirtualList, expected: &VirtualList, label: &str) {
    assert_eq!(actual.row_count(), expected.row_count(), "{label}: row_count");
    assert_eq!(actual.extent(), expected.extent(), "{label}: total extent");
    for r in 0..=actual.row_count() {
        assert_eq!(actual.prefix(r), expected.prefix(r), "{label}: prefix({r})");
    }
    for k in &actual.keys {
        assert_eq!(actual.height(k), expected.height(k), "{label}: height({k:?})");
    }
    for off in [0.0, 20.0, 60.0, 140.0, 240.0] {
        assert_eq!(
            actual.first_visible(off, |_| true),
            expected.first_visible(off, |_| true),
            "{label}: first_visible({off}) (verifies no_anchor parity)"
        );
    }
}

#[test]
fn lockstep_grid_measurement_matches_hashmap_reference_for_uniform_ragged_sectioned_and_diverged_orders() {
    // 1. Flat 4-column grid with ragged heights, NaN/negative heights, and selective no_anchor.
    let mut actual = VirtualList::default();
    actual.viewport = 300.0;
    actual.set_estimate(20.0);
    actual.set_gap(4.0);
    actual.set_grid_layout(4, None);
    let keys: Vec<RowKey> = (0..20).map(|i| RowKey::from(format!("t{i}"))).collect();
    actual.set_keys_deduping(keys, 1, None, false);
    actual.range = 4..16;
    let mut expected = actual.clone();

    let mut recorded_rows = Vec::new();
    let mut recorded_no_anchor = Vec::new();
    let owned_items: Vec<(Option<String>, f32, bool)> = (4..16)
        .map(|i| {
            let key = actual.keys[i].as_str().to_owned();
            let h = match i {
                5 => 42.0,
                7 => f32::NAN,
                9 => -5.0,
                10 => 31.5,
                14 => 55.0,
                _ => 24.0 + (i % 3) as f32 * 3.0,
            };
            (Some(key), h, i % 4 == 0)
        })
        .collect();
    measure_grid_children(
        &mut actual,
        owned_items.iter().map(|(k, h, na)| (k.as_deref(), *h, *na)),
        |_, ev| match ev {
            GridMeasureUndo::Row(r) => recorded_rows.push(r),
            GridMeasureUndo::NoAnchor(idx, na) => recorded_no_anchor.push((idx, na)),
        },
    );
    reference_measure_grid(
        &mut expected,
        owned_items.iter().map(|(k, h, na)| (k.as_deref(), *h, *na)),
    );
    assert_grid_parity(&actual, &expected, "flat-lockstep-ragged");
    assert_eq!(recorded_rows, vec![1, 2, 3]);
    assert_eq!(recorded_no_anchor.len(), 12);

    // 2. Sectioned grid with full-width header rows + pinned out-of-window header.
    let full_rows: Rc<[GridFullRow]> = Rc::from([
        GridFullRow { item: 0, height: Some(36.0) },
        GridFullRow { item: 6, height: Some(36.0) },
    ]);
    let mut sec_actual = VirtualList::default();
    sec_actual.viewport = 300.0;
    sec_actual.set_estimate(24.0);
    sec_actual.set_gap(2.0);
    sec_actual.set_grid_layout(4, Some(full_rows));
    sec_actual.set_keys_deduping(
        (0..15).map(|i| RowKey::from(format!("s{i}"))).collect(),
        1,
        None,
        false,
    );
    sec_actual.pinned_headers = crate::el::virtual_list::PinnedHeaders::one(0);
    sec_actual.range = 6..15;
    let mut sec_expected = sec_actual.clone();
    let sec_items: Vec<(Option<String>, f32, bool)> = sec_actual
        .mounted_indices()
        .map(|i| (Some(sec_actual.keys[i].as_str().to_owned()), 22.0 + (i % 5) as f32 * 6.0, i == 6))
        .collect();
    measure_grid_children(
        &mut sec_actual,
        sec_items.iter().map(|(k, h, na)| (k.as_deref(), *h, *na)),
        |_, _| {},
    );
    reference_measure_grid(
        &mut sec_expected,
        sec_items.iter().map(|(k, h, na)| (k.as_deref(), *h, *na)),
    );
    assert_grid_parity(&sec_actual, &sec_expected, "sectioned-pinned-lockstep");

    // 3. Diverged / non-monotonic child order revisiting an already-flushed row (`r1 -> r2 -> r1`)
    //    with both a smaller and a larger cell must fall back cleanly to HashMap parity.
    let mut div_actual = VirtualList::default();
    div_actual.viewport = 300.0;
    div_actual.set_estimate(20.0);
    div_actual.set_gap(4.0);
    div_actual.set_grid_layout(4, None);
    div_actual.set_keys_deduping(
        (0..16).map(|i| RowKey::from(format!("d{i}"))).collect(),
        1,
        None,
        false,
    );
    div_actual.range = 4..12;
    let mut div_expected = div_actual.clone();
    let diverged: Vec<(Option<&str>, f32, bool)> = vec![
        (Some("d4"), 40.0, true),   // row 1 (flushed when row 2 arrives)
        (Some("d8"), 28.0, false),  // row 2
        (Some("d5"), 18.0, false),  // row 1 revisited with SMALLER height (must keep 40.0!)
        (Some("d9"), 64.0, true),   // row 2 revisited with LARGER height
        (Some("d6"), 52.0, false),  // row 1 revisited with LARGER height (must become 52.0!)
        (Some("unknown"), 99.0, true),
        (None, 77.0, false),
    ];
    measure_grid_children(&mut div_actual, diverged.iter().copied(), |_, _| {});
    reference_measure_grid(&mut div_expected, diverged.iter().copied());
    assert_grid_parity(&div_actual, &div_expected, "diverged-non-monotonic-fallback");
}

#[test]
fn grid_style_cache_reuses_resolved_style_and_releases_on_rest() {
    let mut v = VirtualList::default();
    let mut base = CompactStyle::default();
    base.set_gap(8.0, 8.0);

    let mut frame1 = base.clone();
    v.apply_grid_style(&mut frame1, 50, 96.0, 0.0, 4800.0);
    let mut expected1 = base.clone();
    expected1.set_grid_columns(&[(96.0, 0.0); 50]);
    expected1.set_pad_top(0.0);
    expected1.set_pad_bottom(4800.0);
    assert_eq!(frame1, expected1);
    let bytes_cached = v.estimated_bytes();
    assert!(bytes_cached > 0, "cached grid style must be counted in estimated_bytes");

    // Steady frame: exact cache hit produces identical style.
    let mut frame2 = base.clone();
    v.apply_grid_style(&mut frame2, 50, 96.0, 0.0, 4800.0);
    assert_eq!(frame2, expected1);

    // Scroll padding update: updates pad_top/pad_bottom without stale padding.
    let mut frame3 = base.clone();
    v.apply_grid_style(&mut frame3, 50, 96.0, 1200.0, 3600.0);
    let mut expected3 = base.clone();
    expected3.set_grid_columns(&[(96.0, 0.0); 50]);
    expected3.set_pad_top(1200.0);
    expected3.set_pad_bottom(3600.0);
    assert_eq!(frame3, expected3);

    // Column count change invalidates and rebuilds accurately.
    let mut frame4 = base.clone();
    v.apply_grid_style(&mut frame4, 12, 96.0, 1200.0, 3600.0);
    let mut expected4 = base.clone();
    expected4.set_grid_columns(&[(96.0, 0.0); 12]);
    expected4.set_pad_top(1200.0);
    expected4.set_pad_bottom(3600.0);
    assert_eq!(frame4, expected4);

    // Base style change (e.g., different gap) invalidates and preserves the new base style.
    let mut base2 = base.clone();
    base2.set_gap(16.0, 16.0);
    let mut frame5 = base2.clone();
    v.apply_grid_style(&mut frame5, 12, 96.0, 1200.0, 3600.0);
    let mut expected5 = base2;
    expected5.set_grid_columns(&[(96.0, 0.0); 12]);
    expected5.set_pad_top(1200.0);
    expected5.set_pad_bottom(3600.0);
    assert_eq!(frame5, expected5);

    // `rest()` releases the cached grid style back to 0 bytes.
    v.rest();
    assert_eq!(v.estimated_bytes(), 0);
}

#[test]
fn populate_virtual_children_reuses_el_pool_and_single_list_measure_matches() {
    use std::borrow::Cow;
    use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, row, text};

    struct S {
        tick: u64,
        eager: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let body = if s.eager {
            col()
                .key("eager-list")
                .w_full()
                .growth(GrowthSpec::default())
                .virtualize(28.0)
                .children((0..200).map(|i| {
                    row()
                        .key(format!("e-{i}"))
                        .w_full()
                        .h(28.0)
                        .child(text(format!("Eager {i} t{}", if i == 0 { s.tick } else { 0 })))
                }))
        } else {
            col()
                .key("virt-grid")
                .w_full()
                .gap(2.0)
                .virtual_grid(
                    600,
                    (64.0, 28.0),
                    |_: &S, i| Cow::Owned(format!("g-{i}")),
                    |s: &S, i| {
                        let lbl = if i == (s.tick as usize) % 600 {
                            format!("A{i}")
                        } else {
                            format!("C{i}")
                        };
                        row().size(64.0, 28.0).child(text(lbl))
                    },
                )
                .virtual_grid_cols(20)
                .virtual_rows_version(0u64)
        };
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(body),
        )
    }

    // 1. Virtual grid (> 256 mounted cells) recycles its large Vec<El> buffer through EL_POOL.
    let mut rt = Runtime::new(S { tick: 0, eager: false }, view, (1400.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    for step in 1..10 {
        if !rt.frame(step as f64 / 60.0) {
            break;
        }
    }
    // Run one warm Rebuild after overscan settles so EL_POOL parks the steady-state 600-cell capacity.
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    rt.frame(1.0);
    crate::el::pool::reset_pool_stats();
    rt.update(|s, tx| {
        tx.instant();
        s.tick = 2;
    });
    rt.frame(1.0);
    let stats_grid = crate::el::pool::pool_stats();
    assert!(
        stats_grid.large_children_hits > 0 && stats_grid.large_children_misses == 0,
        "steady virtual grid must reuse parked large Vec<El> from EL_POOL (stats={stats_grid:?})"
    );
    assert!(rt.tree.find_slot(|n| n.key.as_deref() == Some("g-0")).is_some());

    // Direct buffer pointer & capacity reuse check for oversized (> 256) virtual child buffers.
    crate::el::pool::clear_pool();
    let mut first_buf = Vec::new();
    crate::el::pool::extend_children(&mut first_buf, (0..400).map(|_| row().size(64.0, 28.0)));
    let first_ptr = first_buf.as_ptr();
    let first_cap = first_buf.capacity();
    crate::el::pool::recycle_children(first_buf);
    let mut second_buf = Vec::new();
    crate::el::pool::extend_children(&mut second_buf, (0..400).map(|_| row().size(64.0, 28.0)));
    assert_eq!(second_buf.as_ptr(), first_ptr, "pooled large children buffer must reuse exact pointer");
    assert_eq!(second_buf.capacity(), first_cap, "pooled large children buffer must preserve capacity");
    crate::el::pool::recycle_children(second_buf);

    // 2. Eager `.virtualize(..)` filters mounted children through EL_POOL and recycles prior Vec<El>.
    let mut ert = Runtime::new(S { tick: 0, eager: true }, view, (600.0, 320.0), Env::new(true, 1.0));
    ert.frame(0.0);
    crate::el::pool::reset_pool_stats();
    ert.update(|s, tx| {
        tx.instant();
        s.tick = 1;
    });
    ert.frame(1.0 / 60.0);
    let stats_eager = crate::el::pool::pool_stats();
    assert!(
        stats_eager.children_hits > 0,
        "eager virtualize populate_virtual_children must reuse EL_POOL (stats={stats_eager:?})"
    );
    assert!(ert.tree.find_slot(|n| n.key.as_deref() == Some("e-0")).is_some());

    // 3. Single-list resize updates measured viewport and mounted rows identically to a fresh runtime.
    ert.set_viewport((800.0, 800.0), 1.0);
    ert.frame(2.0 / 60.0);
    ert.frame(3.0 / 60.0);
    let mut fresh_ert = Runtime::new(S { tick: 1, eager: true }, view, (800.0, 800.0), Env::new(true, 1.0));
    fresh_ert.frame(0.0);
    fresh_ert.frame(1.0 / 60.0);
    let resized_rows: Vec<_> = ert
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("e-")))
        .map(|n| (n.key.as_deref().unwrap().to_owned(), ert.node_local_of(n)))
        .collect();
    let fresh_rows: Vec<_> = fresh_ert
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("e-")))
        .map(|n| (n.key.as_deref().unwrap().to_owned(), fresh_ert.node_local_of(n)))
        .collect();
    assert!(resized_rows.len() > 10, "resized viewport must mount > 10 rows");
    assert_eq!(resized_rows, fresh_rows, "single-list resize must match freshly mounted rows & rects");
}
#[test]
fn unscrolled_virtual_viewport_resize_past_mounted_window_rebuilds() {
    use std::borrow::Cow;
    use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, row, text};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("vlist")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                300,
                28.0,
                |_: &(), i| Cow::Owned(format!("vr-{i}")),
                |_: &(), i| row().w_full().h(28.0).child(text(format!("Row {i}"))),
            );
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 280.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 60.0) || rt.wake_deadline().is_some() {}

    // Resize from 280 -> 420 pt: mounted rows (0..30 = 840 pt) strictly cover the 420 pt viewport
    // (`viewport_uncovered == false`), while crossing the overscan threshold (`needs_window == true`),
    // so only `windows_move_excluding` can force the Relayout -> Rebuild fallback when `scrolls` is empty.
    rt.core_mut().scroll.scrolls.clear();
    let before_count = rt
        .tree
        .iter_nodes()
        .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("vr-")))
        .count();
    assert!(
        (before_count as f32) * 28.0 > 420.0,
        "420 pt resized viewport must remain strictly covered by mounted rows ({before_count} * 28 pt)"
    );
    {
        let mut probe = rt.core().commit.virtuals.values().next().unwrap().clone();
        probe.viewport = 420.0;
        assert!(!probe.viewport_uncovered(0.0, false), "resized viewport must stay covered");
        assert!(probe.needs_window(0.0, false), "resized viewport must cross overscan edge");
    }
    rt.set_viewport((400.0, 420.0), 1.0);
    rt.frame(1.0 / 60.0);
    let immediate_rows: Vec<_> = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("vr-")))
        .map(|n| (n.key.as_deref().unwrap().to_owned(), rt.node_local_of(n)))
        .collect();
    while rt.frame(1.0 / 60.0) || rt.wake_deadline().is_some() {}

    let mut fresh = Runtime::new((), view, (400.0, 420.0), Env::new(true, 1.0));
    fresh.frame(0.0);
    while fresh.frame(1.0 / 60.0) || fresh.wake_deadline().is_some() {}

    let resized_rows: Vec<_> = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("vr-")))
        .map(|n| (n.key.as_deref().unwrap().to_owned(), rt.node_local_of(n)))
        .collect();
    let fresh_rows: Vec<_> = fresh
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .filter(|n| n.key.as_deref().is_some_and(|k| k.starts_with("vr-")))
        .map(|n| (n.key.as_deref().unwrap().to_owned(), fresh.node_local_of(n)))
        .collect();
    assert_eq!(
        immediate_rows, fresh_rows,
        "viewport-resize rebuild must mount full visible + overscan window immediately on the resize frame"
    );
    assert!(
        resized_rows.len() > before_count,
        "resizing unscrolled virtual viewport must expand mounted rows ({before_count} -> {})",
        resized_rows.len()
    );
    assert_eq!(resized_rows, fresh_rows);
}

#[test]
fn fixed_uniform_cell_height_accepts_handlers_pixels_and_non_layout_cold_rejects_layout_hazards() {
    use std::borrow::Cow;
    use crate::runtime::commit::measure::virtuals::fixed_uniform_cell_height;
    use crate::{Color, Cursor, Cx, El, Env, Pixels, Runtime, ScrollSpec, SurfaceFit, col, el, text};

    let px = Pixels::from_rgba(4, 4, vec![255; 64]);
    let card = col()
        .size(200.0, 248.0)
        .radius(10.0)
        .fill(Color::srgb_u8(28, 30, 36))
        .border(1.0, Color::srgb_u8(60, 64, 72))
        .hover_border(Color::srgb_u8(120, 140, 220))
        .cursor(Cursor::Pointer)
        .label("card")
        .on_press(|_: &mut ()| {})
        .child(el().size(200.0, 196.0).pixels_fit(&px, SurfaceFit::Fill));
    assert_eq!(fixed_uniform_cell_height(&card), Some(248.0));

    let root_px = el().size(120.0, 96.0).pixels_fit(&px, SurfaceFit::Fill);
    assert_eq!(fixed_uniform_cell_height(&root_px), Some(96.0));

    // Reject layout-affecting fields: border_layout, text, min_h/max_h, aspect_fit, h < padding_y.
    assert_eq!(fixed_uniform_cell_height(&col().size(200.0, 248.0).border(2.0, Color::WHITE).border_layout()), None);
    assert_eq!(fixed_uniform_cell_height(&text("hi").size(200.0, 40.0)), None);
    assert_eq!(fixed_uniform_cell_height(&col().size(200.0, 100.0).min_h(50.0)), None);
    assert_eq!(fixed_uniform_cell_height(&col().size(200.0, 100.0).max_h(150.0)), None);
    assert_eq!(fixed_uniform_cell_height(&col().size(200.0, 100.0).aspect_fit(1.5)), None);
    assert_eq!(fixed_uniform_cell_height(&col().size(200.0, 20.0).py(16.0)), None);
    // Reject non-zero or unresolved (Auto / Percent) vertical margins that expand grid track size.
    assert_eq!(fixed_uniform_cell_height(&col().size(200.0, 248.0).my(8.0)), None);
    assert_eq!(fixed_uniform_cell_height(&col().size(200.0, 248.0).mt(4.0)), None);
    assert_eq!(fixed_uniform_cell_height(&col().size(200.0, 248.0).mb(4.0)), None);
    let mut auto_margin = col().size(200.0, 248.0);
    auto_margin.style.modify_cold(|s| s.margin.top = rune_layout::prelude::LengthPercentageAuto::auto());
    assert_eq!(fixed_uniform_cell_height(&auto_margin), None);
    let mut pct_margin = col().size(200.0, 248.0);
    pct_margin.style.modify_cold(|s| s.margin.bottom = rune_layout::prelude::LengthPercentageAuto::percent(0.05));
    assert_eq!(fixed_uniform_cell_height(&pct_margin), None);

    // End-to-end virtual_grid remount with handler/pixel cards preserves uniform row heights.
    fn grid_view(_px: &Pixels, _: &mut Cx<Pixels>) -> El {
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("grid")
                        .w_full()
                        .gap(14.0)
                        .virtual_grid_cols(4)
                        .virtual_grid(
                            200,
                            (180.0, 248.0),
                            |_, i| Cow::Owned(format!("c-{i}")),
                            |px: &Pixels, _| {
                                col()
                                    .size(180.0, 248.0)
                                    .border(1.0, Color::srgb_u8(60, 64, 72))
                                    .hover_border(Color::srgb_u8(120, 140, 220))
                                    .cursor(Cursor::Pointer)
                                    .on_press(|_: &mut Pixels| {})
                                    .child(el().size(180.0, 196.0).pixels_fit(px, SurfaceFit::Fill))
                            },
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(px, grid_view, (800.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 60.0) {}
    let remounts0 = rt.stats.remounts;
    rt.update(|_, tx| tx.scroll_to_y("scroll", 1500.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.stats.remounts > remounts0, "virtual_grid scroll must remount");
    let v = &rt.core().commit.virtuals["#0/scroll/grid"];
    for r in v.mounted_row_range() {
        assert_eq!(v.row_end(r + 1) - v.prefix(r), 248.0, "row {r} height must match uniform 248.0");
    }
}

#[test]
fn virtual_grid_2d_col_window_geometry_fallbacks_and_undo_rollback() {
    use crate::el::virtual_list::{SelectBudget, VirtualListUndo};

    const ROWS: usize = 260;
    const COLS: usize = 50;
    const CELL_W: f32 = 64.0;
    const CELL_H: f32 = 28.0;
    const GAP: f32 = 2.0;
    const STRIDE_X: f32 = CELL_W + GAP;

    let mut v = VirtualList {
        viewport: 800.0,
        indexed: true,
        grid_cell_w: CELL_W,
        grid_col_gap: GAP,
        grid_col_window_ok: true,
        ..Default::default()
    };
    v.set_estimate(CELL_H);
    v.set_gap(GAP);
    v.set_grid_layout(COLS, None);
    let keys: Vec<RowKey> = (0..ROWS * COLS).map(|i| RowKey::from(format!("g-{i}"))).collect();
    v.set_keys_deduping(keys, 1, None, false);

    // (a) 260x50 fixed-width grid in 1280x800 viewport mounts only visible + overscan columns.
    v.select_with(0.0, false, SelectBudget::None, true);
    assert!(v.select_cols(0.0, 1280.0));
    assert_eq!(v.mounted_row_range(), 0..47);
    assert_eq!(v.col_range, 0..30);
    assert!(v.is_col_windowed());
    assert_eq!(v.mounted_grid_cols(), 30);
    assert_eq!(v.pad_left_grid, 0.0);
    assert_eq!(v.pad_right_grid, 20.0 * STRIDE_X);
    let mounted_count = v.mounted_indices().count();
    assert_eq!(mounted_count, 47 * 30);
    assert!(v.is_mounted(0) && v.is_mounted(29) && !v.is_mounted(30) && !v.is_mounted(49));
    assert_eq!(v.mounted_indices().size_hint(), (mounted_count, Some(mounted_count)));

    // Hysteresis edge: 0.25 * 1280 = 320 pt -> triggers past 30 * 66 - 1280 - 320 = 380 pt.
    assert!(!v.needs_col_window(380.0, 1280.0));
    assert!(v.needs_col_window(381.0, 1280.0));
    assert!(!v.col_window_uncovered(700.0, 1280.0));
    assert!(v.col_window_uncovered(701.0, 1280.0));

    // (b) Scrolling horizontally shifts col_range and keeps pad_left + tracks + pad_right invariant.
    let full_w = COLS as f32 * CELL_W + (COLS - 1) as f32 * GAP;
    v.pad_left = 10.0;
    v.pad_right = 20.0;
    for sx in [0.0, 381.0, 1000.0, 1500.0, 2048.0, 9999.0] {
        v.select_cols(sx, 1280.0);
        let m = v.col_range.len();
        let tracks_w = m as f32 * CELL_W + (m - 1) as f32 * GAP;
        assert_eq!(v.pad_left_grid + tracks_w + v.pad_right_grid, full_w, "sx={sx}");
        assert_eq!(v.pad_left + v.pad_left_grid, 10.0 + v.col_range.start as f32 * STRIDE_X);
        assert!(!v.needs_col_window(sx, 1280.0), "must not oscillate at sx={sx}");
        assert!(!v.col_window_uncovered(sx, 1280.0), "must stay covered at sx={sx}");
    }
    v.pad_left = 0.0;
    v.pad_right = 0.0;
    v.select_cols(1000.0, 1280.0);
    assert_eq!(v.col_range, 5..45);
    assert_eq!((v.pad_left_grid, v.pad_right_grid), (5.0 * STRIDE_X, 5.0 * STRIDE_X));
    v.commit_mounted();
    // Row membership checks honor col_range.start when col 0 is scrolled out.
    let shown = v.shown.clone();
    assert!(!shown.contains("g-0") && shown.contains("g-5"));
    assert!(v.fits_instant_pose_overscan(0.0, false));

    // apply_grid_style caches sliced tracks + horizontal padding and restores base when full-width.
    let mut base = CompactStyle::default();
    base.set_gap(GAP, GAP);
    base.set_pad_left(12.0);
    base.set_pad_right(16.0);
    v.pad_left = 12.0;
    v.pad_right = 16.0;
    let mut styled = base.clone();
    v.apply_grid_style(&mut styled, v.mounted_grid_cols(), CELL_W, 0.0, 100.0);
    let mut expected = base.clone();
    expected.set_grid_columns(&[(CELL_W, 0.0); 40]);
    expected.set_pad_top(0.0);
    expected.set_pad_bottom(100.0);
    expected.set_pad_left(12.0 + 5.0 * STRIDE_X);
    expected.set_pad_right(16.0 + 5.0 * STRIDE_X);
    assert_eq!(styled, expected);
    v.reset_col_window();
    let mut restored_style = base.clone();
    v.apply_grid_style(&mut restored_style, v.mounted_grid_cols(), CELL_W, 0.0, 100.0);
    let mut expected_full = base;
    expected_full.set_grid_columns(&[(CELL_W, 0.0); 50]);
    expected_full.set_pad_top(0.0);
    expected_full.set_pad_bottom(100.0);
    assert_eq!(restored_style, expected_full);

    // (d) VirtualListDelta rollback preserves col_range and horizontal grid window fields.
    v.pad_left = 0.0;
    v.pad_right = 0.0;
    v.grid_viewport_w = 1280.0;
    v.grid_left = 24.0;
    v.set_grid_scroll_x_path(Some("vp/inner-x"));
    v.select_cols(1000.0, 1280.0);
    let undo = VirtualListUndo::capture(&v);
    assert!(undo.is_delta());
    v.select_cols(2018.0, 1280.0);
    v.grid_viewport_w = 640.0;
    v.grid_left = 0.0;
    v.set_grid_scroll_x_path(None);
    v.grid_col_window_ok = false;
    assert_eq!(v.col_range, 20..50);
    undo.restore(&mut v);
    assert_eq!(v.col_range, 5..45);
    assert_eq!((v.pad_left_grid, v.pad_right_grid), (5.0 * STRIDE_X, 5.0 * STRIDE_X));
    assert_eq!((v.grid_viewport_w, v.grid_left), (1280.0, 24.0));
    assert_eq!(v.grid_scroll_x_path(), "vp/inner-x");
    assert!(v.grid_col_window_ok);

    // (c) grid_full_rows.is_some() falls back to 0..grid_cols with zero extra horizontal padding.
    let full_rows: Rc<[GridFullRow]> = Rc::from([GridFullRow { item: 0, height: Some(36.0) }]);
    v.set_grid_layout(COLS, Some(full_rows));
    v.select_cols(1000.0, 1280.0);
    assert_eq!(v.col_range, 0..COLS);
    assert!(!v.is_col_windowed());
    assert_eq!((v.pad_left_grid, v.pad_right_grid), (0.0, 0.0));

    // Trailing partial row: mounted_indices size_hint and items match is_mounted exactly.
    let mut partial = VirtualList {
        viewport: 200.0,
        indexed: true,
        grid_cell_w: 100.0,
        grid_col_gap: 0.0,
        ..Default::default()
    };
    partial.set_estimate(20.0);
    partial.set_grid_layout(10, None);
    partial.set_keys_deduping((0..16).map(|i| RowKey::from(format!("p{i}"))).collect(), 1, None, false);
    partial.range = 0..16;
    partial.col_range = 3..8;
    let mut iter = partial.mounted_indices();
    let expected_ids = [3, 4, 5, 6, 7, 13, 14, 15];
    for (step, want) in expected_ids.iter().copied().enumerate() {
        assert_eq!(iter.size_hint(), (expected_ids.len() - step, Some(expected_ids.len() - step)));
        assert_eq!(iter.next(), Some(want));
        assert!(partial.is_mounted(want));
    }
    assert_eq!(iter.size_hint(), (0, Some(0)));
    assert_eq!(iter.next(), None);
    assert!(!partial.is_mounted(12) && !partial.is_mounted(16));

    // prepare_for_park clears all horizontal column-window state.
    v.prepare_for_park();
    assert_eq!(v.col_range, 0..0);
    assert_eq!((v.pad_left_grid, v.pad_right_grid, v.grid_viewport_w, v.grid_left), (0.0, 0.0, 0.0, 0.0));
    assert!(v.grid_scroll_x_path.is_none());
    assert!(!v.grid_col_window_ok);
}

#[test]
fn virtual_grid_2d_scroll_xy_remounts_horizontally_and_reveals_offscreen_col() {
    use std::borrow::Cow;
    use crate::{Cx, El, Env, Runtime, ScrollSpec, col, el};

    const ROWS: usize = 260;
    const COLS: usize = 50;
    const CELL_W: f32 = 64.0;
    const CELL_H: f32 = 28.0;
    const GAP: f32 = 2.0;
    const EXPECTED_MAX_X: f64 = (COLS as f64 * CELL_W as f64 + (COLS - 1) as f64 * GAP as f64) - 1280.0;

    fn view(scroll_xy: &bool, _: &mut Cx<bool>) -> El {
        let grid = col()
            .key("grid")
            .w_full()
            .gap(GAP)
            .virtual_grid(
                ROWS * COLS,
                (CELL_W, CELL_H),
                |_: &bool, i| Cow::Owned(format!("g-{i}")),
                |_: &bool, _| el().size(CELL_W, CELL_H),
            )
            .virtual_grid_cols(COLS)
            .virtual_rows_version(0u64);
        let vp = col().key("vp").size(1280.0, 800.0);
        if *scroll_xy {
            vp.scroll_xy().child(grid)
        } else {
            vp.scroll(ScrollSpec { stick_bottom: false }).child(grid)
        }
    }

    let settle = |rt: &mut Runtime<bool>| {
        rt.frame(0.0);
        for _ in 0..80 {
            if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
                break;
            }
        }
    };

    // 1. Two-axis scroll_xy: mounts 0..30 initially, keeps full max_x, shifts on scroll_to_x, reveals g-49.
    let mut rt = Runtime::new(true, view, (1280.0, 800.0), Env::new(true, 1.0));
    settle(&mut rt);
    let vp_id = rt.core().tree.id_of_path("vp").expect("vp id");
    assert!((rt.core().scroll.scrolls[&vp_id].x.max - EXPECTED_MAX_X).abs() < 0.5);
    {
        let v = &rt.core().commit.virtuals["vp/grid"];
        assert_eq!(v.col_range, 0..30);
        assert_eq!(v.mounted_indices().count(), 47 * 30);
    }
    assert!(rt.find("g-0").is_some() && rt.find("g-49").is_none());

    let remounts0 = rt.stats.remounts;
    rt.update(|_, tx| tx.scroll_to_x("vp", 1000.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.stats.remounts > remounts0, "horizontal scroll must remount");
    assert!((rt.core().scroll.scrolls[&vp_id].x.max - EXPECTED_MAX_X).abs() < 0.5);
    {
        let v = &rt.core().commit.virtuals["vp/grid"];
        assert_eq!(v.col_range, 5..45);
        assert_eq!((v.pad_left_grid, v.pad_right_grid), (330.0, 330.0));
    }
    let g16 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("g-16")).expect("g-16 mounted");
    assert!((g16.rect[0] - (16.0 * 66.0 - 1000.0)).abs() < 0.5, "g-16 x={}", g16.rect[0]);
    assert!(rt.find("g-0").is_none());

    rt.update(|_, tx| tx.scroll_into_view("g-49"));
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    let g49 = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("g-49")).expect("g-49 revealed");
    assert!(g49.visible[2] > 0.0, "g-49 must be horizontally visible: {:?}", g49.visible);

    // 2. Vertical-only scroll (matches grid_13k_virt): clips X to 1280 and mounts 0..30 columns.
    let mut rt_y = Runtime::new(false, view, (1280.0, 800.0), Env::new(true, 1.0));
    settle(&mut rt_y);
    let vy = &rt_y.core().commit.virtuals["vp/grid"];
    assert_eq!(vy.col_range, 0..30);
    assert_eq!(vy.mounted_indices().count(), 47 * 30);
}
