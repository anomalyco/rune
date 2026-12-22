//! Unit and headless `Runtime` tests for sectioned 2D virtual grids
//! (`El::virtual_grid_sections`, `El::virtual_grid_sections_erased`, `El::virtual_grid_full_rows`,
//! and `El::virtual_sticky_headers` on `El::virtual_grid`).

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::{Cx, El, ElementInfo, Env, GridSection, GridSectionItem, Runtime, ScrollSpec, col, el, row, text};

fn scroll_y_of<S: 'static>(rt: &Runtime<S>, key: &str) -> (f64, f64) {
    let n = rt.core().tree.iter_nodes().find(|n| n.key.as_deref() == Some(key)).expect("scroll node");
    let st = rt.core().semantic_view().scroll_state(n.id).expect("scroll state");
    (st.offset, st.max)
}

fn find_elem<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn expected_sectioned_geometry(
    counts: &[usize],
    cols: usize,
    header_h: f32,
    cell_h: f32,
    gap: f32,
) -> (Vec<f32>, Vec<f32>, f32) {
    let mut header_ys = Vec::with_capacity(counts.len());
    let mut first_tile_ys = Vec::with_capacity(counts.len());
    let mut y = 0.0f32;
    let mut first_row = true;
    for &count in counts {
        if !first_row {
            y += gap;
        }
        first_row = false;
        header_ys.push(y);
        y += header_h;
        let tile_rows = count.div_ceil(cols);
        if tile_rows > 0 {
            y += gap;
            first_tile_ys.push(y);
            y += tile_rows as f32 * cell_h + tile_rows.saturating_sub(1) as f32 * gap;
        } else {
            first_tile_ys.push(y);
        }
    }
    (header_ys, first_tile_ys, y)
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    const EPS: f32 = 0.25;
    a[0] + a[2] > b[0] + EPS
        && b[0] + b[2] > a[0] + EPS
        && a[1] + a[3] > b[1] + EPS
        && b[1] + b[3] > a[1] + EPS
}

#[test]
fn grid_row_map_and_virtual_list_section_bookkeeping() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");

    // 3 sections: header 0 + 5 tiles (1..6), header 6 + 0 tiles (empty), header 7 + 3 tiles (8..11).
    let full_rows: Rc<[GridFullRow]> = Rc::from([
        GridFullRow { item: 0, height: Some(32.0) },
        GridFullRow { item: 6, height: Some(32.0) },
        GridFullRow { item: 7, height: Some(32.0) },
        GridFullRow { item: 99, height: Some(32.0) }, // out-of-bounds ignored
    ]);

    let mut v = VirtualList::default();
    v.set_estimate(96.0);
    v.set_gap(8.0);
    v.set_keys((0..11).map(|i| format!("k{i}")).collect(), 0, None);
    assert!(v.set_grid_layout(4, Some(Rc::clone(&full_rows))));
    assert!(!v.set_grid_layout(4, Some(Rc::clone(&full_rows))));
    assert!(v.set_sticky_headers(Some(Rc::from([(0, 0), (6, 0), (7, 0)]))));

    // Row layout at cols = 4:
    // row 0: [0]      (header 0, h=32)
    // row 1: [1..5]   (4 tiles, h=96)
    // row 2: [5..6]   (1 tile, partial row, h=96)
    // row 3: [6]      (header 1, empty section, h=32)
    // row 4: [7]      (header 2, h=32)
    // row 5: [8..11]  (3 tiles, h=96)
    assert_eq!(v.row_count(), 6);
    assert_eq!(v.row_item_range(0), 0..1);
    assert_eq!(v.row_item_range(1), 1..5);
    assert_eq!(v.row_item_range(2), 5..6);
    assert_eq!(v.row_item_range(3), 6..7);
    assert_eq!(v.row_item_range(4), 7..8);
    assert_eq!(v.row_item_range(5), 8..11);
    assert_eq!(v.item_range_of_rows(2..5), 5..8);

    for r in 0..v.row_count() {
        for item in v.row_item_range(r) {
            assert_eq!(v.row_of_item(item), r, "item {item} row mismatch");
        }
    }
    assert!(v.is_grid_full_row(0));
    assert!(!v.is_grid_full_row(5));
    assert!(v.is_grid_full_row(6));
    assert!(v.is_grid_full_row(7));

    // Exact content height uses 32pt for headers and 96pt for tile rows + 5 * 8pt gaps.
    let expected_h = 3.0 * 32.0 + 3.0 * 96.0 + 5.0 * 8.0;
    assert!((v.extent() - expected_h).abs() < 1e-6, "extent={}, expected {expected_h}", v.extent());

    // Section end bounds align with the bottom of each section's last row.
    assert_eq!(v.section_end(0), Some(v.row_end(3)));
    assert_eq!(v.section_end(6), Some(v.row_end(4)));
    assert_eq!(v.section_end(7), Some(v.row_end(6)));

    // Placing rows 2..6 mounts items 5..11 and pins sticky header 0 out-of-window.
    v.place(2..6);
    assert_eq!(v.range, 5..11);
    assert_eq!(v.mounted_row_range(), 2..6);
    assert_eq!(v.pinned_headers.as_slice(), &[0]);

    // Reflowing to cols = 2 updates row count cleanly:
    // row 0: [0], rows 1..4: 5 tiles -> 3 rows, row 4: [6], row 5: [7], rows 6..8: 3 tiles -> 2 rows = 8 rows.
    assert!(v.set_grid_layout(2, Some(full_rows)));
    assert_eq!(v.row_count(), 8);
    assert_eq!(v.row_item_range(3), 5..6);
    assert_eq!(v.row_item_range(4), 6..7);
    assert_eq!(v.row_item_range(5), 7..8);
    assert_eq!(v.row_item_range(6), 8..10);
    assert_eq!(v.row_item_range(7), 10..11);

    // Leading tiles before the first full-row item also map cleanly.
    let leading_full: Rc<[GridFullRow]> = Rc::from([GridFullRow { item: 5, height: None }]);
    assert!(v.set_grid_layout(4, Some(leading_full)));
    assert_eq!(v.row_count(), 5); // [0..4], [4..5], [5], [6..10], [10..11]
    assert_eq!(v.row_item_range(0), 0..4);
    assert_eq!(v.row_item_range(1), 4..5);
    assert_eq!(v.row_item_range(2), 5..6);
    assert_eq!(v.row_item_range(3), 6..10);
    assert_eq!(v.row_item_range(4), 10..11);
}

/// 8 sections summing to 2,000 tiles with non-multiple-of-column counts:
/// verifies virtualization, full-width headers spanning container width, clean row breaks between
/// sections, sticky header pinning on `CommitKind::Remount` (0 view runs), exact total content
/// height, and dynamic width reflow preserving scroll position without overlap.
#[test]
fn virtual_grid_sections_eight_sections_full_width_headers_sticky_reflow_and_virtualization() {
    const COUNTS: [usize; 8] = [251, 249, 253, 247, 250, 255, 246, 249];
    const CELL: f32 = 96.0;
    const HEADER_H: f32 = 32.0;
    const GAP: f32 = 8.0;

    struct App {
        views: Cell<u32>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("grid")
                    .w_full()
                    .gap(GAP)
                    .virtual_overscan(0.5, 0.25)
                    .virtual_grid_sections(
                        COUNTS.iter().map(|&n| GridSection::new(n).header_height(HEADER_H).sticky()),
                        (CELL, CELL),
                        |_: &App, item| match item {
                            GridSectionItem::Header(sec) => Cow::Owned(format!("hdr-{sec}")),
                            GridSectionItem::Tile { section, index } => {
                                Cow::Owned(format!("t-{section}-{index}"))
                            }
                        },
                        |_: &App, item| match item {
                            GridSectionItem::Header(sec) => {
                                row().w_full().h(HEADER_H).child(text(format!("Section {sec}")))
                            }
                            GridSectionItem::Tile { section, index } => {
                                el().size(CELL, CELL).child(text(format!("{section}:{index}")))
                            }
                        },
                    ),
            )
    }

    // 800pt wide -> floor((800 + 8) / (96 + 8)) = 7 columns (track sum = 720pt < 800pt).
    let mut rt = Runtime::new(App { views: Cell::new(0) }, view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    // 1. Virtualization: only visible + overscan window mounted (far fewer than 2,008 items).
    let mounted_items: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| {
            e.key
                .as_deref()
                .is_some_and(|k| k.starts_with("hdr-") || k.starts_with("t-"))
        })
        .collect();
    assert!(
        mounted_items.len() < 150,
        "must mount only visible + overscan window, got {} of 2008",
        mounted_items.len()
    );
    assert!(
        mounted_items.len() >= 30,
        "must cover 600pt viewport, got {} items",
        mounted_items.len()
    );

    // 2. Accurate total content height on frame 1 (before mounting offscreen sections).
    let (hdr_ys_7, tile_ys_7, total_h_7) =
        expected_sectioned_geometry(&COUNTS, 7, HEADER_H, CELL, GAP);
    let (_, max_y_7) = scroll_y_of(&rt, "scroll");
    assert!(
        ((max_y_7 + 600.0) - f64::from(total_h_7)).abs() < 1.0,
        "total content height = {}, expected {total_h_7}",
        max_y_7 + 600.0
    );

    // 3. Full-width header 0 spans full 800pt container width (not truncated to 720pt tracks).
    let hdr0 = find_elem(&rt, "hdr-0").expect("hdr-0 mounted");
    assert!(hdr0.rect[0].abs() < 0.05, "hdr-0 x={}, expected 0", hdr0.rect[0]);
    assert!(hdr0.rect[1].abs() < 0.05, "hdr-0 y={}, expected 0", hdr0.rect[1]);
    assert!((hdr0.rect[2] - 800.0).abs() < 0.5, "hdr-0 w={}, expected 800", hdr0.rect[2]);
    assert!((hdr0.rect[3] - HEADER_H).abs() < 0.5, "hdr-0 h={}, expected {HEADER_H}", hdr0.rect[3]);

    // First tile of section 0 sits right below hdr-0 at col 0.
    let t0_0 = find_elem(&rt, "t-0-0").expect("t-0-0 mounted");
    assert!(t0_0.rect[0].abs() < 0.05, "t-0-0 x={}", t0_0.rect[0]);
    assert!(
        (t0_0.rect[1] - (HEADER_H + GAP)).abs() < 0.5,
        "t-0-0 y={}, expected {}",
        t0_0.rect[1],
        HEADER_H + GAP
    );

    // 4. Scroll down via wheel across section 0 into section 1 boundary:
    //    Remount fast path (0 views, 0 rebuilds), sticky hdr-0 stays pinned at y=0 & w=800.
    let views0 = rt.state.views.get();
    let rebuilds0 = rt.stats.rebuilds;
    let remounts0 = rt.stats.remounts;
    for _ in 0..10 {
        rt.wheel(400.0, 300.0, -120.0);
        rt.frame(1.0 / 60.0);
    }
    for _ in 0..24 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.views.get(), views0, "scrolling sectioned grid must run 0 views");
    assert_eq!(rt.stats.rebuilds, rebuilds0, "scrolling sectioned grid must record 0 rebuilds");
    assert!(rt.stats.remounts > remounts0, "scrolling sectioned grid must record remounts");

    let hdr0_stuck = find_elem(&rt, "hdr-0").expect("hdr-0 must stay pinned while scrolling section 0");
    assert!(
        hdr0_stuck.rect[1].abs() < 0.5,
        "pinned hdr-0 y={}, expected 0.0",
        hdr0_stuck.rect[1]
    );
    assert!(
        (hdr0_stuck.rect[2] - 800.0).abs() < 0.5,
        "pinned hdr-0 w={}, expected 800.0",
        hdr0_stuck.rect[2]
    );

    // 5. Jump right above the section 0 -> section 1 boundary and verify clean row break:
    //    Section 0 has 251 tiles -> 251 % 7 = 6 tiles on its partial last row (cols 0..6, col 6 empty).
    //    Section 1's header MUST start on a fresh full-width row below that partial row, and
    //    t-1-0 MUST start at col 0 below hdr-1 (NEVER in col 6 of section 0's partial row).
    let boundary_scroll = (hdr_ys_7[1] - 220.0).max(0.0);
    rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, boundary_scroll));
    settle(&mut rt);
    let (scroll_b, _) = scroll_y_of(&rt, "scroll");
    let scroll_b = scroll_b as f32;

    let last_sec0 = find_elem(&rt, "t-0-250").expect("last tile of section 0 mounted");
    let hdr1 = find_elem(&rt, "hdr-1").expect("hdr-1 mounted");
    let first_sec1 = find_elem(&rt, "t-1-0").expect("first tile of section 1 mounted");

    let expected_last_col = 250 % 7; // col 5
    let expected_last_x = expected_last_col as f32 * (CELL + GAP);
    assert!(
        (last_sec0.rect[0] - expected_last_x).abs() < 0.5,
        "t-0-250 x={}, expected {expected_last_x}",
        last_sec0.rect[0]
    );
    assert!(
        (hdr1.rect[0]).abs() < 0.5 && (hdr1.rect[2] - 800.0).abs() < 0.5,
        "hdr-1 x={} w={}, expected x=0 w=800",
        hdr1.rect[0],
        hdr1.rect[2]
    );
    assert!(
        (hdr1.rect[1] - (hdr_ys_7[1] - scroll_b)).abs() < 0.5,
        "hdr-1 y={}, expected {}",
        hdr1.rect[1],
        hdr_ys_7[1] - scroll_b
    );
    assert!(
        (hdr1.rect[1] - (last_sec0.rect[1] + CELL + GAP)).abs() < 0.5,
        "hdr-1 must break cleanly below partial last row of section 0: hdr1.y={}, prev_bottom+gap={}",
        hdr1.rect[1],
        last_sec0.rect[1] + CELL + GAP
    );
    assert!(
        first_sec1.rect[0].abs() < 0.5,
        "t-1-0 must start at column 0, got x={}",
        first_sec1.rect[0]
    );
    assert!(
        (first_sec1.rect[1] - (tile_ys_7[1] - scroll_b)).abs() < 0.5,
        "t-1-0 y={}, expected {}",
        first_sec1.rect[1],
        tile_ys_7[1] - scroll_b
    );

    // 6. Scroll deep into section 2: hdr-2 pins at top, hdr-0 is unmounted.
    let sec2_mid = hdr_ys_7[2] + 900.0;
    rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, sec2_mid));
    settle(&mut rt);
    assert!(find_elem(&rt, "hdr-0").is_none(), "hdr-0 must be unmounted deep in section 2");
    let hdr2_stuck = find_elem(&rt, "hdr-2").expect("hdr-2 must be pinned in section 2");
    assert!(hdr2_stuck.rect[1].abs() < 0.5, "pinned hdr-2 y={}", hdr2_stuck.rect[1]);
    assert!((hdr2_stuck.rect[2] - 800.0).abs() < 0.5, "pinned hdr-2 w={}", hdr2_stuck.rect[2]);

    // Record a visible tile before resize so we verify reflow preserves scroll position.
    let anchor_before = rt
        .elements()
        .into_iter()
        .find(|e| {
            e.key.as_deref().is_some_and(|k| k.starts_with("t-2-"))
                && e.rect[1] >= HEADER_H + 10.0
                && e.rect[1] < 300.0
        })
        .expect("visible section 2 tile before resize");
    let anchor_key = anchor_before.key.clone().expect("anchor key");

    // 7. Resize viewport to 420pt wide -> floor((420 + 8) / 104) = 4 columns.
    rt.set_viewport((420.0, 600.0), 1.0);
    for _ in 0..16 {
        rt.frame(1.0 / 60.0);
    }

    let (_, tile_ys_4, total_h_4) =
        expected_sectioned_geometry(&COUNTS, 4, HEADER_H, CELL, GAP);
    let (scroll_after, max_y_4) = scroll_y_of(&rt, "scroll");
    let scroll_after = scroll_after as f32;
    assert!(
        ((max_y_4 + 600.0) - f64::from(total_h_4)).abs() < 2.0,
        "reflowed total height = {}, expected {total_h_4}",
        max_y_4 + 600.0
    );

    // Anchor tile stays mounted & visible after reflow.
    let anchor_after = find_elem(&rt, &anchor_key).expect("anchor tile must remain mounted after reflow");
    assert!(
        anchor_after.visible[2] > 0.0 && anchor_after.visible[3] > 0.0,
        "anchor tile {anchor_key} must remain visible after reflow: {:?}",
        anchor_after.visible
    );

    // Pinned header 2 updates to the new 420pt container width.
    let hdr2_reflow = find_elem(&rt, "hdr-2").expect("hdr-2 stays pinned after reflow");
    assert!(
        (hdr2_reflow.rect[2] - 420.0).abs() < 0.5,
        "reflowed hdr-2 w={}, expected 420.0",
        hdr2_reflow.rect[2]
    );

    // Every mounted tile matches exact 4-column sectioned coordinates.
    let reflow_tiles: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("t-")))
        .collect();
    assert!(!reflow_tiles.is_empty() && reflow_tiles.len() < 120);
    for e in &reflow_tiles {
        let rest = e.key.as_deref().unwrap().strip_prefix("t-").unwrap();
        let mut parts = rest.split('-');
        let sec: usize = parts.next().unwrap().parse().unwrap();
        let idx: usize = parts.next().unwrap().parse().unwrap();
        let (c, r) = (idx % 4, idx / 4);
        let want_x = c as f32 * (CELL + GAP);
        let want_y = tile_ys_4[sec] + r as f32 * (CELL + GAP) - scroll_after;
        assert!(
            (e.rect[0] - want_x).abs() < 0.5,
            "{} x={}, expected {want_x}",
            e.key.as_deref().unwrap(),
            e.rect[0]
        );
        assert!(
            (e.rect[1] - want_y).abs() < 0.5,
            "{} y={}, expected {want_y}",
            e.key.as_deref().unwrap(),
            e.rect[1]
        );
    }

    // 8. Tx::scroll_into_view reaches a far-offscreen tile in section 7.
    rt.update(|_, tx| tx.scroll_into_view("t-7-248"));
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
    }
    let last_tile = find_elem(&rt, "t-7-248").expect("t-7-248 mounted");
    assert!(
        last_tile.visible[2] > 0.0 && last_tile.visible[3] > 0.0,
        "t-7-248 must be visible: {:?}",
        last_tile.visible
    );
}

/// Low-level `El::virtual_grid` + `El::virtual_grid_full_rows` + horizontal padding across 8
/// short uneven sections visible together: checks exact inner-width headers, zero pairwise
/// overlaps across headers & tiles, and clean reflow across multiple container widths.
#[test]
fn virtual_grid_full_rows_multi_section_visible_no_overlap_and_resize() {
    const COUNTS: [usize; 8] = [5, 3, 9, 1, 6, 4, 8, 2];
    const CELL: f32 = 80.0;
    const HEADER_H: f32 = 28.0;
    const GAP: f32 = 8.0;
    const PAD_X: f32 = 16.0;

    let mut header_indices = Vec::with_capacity(COUNTS.len());
    let mut flat_items: Vec<(bool, usize, usize)> = Vec::new();
    for (sec, &count) in COUNTS.iter().enumerate() {
        header_indices.push(flat_items.len());
        flat_items.push((true, sec, 0));
        for idx in 0..count {
            flat_items.push((false, sec, idx));
        }
    }

    struct App {
        headers: Vec<usize>,
        items: Vec<(bool, usize, usize)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("grid")
                    .w_full()
                    .px(PAD_X)
                    .gap(GAP)
                    .virtual_grid(
                        s.items.len(),
                        (CELL, CELL),
                        |s: &App, i| {
                            let (is_hdr, sec, idx) = s.items[i];
                            if is_hdr {
                                Cow::Owned(format!("h-{sec}"))
                            } else {
                                Cow::Owned(format!("i-{sec}-{idx}"))
                            }
                        },
                        |s: &App, i| {
                            let (is_hdr, sec, idx) = s.items[i];
                            if is_hdr {
                                row().w_full().h(HEADER_H).child(text(format!("Header {sec}")))
                            } else {
                                el().size(CELL, CELL).child(text(format!("{sec}-{idx}")))
                            }
                        },
                    )
                    .virtual_grid_full_rows(s.headers.iter().copied())
                    .virtual_sticky_headers(s.headers.iter().copied()),
            )
    }

    let mut rt = Runtime::new(
        App { headers: header_indices, items: flat_items },
        view,
        (800.0, 900.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Check three distinct widths: 800pt (8 cols), 420pt (4 cols), 580pt (6 cols).
    for width in [800.0_f32, 420.0_f32, 580.0_f32] {
        rt.set_viewport((width, 900.0), 1.0);
        for _ in 0..16 {
            rt.frame(1.0 / 60.0);
        }
        let inner_w = width - 2.0 * PAD_X;
        let cols = (((inner_w + GAP) / (CELL + GAP)).floor() as usize).max(1);
        let (hdr_ys, tile_ys, _) = expected_sectioned_geometry(&COUNTS, cols, HEADER_H, CELL, GAP);
        let (scroll_y, _) = scroll_y_of(&rt, "scroll");
        let scroll_y = scroll_y as f32;

        let elems: Vec<_> = rt
            .elements()
            .into_iter()
            .filter(|e| {
                e.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("h-") || k.starts_with("i-"))
            })
            .collect();
        assert!(!elems.is_empty());

        for e in &elems {
            let k = e.key.as_deref().unwrap();
            if let Some(rest) = k.strip_prefix("h-") {
                let sec: usize = rest.parse().unwrap();
                assert!(
                    (e.rect[0] - PAD_X).abs() < 0.5,
                    "w={width} {k} x={}, expected {PAD_X}",
                    e.rect[0]
                );
                assert!(
                    (e.rect[2] - inner_w).abs() < 0.5,
                    "w={width} {k} w={}, expected {inner_w}",
                    e.rect[2]
                );
                assert!(
                    (e.rect[1] - (hdr_ys[sec] - scroll_y)).abs() < 0.5,
                    "w={width} {k} y={}, expected {}",
                    e.rect[1],
                    hdr_ys[sec] - scroll_y
                );
            } else if let Some(rest) = k.strip_prefix("i-") {
                let mut parts = rest.split('-');
                let sec: usize = parts.next().unwrap().parse().unwrap();
                let idx: usize = parts.next().unwrap().parse().unwrap();
                let (c, r) = (idx % cols, idx / cols);
                let want_x = PAD_X + c as f32 * (CELL + GAP);
                let want_y = tile_ys[sec] + r as f32 * (CELL + GAP) - scroll_y;
                assert!(
                    (e.rect[0] - want_x).abs() < 0.5,
                    "w={width} {k} x={}, expected {want_x}",
                    e.rect[0]
                );
                assert!(
                    (e.rect[1] - want_y).abs() < 0.5,
                    "w={width} {k} y={}, expected {want_y}",
                    e.rect[1]
                );
            }
        }

        // Pairwise non-overlap check across every mounted header and tile.
        for a in 0..elems.len() {
            for b in (a + 1)..elems.len() {
                assert!(
                    !rects_overlap(elems[a].rect, elems[b].rect),
                    "w={width}: {:?} ({:?}) overlapped {:?} ({:?})",
                    elems[a].key,
                    elems[a].rect,
                    elems[b].key,
                    elems[b].rect
                );
            }
        }
    }
}

/// `El::virtual_grid_sections_erased` handles empty sections (0 tiles) and fixed
/// `El::virtual_grid_cols` without overlapping headers or shifting subsequent tiles.
#[test]
fn virtual_grid_sections_erased_handles_empty_sections_and_fixed_cols() {
    const COUNTS: [usize; 4] = [2, 0, 5, 0];
    const CELL: f32 = 60.0;
    const HEADER_H: f32 = 24.0;
    const GAP: f32 = 6.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(500.0, 600.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("grid")
                    .w_full()
                    .gap(GAP)
                    .virtual_grid_cols(3)
                    .virtual_grid_sections_erased(
                        COUNTS.iter().map(|&n| GridSection::new(n).header_height(HEADER_H)),
                        (CELL, CELL),
                        |_, item| match item {
                            GridSectionItem::Header(sec) => Cow::Owned(format!("eh-{sec}")),
                            GridSectionItem::Tile { section, index } => {
                                Cow::Owned(format!("et-{section}-{index}"))
                            }
                        },
                        |_, item| match item {
                            GridSectionItem::Header(sec) => {
                                row().w_full().h(HEADER_H).child(text(format!("E{sec}")))
                            }
                            GridSectionItem::Tile { section, index } => {
                                el().size(CELL, CELL).child(text(format!("{section}:{index}")))
                            }
                        },
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (500.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);

    let (hdr_ys, tile_ys, _) = expected_sectioned_geometry(&COUNTS, 3, HEADER_H, CELL, GAP);
    for (sec, &want_y) in hdr_ys.iter().enumerate() {
        let h = find_elem(&rt, &format!("eh-{sec}")).expect("erased header mounted");
        assert!(h.rect[0].abs() < 0.5, "eh-{sec} x={}", h.rect[0]);
        assert!((h.rect[1] - want_y).abs() < 0.5, "eh-{sec} y={}, expected {want_y}", h.rect[1]);
        assert!((h.rect[2] - 500.0).abs() < 0.5, "eh-{sec} w={}, expected 500", h.rect[2]);
    }
    let t2_0 = find_elem(&rt, "et-2-0").expect("et-2-0 mounted");
    assert!(t2_0.rect[0].abs() < 0.5, "et-2-0 x={}", t2_0.rect[0]);
    assert!(
        (t2_0.rect[1] - tile_ys[2]).abs() < 0.5,
        "et-2-0 y={}, expected {}",
        t2_0.rect[1],
        tile_ys[2]
    );
    let t2_3 = find_elem(&rt, "et-2-3").expect("et-2-3 mounted");
    assert!(t2_3.rect[0].abs() < 0.5, "et-2-3 x={}", t2_3.rect[0]);
    assert!(
        (t2_3.rect[1] - (tile_ys[2] + CELL + GAP)).abs() < 0.5,
        "et-2-3 y={}",
        t2_3.rect[1]
    );
}

/// A sticky section header must end at any subsequent section header (sticky or non-sticky) so it
/// never stays pinned over a following non-sticky section.
#[test]
fn sticky_section_header_ends_at_subsequent_non_sticky_section() {
    // Bookkeeping check: sticky sec 0 (0 + 5 tiles), non-sticky sec 1 (6 + 10 tiles),
    // sticky sec 2 (17 + 3 tiles), empty sticky sec 3 (21 + 0 tiles), non-sticky sec 4 (22 + 2 tiles).
    let full_rows: Rc<[GridFullRow]> = Rc::from([
        GridFullRow { item: 0, height: Some(32.0) },
        GridFullRow { item: 6, height: Some(32.0) },
        GridFullRow { item: 17, height: Some(32.0) },
        GridFullRow { item: 21, height: Some(32.0) },
        GridFullRow { item: 22, height: Some(32.0) },
    ]);
    let mut v = VirtualList::default();
    v.set_estimate(96.0);
    v.set_gap(8.0);
    v.set_keys((0..25).map(|i| format!("k{i}")).collect(), 0, None);
    assert!(v.set_grid_layout(4, Some(full_rows)));
    assert!(v.set_sticky_headers(Some(Rc::from([(0, 0), (17, 0), (21, 0)]))));

    // Row indices at cols = 4:
    // row 0: [0] hdr0 (sticky), rows 1..3: [1..6] tiles,
    // row 3: [6] hdr1 (non-sticky), rows 4..7: [7..17] tiles,
    // row 7: [17] hdr2 (sticky), row 8: [18..21] tiles,
    // row 9: [21] hdr3 (sticky, empty),
    // row 10: [22] hdr4 (non-sticky), row 11: [23..25] tiles.
    assert_eq!(v.section_end(0), Some(v.row_end(3)));
    assert_eq!(v.section_end(6), None);
    assert_eq!(v.section_end(17), Some(v.row_end(9)));
    assert_eq!(v.section_end(21), Some(v.row_end(10)));

    v.place(2..6);
    assert_eq!(v.pinned_headers.as_slice(), &[0]);
    v.place(3..8);
    assert!(v.pinned_headers.is_empty());
    v.place(5..9);
    assert!(v.pinned_headers.is_empty());
    v.place(8..12);
    assert_eq!(v.pinned_headers.as_slice(), &[17]);
    v.place(11..12);
    assert!(v.pinned_headers.is_empty());

    // End-to-end headless Runtime check with mixed sticky / non-sticky / sticky sections.
    const COUNTS: [usize; 3] = [60, 80, 60];
    const CELL: f32 = 96.0;
    const HEADER_H: f32 = 32.0;
    const GAP: f32 = 8.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let specs = [
            GridSection::new(COUNTS[0]).header_height(HEADER_H).sticky(),
            GridSection::new(COUNTS[1]).header_height(HEADER_H),
            GridSection::new(COUNTS[2]).header_height(HEADER_H).sticky(),
        ];
        col()
            .key("scroll")
            .w_full()
            .h_full()
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("grid")
                    .w_full()
                    .gap(GAP)
                    .virtual_overscan(0.5, 0.25)
                    .virtual_grid_sections(
                        specs,
                        (CELL, CELL),
                        |_: &(), item| match item {
                            GridSectionItem::Header(sec) => Cow::Owned(format!("mh-{sec}")),
                            GridSectionItem::Tile { section, index } => {
                                Cow::Owned(format!("mt-{section}-{index}"))
                            }
                        },
                        |_: &(), item| match item {
                            GridSectionItem::Header(sec) => {
                                row().w_full().h(HEADER_H).child(text(format!("Mixed {sec}")))
                            }
                            GridSectionItem::Tile { section, index } => {
                                el().size(CELL, CELL).child(text(format!("{section}:{index}")))
                            }
                        },
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (800.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);
    let (hdr_ys, _, _) = expected_sectioned_geometry(&COUNTS, 7, HEADER_H, CELL, GAP);

    // Inside sticky section 0: mh-0 pins at y=0.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 300.0));
    settle(&mut rt);
    let mh0 = find_elem(&rt, "mh-0").expect("mh-0 pinned in section 0");
    assert!(mh0.rect[1].abs() < 0.5, "mh-0 y={}, expected 0.0", mh0.rect[1]);

    // Just past non-sticky section 1's header (overscan still touches section 0):
    // mh-0 must already be pushed completely above the viewport, never pinned over section 1.
    let sec1_near = hdr_ys[1] + 50.0;
    rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, sec1_near));
    settle(&mut rt);
    if let Some(mh0_past) = find_elem(&rt, "mh-0") {
        assert!(
            mh0_past.rect[1] + mh0_past.rect[3] <= 0.5 && mh0_past.visible[3] <= 0.0,
            "mh-0 must not stay pinned over non-sticky section 1: rect={:?} visible={:?}",
            mh0_past.rect,
            mh0_past.visible
        );
    }

    // Deep inside non-sticky section 1: mh-0 and non-sticky mh-1 are both unmounted.
    let sec1_deep = hdr_ys[1] + 600.0;
    rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, sec1_deep));
    settle(&mut rt);
    assert!(find_elem(&rt, "mh-0").is_none(), "mh-0 must unmount deep in non-sticky section 1");
    assert!(find_elem(&rt, "mh-1").is_none(), "non-sticky mh-1 must not pin");

    // Inside sticky section 2: mh-2 pins cleanly at y=0.
    let sec2_mid = hdr_ys[2] + 300.0;
    rt.update(move |_, tx| tx.scroll_to_instant("scroll", 0.0, sec2_mid));
    settle(&mut rt);
    let mh2 = find_elem(&rt, "mh-2").expect("mh-2 pinned in section 2");
    assert!(mh2.rect[1].abs() < 0.5, "mh-2 y={}, expected 0.0", mh2.rect[1]);
}
