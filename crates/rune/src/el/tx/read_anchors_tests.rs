//! Deterministic headless tests for [`Tx::read_anchors`] and [`Tx::read_anchors_erased`].

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::{
    App, AppSpec, CloseResponse, Cx, El, Env, GrowthSpec, QuitReason, QuitResponse, Runtime,
    ScrollAnchor, ScrollSpec, Tx, col, el, row,
};

fn scroll_y<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let core = rt.core();
    let i = core.live_named(None, key).expect("live scroll viewport");
    let id = core.tree.nodes[i].id;
    core.semantic_view().scroll_state(id).map_or(0.0, |st| st.offset)
}

fn scroll_x<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let core = rt.core();
    let i = core.live_named(None, key).expect("live scroll viewport");
    let id = core.tree.nodes[i].id;
    core.semantic_view().scroll_state(id).map_or(0.0, |st| st.x.offset)
}

#[derive(Default)]
struct ListState {
    keys: Vec<String>,
    heights: Vec<f32>,
    no_anchor_rows: Vec<usize>,
    header_h: f32,
    pad_top: f32,
    gap: f32,
    viewport_h: f32,
    list_no_anchor: bool,
    show_list: bool,
    version: u64,
    anchors: Option<Vec<ScrollAnchor>>,
    anchor_one: Option<Option<(String, f32)>>,
}

impl ListState {
    fn uniform(count: usize, row_h: f32, viewport_h: f32) -> Self {
        Self {
            keys: (0..count).map(|i| format!("row-{i}")).collect(),
            heights: vec![row_h; count],
            viewport_h,
            show_list: true,
            ..Self::default()
        }
    }
}

fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let mut scroll = col()
        .key("scroll")
        .size(200.0, s.viewport_h)
        .scroll(ScrollSpec { stick_bottom: false });
    if s.header_h > 0.0 {
        scroll = scroll.child(el().key("header").w_full().h(s.header_h));
    }
    if s.show_list {
        let mut list = col()
            .key("rows")
            .w_full()
            .pt(s.pad_top)
            .gap(s.gap)
            .growth(GrowthSpec::default())
            .virtual_rows_version(s.version);
        if s.list_no_anchor {
            list = list.no_scroll_anchor();
        }
        list = list.virtual_rows(
            s.keys.len(),
            s.heights.first().copied().unwrap_or(40.0),
            |s: &ListState, i| s.keys[i].as_str().into(),
            |s: &ListState, i| {
                let h = s.heights.get(i).copied().unwrap_or(40.0);
                let mut r = el().w_full().h(h);
                if s.no_anchor_rows.contains(&i) {
                    r = r.no_scroll_anchor();
                }
                r
            },
        );
        scroll = scroll.child(list);
    } else {
        scroll = scroll.child(el().key("empty-tab").w_full().h(s.viewport_h));
    }
    col().size(200.0, s.viewport_h).child(scroll)
}

fn read_anchors_now(rt: &mut Runtime<ListState>, key: &str, limit: usize) -> Vec<ScrollAnchor> {
    let key = key.to_owned();
    rt.state.anchors = None;
    rt.update(move |_, tx| {
        tx.read_anchors(key, limit, |s: &mut ListState, a, _| s.anchors = Some(a));
    });
    rt.state.anchors.take().expect("read_anchors callback ran synchronously")
}

#[test]
fn issue_7803_fallback_restores_next_surviving_row_when_saved_anchor_disappears() {
    // 80 pt rows in a 200 pt viewport with A at index 10 (y=800), B at 11 (y=880), C at 12 (y=960).
    let mut state = ListState::uniform(26, 80.0, 200.0);
    state.keys[10] = "A".into();
    state.keys[11] = "B".into();
    state.keys[12] = "C".into();
    let mut rt = Runtime::new(state, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Scroll to 820 -> A at -20, B at +60, C at +140 (row-13 starts at 220 >= 200).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 820.0));
    rt.frame(0.0);

    let saved = read_anchors_now(&mut rt, "rows", 8);
    assert_eq!(
        saved,
        vec![
            ScrollAnchor::from_viewport_offset("A", -20.0),
            ScrollAnchor::from_viewport_offset("B", 60.0),
            ScrollAnchor::from_viewport_offset("C", 140.0),
        ],
    );

    // 1. Delete A while scrolled away, then restore first surviving anchor (B at +60.0).
    rt.update(|s, tx| {
        s.keys.remove(10);
        s.heights.remove(10);
        s.version += 1;
        tx.instant();
        tx.scroll_to_instant("scroll", 0.0, 0.0);
    });
    rt.frame(0.0);
    let fallback_b = saved.iter().find(|a| rt.state.keys.iter().any(|k| k == &a.key)).cloned().unwrap();
    assert_eq!(fallback_b.key(), "B");
    rt.update(move |_, tx| tx.scroll_to_anchor(fallback_b));
    rt.frame(0.0);
    let (b_rect, _) = rt.presented("B").expect("B mounted after restore");
    assert!((b_rect[1] - 60.0).abs() < 1e-3, "expected B at +60.0, got {}", b_rect[1]);
    assert!((scroll_y(&rt, "scroll") - 740.0).abs() < 1e-3);

    // 2. Delete B as well (both A and B gone), then restore next surviving anchor (C at +140.0).
    rt.update(|s, tx| {
        s.keys.remove(10);
        s.heights.remove(10);
        s.version += 1;
        tx.instant();
        tx.scroll_to_instant("scroll", 0.0, 0.0);
    });
    rt.frame(0.0);
    let fallback_c = saved.iter().find(|a| rt.state.keys.iter().any(|k| k == &a.key)).cloned().unwrap();
    assert_eq!(fallback_c.key(), "C");
    rt.update(move |_, tx| tx.scroll_to_anchor(fallback_c));
    rt.frame(0.0);
    let (c_rect, _) = rt.presented("C").expect("C mounted after restore");
    assert!((c_rect[1] - 140.0).abs() < 1e-3, "expected C at +140.0, got {}", c_rect[1]);
    assert!((scroll_y(&rt, "scroll") - 660.0).abs() < 1e-3);
}

#[test]
fn variable_heights_dividers_slashes_limits_and_empty_cases() {
    let mut state = ListState::uniform(20, 40.0, 200.0);
    state.heights[0] = 30.0;
    state.heights[1] = 50.0;
    state.heights[2] = 20.0;
    state.heights[3] = 80.0;
    state.pad_top = 12.0;
    state.gap = 8.0;
    state.header_h = 24.0;
    state.no_anchor_rows = vec![1];
    state.keys[2] = "src/main.rs".into();
    // Starts (top=24, pad_top=12, gap=8):
    //   row-0: [36, 66], row-1: [74, 124] (no_anchor), src/main.rs: [132, 152],
    //   row-3: [160, 240], row-4: [248, 288], row-5: [296, 336].
    let mut rt = Runtime::new(state, list_view, (200.0, 200.0), Env::new(true, 1.0));
    assert!(read_anchors_now(&mut rt, "rows", 4).is_empty(), "empty before first frame");
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 50.0));
    rt.frame(0.0);

    // limit bounds: 0, 1 (matches read_anchor), < visible (2), usize::MAX (no OOM).
    assert!(read_anchors_now(&mut rt, "rows", 0).is_empty());
    let one = read_anchors_now(&mut rt, "rows", 1);
    rt.update(|_, tx| tx.read_anchor("rows", |s: &mut ListState, a, _| s.anchor_one = Some(a)));
    let single = rt.state.anchor_one.take().unwrap().unwrap();
    assert_eq!(one, vec![ScrollAnchor::from_viewport_offset("row-0", -14.0)]);
    assert_eq!(one[0].key(), single.0);
    assert!((one[0].viewport_relative_start() as f32 - single.1).abs() < 1e-6);

    assert_eq!(
        read_anchors_now(&mut rt, "rows", 2),
        vec![
            ScrollAnchor::from_viewport_offset("row-0", -14.0),
            ScrollAnchor::from_viewport_offset("src/main.rs", 82.0),
        ],
    );
    assert_eq!(
        read_anchors_now(&mut rt, "rows", usize::MAX),
        vec![
            ScrollAnchor::from_viewport_offset("row-0", -14.0),
            ScrollAnchor::from_viewport_offset("src/main.rs", 82.0),
            ScrollAnchor::from_viewport_offset("row-3", 110.0),
            ScrollAnchor::from_viewport_offset("row-4", 198.0),
        ],
    );

    // Empty / missing / non-virtual / no_scroll_anchor / offscreen / exiting parity with read_anchor.
    assert!(read_anchors_now(&mut rt, "", 4).is_empty());
    assert!(read_anchors_now(&mut rt, "missing", 4).is_empty());
    assert!(read_anchors_now(&mut rt, "scroll", 4).is_empty());

    rt.update(|s, _| s.list_no_anchor = true);
    rt.frame(0.0);
    assert!(read_anchors_now(&mut rt, "rows", 4).is_empty());

    rt.update(|s, tx| {
        s.list_no_anchor = false;
        s.header_h = 260.0;
        tx.scroll_to_instant("scroll", 0.0, 0.0);
    });
    rt.frame(0.0);
    assert!(read_anchors_now(&mut rt, "rows", 4).is_empty(), "list wholly below viewport");

    rt.update(|s, _| {
        s.header_h = 0.0;
        s.show_list = false;
    });
    rt.frame(0.0);
    assert!(read_anchors_now(&mut rt, "rows", 4).is_empty(), "exiting list returns empty");
}

#[test]
fn wide_f64_rebased_list_preserves_quarter_point_precision() {
    const TOTAL_ROWS: usize = 200_050;
    const ROW_H: f32 = 100.0;

    #[derive(Default)]
    struct WideState {
        deleted_200k: bool,
        version: u64,
        anchors: Vec<ScrollAnchor>,
    }

    fn wide_view(s: &WideState, _: &mut Cx<WideState>) -> El {
        let len = if s.deleted_200k { TOTAL_ROWS - 1 } else { TOTAL_ROWS };
        col().key("scroll").size(240.0, 250.0).scroll(ScrollSpec { stick_bottom: false }).child(
            col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .instant_changes()
                .virtual_rows_version(s.version)
                .virtual_rows(
                    len,
                    ROW_H,
                    |s: &WideState, i| {
                        let id = if s.deleted_200k && i >= 200_000 { i + 1 } else { i };
                        format!("r{id}").into()
                    },
                    |_: &WideState, _| el().w_full().h(ROW_H),
                ),
        )
    }

    let mut rt = Runtime::new(WideState::default(), wide_view, (240.0, 250.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let target_y = 200_000.0 * f64::from(ROW_H) + 18.25; // 20,000,018.25 > 2^24
    rt.update(move |_, tx| tx.scroll_to_instant_f64("scroll", 0.0, target_y));
    rt.frame(0.0);
    assert!(rt.core().commit.virtuals["scroll/rows"].is_rebased(), "expected rebased window");

    rt.update(|_, tx| tx.read_anchors("rows", 4, |s: &mut WideState, a, _| s.anchors = a));
    assert_eq!(
        rt.state.anchors,
        vec![
            ScrollAnchor::from_viewport_offset("r200000", -18.25),
            ScrollAnchor::from_viewport_offset("r200001", 81.75),
            ScrollAnchor::from_viewport_offset("r200002", 181.75),
        ],
    );

    // Jump away so r200001 unmounts, delete r200000, and restore r200001 with 0.25 pt accuracy.
    let fallback = rt.state.anchors[1].clone();
    rt.update(|s, tx| {
        s.deleted_200k = true;
        s.version += 1;
        tx.instant();
        tx.scroll_to_instant_f64("scroll", 0.0, 0.0);
    });
    rt.frame(0.0);
    rt.update(move |_, tx| tx.scroll_to_anchor(fallback));
    rt.frame(0.0);
    let (_, got_y) = rt.scroll_offset_f64("scroll").expect("scroll offset");
    let expected_y = 200_000.0 * f64::from(ROW_H) - 81.75; // 19,999,918.25
    assert!((got_y - expected_y).abs() < 1e-6, "expected {expected_y}, got {got_y}");
}

#[test]
fn virtual_grid_emits_row_items_and_restores_unmounted_fallback() {
    struct GridState {
        keys: Vec<String>,
        version: u64,
        anchors: Vec<ScrollAnchor>,
    }

    fn grid_view(s: &GridState, _: &mut Cx<GridState>) -> El {
        col().size(120.0, 100.0).child(
            col().key("gscroll").size(120.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col()
                    .key("grid")
                    .w_full()
                    .virtual_rows_version(s.version)
                    .virtual_grid_cols(2)
                    .virtual_grid(
                        s.keys.len(),
                        (60.0, 40.0),
                        |s: &GridState, i| s.keys[i].as_str().into(),
                        |s: &GridState, i| {
                            let mut t = el().size(60.0, 40.0);
                            if s.keys[i] == "tile-2" {
                                t = t.no_scroll_anchor();
                            }
                            t
                        },
                    ),
            ),
        )
    }

    let state = GridState { keys: (0..80).map(|i| format!("tile-{i}")).collect(), version: 0, anchors: Vec::new() };
    let mut rt = Runtime::new(state, grid_view, (120.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Row 1 [40, 80]: tile-2 (no_anchor skipped), tile-3 (-12); Row 2 [80, 120]: tile-4, tile-5 (+28); Row 3: tile-6 (+68).
    rt.update(|_, tx| tx.scroll_to_instant("gscroll", 0.0, 52.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.read_anchors("grid", 4, |s: &mut GridState, a, _| s.anchors = a));
    assert_eq!(
        rt.state.anchors,
        vec![
            ScrollAnchor::from_viewport_offset("tile-3", -12.0),
            ScrollAnchor::from_viewport_offset("tile-4", 28.0),
            ScrollAnchor::from_viewport_offset("tile-5", 28.0),
            ScrollAnchor::from_viewport_offset("tile-6", 68.0),
        ],
    );

    // Scroll to row 30 (tile-60, tile-61 at y=1200) -> capture, jump to 0 so row 30/31 unmount,
    // delete tile-60 & tile-61, and restore unmounted tile-62 at exact +28.0 (row 30 -> y=1172).
    rt.update(|_, tx| tx.scroll_to_instant("gscroll", 0.0, 1212.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.read_anchors("grid", 4, |s: &mut GridState, a, _| s.anchors = a));
    let fallback_tile = rt.state.anchors[2].clone();
    assert_eq!(fallback_tile, ScrollAnchor::from_viewport_offset("tile-62", 28.0));

    rt.update(|s, tx| {
        s.keys.drain(60..62);
        s.version += 1;
        tx.instant();
        tx.scroll_to_instant("gscroll", 0.0, 0.0);
    });
    rt.frame(0.0);
    assert!(rt.presented("tile-62").is_none(), "tile-62 must be unmounted before restore");
    rt.update(move |_, tx| tx.scroll_to_anchor(fallback_tile));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "gscroll") - 1172.0).abs() < 1e-3, "got {}", scroll_y(&rt, "gscroll"));
    let (tile_rect, _) = rt.presented("tile-62").expect("tile-62 mounted after unmounted jump");
    assert!((tile_rect[1] - 28.0).abs() < 1e-3, "expected tile-62 at +28.0, got {}", tile_rect[1]);
}

#[test]
fn skips_zero_extent_rows_so_invisible_rows_do_not_consume_limit() {
    let mut state = ListState::uniform(12, 60.0, 200.0);
    // Interleave zero-height rows at indices 1, 2, and 4 among visible 60 pt rows:
    //   row-0: [0, 60], row-1/row-2: [60, 60] (0 pt), row-3: [60, 120],
    //   row-4: [120, 120] (0 pt), row-5: [120, 180], row-6: [180, 240].
    state.heights[1] = 0.0;
    state.heights[2] = 0.0;
    state.heights[4] = 0.0;
    let mut rt = Runtime::new(state, list_view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 20.0));
    rt.frame(0.0);

    // limit = 3 must return the 3 genuinely visible rows, never consuming slots on 0-height rows.
    assert_eq!(
        read_anchors_now(&mut rt, "rows", 3),
        vec![
            ScrollAnchor::from_viewport_offset("row-0", -20.0),
            ScrollAnchor::from_viewport_offset("row-3", 40.0),
            ScrollAnchor::from_viewport_offset("row-5", 100.0),
        ],
    );
    // Leading 0-height rows at the viewport start (scroll = 60) are skipped too (matching read_anchor).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 60.0));
    rt.frame(0.0);
    assert_eq!(
        read_anchors_now(&mut rt, "rows", 3),
        vec![
            ScrollAnchor::from_viewport_offset("row-3", 0.0),
            ScrollAnchor::from_viewport_offset("row-5", 60.0),
            ScrollAnchor::from_viewport_offset("row-6", 120.0),
        ],
    );
}

#[test]
fn horizontal_virtual_cols_returns_ordered_visible_column_anchors_and_restores_fallback() {
    struct Horiz {
        keys: Vec<String>,
        version: u64,
        anchors: Vec<ScrollAnchor>,
    }
    fn horiz_view(s: &Horiz, _: &mut Cx<Horiz>) -> El {
        col().size(160.0, 80.0).child(
            row().key("hscroll").size(160.0, 80.0).scroll_x()
                .child(el().w(20.0).h_full())
                .child(
                    row()
                        .key("cols")
                        .h_full()
                        .pl(10.0)
                        .gap(5.0)
                        .virtual_rows_version(s.version)
                        .virtual_cols(
                            s.keys.len(),
                            50.0,
                            |s: &Horiz, i| s.keys[i].as_str().into(),
                            |s: &Horiz, i| {
                                let mut c = el().size(50.0, 80.0);
                                if s.keys[i] == "col-2" {
                                    c = c.no_scroll_anchor();
                                }
                                c
                            },
                        ),
                ),
        )
    }
    // col starts (top=20, pad_left=10, width=50, gap=5):
    //   col-1: [85, 135], col-2: [140, 190] (no_anchor), col-3: [195, 245], col-4: [250, 300].
    let init = Horiz { keys: (0..40).map(|i| format!("col-{i}")).collect(), version: 0, anchors: Vec::new() };
    let mut hrt = Runtime::new(init, horiz_view, (160.0, 80.0), Env::new(true, 1.0));
    hrt.frame(0.0);
    hrt.update(|_, tx| tx.scroll_to_x("hscroll", 100.0));
    hrt.frame(0.0);
    assert!((scroll_x(&hrt, "hscroll") - 100.0).abs() < 1e-3);
    hrt.update(|_, tx| tx.read_anchors("cols", 4, |s: &mut Horiz, a, _| s.anchors = a));
    assert_eq!(
        hrt.state.anchors,
        vec![
            ScrollAnchor::from_viewport_offset("col-1", -15.0),
            ScrollAnchor::from_viewport_offset("col-3", 95.0),
            ScrollAnchor::from_viewport_offset("col-4", 150.0),
        ],
    );

    // Capture far right (col-10 at x=580 -> -20, col-11 at x=635 -> +35), jump back to 0 so
    // col-11 unmounts, delete col-10, and restore col-11 via tx.scroll_to_anchor.
    hrt.update(|_, tx| tx.scroll_to_x("hscroll", 600.0));
    hrt.frame(0.0);
    hrt.update(|_, tx| tx.read_anchors("cols", 4, |s: &mut Horiz, a, _| s.anchors = a));
    assert_eq!(hrt.state.anchors[0], ScrollAnchor::from_viewport_offset("col-10", -20.0));
    let fallback_col = hrt.state.anchors[1].clone();
    assert_eq!(fallback_col, ScrollAnchor::from_viewport_offset("col-11", 35.0));

    hrt.update(|s, tx| {
        s.keys.remove(10);
        s.version += 1;
        tx.instant();
        tx.scroll_to_x("hscroll", 0.0);
    });
    hrt.frame(0.0);
    assert!(hrt.presented("col-11").is_none(), "col-11 must be unmounted before restore");
    hrt.update(move |_, tx| tx.scroll_to_anchor(fallback_col));
    hrt.frame(0.0);
    // col-11 shifted to index 10 (x = 30 + 10 * 55 = 580) -> scroll_x = 580 - 35 = 545.
    assert!((scroll_x(&hrt, "hscroll") - 545.0).abs() < 1e-3, "got {}", scroll_x(&hrt, "hscroll"));
    let (col_rect, _) = hrt.presented("col-11").expect("col-11 mounted after horizontal restore");
    assert!((col_rect[0] - 35.0).abs() < 1e-3, "expected col-11 at x=+35.0, got {}", col_rect[0]);
}

#[test]
fn scoped_multi_pane_and_read_anchors_erased() {
    #[derive(Default)]
    struct DualState {
        a: Vec<ScrollAnchor>,
        b: Vec<ScrollAnchor>,
        erased_b: Vec<ScrollAnchor>,
    }
    struct OtherState;

    fn dual_view(_: &DualState, _: &mut Cx<DualState>) -> El {
        let pane = |pane_key: &'static str, scroll_key: Option<&'static str>| {
            let mut scroll = col().size(100.0, 100.0).scroll(ScrollSpec { stick_bottom: false });
            if let Some(sk) = scroll_key {
                scroll = scroll.key(sk);
            }
            col().key(pane_key).size(100.0, 100.0).child(
                col().size(100.0, 100.0).child(
                    scroll.child(
                        col().key("list").w_full().growth(GrowthSpec::default()).virtual_rows(
                            30,
                            40.0,
                            |_: &DualState, i| format!("r-{i}").into(),
                            |_: &DualState, _| el().w_full().h(40.0),
                        ),
                    ),
                ),
            )
        };
        row().size(200.0, 100.0)
            .child(pane("pane-a", None))
            .child(pane("pane-b", Some("scroll-b")))
    }

    let mut rt = Runtime::new(DualState::default(), dual_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_instant("pane-a/list", 0.0, 50.0);
        tx.scroll_to_instant("scroll-b", 0.0, 175.0);
    });
    rt.frame(0.0);

    let wrong_generic_called = Rc::new(Cell::new(false));
    let wrong_flag = wrong_generic_called.clone();
    let wrong_erased_skipped = Rc::new(Cell::new(false));
    let wrong_erased_flag = wrong_erased_skipped.clone();
    rt.update(move |_, tx| {
        tx.read_anchors("pane-a/list", 2, |s: &mut DualState, a, _| s.a = a);
        tx.read_anchors("pane-b/scroll-b/list", 2, |s: &mut DualState, a, _| s.b = a);
        tx.read_anchors("pane-b/scroll-b/list", 2, move |_: &mut OtherState, _, _| wrong_flag.set(true));
        tx.read_anchors_erased("pane-b/scroll-b/list", 2, move |st, _, _| {
            wrong_erased_flag.set(st.cast::<OtherState>().is_none());
        });
        tx.read_anchors_erased("scroll-b/list", 2, |st, a, _| {
            st.downcast::<DualState>().erased_b = a;
        });
    });

    assert_eq!(
        rt.state.a,
        vec![
            ScrollAnchor::from_viewport_offset("r-1", -10.0),
            ScrollAnchor::from_viewport_offset("r-2", 30.0),
        ],
    );
    let want_b = vec![
        ScrollAnchor::from_viewport_offset("r-4", -15.0),
        ScrollAnchor::from_viewport_offset("r-5", 25.0),
    ];
    assert_eq!(rt.state.b, want_b);
    assert_eq!(rt.state.erased_b, want_b);
    assert!(wrong_erased_skipped.get());
    assert!(!wrong_generic_called.get());

    // Scoped multi-pane restoration: both panes share identical row keys ("r-0".."r-29").
    // Scroll pane B far down (r-24 @ -15, r-25 @ +25), reset pane B to 0 so r-25 unmounts,
    // qualify pane B's fallback anchor with "pane-b/scroll-b/list/{key}", and restore only pane B.
    rt.update(|_, tx| tx.scroll_to_instant("scroll-b", 0.0, 975.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.read_anchors("pane-b/scroll-b/list", 2, |s: &mut DualState, a, _| s.b = a));
    let pane_b_fallback = rt.state.b[1].clone();
    assert_eq!(pane_b_fallback, ScrollAnchor::from_viewport_offset("r-25", 25.0));

    rt.update(|_, tx| tx.scroll_to_instant("scroll-b", 0.0, 0.0));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "scroll-b") - 0.0).abs() < 1e-3);
    let qualified = ScrollAnchor::new(
        format!("pane-b/scroll-b/list/{}", pane_b_fallback.key()),
        pane_b_fallback.local_offset(),
    );
    rt.update(move |_, tx| tx.scroll_to_anchor(qualified));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "scroll-b") - 975.0).abs() < 1e-3, "got {}", scroll_y(&rt, "scroll-b"));

    // Sibling pane A must stay untouched at y = 50.0.
    rt.update(|_, tx| tx.read_anchors("pane-a/list", 2, |s: &mut DualState, a, _| s.a = a));
    assert_eq!(
        rt.state.a,
        vec![
            ScrollAnchor::from_viewport_offset("r-1", -10.0),
            ScrollAnchor::from_viewport_offset("r-2", 30.0),
        ],
    );
}

#[test]
fn live_only_zero_rebuild_pre_commit_unmount_and_app_lifecycle() {
    // 1. tx.live_only() inside read_anchors skips view rebuilds across frames.
    #[derive(Default)]
    struct LiveState {
        views: Cell<u32>,
        reads: u32,
        last: Vec<ScrollAnchor>,
    }
    fn live_view(s: &LiveState, _: &mut Cx<LiveState>) -> El {
        s.views.set(s.views.get() + 1);
        col().size(200.0, 100.0).child(
            col().key("scroll").size(200.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("rows").w_full().growth(GrowthSpec::default()).virtual_rows(
                    30,
                    40.0,
                    |_: &LiveState, i| format!("row-{i}").into(),
                    |_: &LiveState, _| el().w_full().h(40.0),
                ),
            ),
        )
    }
    fn poll(_: &mut LiveState, _: f64, tx: &mut Tx) -> bool {
        tx.read_anchors("rows", 2, |s: &mut LiveState, a, tx| {
            s.reads += 1;
            s.last = a;
            tx.live_only();
        });
        false
    }

    let mut lrt = Runtime::new(LiveState::default(), live_view, (200.0, 100.0), Env::new(true, 1.0));
    lrt.frame(0.0);
    lrt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 50.0));
    lrt.frame(0.0);
    lrt.poll = Some(poll);
    let v0 = lrt.state.views.get();
    for _ in 0..5 {
        lrt.frame(1.0 / 60.0);
    }
    assert_eq!(lrt.state.reads, 5);
    assert_eq!(lrt.state.views.get(), v0, "live_only read_anchors must not rebuild view");
    assert!(!lrt.core().commit.dirty);
    assert_eq!(
        lrt.state.last,
        vec![
            ScrollAnchor::from_viewport_offset("row-1", -10.0),
            ScrollAnchor::from_viewport_offset("row-2", 30.0),
        ],
    );

    // 2. Pre-commit unmount: read_anchors captures outgoing list before tab switch unmounts it.
    let mut rt = Runtime::new(ListState::uniform(40, 40.0, 100.0), list_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 415.0));
    rt.frame(0.0);
    let captured: Rc<RefCell<Vec<ScrollAnchor>>> = Rc::new(RefCell::new(Vec::new()));
    let cap_clone = captured.clone();
    rt.update(move |s, tx| {
        s.show_list = false;
        tx.instant();
        tx.read_anchors("rows", 2, move |_: &mut ListState, a, _| *cap_clone.borrow_mut() = a);
    });
    rt.frame(0.0);
    assert!(rt.find("rows").is_none());
    assert_eq!(
        *captured.borrow(),
        vec![
            ScrollAnchor::from_viewport_offset("row-10", -15.0),
            ScrollAnchor::from_viewport_offset("row-11", 25.0),
        ],
    );

    // 3. App::on_close and App::on_quit run read_anchors synchronously.
    #[derive(Default)]
    struct PersistState {
        on_close: Vec<ScrollAnchor>,
        on_quit: Vec<ScrollAnchor>,
    }
    fn persist_view(_: &PersistState, _: &mut Cx<PersistState>) -> El {
        col().size(200.0, 100.0).child(
            col().key("scroll").size(200.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("feed").w_full().growth(GrowthSpec::default()).virtual_rows(
                    50,
                    30.0,
                    |_: &PersistState, i| format!("msg-{i}").into(),
                    |_: &PersistState, _| el().w_full().h(30.0),
                ),
            ),
        )
    }

    let close_app = App::new(AppSpec::new("Close", (200.0, 100.0), PersistState::default, persist_view))
        .on_close(|_, tx| {
            tx.read_anchors("feed", 2, |s: &mut PersistState, a, _| s.on_close = a);
        });
    let mut rt_close = close_app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt_close.frame(0.0);
    rt_close.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 100.0));
    rt_close.frame(0.0);
    assert_eq!(rt_close.request_close(), CloseResponse::Close);
    assert_eq!(
        rt_close.state.on_close,
        vec![
            ScrollAnchor::from_viewport_offset("msg-3", -10.0),
            ScrollAnchor::from_viewport_offset("msg-4", 20.0),
        ],
    );

    let quit_app = App::new(AppSpec::new("Quit", (200.0, 100.0), PersistState::default, persist_view))
        .on_quit(|_, tx| {
            tx.read_anchors("feed", 2, |s: &mut PersistState, a, _| s.on_quit = a);
        })
        .on_close(|_, tx| {
            tx.read_anchors("feed", 2, |s: &mut PersistState, a, _| s.on_close = a);
        });
    let mut rt_quit = quit_app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt_quit.frame(0.0);
    rt_quit.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 225.0));
    rt_quit.frame(0.0);
    assert_eq!(rt_quit.request_quit(QuitReason::Unknown), QuitResponse::Quit);
    let want_quit = vec![
        ScrollAnchor::from_viewport_offset("msg-7", -15.0),
        ScrollAnchor::from_viewport_offset("msg-8", 15.0),
    ];
    assert_eq!(rt_quit.state.on_quit, want_quit);
    assert_eq!(rt_quit.state.on_close, want_quit);
}

#[test]
fn nested_horizontal_scroller_keeps_scroll_key_to_vertical_and_virtual_cols_anchor_horizontal() {
    #[derive(Default)]
    struct NestedState {
        anchors: Vec<ScrollAnchor>,
    }

    fn nested_view(_: &NestedState, _: &mut Cx<NestedState>) -> El {
        col().size(160.0, 120.0).child(
            col().key("vscroll").size(160.0, 120.0).scroll(ScrollSpec { stick_bottom: false })
                .child(el().w_full().h(180.0))
                .child(
                    row().key("hscroll").size(160.0, 60.0).scroll_x()
                        .child(el().key("plain-card").size(80.0, 60.0))
                        .child(
                            row().key("nested-cols").h_full().virtual_cols(
                                40,
                                50.0,
                                |_: &NestedState, i| format!("ncol-{i}").into(),
                                |_: &NestedState, _| el().size(50.0, 60.0),
                            ),
                        ),
                )
                .child(el().w_full().h(300.0)),
        )
    }

    let mut rt = Runtime::new(NestedState::default(), nested_view, (160.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_x("hscroll", 40.0));
    rt.frame(0.0);
    assert!((scroll_x(&rt, "hscroll") - 40.0).abs() < 1e-3);

    // 1. Tx::scroll_key_to on a child inside the nested horizontal-only scroller MUST skip the
    //    horizontal scroller and scroll the outer vertical viewport (y = 180 - 20 = 160).
    rt.update(|_, tx| tx.scroll_key_to("plain-card", 20.0));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "vscroll") - 160.0).abs() < 1e-3, "got vscroll={}", scroll_y(&rt, "vscroll"));
    assert!((scroll_x(&rt, "hscroll") - 40.0).abs() < 1e-3, "scroll_key_to must not move hscroll");

    // 2. Even on a mounted virtual_cols child ("ncol-2"), Tx::scroll_key_to stays vertical (y = 150).
    rt.update(|_, tx| tx.scroll_key_to("ncol-2", 30.0));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "vscroll") - 150.0).abs() < 1e-3, "got vscroll={}", scroll_y(&rt, "vscroll"));
    assert!((scroll_x(&rt, "hscroll") - 40.0).abs() < 1e-3, "scroll_key_to must not move hscroll");

    // 3. Tx::scroll_to_anchor on the nested virtual_cols restores horizontally (even when unmounted)
    //    without disturbing the outer vertical viewport.
    //    ncol starts at 80 + 50*i -> at x=1500: ncol-28 (1480) -> -20.0, ncol-29 (1530) -> +30.0.
    rt.update(|_, tx| tx.scroll_to_x("hscroll", 1500.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.read_anchors("nested-cols", 2, |s: &mut NestedState, a, _| s.anchors = a));
    assert_eq!(
        rt.state.anchors,
        vec![
            ScrollAnchor::from_viewport_offset("ncol-28", -20.0),
            ScrollAnchor::from_viewport_offset("ncol-29", 30.0),
        ],
    );
    let fallback = rt.state.anchors[1].clone();
    rt.update(|_, tx| tx.scroll_to_x("hscroll", 0.0));
    rt.frame(0.0);
    assert!(rt.presented("ncol-29").is_none(), "ncol-29 unmounted before restore");
    rt.update(move |_, tx| tx.scroll_to_anchor(fallback));
    rt.frame(0.0);
    assert!((scroll_x(&rt, "hscroll") - 1500.0).abs() < 1e-3, "got hscroll={}", scroll_x(&rt, "hscroll"));
    assert!((scroll_y(&rt, "vscroll") - 150.0).abs() < 1e-3, "scroll_to_anchor must not move vscroll");
    let (ncol_rect, _) = rt.presented("ncol-29").expect("ncol-29 mounted after restore");
    assert!((ncol_rect[0] - 30.0).abs() < 1e-3, "expected ncol-29 at x=+30.0, got {}", ncol_rect[0]);
}
