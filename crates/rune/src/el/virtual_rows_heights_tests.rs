use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::ops::Range;

use crate::{Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, region, row};

thread_local! {
    static BUILT_ROWS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
    static REGION_BUILDS: Cell<usize> = const { Cell::new(0) };
}

fn node_by_key<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> Option<&'a crate::runtime::Node> {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key))
}

fn target_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<[f32; 4]> {
    rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some(key)).map(|i| rt.node_target(i))
}

fn scroll_offset<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let n = node_by_key(rt, key).expect("scroll viewport");
    rt.core().semantic_view().scroll_state(n.id).map_or(0.0, |s| s.offset)
}

fn scroll_max<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let n = node_by_key(rt, key).expect("scroll viewport");
    rt.core().semantic_view().scroll_state(n.id).map_or(0.0, |s| s.max)
}

fn scroll_x_max<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let n = node_by_key(rt, key).expect("scroll viewport");
    rt.core().semantic_view().scroll_state(n.id).map_or(0.0, |s| s.x.max)
}

fn expected_prefix(heights: &[f32], gap: f32, end: usize) -> f32 {
    let sum: f32 = heights[..end].iter().sum();
    let gaps = if end == 0 {
        0.0
    } else if end < heights.len() {
        end as f32 * gap
    } else {
        (end - 1) as f32 * gap
    };
    sum + gaps
}

#[test]
fn known_mixed_heights_are_exact_from_frame_one_for_extent_visible_rows_and_jumps() {
    struct Pdf {
        pages: Vec<f32>,
        zoom: f32,
        visible: Option<Range<usize>>,
    }
    const GAP: f32 = 12.0;
    const PAD: f32 = 16.0;
    const VIEWPORT_H: f32 = 600.0;

    fn view(s: &Pdf, _: &mut Cx<Pdf>) -> El {
        col().key("scroll").size(800.0, VIEWPORT_H).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("pages").w_full().py(PAD).gap(GAP).growth(GrowthSpec::default())
                .virtual_rows(
                    s.pages.len(),
                    842.0,
                    |_: &Pdf, i| Cow::Owned(format!("p{i}")),
                    |s: &Pdf, i| {
                        BUILT_ROWS.with_borrow_mut(|b| b.push(i));
                        el().w_full().h(s.pages[i] * s.zoom)
                    },
                )
                .virtual_row_heights(|s: &Pdf, i| s.pages[i] * s.zoom)
                .on_visible_rows(|s: &mut Pdf, r| {
                    s.visible = Some(r);
                    false
                }),
        )
    }

    // 40 mixed pages: A4 portrait (842), Letter (792), landscape spread (595), tall poster (1400).
    let pages: Vec<f32> = (0..40)
        .map(|i| match i % 4 {
            0 => 842.0,
            1 => 792.0,
            2 => 595.0,
            _ => 1400.0,
        })
        .collect();
    let total_1x = PAD * 2.0 + expected_prefix(&pages, GAP, pages.len());

    BUILT_ROWS.with_borrow_mut(Vec::clear);
    let mut rt = Runtime::new(
        Pdf { pages: pages.clone(), zoom: 1.0, visible: None },
        view,
        (800.0, VIEWPORT_H),
        Env::default(),
    );
    rt.frame(0.0);

    // Frame 1: only a small window mounted, yet total extent, scroll.max and visible_rows are exact!
    let built_frame1 = BUILT_ROWS.with_borrow(|b| b.len());
    assert!(built_frame1 < 10, "frame 1 should mount only visible + overscan budget, built {built_frame1}");
    assert!(
        (scroll_max(&rt, "scroll") - f64::from(total_1x - VIEWPORT_H)).abs() < 0.5,
        "frame 1 scroll max must match exact mixed heights: got {}, expected {}",
        scroll_max(&rt, "scroll"),
        total_1x - VIEWPORT_H,
    );
    assert_eq!(rt.state.visible, Some(0..1), "page 0 (842pt) fills the 600pt viewport");

    // Jump to unmounted page 30 with scroll_key_to: lands at exact offset with zero drift on follow-up frames.
    let expected_p30 = f64::from(PAD + expected_prefix(&pages, GAP, 30) - 24.0);
    rt.update_if(|_, tx| {
        tx.scroll_key_to("p30", 24.0);
        false
    });
    rt.frame(1.0 / 60.0);
    let after_jump = scroll_offset(&rt, "scroll");
    assert!(
        (after_jump - expected_p30).abs() < 0.5,
        "scroll_key_to(p30, 24) must land at exact offset {expected_p30}, got {after_jump}",
    );
    let p30_top = target_by_key(&rt, "p30").expect("p30 mounted")[1];
    assert!(
        (p30_top - (after_jump as f32 + 24.0)).abs() < 0.5,
        "p30 laid out at exact position: target={p30_top}, expected={}",
        after_jump as f32 + 24.0,
    );
    // Settling frames do not jump or shift the offset.
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        (scroll_offset(&rt, "scroll") - expected_p30).abs() < 0.5,
        "offset stayed exact after settling",
    );
    // Because p30 sits 24pt below the viewport top and GAP is 12pt, 12pt of p29 is visible at the top.
    assert_eq!(rt.state.visible, Some(29..31));

    // Instant scroll_center onto unmounted page 14 (595 < 600) lands centered in one frame without jumping.
    let expected_p14_center = f64::from(PAD + expected_prefix(&pages, GAP, 14) - (VIEWPORT_H - 595.0) * 0.5);
    rt.update_if(|_, tx| {
        tx.instant();
        tx.scroll_center("p14");
        false
    });
    rt.frame(1.0 / 60.0);
    assert!(
        (scroll_offset(&rt, "scroll") - expected_p14_center).abs() < 1.0,
        "scroll_center(p14) must land at exact centered offset {expected_p14_center}, got {}",
        scroll_offset(&rt, "scroll"),
    );

    // scroll_into_view onto unmounted tall page 35 (height 1400 > 600) aligns its bottom to the viewport bottom.
    rt.update_if(|_, tx| {
        tx.scroll_into_view("p35");
        false
    });
    rt.frame(1.0 / 60.0);
    let p35 = node_by_key(&rt, "p35").expect("p35 mounted after scroll_into_view");
    let off = scroll_offset(&rt, "scroll") as f32;
    let p35_bottom = target_by_key(&rt, "p35").unwrap()[1] + rt.geom().h(p35);
    assert!(
        (p35_bottom - (off + VIEWPORT_H)).abs() < 1.0,
        "tall p35 bottom must align with viewport bottom after scroll_into_view: bottom={p35_bottom}, vp_bottom={}",
        off + VIEWPORT_H,
    );
}

#[test]
fn zoom_change_invalidates_stale_offscreen_measurements_and_keeps_anchor_and_scroll_key_to_exact() {
    struct Pdf {
        pages: Vec<f32>,
        zoom: f32,
        visible: Option<Range<usize>>,
    }
    const GAP: f32 = 10.0;
    const VIEWPORT_H: f32 = 500.0;

    fn view(s: &Pdf, _: &mut Cx<Pdf>) -> El {
        col().key("scroll").size(600.0, VIEWPORT_H).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("pages").w_full().gap(GAP).growth(GrowthSpec::default())
                .virtual_rows(
                    s.pages.len(),
                    400.0,
                    |_: &Pdf, i| Cow::Owned(format!("p{i}")),
                    |s: &Pdf, i| el().w_full().h(s.pages[i] * s.zoom),
                )
                .virtual_row_heights(|s: &Pdf, i| s.pages[i] * s.zoom)
                .on_visible_rows(|s: &mut Pdf, r| {
                    s.visible = Some(r);
                    false
                }),
        )
    }

    let pages: Vec<f32> = (0..30).map(|i| if i % 2 == 0 { 300.0 } else { 500.0 }).collect();
    let mut rt = Runtime::new(
        Pdf { pages: pages.clone(), zoom: 1.0, visible: None },
        view,
        (600.0, VIEWPORT_H),
        Env::default(),
    );
    rt.frame(0.0);
    // Visit top pages (0..5 are measured at zoom 1.0), then jump so p20 is the first visible row at the top!
    rt.update_if(|_, tx| {
        tx.scroll_key_to("p20", 0.0);
        false
    });
    for _ in 0..4 {
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.find("p0").is_none(), "p0 should be offscreen while viewing p20");

    // Zoom to 2.0x WITHOUT calling scroll_key_to: anchor preservation must account for all 20 pages above (measured + unmeasured)!
    rt.update(|s, _| s.zoom = 2.0);
    rt.frame(1.0 / 60.0);

    let scaled_2x: Vec<f32> = pages.iter().map(|&h| h * 2.0).collect();
    let expected_total_2x = expected_prefix(&scaled_2x, GAP, scaled_2x.len());
    assert!(
        (scroll_max(&rt, "scroll") - f64::from(expected_total_2x - VIEWPORT_H)).abs() < 1.0,
        "scroll max after 2x zoom must reflect all pages including previously measured offscreen pages: got {}, expected {}",
        scroll_max(&rt, "scroll"),
        expected_total_2x - VIEWPORT_H,
    );
    let expected_p20_2x = expected_prefix(&scaled_2x, GAP, 20);
    let p20_2x = target_by_key(&rt, "p20").expect("p20 remains mounted after 2x zoom");
    assert!(
        (p20_2x[1] - expected_p20_2x).abs() < 1.0,
        "p20 top at 2x zoom must be exact {expected_p20_2x}, got {}",
        p20_2x[1],
    );
    let screen_y_2x = p20_2x[1] - scroll_offset(&rt, "scroll") as f32;
    assert!(
        screen_y_2x.abs() < 1.0,
        "p20 stays anchored at viewport top across 2x zoom, got {screen_y_2x}",
    );

    // Zoom to 0.5x WITH scroll_key_to("p20", 80.0) in the same update (typical wheel-zoom anchor).
    rt.update(|s, tx| {
        s.zoom = 0.5;
        tx.scroll_key_to("p20", 80.0);
    });
    rt.frame(1.0 / 60.0);
    let scaled_half: Vec<f32> = pages.iter().map(|&h| h * 0.5).collect();
    let expected_p20_half = f64::from(expected_prefix(&scaled_half, GAP, 20) - 80.0);
    assert!(
        (scroll_offset(&rt, "scroll") - expected_p20_half).abs() < 1.0,
        "scroll_key_to after 0.5x zoom must land at {expected_p20_half}, got {}",
        scroll_offset(&rt, "scroll"),
    );
}

#[test]
fn measured_height_wins_while_known_is_unchanged_and_partial_known_falls_back_to_estimate() {
    struct S {
        known: Vec<Option<f32>>,
        actual_0: f32,
        estimate: f32,
        tick: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.known.len(),
                    s.estimate,
                    |_: &S, i| Cow::Owned(format!("r{i}")),
                    |s: &S, i| {
                        let h = if i == 0 { s.actual_0 } else { s.known[i].unwrap_or(s.estimate) };
                        el().w_full().h(h)
                    },
                )
                .virtual_row_heights(|s: &S, i| s.known[i]),
        )
    }

    // Row 0 is known 100.0 but actually lays out at 116.0; rows 1..20 alternate Some(80.0) and None (uses estimate 40.0).
    let mut known: Vec<Option<f32>> = (0..20).map(|i| if i % 2 == 0 { Some(80.0) } else { None }).collect();
    known[0] = Some(100.0);
    let mut rt = Runtime::new(S { known, actual_0: 116.0, estimate: 40.0, tick: 0 }, view, (400.0, 200.0), Env::default());
    rt.frame(0.0);

    // Total: row0 measured 116 + 9 known even rows (9*80=720) + 10 unknown odd rows (10*40=400) = 1236.
    let expected1 = 116.0 + 9.0 * 80.0 + 10.0 * 40.0 - 200.0;
    assert!(
        (scroll_max(&rt, "scroll") - expected1).abs() < 0.5,
        "got {}, expected {expected1}",
        scroll_max(&rt, "scroll"),
    );

    // Unrelated commit with unchanged known[0] == Some(100.0): row 0 keeps measured 116.0!
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert!((scroll_max(&rt, "scroll") - expected1).abs() < 0.5);

    // Changing uniform estimate from 40.0 to 60.0 updates only unmeasured unknown rows (the offscreen odd rows).
    rt.update(|s, _| s.estimate = 60.0);
    rt.frame(1.0 / 60.0);
    // Every odd row (mounted ones re-build at 60.0, unmounted ones use new estimate 60.0) is now 60.0; known rows stay 80.0.
    let expected2 = 116.0 + 9.0 * 80.0 + 10.0 * 60.0 - 200.0;
    assert!(
        (scroll_max(&rt, "scroll") - expected2).abs() < 0.5,
        "estimate change updated only unknown rows: got {}, expected {expected2}",
        scroll_max(&rt, "scroll"),
    );
}

#[test]
fn prepend_and_append_only_with_known_heights_preserve_anchor_and_extent() {
    struct S {
        keys: Vec<String>,
        heights: Vec<f32>,
        version: u64,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("scroll").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows").w_full().growth(GrowthSpec::default())
                .virtual_rows(
                    s.keys.len(),
                    40.0,
                    |s: &S, i| Cow::Borrowed(s.keys[i].as_str()),
                    |s: &S, i| el().w_full().h(s.heights[i]),
                )
                .virtual_row_heights(|s: &S, i| s.heights[i])
                .virtual_rows_version(s.version)
                .virtual_rows_append_only(),
        )
    }

    let keys: Vec<String> = (0..20).map(|i| format!("r{i}")).collect();
    let heights: Vec<f32> = (0..20).map(|i| 30.0 + (i % 5) as f32 * 25.0).collect();
    let mut rt = Runtime::new(S { keys, heights, version: 0 }, view, (400.0, 200.0), Env::default());
    rt.frame(0.0);

    // Scroll to r10 at y = 40.0.
    rt.update_if(|_, tx| {
        tx.scroll_key_to("r10", 40.0);
        false
    });
    rt.frame(1.0 / 60.0);
    let r10_screen_before = target_by_key(&rt, "r10").expect("r10")[1] - scroll_offset(&rt, "scroll") as f32;
    assert!((r10_screen_before - 40.0).abs() < 0.5);

    // Prepend 5 rows of mixed known heights (total = 50 + 120 + 70 + 200 + 60 = 500) and bump version.
    rt.update(|s, _| {
        let prep_h = [50.0, 120.0, 70.0, 200.0, 60.0];
        let prep_k: Vec<String> = (0..5).map(|i| format!("pre{i}")).collect();
        s.keys.splice(0..0, prep_k);
        s.heights.splice(0..0, prep_h);
        s.version += 1;
    });
    rt.frame(1.0 / 60.0);
    let r10_screen_after = target_by_key(&rt, "r10").expect("r10 after prepend")[1] - scroll_offset(&rt, "scroll") as f32;
    assert!(
        (r10_screen_after - r10_screen_before).abs() < 0.5,
        "r10 must stay pixel-locked after prepending known mixed heights: before={r10_screen_before}, after={r10_screen_after}",
    );

    // Append 3 rows via virtual_rows_append_only (without bumping version).
    rt.update(|s, _| {
        for (i, h) in [180.0, 90.0, 240.0].into_iter().enumerate() {
            s.keys.push(format!("app{i}"));
            s.heights.push(h);
        }
    });
    rt.frame(1.0 / 60.0);
    let total: f32 = rt.state.heights.iter().sum();
    assert!(
        (scroll_max(&rt, "scroll") - f64::from(total - 200.0)).abs() < 0.5,
        "append_only with known heights must reflect exact total: got {}, expected {}",
        scroll_max(&rt, "scroll"),
        total - 200.0,
    );
}

#[test]
fn eager_virtualize_horizontal_virtual_cols_and_virtual_grid_support_virtual_row_heights() {
    // 1. Eager El::virtualize with known heights.
    struct Eager { heights: Vec<f32> }
    fn eager_view(s: &Eager, _: &mut Cx<Eager>) -> El {
        col().key("scroll").size(300.0, 150.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows").w_full().growth(GrowthSpec::default())
                .virtualize(30.0)
                .virtual_row_heights(|s: &Eager, i| s.heights[i])
                .children(s.heights.iter().enumerate().map(|(i, &h)| el().key(format!("e{i}")).w_full().h(h))),
        )
    }
    let heights = vec![60.0, 140.0, 50.0, 220.0, 90.0, 170.0, 80.0, 190.0];
    let total: f32 = heights.iter().sum();
    let mut rt = Runtime::new(Eager { heights }, eager_view, (300.0, 150.0), Env::default());
    rt.frame(0.0);
    assert!((scroll_max(&rt, "scroll") - f64::from(total - 150.0)).abs() < 0.5);

    // 2. Horizontal El::virtual_cols with known column widths.
    struct Cols { widths: Vec<f32> }
    fn cols_view(s: &Cols, _: &mut Cx<Cols>) -> El {
        row().key("strip").size(300.0, 100.0).scroll_x().child(
            row().key("cols").h_full().gap(8.0)
                .virtual_cols(
                    s.widths.len(),
                    80.0,
                    |_: &Cols, i| Cow::Owned(format!("c{i}")),
                    |s: &Cols, i| el().size(s.widths[i], 100.0),
                )
                .virtual_row_heights(|s: &Cols, i| s.widths[i]),
        )
    }
    let widths = vec![120.0, 250.0, 60.0, 310.0, 90.0, 200.0, 150.0, 180.0, 75.0, 165.0];
    let total_w = expected_prefix(&widths, 8.0, widths.len());
    let mut rt_cols = Runtime::new(Cols { widths }, cols_view, (300.0, 100.0), Env::default());
    rt_cols.frame(0.0);
    assert!(
        (scroll_x_max(&rt_cols, "strip") - f64::from(total_w - 300.0)).abs() < 0.5,
        "virtual_cols with known widths: got {}, expected {}",
        scroll_x_max(&rt_cols, "strip"),
        total_w - 300.0,
    );

    // 3. 2D El::virtual_grid with known item heights (2 fixed columns).
    struct Grid { heights: Vec<f32> }
    fn grid_view(s: &Grid, _: &mut Cx<Grid>) -> El {
        col().key("scroll").size(240.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("grid").w_full().gap(10.0)
                .virtual_grid(
                    s.heights.len(),
                    (100.0, 50.0),
                    |_: &Grid, i| Cow::Owned(format!("g{i}")),
                    |s: &Grid, i| el().size(100.0, s.heights[i]),
                )
                .virtual_grid_cols(2)
                .virtual_row_heights(|s: &Grid, i| s.heights[i]),
        )
    }
    // 10 tiles -> 5 grid rows with row maxes: [120, 80, 200, 60, 150], gaps = 4*10 = 40 -> total = 650.
    let tile_h = vec![60.0, 120.0, 80.0, 50.0, 200.0, 110.0, 40.0, 60.0, 150.0, 90.0];
    let mut rt_grid = Runtime::new(Grid { heights: tile_h }, grid_view, (240.0, 200.0), Env::default());
    rt_grid.frame(0.0);
    assert!(
        (scroll_max(&rt_grid, "scroll") - 450.0).abs() < 0.5,
        "virtual_grid with known heights: got {}, expected 450.0",
        scroll_max(&rt_grid, "scroll"),
    );
}

#[test]
fn virtual_row_heights_inside_region_reuses_when_unchanged_and_updates_when_changed() {
    struct S {
        zoom: f32,
        unrelated: u32,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().key("root").w_full().h_full().children([
            el().key("badge").h(20.0).opacity(if s.unrelated.is_multiple_of(2) { 1.0 } else { 0.8 }),
            col().key("scroll").size(400.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(
                region("rows", || {
                    REGION_BUILDS.set(REGION_BUILDS.get() + 1);
                    col().w_full().growth(GrowthSpec::default())
                        .virtual_rows(
                            30,
                            50.0,
                            |_: &S, i| Cow::Owned(format!("r{i}")),
                            |s: &S, i| {
                                BUILT_ROWS.with_borrow_mut(|b| b.push(i));
                                el().w_full().h((40.0 + (i % 3) as f32 * 30.0) * s.zoom)
                            },
                        )
                        .virtual_row_heights(|s: &S, i| (40.0 + (i % 3) as f32 * 30.0) * s.zoom)
                }),
            ),
        ])
    }

    BUILT_ROWS.with_borrow_mut(Vec::clear);
    REGION_BUILDS.set(0);
    let mut rt = Runtime::new(S { zoom: 1.0, unrelated: 0 }, view, (400.0, 220.0), Env::default());
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }
    // 10 groups of (40 + 70 + 100) = 2100.
    assert!((scroll_max(&rt, "scroll") - (2100.0 - 200.0)).abs() < 0.5);

    // Warm-up view commit after overscan settle records the region's flattened slice.
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(1.0 / 60.0);

    // Subsequent unrelated commit: region memo holds, rows are not rebuilt!
    BUILT_ROWS.with_borrow_mut(Vec::clear);
    rt.update(|s, _| s.unrelated += 1);
    rt.frame(1.0 / 60.0);
    assert!(
        BUILT_ROWS.with_borrow(|b| b.is_empty()),
        "unchanged known heights inside a memo region must keep cached rows",
    );

    // Zoom changes to 2.0: region must invalidate and rebuild rows at 2x height!
    rt.update(|s, _| s.zoom = 2.0);
    rt.frame(1.0 / 60.0);
    assert!(
        !BUILT_ROWS.with_borrow(|b| b.is_empty()),
        "changed known heights must rebuild mounted rows",
    );
    assert!(
        (scroll_max(&rt, "scroll") - (4200.0 - 200.0)).abs() < 0.5,
        "region zoom 2x extent must update immediately: got {}",
        scroll_max(&rt, "scroll"),
    );
}

#[test]
fn large_20k_virtual_rows_with_known_mixed_heights_mounts_only_window_and_jumps_exactly() {
    struct Big {
        count: usize,
        visible: Option<Range<usize>>,
    }
    const GAP: f32 = 4.0;
    const VIEWPORT_H: f32 = 500.0;
    fn height_of(i: usize) -> f32 {
        match i % 5 {
            0 => 24.0,
            1 => 48.0,
            2 => 96.0,
            3 => 36.0,
            _ => 72.0,
        }
    }
    fn view(s: &Big, _: &mut Cx<Big>) -> El {
        col().key("scroll").size(500.0, VIEWPORT_H).scroll(ScrollSpec { stick_bottom: false }).child(
            col().key("rows").w_full().gap(GAP).growth(GrowthSpec::default())
                .virtual_rows(
                    s.count,
                    50.0,
                    |_: &Big, i| Cow::Owned(format!("r{i}")),
                    |_: &Big, i| {
                        BUILT_ROWS.with_borrow_mut(|b| b.push(i));
                        el().w_full().h(height_of(i))
                    },
                )
                .virtual_row_heights(|_: &Big, i| height_of(i))
                .virtual_rows_version(0u8)
                .on_visible_rows(|s: &mut Big, r| {
                    s.visible = Some(r);
                    false
                }),
        )
    }

    BUILT_ROWS.with_borrow_mut(Vec::clear);
    let mut rt = Runtime::new(Big { count: 20_000, visible: None }, view, (500.0, VIEWPORT_H), Env::default());
    rt.frame(0.0);

    // Every group of 5 rows = (24 + 48 + 96 + 36 + 72) + 5*4 = 296.0.
    // 4,000 groups -> total = 4,000 * 296 - 4 = 1,183,996.0.
    let expected_total = 4_000.0 * 296.0 - GAP;
    let built_initial = BUILT_ROWS.with_borrow(|b| b.len());
    assert!(built_initial < 100, "20k list must mount only visible + overscan budget, built {built_initial}");
    // Settle lazy initial reconciliation via `ExactNeed::All` before asserting exact 20k scroll max.
    rt.update(|_, tx| tx.scroll_to_y("scroll", 0.0));
    rt.frame(1.0 / 60.0);
    assert!(
        (scroll_max(&rt, "scroll") - f64::from(expected_total - VIEWPORT_H)).abs() < 1.0,
        "20k list frame-1 scroll max exact: got {}, expected {}",
        scroll_max(&rt, "scroll"),
        expected_total - VIEWPORT_H,
    );

    // Jump straight to row 18,000 (never mounted) -> exact offset = 3,600 * 296 = 1,065,600.0!
    BUILT_ROWS.with_borrow_mut(Vec::clear);
    rt.update_if(|_, tx| {
        tx.scroll_key_to("r18000", 0.0);
        false
    });
    rt.frame(1.0 / 60.0);
    let expected_18k = 3_600.0 * 296.0;
    assert!(
        (scroll_offset(&rt, "scroll") - expected_18k).abs() < 1.0,
        "jump to r18000 must land at {expected_18k}, got {}",
        scroll_offset(&rt, "scroll"),
    );
    assert_eq!(rt.state.visible.as_ref().map(|r| r.start), Some(18_000));
    let built_jump = BUILT_ROWS.with_borrow(|b| b.len());
    assert!(built_jump < 100, "jump to r18000 must build only window rows, built {built_jump}");
}