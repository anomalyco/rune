//! Deterministic headless tests for [`Tx::read_anchor`] and [`Tx::read_anchor_erased`].

use std::cell::Cell;
use std::rc::Rc;

use crate::{
    App, AppSpec, CloseResponse, Cx, El, Env, GrowthSpec, QuitReason, QuitResponse, Runtime,
    ScrollSpec, Tx, col, el, row,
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
    assert_eq!(std::mem::size_of::<El>(), 192);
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