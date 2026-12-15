//! Deterministic headless tests for [`Tx::read_anchor`], [`Tx::read_anchor_erased`],
//! [`Tx::read_scroll_offset`], [`Tx::read_scroll_offset_erased`], and [`auto_grow`] scroll lifting.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::{
    App, AppSpec, CloseResponse, Color, Cx, Direction, El, Env, GesturePhase, GrowthSpec,
    QuitReason, QuitResponse, Runtime, ScrollPos, ScrollSource, ScrollSpec, TextEdit, TextStyle,
    Transition, Tx, WheelEvent, auto_grow, col, el, row, text_input,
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
    count: usize,
    heights: Vec<f32>,
    no_anchor_rows: Vec<usize>,
    keys: Vec<String>,
    header_h: f32,
    footer_h: f32,
    pad_top: f32,
    gap: f32,
    list_no_anchor: bool,
    scroll_no_anchor: bool,
    stick_bottom: bool,
    show_list: bool,
    density: f32,
    anchor: Option<Option<(String, f32)>>,
}

impl ListState {
    fn uniform(count: usize, row_h: f32) -> Self {
        Self {
            count,
            heights: vec![row_h; count],
            keys: (0..count).map(|i| format!("row-{i}")).collect(),
            show_list: true,
            density: 1.0,
            ..Self::default()
        }
    }
}

fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
    let mut scroll = col()
        .key("scroll")
        .size(200.0, 100.0)
        .scroll(ScrollSpec { stick_bottom: s.stick_bottom });
    if s.scroll_no_anchor {
        scroll = scroll.no_scroll_anchor();
    }
    if s.header_h > 0.0 {
        scroll = scroll.child(el().key("header").w_full().h(s.header_h));
    }
    if s.show_list {
        let mut list = col().key("rows").w_full().pt(s.pad_top).gap(s.gap).growth(GrowthSpec::default());
        if s.list_no_anchor {
            list = list.no_scroll_anchor();
        }
        list = list.virtual_rows(
            s.count,
            40.0 * s.density,
            |s: &ListState, i| s.keys[i].as_str().into(),
            |s: &ListState, i| {
                let h = s.heights.get(i).copied().unwrap_or(40.0) * s.density;
                let mut r = el().w_full().h(h);
                if s.no_anchor_rows.contains(&i) {
                    r = r.no_scroll_anchor();
                }
                r
            },
        );
        scroll = scroll.child(list);
    } else {
        scroll = scroll.child(el().key("empty-tab").w_full().h(100.0));
    }
    col().size(200.0, 100.0).child(
        if s.footer_h > 0.0 {
            scroll.child(el().key("footer").w_full().h(s.footer_h))
        } else {
            scroll
        },
    )
}

fn read_anchor_now(rt: &mut Runtime<ListState>, key: &str) -> Option<(String, f32)> {
    let key = key.to_owned();
    rt.state.anchor = None;
    rt.update(move |_, tx| {
        tx.read_anchor(key, |s: &mut ListState, a, _| s.anchor = Some(a));
    });
    rt.state.anchor.take().expect("read_anchor callback ran synchronously")
}

#[test]
fn size_guards_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<Tx>() <= 400);
}

#[test]
fn read_anchor_exact_offsets_and_round_trip_with_scroll_key_to() {
    let mut state = ListState::uniform(200, 40.0);
    // Variable heights across the first rows to check measured prefix sums + pad + gap + header.
    state.heights[0] = 30.0;
    state.heights[1] = 50.0;
    state.heights[2] = 20.0;
    state.heights[3] = 80.0;
    state.pad_top = 12.0;
    state.gap = 8.0;
    state.header_h = 24.0;
    // Row starts in scroll-content coordinates (top = 24, pad_top = 12, gap = 8):
    //   row-0: [36, 66]
    //   row-1: [74, 124]
    //   row-2: [132, 152]
    //   row-3: [160, 240]
    let mut rt = Runtime::new(state, list_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // At scroll = 0: header + pad_top put row-0 at +36.0 relative to viewport top.
    assert_eq!(read_anchor_now(&mut rt, "rows"), Some(("row-0".into(), 36.0)));

    // Partially scrolled past header, row-0 still below viewport top (+16.0).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 20.0));
    rt.frame(0.0);
    let a_header = read_anchor_now(&mut rt, "rows").unwrap();
    assert_eq!(a_header, ("row-0".into(), 16.0));

    // Partially scrolled off top of row-1 (scroll = 89 -> row-1 starts at 74 -> offset = -15).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 89.0));
    rt.frame(0.0);
    let a_neg = read_anchor_now(&mut rt, "rows").unwrap();
    assert_eq!(a_neg, ("row-1".into(), -15.0));

    // Scroll inside the inter-row gap between row-1 (ends 124) and row-2 (starts 132).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 127.0));
    rt.frame(0.0);
    let a_gap = read_anchor_now(&mut rt, "rows").unwrap();
    assert_eq!(a_gap, ("row-2".into(), 5.0));

    // Boundary: row-1 bottom flush with viewport top (scroll = 124) advances to row-2 (+8).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 124.0));
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), Some(("row-2".into(), 8.0)));

    // Far down the list (row-120 partially off top), jump back to 0 so row-120 unmounts,
    // then round-trip back via Tx::scroll_key_to(key, offset)!
    rt.update(|_, tx| tx.scroll_key_to("row-120", -17.5));
    rt.frame(0.0);
    let expected_y = scroll_y(&rt, "scroll");
    let far_anchor = read_anchor_now(&mut rt, "rows").unwrap();
    assert_eq!(far_anchor.0, "row-120");
    assert!((far_anchor.1 - (-17.5)).abs() < 1e-3, "got {far_anchor:?}");

    // Jump away to top so row-120 is unmounted, then restore every captured anchor.
    for (target_y, (key, at)) in [
        (20.0, a_header),
        (89.0, a_neg),
        (127.0, a_gap),
        (expected_y, far_anchor),
    ] {
        rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 0.0));
        rt.frame(0.0);
        let k = key.clone();
        rt.update(move |_, tx| tx.scroll_key_to(k, at));
        rt.frame(0.0);
        let got_y = scroll_y(&rt, "scroll");
        assert!(
            (got_y - target_y).abs() < 1e-3,
            "round-trip ({key:?}, {at}) landed at {got_y}, expected {target_y}",
        );
    }
}

#[test]
fn raw_row_key_returned_verbatim_including_slashes() {
    let mut state = ListState::uniform(10, 40.0);
    state.keys[2] = "src/main.rs".into();
    let mut rt = Runtime::new(state, list_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 92.0));
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), Some(("src/main.rs".into(), -12.0)));
}

#[test]
fn skips_no_scroll_anchor_rows_for_indexed_and_eager_virtualize() {
    // Indexed virtual_rows: row-0 and row-1 are date dividers / markers.
    let mut state = ListState::uniform(80, 40.0);
    state.no_anchor_rows = vec![0, 1, 40, 41];
    let mut rt = Runtime::new(state, list_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // At scroll = 10: row-0 [-10, 30] and row-1 [30, 70] are skipped -> row-2 at +70.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 10.0));
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), Some(("row-2".into(), 70.0)));

    // Scroll far down (virtual remount without view rebuild): row-40 and row-41 skipped -> row-42.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 40.0 * 40.0 + 15.0));
    rt.frame(0.0);
    let anchor = read_anchor_now(&mut rt, "rows").unwrap();
    assert_eq!(anchor, ("row-42".into(), 65.0));
    // Round-trip via scroll_key_to preserves the exact offset past the skipped dividers.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 0.0));
    rt.frame(0.0);
    rt.update(move |_, tx| tx.scroll_key_to(anchor.0, anchor.1));
    rt.frame(0.0);
    assert!((scroll_y(&rt, "scroll") - (40.0 * 40.0 + 15.0)).abs() < 1e-3);

    // Eager El::virtualize also skips no_scroll_anchor rows.
    #[derive(Default)]
    struct Eager {
        anchor: Option<(String, f32)>,
    }
    fn eager_view(_: &Eager, _: &mut Cx<Eager>) -> El {
        let items = (0..12).map(|i| {
            let mut r = el().key(format!("item-{i}")).w_full().h(30.0);
            if i == 1 {
                r = r.no_scroll_anchor();
            }
            r
        });
        col().size(120.0, 90.0).child(
            col().key("sc").size(120.0, 90.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("eager").w_full().growth(GrowthSpec::default()).virtualize(30.0).children(items),
            ),
        )
    }
    let mut ert = Runtime::new(Eager::default(), eager_view, (120.0, 90.0), Env::new(true, 1.0));
    ert.frame(0.0);
    ert.update(|_, tx| tx.scroll_to_instant("sc", 0.0, 40.0));
    ert.frame(0.0);
    ert.update(|_, tx| tx.read_anchor("eager", |s: &mut Eager, a, _| s.anchor = a));
    assert_eq!(ert.state.anchor, Some(("item-2".into(), 20.0)));
}

#[test]
fn returns_none_for_missing_non_virtual_empty_exiting_excluded_and_offscreen_lists() {
    // Before first frame: tree is empty -> None.
    let mut rt = Runtime::new(ListState::uniform(10, 40.0), list_view, (200.0, 100.0), Env::new(true, 1.0));
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);
    rt.frame(0.0);

    // Empty / missing / non-virtual keys (including the scroll viewport wrapper).
    assert_eq!(read_anchor_now(&mut rt, ""), None);
    assert_eq!(read_anchor_now(&mut rt, "does-not-exist"), None);
    assert_eq!(read_anchor_now(&mut rt, "scroll"), None);

    // Empty virtual list (0 rows).
    rt.update(|s, _| s.count = 0);
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);

    // All rows marked no_scroll_anchor.
    rt.update(|s, _| {
        s.count = 5;
        s.no_anchor_rows = (0..5).collect();
    });
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);

    // Only visible rows marked no_scroll_anchor (row-3 starts at 120 >= viewport 100) -> None.
    rt.update(|s, _| {
        s.count = 10;
        s.no_anchor_rows = vec![0, 1, 2];
    });
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);

    // List itself or scroll viewport opted out via El::no_scroll_anchor.
    rt.update(|s, _| {
        s.no_anchor_rows.clear();
        s.list_no_anchor = true;
    });
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);
    rt.update(|s, _| {
        s.list_no_anchor = false;
        s.scroll_no_anchor = true;
    });
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);

    // List wholly below viewport (tall header).
    rt.update(|s, _| {
        s.scroll_no_anchor = false;
        s.header_h = 120.0;
    });
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);

    // List wholly above viewport (tall footer, scrolled past the 10 * 40 = 400pt list).
    rt.update(|s, tx| {
        s.header_h = 0.0;
        s.footer_h = 600.0;
        tx.scroll_to_instant("scroll", 0.0, 450.0);
    });
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);

    // Reset to visible and verify exiting list returns None while its exit transition plays.
    rt.update(|s, tx| {
        s.footer_h = 0.0;
        tx.scroll_to_instant("scroll", 0.0, 50.0);
    });
    rt.frame(0.0);
    assert_eq!(read_anchor_now(&mut rt, "rows"), Some(("row-1".into(), -10.0)));

    // Unmount with an exit animation (no tx.instant()): while the node is still in the tree
    // exiting, live_named skips it and read_anchor returns None.
    rt.update(|s, _| s.show_list = false);
    rt.frame(0.0);
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("rows") && e.exiting),
        "rows must still be exiting on this frame",
    );
    assert_eq!(read_anchor_now(&mut rt, "rows"), None);
}

#[test]
fn runs_before_commit_unmounts_outgoing_view_and_supports_same_frame_density_restore() {
    let mut rt = Runtime::new(ListState::uniform(100, 40.0), list_view, (200.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 415.0));
    rt.frame(0.0);

    // Tab switch unmounts "rows" with tx.instant() in the same handler that calls read_anchor.
    let saved: Rc<Cell<Option<(String, f32)>>> = Rc::new(Cell::new(None));
    let saved_clone = saved.clone();
    rt.update(move |s, tx| {
        s.show_list = false;
        tx.instant();
        tx.read_anchor("rows", move |s: &mut ListState, a, _| {
            s.anchor = Some(a.clone());
            saved_clone.set(a);
        });
    });
    rt.frame(0.0);
    assert!(rt.find("rows").is_none(), "list unmounted on commit");
    let captured = saved.take().expect("captured outgoing anchor before unmount");
    assert_eq!(captured, ("row-10".into(), -15.0));

    // Switch back and restore via Tx::scroll_key_to.
    let restore = captured.clone();
    rt.update(move |s, tx| {
        s.show_list = true;
        tx.instant();
        tx.scroll_key_to(restore.0, restore.1);
    });
    rt.frame(0.0);
    assert!((scroll_y(&rt, "scroll") - 415.0).abs() < 1e-3);

    // Density change: read pre-commit anchor and call tx.scroll_key_to inside read_anchor's callback
    // so the same frame's commit keeps row-10 pinned at -15pt at the new 2x row height (80pt).
    rt.update(|s, tx| {
        s.density = 2.0;
        tx.instant();
        tx.read_anchor("rows", |_: &mut ListState, a, tx| {
            if let Some((key, at)) = a {
                tx.scroll_key_to(key, at);
            }
        });
    });
    rt.frame(0.0);
    let (row10_rect, _) = rt.presented("row-10").expect("row-10 mounted");
    assert!((row10_rect[1] - (-15.0)).abs() < 1e-3, "row-10 top expected -15, got {}", row10_rect[1]);
    assert!((row10_rect[3] - 80.0).abs() < 1e-3, "row-10 height expected 80, got {}", row10_rect[3]);
    assert_eq!(read_anchor_now(&mut rt, "rows"), Some(("row-10".into(), -15.0)));
}

#[test]
fn runs_synchronously_inside_app_on_close_and_on_quit() {
    #[derive(Default)]
    struct PersistState {
        on_close_anchor: Option<(String, f32)>,
        on_quit_anchor: Option<(String, f32)>,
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

    // 1. App::on_close via request_close.
    let close_app = App::new(AppSpec::new("Close", (200.0, 100.0), PersistState::default, persist_view))
        .on_close(|_, tx| {
            tx.read_anchor("feed", |s: &mut PersistState, a, _| s.on_close_anchor = a);
        });
    let mut rt_close = close_app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt_close.frame(0.0);
    rt_close.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 100.0));
    rt_close.frame(0.0);
    assert_eq!(rt_close.request_close(), CloseResponse::Close);
    assert_eq!(rt_close.state.on_close_anchor, Some(("msg-3".into(), -10.0)));

    // 2. App::on_quit via request_quit.
    let quit_app = App::new(AppSpec::new("Quit", (200.0, 100.0), PersistState::default, persist_view))
        .on_quit(|_, tx| {
            tx.read_anchor("feed", |s: &mut PersistState, a, _| s.on_quit_anchor = a);
        })
        .on_close(|_, tx| {
            tx.read_anchor("feed", |s: &mut PersistState, a, _| s.on_close_anchor = a);
        });
    let mut rt_quit = quit_app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt_quit.frame(0.0);
    rt_quit.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 225.0));
    rt_quit.frame(0.0);
    assert_eq!(rt_quit.request_quit(QuitReason::Unknown), QuitResponse::Quit);
    assert_eq!(rt_quit.state.on_quit_anchor, Some(("msg-7".into(), -15.0)));
    assert_eq!(rt_quit.state.on_close_anchor, Some(("msg-7".into(), -15.0)));
}

#[test]
fn scoped_key_path_and_erased_completion() {
    #[derive(Default)]
    struct DualState {
        a: Option<(String, f32)>,
        b: Option<(String, f32)>,
        erased_b: Option<(String, f32)>,
    }
    struct OtherState;

    fn dual_view(_: &DualState, _: &mut Cx<DualState>) -> El {
        let pane = |pane_key: &'static str, scroll_key: Option<&'static str>| {
            let mut scroll = col().size(100.0, 100.0).scroll(ScrollSpec { stick_bottom: false });
            if let Some(sk) = scroll_key {
                scroll = scroll.key(sk);
            }
            col().key(pane_key).size(100.0, 100.0).child(
                // Unkeyed intermediate wrapper verifies keyed-ancestor suffix resolution.
                col().size(100.0, 100.0).child(
                    scroll.child(
                        col().key("list").w_full().growth(GrowthSpec::default()).virtual_rows(
                            30,
                            25.0,
                            |_: &DualState, i| format!("r-{i}").into(),
                            |_: &DualState, _| el().w_full().h(25.0),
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
        tx.scroll_to_instant("pane-a/list", 0.0, 30.0);
        tx.scroll_to_instant("scroll-b", 0.0, 110.0);
    });
    rt.frame(0.0);

    let wrong_generic_called = Rc::new(Cell::new(false));
    let wrong_flag = wrong_generic_called.clone();
    let wrong_erased_skipped = Rc::new(Cell::new(false));
    let wrong_erased_flag = wrong_erased_skipped.clone();
    rt.update(move |_, tx| {
        // Skips unkeyed wrapper + unkeyed scroll container.
        tx.read_anchor("pane-a/list", |s: &mut DualState, a, _| s.a = a);
        // Full keyed suffix across keyed scroll container.
        tx.read_anchor("pane-b/scroll-b/list", |s: &mut DualState, a, _| s.b = a);
        tx.read_anchor("pane-b/scroll-b/list", move |_: &mut OtherState, _, _| wrong_flag.set(true));
        tx.read_anchor_erased("pane-b/scroll-b/list", move |st, _, _| {
            wrong_erased_flag.set(st.cast::<OtherState>().is_none());
        });
        tx.read_anchor_erased("scroll-b/list", |st, a, _| {
            st.downcast::<DualState>().erased_b = a;
        });
    });

    assert_eq!(rt.state.a, Some(("r-1".into(), -5.0)));
    assert_eq!(rt.state.b, Some(("r-4".into(), -10.0)));
    assert_eq!(rt.state.erased_b, Some(("r-4".into(), -10.0)));
    assert!(wrong_erased_skipped.get(), "erased cast returns None for mismatched state type");
    assert!(!wrong_generic_called.get(), "typed read_anchor skips mismatched state type");
}

#[test]
fn horizontal_virtual_cols_and_stick_bottom_and_virtual_grid() {
    // 1. Horizontal virtual_cols: reads horizontal scroll offset, pad_left, gap, left-header top,
    //    and skips no_scroll_anchor columns.
    #[derive(Default)]
    struct Horiz {
        anchor: Option<(String, f32)>,
    }
    fn horiz_view(_: &Horiz, _: &mut Cx<Horiz>) -> El {
        col().size(160.0, 80.0).child(
            row().key("hscroll").size(160.0, 80.0).scroll_x()
                .child(el().w(20.0).h_full())
                .child(
                    row().key("cols").h_full().pl(10.0).gap(5.0).virtual_cols(
                        40,
                        50.0,
                        |_: &Horiz, i| format!("col-{i}").into(),
                        |_: &Horiz, i| {
                            let mut c = el().size(50.0, 80.0);
                            if i == 2 {
                                c = c.no_scroll_anchor();
                            }
                            c
                        },
                    ),
                ),
        )
    }
    // col starts (top=20, pad_left=10, width=50, gap=5):
    //   col-0: [30, 80], col-1: [85, 135], col-2: [140, 190] (no_anchor), col-3: [195, 245]
    let mut hrt = Runtime::new(Horiz::default(), horiz_view, (160.0, 80.0), Env::new(true, 1.0));
    hrt.frame(0.0);
    hrt.update(|_, tx| tx.scroll_to_x("hscroll", 100.0));
    hrt.frame(0.0);
    assert!((scroll_x(&hrt, "hscroll") - 100.0).abs() < 1e-3);
    hrt.update(|_, tx| tx.read_anchor("cols", |s: &mut Horiz, a, _| s.anchor = a));
    assert_eq!(hrt.state.anchor, Some(("col-1".into(), -15.0)));

    // Scroll onto col-2 (no_scroll_anchor): skips to col-3 at 195 - 150 = +45.
    hrt.update(|_, tx| tx.scroll_to_x("hscroll", 150.0));
    hrt.frame(0.0);
    hrt.update(|_, tx| tx.read_anchor("cols", |s: &mut Horiz, a, _| s.anchor = a));
    assert_eq!(hrt.state.anchor, Some(("col-3".into(), 45.0)));

    // 2. stick_bottom list pinned at bottom reports the exact pinned viewport anchor.
    let mut sticky = ListState::uniform(20, 30.0);
    sticky.stick_bottom = true;
    let mut srt = Runtime::new(sticky, list_view, (200.0, 100.0), Env::new(true, 1.0));
    srt.frame(0.0);
    // extent = 600, viewport = 100 -> offset = 500 -> row-16 [480, 510] -> -20.0.
    assert!((scroll_y(&srt, "scroll") - 500.0).abs() < 1e-3);
    assert_eq!(read_anchor_now(&mut srt, "rows"), Some(("row-16".into(), -20.0)));

    // 3. 2D virtual_grid: skips no_scroll_anchor tile inside the same row, round-trips via scroll_key_to.
    #[derive(Default)]
    struct Grid {
        anchor: Option<(String, f32)>,
    }
    fn grid_view(_: &Grid, _: &mut Cx<Grid>) -> El {
        col().size(120.0, 100.0).child(
            col().key("gscroll").size(120.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).child(
                col().key("grid").w_full().virtual_grid_cols(2).virtual_grid(
                    40,
                    (60.0, 40.0),
                    |_: &Grid, i| format!("tile-{i}").into(),
                    |_: &Grid, i| {
                        let mut t = el().size(60.0, 40.0);
                        if i == 2 {
                            t = t.no_scroll_anchor();
                        }
                        t
                    },
                ),
            ),
        )
    }
    let mut grt = Runtime::new(Grid::default(), grid_view, (120.0, 100.0), Env::new(true, 1.0));
    grt.frame(0.0);
    // Row 1 holds tile-2 (no_anchor) and tile-3 at y = [40, 80]. Scroll to 52 -> tile-3 at -12.
    grt.update(|_, tx| tx.scroll_to_instant("gscroll", 0.0, 52.0));
    grt.frame(0.0);
    grt.update(|_, tx| tx.read_anchor("grid", |s: &mut Grid, a, _| s.anchor = a));
    let g_anchor = grt.state.anchor.clone().unwrap();
    assert_eq!(g_anchor, ("tile-3".into(), -12.0));
    grt.update(|_, tx| tx.scroll_to_instant("gscroll", 0.0, 0.0));
    grt.frame(0.0);
    grt.update(move |_, tx| tx.scroll_key_to(g_anchor.0, g_anchor.1));
    grt.frame(0.0);
    assert!((scroll_y(&grt, "gscroll") - 52.0).abs() < 1e-3);
}

#[test]
fn read_scroll_offset_snapshots_exact_pos_descendants_rtl_and_erased() {
    #[derive(Default)]
    struct ScrollState {
        vpos: Option<ScrollPos>,
        desc_pos: Option<ScrollPos>,
        hpos: Option<ScrollPos>,
        erased_pos: Option<ScrollPos>,
    }
    struct OtherState;

    fn view(_: &ScrollState, _: &mut Cx<ScrollState>) -> El {
        row()
            .size(360.0, 120.0)
            .child(
                col()
                    .key("pane-v")
                    .size(200.0, 100.0)
                    .child(
                        col()
                            .key("vscroll")
                            .size(200.0, 100.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(el().key("inner").w_full().h(500.0)),
                    ),
            )
            .child(
                row()
                    .key("hscroll")
                    .size(160.0, 80.0)
                    .dir(Direction::Rtl)
                    .scroll_x()
                    .child(el().size(460.0, 80.0)),
            )
    }

    let mut rt = Runtime::new(ScrollState::default(), view, (360.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.scroll_to_instant("vscroll", 0.0, 125.0);
        tx.scroll_to_x("hscroll", 90.0);
    });
    rt.frame(0.0);

    let wrong_typed = Rc::new(Cell::new(false));
    let wrong_typed_cb = wrong_typed.clone();
    let wrong_erased = Rc::new(Cell::new(false));
    let wrong_erased_cb = wrong_erased.clone();

    rt.update(move |_, tx| {
        tx.read_scroll_offset("vscroll", |s: &mut ScrollState, p, _| s.vpos = p);
        // Symmetric with Tx::scroll_to_y: resolving via a descendant key or scoped path finds the
        // nearest enclosing scroll viewport.
        tx.read_scroll_offset("pane-v/vscroll/inner", |s: &mut ScrollState, p, _| s.desc_pos = p);
        tx.read_scroll_offset("hscroll", |s: &mut ScrollState, p, _| s.hpos = p);
        tx.read_scroll_offset("vscroll", move |_: &mut OtherState, _, _| wrong_typed_cb.set(true));
        tx.read_scroll_offset_erased("vscroll", move |st, _, _| {
            wrong_erased_cb.set(st.cast::<OtherState>().is_none());
        });
        tx.read_scroll_offset_erased("vscroll", |st, p, _| {
            st.downcast::<ScrollState>().erased_pos = p;
        });
    });

    let expected_v = ScrollPos {
        offset: [0.0, 125.0],
        max: [0.0, 400.0],
        viewport: [200.0, 100.0],
        drawn: [200.0, 100.0],
        direction: Direction::Ltr,
        source: ScrollSource::None,
    };
    assert_eq!(rt.state.vpos, Some(expected_v));
    assert_eq!(rt.state.desc_pos, Some(expected_v));
    assert_eq!(rt.state.erased_pos, Some(expected_v));
    assert_eq!(
        rt.state.hpos,
        Some(ScrollPos {
            offset: [90.0, 0.0],
            max: [300.0, 0.0],
            viewport: [160.0, 80.0],
            drawn: [160.0, 80.0],
            direction: Direction::Rtl,
            source: ScrollSource::None,
        })
    );
    assert!(!wrong_typed.get(), "typed read_scroll_offset skips mismatched state type");
    assert!(wrong_erased.get(), "erased cast returns None for mismatched state type");
}

#[test]
fn read_scroll_offset_none_for_missing_unmounted_exiting_and_runs_in_close_quit() {
    struct State {
        show: bool,
        pos: Option<Option<ScrollPos>>,
        on_close: Option<ScrollPos>,
        on_quit: Option<ScrollPos>,
    }
    impl Default for State {
        fn default() -> Self {
            Self { show: true, pos: None, on_close: None, on_quit: None }
        }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(200.0, 100.0).child(el().key("plain").size(50.0, 10.0));
        if s.show {
            root = root.child(
                col()
                    .key("vp")
                    .size(200.0, 90.0)
                    .transition(Transition::opacity())
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().key("body").transition(Transition::opacity()).w_full().h(390.0)),
            );
        }
        root
    }

    let read_now = |rt: &mut Runtime<State>, key: &str| -> Option<ScrollPos> {
        let k = key.to_owned();
        rt.update(move |s, tx| {
            s.pos = None;
            tx.read_scroll_offset(k, |s: &mut State, p, _| s.pos = Some(p));
        });
        rt.state.pos.take().expect("read_scroll_offset callback ran synchronously")
    };

    // Before first frame: unmounted -> None.
    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    assert_eq!(read_now(&mut rt, "vp"), None);

    rt.frame(0.0);
    assert_eq!(read_now(&mut rt, ""), None);
    assert_eq!(read_now(&mut rt, "missing"), None);
    assert_eq!(read_now(&mut rt, "plain"), None);

    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 80.0));
    rt.frame(0.0);
    assert_eq!(read_now(&mut rt, "vp").map(|p| p.offset), Some([0.0, 80.0]));
    assert_eq!(read_now(&mut rt, "body").map(|p| p.offset), Some([0.0, 80.0]));

    // An exiting or unmounted descendant still present in tree.nodes must never resolve to its
    // surviving ancestor scroll viewport.
    let body_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("body")).unwrap().id;
    rt.core_mut().scene.remove(body_id);
    assert_eq!(read_now(&mut rt, "body"), None);
    assert_eq!(read_now(&mut rt, "vp").map(|p| p.offset), Some([0.0, 80.0]));
    rt.core_mut().scene.unmount(body_id);
    assert!(!rt.core().scene.contains(body_id));
    assert_eq!(read_now(&mut rt, "body"), None);
    assert_eq!(read_now(&mut rt, "vp").map(|p| p.offset), Some([0.0, 80.0]));

    // Unmount with an exit transition (no tx.instant()): while exiting, read_scroll_offset
    // returns None for both the viewport key and its descendant key.
    rt.update(|s, _| s.show = false);
    rt.frame(0.0);
    assert!(
        rt.elements().iter().any(|e| e.key.as_deref() == Some("vp") && e.exiting),
        "vp must still be exiting on this frame",
    );
    assert_eq!(read_now(&mut rt, "vp"), None);
    assert_eq!(read_now(&mut rt, "body"), None);

    // Remount, scroll, then capture before same-handler instant unmount.
    rt.update(|s, tx| {
        s.show = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 65.0));
    rt.frame(0.0);
    let captured: Rc<Cell<Option<ScrollPos>>> = Rc::new(Cell::new(None));
    let cap_cb = captured.clone();
    rt.update(move |s, tx| {
        s.show = false;
        tx.instant();
        tx.read_scroll_offset("vp", move |_: &mut State, p, _| cap_cb.set(p));
    });
    rt.frame(0.0);
    assert!(rt.find("vp").is_none(), "vp unmounted on instant commit");
    assert_eq!(captured.get().map(|p| p.offset), Some([0.0, 65.0]));
    assert_eq!(read_now(&mut rt, "vp"), None);

    // Synchronous delivery inside App::on_close and App::on_quit.
    let app = App::new(AppSpec::new("Quit", (200.0, 100.0), State::default, view))
        .on_quit(|_, tx| {
            tx.read_scroll_offset("vp", |s: &mut State, p, _| s.on_quit = p);
        })
        .on_close(|_, tx| {
            tx.read_scroll_offset("vp", |s: &mut State, p, _| s.on_close = p);
        });
    let mut rt_q = app.headless_runtime((200.0, 100.0), Env::new(true, 1.0));
    rt_q.frame(0.0);
    rt_q.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 110.0));
    rt_q.frame(0.0);
    assert_eq!(rt_q.request_quit(QuitReason::Unknown), QuitResponse::Quit);
    assert_eq!(rt_q.state.on_quit.map(|p| p.offset), Some([0.0, 110.0]));
    assert_eq!(rt_q.state.on_close.map(|p| p.offset), Some([0.0, 110.0]));
}

#[test]
fn read_scroll_offset_does_not_block_pose_only_scrolling() {
    const BG: Color = Color { r: 0.08, g: 0.10, b: 0.14, a: 1.0 };
    const ROW_A: Color = Color { r: 0.82, g: 0.24, b: 0.28, a: 1.0 };

    #[derive(Default)]
    struct PoseState {
        with_observer: bool,
        pos: Option<ScrollPos>,
    }

    fn pose_view(s: &PoseState, _: &mut Cx<PoseState>) -> El {
        let rows = (0..12).map(|i| el().key(format!("r{i}")).size(120.0, 30.0).fill(ROW_A));
        let spec = RetainedLayerSpec::new(RetainedLayerId(77)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 360.0), 0.0),
        );
        let mut vp = col()
            .key("vp")
            .absolute(0.0, 0.0)
            .size(120.0, 120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children(rows)
            .retained_layer(spec);
        if s.with_observer {
            vp = vp.on_scroll_offset(|_| {});
        }
        el().w_full().h_full().fill(BG).child(vp)
    }

    // Without on_scroll_offset: arm PoseOnly, run a headless PoseOnly wheel scroll step, read via
    // update_if(..., false) + live_only without dirtying commit, and run another PoseOnly step.
    let mut rt = Runtime::new(PoseState::default(), pose_view, (300.0, 200.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().expect("present bridge");
        let frame = bridge.latest_frame().expect("latest frame");
        let (armed, _) = bridge
            .plan_arm_single_layer(&frame, [300, 200], 1, 1)
            .expect("viewport without on_scroll_offset must arm PoseOnly");
        let _ = bridge.commit_armed_pose(armed);
    }
    rt.wheel_event(
        WheelEvent::new(0.0, -30.0).at(60.0, 60.0).phase(GesturePhase::Began).precise(true).notch(false),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    let plan1 = rt.core_mut().step_retained_pose_only([300, 200], 1, 1).expect("PoseOnly step 1");
    assert_eq!(plan1.projection, [0.0, 30.0, 0.0, 0.0]);
    rt.core_mut().paint.present.as_deref_mut().unwrap().note_pose_submit_succeeded(plan1.encoded_frame_id);

    let stale = rt.update_if(|_, tx| {
        tx.read_scroll_offset("vp", |s: &mut PoseState, p, tx| {
            s.pos = p;
            tx.live_only();
        });
        false
    });
    assert!(!stale, "live_only read_scroll_offset in update_if(false) must not dirty commit");
    assert_eq!(
        rt.state.pos,
        Some(ScrollPos {
            offset: [0.0, 30.0],
            max: [0.0, 240.0],
            viewport: [120.0, 120.0],
            drawn: [120.0, 120.0],
            direction: Direction::Ltr,
            source: ScrollSource::None,
        })
    );
    rt.wheel_event(
        WheelEvent::new(0.0, -24.0).at(60.0, 60.0).phase(GesturePhase::Moved).precise(true).notch(false),
    );
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    let plan2 = rt.core_mut().step_retained_pose_only([300, 200], 1, 1).expect("PoseOnly step 2");
    assert_eq!(plan2.projection, [0.0, 54.0, 0.0, 0.0]);
    rt.core_mut().paint.present.as_deref_mut().unwrap().note_pose_submit_succeeded(plan2.encoded_frame_id);
    assert_eq!(rt.present_pose_telemetry().pose_only_frames, 2);

    // Contrast: attaching on_scroll_offset blocks PoseOnly with UnsupportedSubtree.
    let mut rt_obs = Runtime::new(
        PoseState { with_observer: true, pos: None },
        pose_view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt_obs.frame(0.0);
    let bridge = rt_obs.core().paint.present.as_deref().expect("present bridge");
    let frame = bridge.latest_frame().expect("latest frame");
    assert_eq!(
        bridge.plan_arm_single_layer(&frame, [300, 200], 1, 1),
        Err(PoseRejectReason::UnsupportedSubtree),
    );
}

#[test]
fn auto_grow_lifts_on_scroll_offset_without_allocating_handlers_when_absent() {
    // 1. Zero allocation when on_scroll_offset is absent (plain El and plain text_input).
    let plain_el = auto_grow(el(), 1, 3);
    assert!(plain_el.handlers.is_empty(), "outer scrollport must not allocate Handlers when absent");
    assert!(plain_el.children[0].handlers.is_empty(), "plain child must not allocate Handlers");

    let edit = TextEdit::new("hello");
    let plain_input = auto_grow(
        text_input(&edit, TextStyle::new(14.0, 400.0)).key("msg"),
        1,
        3,
    );
    assert!(
        plain_input.handlers.is_empty(),
        "outer scrollport must not allocate Handlers for text_input without on_scroll_offset",
    );
    assert!(
        plain_input.children[0].handlers.get().is_none_or(|h| h.rare.is_empty()),
        "auto_grow must not allocate HandlersRare on field when absent",
    );

    // 2. Lifting: field.on_scroll_offset(...) moves onto the outer "scroll" viewport and fires
    //    when the auto_grow viewport scrolls, matching Tx::read_scroll_offset geometry.
    struct EditorState {
        edit: TextEdit,
        seen: Rc<RefCell<Vec<ScrollPos>>>,
        snap: Option<ScrollPos>,
    }

    let seen = Rc::new(RefCell::new(Vec::new()));
    let lifted_tree = auto_grow(
        text_input(&edit, TextStyle::new(14.0, 400.0))
            .key("msg")
            .on_scroll_offset(|_| {}),
        1,
        2,
    );
    assert!(
        lifted_tree
            .handlers
            .get()
            .and_then(|h| h.rare.get())
            .is_some_and(|r| r.on_scroll_offset.is_some()),
        "outer scrollport must receive lifted on_scroll_offset",
    );
    assert!(
        lifted_tree.children[0]
            .handlers
            .get()
            .and_then(|h| h.rare.get())
            .is_none_or(|r| r.on_scroll_offset.is_none()),
        "inner field must have on_scroll_offset removed after lifting",
    );

    fn editor_view(s: &EditorState, _: &mut Cx<EditorState>) -> El {
        let log = s.seen.clone();
        col().size(200.0, 200.0).child(auto_grow(
            text_input(&s.edit, TextStyle::new(14.0, 400.0))
                .key("msg")
                .w_full()
                .on_edit(|s: &mut EditorState| &mut s.edit)
                .on_scroll_offset(move |pos: ScrollPos| log.borrow_mut().push(pos)),
            1,
            2,
        ))
    }

    let mut rt = Runtime::new(
        EditorState {
            edit: TextEdit::new("line 1\nline 2\nline 3\nline 4\nline 5\nline 6"),
            seen: seen.clone(),
            snap: None,
        },
        editor_view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(!seen.borrow().is_empty(), "lifted on_scroll_offset must fire on initial layout");

    rt.update(|_, tx| tx.scroll_to_instant("msg", 0.0, 20.0));
    rt.frame(0.0);
    let last = *seen.borrow().last().expect("lifted on_scroll_offset fired after scroll");
    assert!(
        (last.offset[1] - 20.0).abs() < 1e-3 && last.max[1] > 20.0,
        "lifted on_scroll_offset must report scrolled offset on auto_grow viewport: {last:?}",
    );

    rt.update(|_, tx| {
        tx.read_scroll_offset("msg", |s: &mut EditorState, p, _| s.snap = p);
    });
    assert_eq!(
        rt.state.snap,
        Some(ScrollPos { source: ScrollSource::None, ..last }),
    );
}
