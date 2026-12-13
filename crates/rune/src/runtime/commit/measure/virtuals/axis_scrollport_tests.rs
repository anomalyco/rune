//! Headless tests for axis-aware scrollport propagation (`.scroll_x()` preserving an enclosing
//! vertical `.scroll(..)` viewport for `virtual_rows` remounts & memo keeps), pre-order outer-
//! before-inner measurement, and shared-viewport `stick_bottom` tail unpinning.

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use crate::{
    Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, TextStyle, Tracked, col, region, row, text,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..80 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn find_virtual_ending<S: 'static>(rt: &Runtime<S>, suffix: &str) -> String {
    rt.commit
        .virtuals
        .keys()
        .find(|p| p.ends_with(suffix))
        .unwrap_or_else(|| {
            panic!(
                "expected virtual list ending with {suffix:?}, got {:?}",
                rt.commit.virtuals.keys().collect::<Vec<_>>()
            )
        })
        .clone()
}

#[test]
fn vertical_virtual_rows_inside_scroll_x_inherits_vertical_viewport_and_remounts() {
    struct State {
        views: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let font = TextStyle::new(13.0, 400.0).lh(20.0);
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(300.0)
                .h(200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("hwrap")
                        .w(300.0)
                        .scroll_x()
                        .child(
                            col()
                                .key("rows")
                                .w(640.0)
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.5, 0.25)
                                .virtual_rows(
                                    120,
                                    24.0,
                                    |_: &State, i| Cow::Owned(format!("r{i}")),
                                    move |_: &State, i| {
                                        row().w(640.0).h(24.0).children([
                                            text(format!("row-{i}-col0")).w(320.0).font(font),
                                            text(format!("row-{i}-col1")).w(320.0).font(font),
                                        ])
                                    },
                                ),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(
        State { views: Rc::new(Cell::new(0)) },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let list_path = find_virtual_ending(&rt, "/rows");
    let v = &rt.commit.virtuals[&list_path];
    assert!(
        v.scroll_path.ends_with("/vp") || v.scroll_path == "vp",
        "vertical virtual_rows inside .scroll_x() must bind to enclosing vertical viewport, got {:?}",
        v.scroll_path
    );
    assert!(
        !v.sole_scroll_child,
        "intervening .scroll_x() wrapper must clear sole_scroll_child"
    );
    assert!(!v.horizontal);

    let views_before = rt.state.views.get();
    let rebuilds_before = rt.stats.rebuilds;
    let remounts_before = rt.stats.remounts;

    // Vertical wheel scrolling must remount rows in place with 0 view rebuilds.
    for _ in 0..8 {
        rt.wheel(150.0, 100.0, -160.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);

    assert_eq!(rt.state.views.get(), views_before, "vertical wheel scroll must run 0 view builds");
    assert_eq!(rt.stats.rebuilds, rebuilds_before, "vertical wheel scroll must record 0 full rebuilds");
    assert!(rt.stats.remounts > remounts_before, "vertical wheel scroll must take CommitKind::Remount");
    assert!(
        rt.commit.virtuals[&list_path].range.start > 0,
        "window must advance while scrolling down: {:?}",
        rt.commit.virtuals[&list_path].range
    );

    // Horizontal scroll on the .scroll_x() wrapper works independently without losing vertical binding.
    rt.wheel_xy(150.0, 100.0, -120.0, 0.0);
    settle(&mut rt);
    let (hx, _) = rt.scroll_offset_f64("hwrap").expect("hwrap scroll state");
    assert!(hx > 0.0, "horizontal scroll_x wrapper must scroll horizontally: hx={hx}");
    assert!(rt.commit.virtuals[&list_path].scroll_path.ends_with("vp"));
}

#[test]
fn nested_virtual_rows_inside_scroll_x_keeps_memo_on_unchanged_commit() {
    struct State {
        badge: Tracked<u32>,
        outer_builds: Rc<Cell<usize>>,
        inner_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(12.0, 400.0).lh(18.0);
        col().w_full().h_full().children([
            region("hdr", || text(format!("b={}", *s.badge)).h(24.0).font(font)),
            region("doc", || {
                col()
                    .key("vp")
                    .w(320.0)
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("outer")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                40,
                                28.0,
                                |_: &State, i| Cow::Owned(if i == 1 { "table-block".into() } else { format!("o-{i}") }),
                                move |s: &State, i| {
                                    s.outer_builds.set(s.outer_builds.get() + 1);
                                    if i == 1 {
                                        col().w(320.0).scroll_x().child(
                                            col()
                                                .key("inner")
                                                .w(600.0)
                                                .growth(GrowthSpec::default())
                                                .virtual_rows(
                                                    20,
                                                    22.0,
                                                    |_: &State, r| Cow::Owned(format!("tr-{r}")),
                                                    move |s: &State, r| {
                                                        s.inner_builds.set(s.inner_builds.get() + 1);
                                                        text(format!("cell-{r}")).w(600.0).h(22.0).font(font)
                                                    },
                                                ),
                                        )
                                    } else {
                                        text(format!("outer-{i}")).w_full().h(28.0).font(font)
                                    }
                                },
                            ),
                    )
            }),
        ])
    }

    let mut rt = Runtime::new(
        State {
            badge: Tracked::new(0),
            outer_builds: Rc::new(Cell::new(0)),
            inner_builds: Rc::new(Cell::new(0)),
        },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let inner_path = find_virtual_ending(&rt, "/inner");
    assert!(rt.commit.virtuals[&inner_path].nested);
    assert!(rt.commit.virtuals[&inner_path].scroll_path.ends_with("vp"));

    // Warm-up commit populates flattened caches before verifying steady-state keep reuse.
    rt.update(|s, _| *s.badge += 1);
    rt.frame(1.0 / 60.0);
    rt.state.outer_builds.set(0);
    rt.state.inner_builds.set(0);

    // Mutating unrelated header state must keep both the outer list and the inner list inside `.scroll_x()`.
    for _ in 0..4 {
        rt.update(|s, _| *s.badge += 1);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.outer_builds.get(), 0, "outer virtual_rows must stay kept");
    assert_eq!(rt.state.inner_builds.get(), 0, "inner vertical virtual_rows inside .scroll_x() must stay kept");
}

#[test]
fn shared_viewport_stick_bottom_table_with_streamed_tail_unmounts_past_overscan() {
    struct State {
        tail_h: f32,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = TextStyle::new(13.0, 400.0).lh(20.0);
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(320.0)
                .h(200.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .children([
                    col()
                        .key("hwrap")
                        .w(320.0)
                        .scroll_x()
                        .child(
                            col()
                                .key("table")
                                .w(500.0)
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.5, 0.25)
                                .virtual_rows(
                                    80,
                                    24.0,
                                    |_: &State, i| Cow::Owned(format!("row-{i}")),
                                    move |_: &State, i| {
                                        text(format!("table-row-{i}")).w(500.0).h(24.0).font(font)
                                    },
                                ),
                        ),
                    col().key("prose").w_full().h(s.tail_h),
                ]),
        )
    }

    let mut rt = Runtime::new(State { tail_h: 0.0 }, view, (320.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);

    let table_path = find_virtual_ending(&rt, "/table");
    assert!(!rt.commit.virtuals[&table_path].sole_scroll_child);
    assert!(!rt.commit.virtuals[&table_path].passed());
    assert!(
        !rt.commit.virtuals[&table_path].range.is_empty(),
        "with tail_h == 0, table end must stay mounted"
    );

    // Stream prose well past the table's overscan (`200 * (1 + 0.5) = 300pt`):
    // `tail` grows to 900pt so the table unpins, sets `passed`, and unmounts all rows.
    rt.update(|s, _| s.tail_h = 900.0);
    settle(&mut rt);
    // One more commit confirms the measured `v.tail` unmounts the table cleanly.
    rt.update(|s, _| s.tail_h = 920.0);
    settle(&mut rt);

    let v = &rt.commit.virtuals[&table_path];
    assert!(v.tail >= 900.0, "expected measured tail >= 900, got {}", v.tail);
    assert!(v.passed(), "table scrolled above stick_bottom viewport must set passed");
    assert!(
        v.range.is_empty(),
        "table scrolled past overscan must unmount all rows instead of pinning 32 rows: {:?}",
        v.range
    );

    // Scrolling back up into the table clears `passed` and remounts rows cleanly.
    rt.update(|_, tx| tx.scroll_to_y("vp", 400.0));
    settle(&mut rt);
    let v = &rt.commit.virtuals[&table_path];
    assert!(!v.passed(), "scrolling back into table must clear passed");
    assert!(!v.range.is_empty(), "scrolling back into table must remount visible rows");
}