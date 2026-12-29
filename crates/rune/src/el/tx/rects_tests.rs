use crate::{Cx, El, Env, Runtime, ScrollSpec, col, el};

#[derive(Default)]
struct S {
    rows: Vec<u32>,
    layout: Option<Option<[f32; 4]>>,
    presented: Option<Option<([f32; 4], f32)>>,
}

/// Twenty 20-point rows in a 100-point scrolling viewport.
fn view(s: &S, _: &mut Cx<S>) -> El {
    let rows = col().key("rows").w_full().children(s.rows.iter().map(|n| el().key(format!("row-{n}")).w_full().h(20.0)));
    col().size(100.0, 100.0).child(col().key("scroll").size(100.0, 100.0).scroll(ScrollSpec { stick_bottom: false }).child(rows))
}

fn runtime() -> Runtime<S> {
    let mut rt = Runtime::new(S { rows: (0..20).collect(), ..S::default() }, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn read(rt: &mut Runtime<S>, key: &'static str, remove: Option<u32>) {
    rt.update(move |s, tx| {
        if let Some(n) = remove { s.rows.retain(|&r| r != n); }
        tx.read_layout(key, |s: &mut S, rect, _| s.layout = Some(rect));
        tx.read_presented(key, |s: &mut S, drawn, _| s.presented = Some(drawn));
    });
    rt.frame(0.0);
}

#[test]
fn a_handler_reads_a_row_it_removes_where_it_stood() {
    let mut rt = runtime();
    let before = rt.presented("row-3");
    read(&mut rt, "row-3", Some(3));
    assert!(!rt.state.rows.contains(&3), "the handler removed the row from the model");
    assert_eq!(rt.state.layout, Some(Some([0.0, 60.0, 100.0, 20.0])));
    assert_eq!(rt.state.presented, Some(before));
    // A removed row is drawn until its exit ends (`Runtime::presented` answers "exiting or not"):
    // after the commit it is on its way out, and gone once the exit is over.
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("row-3") && e.exiting), "the row is leaving after the commit");
    for _ in 0..180 {
        if rt.presented("row-3").is_none() { break; }
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.presented("row-3").is_none(), "the row is gone once its exit ends");
}

#[test]
fn an_instant_removal_reads_where_it_stood_and_is_unmounted_from_presented() {
    let mut rt = runtime();
    let before = rt.presented("row-3");
    rt.update(|s, tx| {
        s.rows.retain(|&r| r != 3);
        tx.instant();
        tx.read_layout("row-3", |s: &mut S, rect, _| s.layout = Some(rect));
        tx.read_presented("row-3", |s: &mut S, drawn, _| s.presented = Some(drawn));
    });
    rt.frame(0.0);
    assert!(rt.find("row-3").is_none(), "the row left the live tree after the commit");
    assert!(rt.presented("row-3").is_none(), "an instant-removed unmounted row must not be reported as presented");
    assert_eq!(rt.state.layout, Some(Some([0.0, 60.0, 100.0, 20.0])));
    assert_eq!(rt.state.presented, Some(before));
}

#[test]
fn layout_is_read_after_scrolling_and_key_paths_resolve() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 40.0));
    rt.frame(0.0);
    let drawn = rt.presented("rows/row-5");
    read(&mut rt, "rows/row-5", None);
    assert_eq!(rt.state.layout, Some(Some([0.0, 60.0, 100.0, 20.0])), "where the scrolled window shows it");
    assert_eq!(rt.state.presented, Some(drawn));
}

#[test]
fn a_missing_key_reads_none() {
    let mut rt = runtime();
    read(&mut rt, "nowhere", None);
    assert_eq!(rt.state.layout, Some(None));
    assert_eq!(rt.state.presented, Some(None));
}

#[test]
fn frame_answered_read_callbacks_see_the_frame_clock() {
    #[derive(Default)]
    struct State {
        asked: f64,
        layout_clock: Option<f64>,
        presented_clock: Option<f64>,
    }

    fn box_view(_: &State, _: &mut Cx<State>) -> El {
        el().key("box").size(100.0, 20.0).on_press(|s: &mut State, tx: &mut crate::Tx| {
            s.asked = tx.clock();
            tx.read_layout("box", |s: &mut State, _, tx| s.layout_clock = Some(tx.clock()));
            tx.read_presented("box", |s: &mut State, _, tx| s.presented_clock = Some(tx.clock()));
        })
    }

    let mut rt = Runtime::new(State::default(), box_view, (100.0, 100.0), Env::new(true, 1.0));
    rt.frame(60.0);
    let (x, y) = rt.find("box").unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.asked, 60.0);
    assert_eq!(rt.state.layout_clock, Some(60.0));
    assert_eq!(rt.state.presented_clock, Some(60.0));
}

#[test]
fn batched_read_layout_builds_key_index_and_matches_linear_scan() {
    use crate::runtime::{key_index::SCAN_READS, layout_read::window_key};

    struct State {
        panel_base: f32,
        show_leaving: bool,
        show_first_dup: bool,
        show_slash_literal: bool,
        results: Vec<(String, Option<[f32; 4]>)>,
    }

    fn batch_view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(400.0, 400.0);
        if s.show_slash_literal {
            root = root.child(el().key("a/b").size(77.0, 10.0));
        }
        root = root
            .child(col().key("a").child(el().key("b").size(33.0, 10.0)))
            .child(col().key("other").children((0..12).map(|i| el().key(format!("cell-{i}")).size(10.0 + i as f32, 8.0))))
            .child(col().key("panel").children((0..12).map(|i| el().key(format!("cell-{i}")).size(s.panel_base + i as f32, 8.0))));
        if s.show_first_dup {
            root = root.child(col().key("dup-a").child(el().key("dup-exit").size(21.0, 10.0)));
        }
        root = root.child(col().key("dup-b").child(el().key("dup-exit").size(42.0, 10.0)));
        if s.show_leaving {
            root = root.child(el().key("leaving").size(64.0, 10.0));
        }
        let srows = col().key("srows").w_full().children((0..6).map(|i| el().key(format!("srow-{i}")).size(100.0, 20.0)));
        root.child(col().key("scroll").size(100.0, 60.0).scroll(ScrollSpec { stick_bottom: false }).child(srows))
    }

    let mut rt = Runtime::new(
        State {
            panel_base: 50.0,
            show_leaving: true,
            show_first_dup: true,
            show_slash_literal: false,
            results: Vec::new(),
        },
        batch_view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().key_index().is_none(), "initial frame should not eagerly build KeyIndex");

    // Up to SCAN_READS non-empty layout reads (even alongside empty-key and non-layout pick reads)
    // keep scanning instead of building KeyIndex.
    let stale = rt.update_if(|s, tx| {
        s.results.clear();
        for i in 0..SCAN_READS {
            let key = format!("cell-{i}");
            tx.read_layout(key.clone(), move |s: &mut State, r, tx| {
                s.results.push((key, r));
                tx.live_only();
            });
        }
        for _ in 0..2 {
            tx.read_layout("", |s: &mut State, r, tx| {
                s.results.push((String::new(), r));
                tx.live_only();
            });
            tx.read_frame_damage(|_: &mut State, _, tx| tx.live_only());
        }
        false
    });
    assert!(!stale);
    assert!(rt.core().key_index().is_none(), "at most SCAN_READS non-empty layout reads should not index");
    assert_eq!(rt.state.results.len(), SCAN_READS + 2);

    // Scroll, start exits on `leaving` and `dup-a/dup-exit`, and prepend literal `a/b` so it gets
    // a newer slot than `a`'s child `b` while appearing earlier in pre-order.
    rt.update(|s, tx| {
        s.show_leaving = false;
        s.show_first_dup = false;
        s.show_slash_literal = true;
        tx.scroll_to_instant("scroll", 0.0, 40.0);
    });
    rt.frame(0.0);
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("leaving") && e.exiting));
    assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("dup-exit") && e.exiting));
    assert!(rt.core().key_index().is_none(), "new commit starts without a KeyIndex");

    let mut queries: Vec<String> = (0..12).map(|i| format!("cell-{i}")).collect();
    queries.extend(
        ["panel/cell-3", "other/cell-3", "panel/missing", "nowhere", "", "srow-3", "leaving", "dup-exit", "dup-a/dup-exit", "a/b"]
            .into_iter()
            .map(String::from),
    );
    assert!(queries.len() > SCAN_READS);

    let expected: Vec<(String, Option<[f32; 4]>)> = queries
        .iter()
        .map(|k| {
            let rect = (!k.is_empty()).then(|| rt.core().layout_of_tree(None, &window_key(k))).flatten();
            (k.clone(), rect)
        })
        .collect();

    let batch = queries.clone();
    let stale = rt.update_if(move |s, tx| {
        s.results.clear();
        for key in batch {
            tx.read_layout(key.clone(), move |s: &mut State, r, tx| {
                s.results.push((key, r));
                tx.live_only();
            });
        }
        false
    });
    assert!(!stale);
    assert!(rt.core().key_index().is_some(), "batch exceeding SCAN_READS must build KeyIndex");
    assert_eq!(rt.state.results, expected, "indexed batch must match unindexed linear scan");

    let got = |k: &str| rt.state.results.iter().find(|(name, _)| name == k).and_then(|(_, r)| *r);
    assert_eq!(got("cell-3").map(|r| r[2]), Some(13.0), "duplicate bare key picks first present node");
    assert_eq!(got("panel/cell-3").map(|r| r[2]), Some(53.0), "scoped key picks panel child");
    assert_eq!(got("panel/missing"), None);
    assert_eq!(got("nowhere"), None);
    assert_eq!(got(""), None);
    assert_eq!(got("leaving").map(|r| r[2]), Some(64.0), "exiting-only key still resolves");
    assert_eq!(got("dup-exit").map(|r| r[2]), Some(42.0), "present duplicate beats exiting duplicate");
    assert_eq!(got("dup-a/dup-exit").map(|r| r[2]), Some(21.0), "scoped exiting key still resolves");
    assert_eq!(got("a/b").map(|r| r[2]), Some(77.0), "multi-tail tie follows pre-order, not slot index");
    for (k, rect) in &expected {
        assert_eq!(rt.core().window_layout_now(k), *rect, "window_layout_now({k:?})");
    }

    // A later commit invalidates the old KeyIndex and a fresh batch reads the updated geometry.
    rt.update(|s, tx| {
        s.panel_base = 90.0;
        tx.instant();
    });
    rt.frame(0.0);
    assert!(rt.core().key_index().is_none(), "commit must invalidate prior KeyIndex");
    let stale = rt.update_if(|s, tx| {
        s.results.clear();
        for i in 0..=SCAN_READS {
            let key = format!("panel/cell-{i}");
            tx.read_layout(key.clone(), move |s: &mut State, r, tx| {
                s.results.push((key, r));
                tx.live_only();
            });
        }
        false
    });
    assert!(!stale);
    assert!(rt.core().key_index().is_some());
    assert_eq!(rt.state.results[3].1.map(|r| r[2]), Some(93.0));
}
