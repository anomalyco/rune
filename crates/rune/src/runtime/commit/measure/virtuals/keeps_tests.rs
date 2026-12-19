//! Headless regression tests for keeping outer `virtual_rows` lists whose mounted rows contain
//! nested `virtual_rows` lists (shared scroll viewport, independent scroll viewport, `scroll_xy`,
//! sibling `keeps_list_window`, `virtual_row_heights`, unversioned key changes, 3-level nesting,
//! offscreen focused inputs, and outer scroll-spec changes).

use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use crate::{
    Color, Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime, ScrollSpec, TextEdit, TextStyle,
    Tracked, col, memo, region, row, text, text_input,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..80 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn find_virtual_ending<S: 'static>(rt: &Runtime<S>, suffix: &str) -> String {
    rt.commit
        .virtuals
        .keys()
        .find(|p| p.ends_with(suffix))
        .unwrap_or_else(|| panic!("expected virtual list ending with {suffix:?}, got {:?}", rt.commit.virtuals.keys().collect::<Vec<_>>()))
        .clone()
}

fn has_text<S: 'static>(rt: &Runtime<S>, needle: &str) -> bool {
    rt.tree
        .nodes
        .iter()
        .filter_map(|n| n.text())
        .any(|t| t.content.contains(needle))
}

#[test]
fn nested_virtual_rows_shared_scroll_keeps_outer_inner_and_memos_until_invalidated_or_unmounted() {
    struct State {
        counter: Tracked<u32>,
        outer_note: Tracked<u32>,
        inner_note: Tracked<u32>,
        outer_builds: Rc<Cell<usize>>,
        inner_builds: Rc<Cell<usize>>,
        outer_memo_builds: Rc<Cell<usize>>,
        inner_memo_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            region("hdr", || text(format!("c={}", *s.counter)).h(24.0).font(TextStyle::new(12.0, 400.0))),
            region("timeline", || {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("outer")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                80,
                                32.0,
                                |_: &State, i| {
                                    Cow::Owned(if i == 1 {
                                        "group".to_owned()
                                    } else {
                                        format!("o-{i}")
                                    })
                                },
                                |s: &State, i| {
                                    s.outer_builds.set(s.outer_builds.get() + 1);
                                    if i == 0 {
                                        let note = *s.outer_note;
                                        return row()
                                            .w_full()
                                            .h(32.0)
                                            .child(text(format!("Outer-0 note={note}")).font(TextStyle::new(12.0, 400.0)));
                                    }
                                    if i == 1 {
                                        let inner = col()
                                            .key("inner")
                                            .w_full()
                                            .growth(GrowthSpec::default())
                                            .virtual_rows(
                                                60,
                                                22.0,
                                                |_: &State, j| Cow::Owned(format!("step-{j}")),
                                                |s: &State, j| {
                                                    s.inner_builds.set(s.inner_builds.get() + 1);
                                                    let note = if j == 0 { *s.inner_note } else { 0 };
                                                    let mb = Rc::clone(&s.inner_memo_builds);
                                                    memo(&format!("step-memo-{j}"), note, move || {
                                                        mb.set(mb.get() + 1);
                                                        row()
                                                            .w_full()
                                                            .h(22.0)
                                                            .child(text(format!("Step-{j} n={note}")).font(TextStyle::new(12.0, 400.0)))
                                                    })
                                                },
                                            );
                                        return col()
                                            .w_full()
                                            .child(row().key("ghdr").w_full().h(24.0).child(text("Group").font(TextStyle::new(12.0, 400.0))))
                                            .child(inner);
                                    }
                                    let mb = Rc::clone(&s.outer_memo_builds);
                                    memo(&format!("outer-memo-{i}"), 1u32, move || {
                                        mb.set(mb.get() + 1);
                                        row().w_full().h(32.0).child(text(format!("Outer-{i}")).font(TextStyle::new(12.0, 400.0)))
                                    })
                                },
                            ),
                    )
            }),
        ])
    }

    let state = State {
        counter: Tracked::new(0),
        outer_note: Tracked::new(0),
        inner_note: Tracked::new(0),
        outer_builds: Rc::new(Cell::new(0)),
        inner_builds: Rc::new(Cell::new(0)),
        outer_memo_builds: Rc::new(Cell::new(0)),
        inner_memo_builds: Rc::new(Cell::new(0)),
    };
    let mut rt = Runtime::new(state, view, (420.0, 260.0), Env::new(true, 1.0));
    settle(&mut rt);

    let inner_path = find_virtual_ending(&rt, "/inner");
    assert!(rt.commit.virtuals[&inner_path].nested, "shared-scroll inner list must be marked nested");

    // Warm-up commit ensures flattened caches are populated, then verify repeated unrelated
    // App::view() commits do zero outer/inner row rebuilds and never prune or evict memos.
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    rt.state.outer_builds.set(0);
    rt.state.inner_builds.set(0);
    rt.state.outer_memo_builds.set(0);
    rt.state.inner_memo_builds.set(0);

    for _ in 0..8 {
        rt.update(|s, _| *s.counter += 1);
        rt.frame(1.0 / 60.0);
        assert!(rt.commit.virtuals.contains_key(&inner_path), "kept nested list must stay live in commit.virtuals");
        assert!(!rt.commit.recent_virtuals.contains_key(&inner_path), "kept nested list must not be parked");
    }
    assert_eq!(rt.state.outer_builds.get(), 0, "unrelated commits must not rebuild outer virtual_rows");
    assert_eq!(rt.state.inner_builds.get(), 0, "unrelated commits must not rebuild nested virtual_rows");
    assert_eq!(rt.state.outer_memo_builds.get(), 0, "outer row memos must stay cached");
    assert_eq!(rt.state.inner_memo_builds.get(), 0, "nested row memos must stay cached");

    // Trigger an outer-only row read change: row closures rerun, yet nested row memos must still
    // be alive in MemoCache because `keep_rows` retained them across the 8 kept commits.
    rt.update(|s, _| *s.outer_note = 7);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.outer_builds.get() > 0, "outer row read change must rebuild outer rows");
    assert!(has_text(&rt, "Outer-0 note=7"));
    assert_eq!(rt.state.inner_memo_builds.get(), 0, "nested row memos must survive kept commits via keep_rows");

    // Mutating a Tracked cell read only inside the nested list's row builder must invalidate.
    rt.state.outer_builds.set(0);
    rt.state.inner_builds.set(0);
    rt.state.inner_memo_builds.set(0);
    rt.update(|s, _| *s.inner_note = 42);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.inner_builds.get() > 0, "nested Tracked read change must rebuild nested rows");
    assert_eq!(rt.state.inner_memo_builds.get(), 1, "only step-0 memo version changed");
    assert!(has_text(&rt, "Step-0 n=42"));

    // Next unrelated commit goes right back to zero rebuilds.
    settle(&mut rt);
    rt.state.outer_builds.set(0);
    rt.state.inner_builds.set(0);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0);
    assert_eq!(rt.state.inner_builds.get(), 0);

    // Scrolling the outer list far past the group row unmounts and prunes/parks the nested list.
    let scroll_path = rt.commit.virtuals[&inner_path].scroll_path.clone();
    let scroll_id = rt.tree.path_ids[scroll_path.as_str()];
    rt.scroll.scrolls.get_mut(&scroll_id).unwrap().offset = 3200.0;
    rt.update(|s, _| *s.counter += 1);
    settle(&mut rt);
    assert!(
        !rt.commit.virtuals.contains_key(&inner_path),
        "unmounting outer row holding nested virtual_rows must prune nested list from commit.virtuals",
    );
}

#[test]
fn nested_virtual_rows_independent_and_scroll_xy_keep_and_invalidate_on_scroll() {
    struct State {
        counter: Tracked<u32>,
        outer_builds: Rc<Cell<usize>>,
        log_builds: Rc<Cell<usize>>,
        diff_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            region("hdr", || text(format!("c={}", *s.counter)).h(20.0).font(TextStyle::new(12.0, 400.0))),
            region("body", || {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("outer")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                20,
                                40.0,
                                |_: &State, i| Cow::Owned(format!("card-{i}")),
                                |s: &State, i| {
                                    s.outer_builds.set(s.outer_builds.get() + 1);
                                    if i == 0 {
                                        return col()
                                            .key("log-vp")
                                            .w_full()
                                            .h(120.0)
                                            .scroll(ScrollSpec { stick_bottom: false })
                                            .child(
                                                col()
                                                    .key("log")
                                                    .w_full()
                                                    .growth(GrowthSpec::default())
                                                    .virtual_rows(
                                                        120,
                                                        20.0,
                                                        |_: &State, j| Cow::Owned(format!("l-{j}")),
                                                        |s: &State, j| {
                                                            s.log_builds.set(s.log_builds.get() + 1);
                                                            text(format!("Log {j}")).h(20.0).font(TextStyle::new(11.0, 400.0))
                                                        },
                                                    ),
                                            );
                                    }
                                    if i == 1 {
                                        return col()
                                            .key("diff-vp")
                                            .w_full()
                                            .h(120.0)
                                            .scroll(ScrollSpec { stick_bottom: false })
                                            .scroll_xy()
                                            .child(
                                                col()
                                                    .key("diff")
                                                    .min_w(900.0)
                                                    .growth(GrowthSpec::default())
                                                    .virtual_rows(
                                                        80,
                                                        20.0,
                                                        |_: &State, j| Cow::Owned(format!("d-{j}")),
                                                        |s: &State, j| {
                                                            s.diff_builds.set(s.diff_builds.get() + 1);
                                                            text(format!("Diff line {j}")).h(20.0).font(TextStyle::new(11.0, 400.0))
                                                        },
                                                    ),
                                            );
                                    }
                                    text(format!("Card {i}")).h(40.0).font(TextStyle::new(12.0, 400.0))
                                },
                            ),
                    )
            }),
        ])
    }

    let mut rt = Runtime::new(
        State {
            counter: Tracked::new(0),
            outer_builds: Rc::new(Cell::new(0)),
            log_builds: Rc::new(Cell::new(0)),
            diff_builds: Rc::new(Cell::new(0)),
        },
        view,
        (460.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let log_path = find_virtual_ending(&rt, "/log");
    let diff_path = find_virtual_ending(&rt, "/diff");
    assert!(!rt.commit.virtuals[&log_path].nested, "independent inner scroll list is not nested");
    assert!(!rt.commit.virtuals[&diff_path].nested, "scroll_xy inner diff list is not nested");

    // Warm-up Rebuild after settle's Remount overscan fills so flattened caches are recorded.
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);

    rt.state.outer_builds.set(0);
    rt.state.log_builds.set(0);
    rt.state.diff_builds.set(0);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0, "outer kept with independent + scroll_xy nested lists");
    assert_eq!(rt.state.log_builds.get(), 0, "independent nested log list kept");
    assert_eq!(rt.state.diff_builds.get(), 0, "scroll_xy nested diff list kept");

    // Horizontal scroll inside vertical `scroll_xy` diff list keeps all windows unchanged.
    let diff_scroll_id = rt.tree.path_ids[rt.commit.virtuals[&diff_path].scroll_path.as_str()];
    rt.scroll.scrolls.get_mut(&diff_scroll_id).unwrap().x.offset = 180.0;
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0, "horizontal scroll inside vertical scroll_xy nested list keeps outer");
    assert_eq!(rt.state.log_builds.get(), 0);
    assert_eq!(rt.state.diff_builds.get(), 0);

    // Scroll the independent inner log container and bump counter on the same frame so Rebuild
    // runs `keeps_windows` against the new inner scroll offset.
    let log_scroll_path = rt.commit.virtuals[&log_path].scroll_path.clone();
    let log_scroll_id = rt.tree.path_ids[log_scroll_path.as_str()];
    rt.scroll.scrolls.get_mut(&log_scroll_id).unwrap().offset = 1200.0;
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.log_builds.get() > 0, "scrolling independent nested list must invalidate and rebuild it");
    assert!(
        rt.commit.virtuals[&log_path].range.start > 15,
        "nested log window moved after scroll: {:?}",
        rt.commit.virtuals[&log_path].range,
    );

    // After settling at the new inner scroll offset (+ warm-up Rebuild), unrelated commits return to 0 rebuilds.
    settle(&mut rt);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    rt.state.outer_builds.set(0);
    rt.state.log_builds.set(0);
    rt.state.diff_builds.set(0);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0);
    assert_eq!(rt.state.log_builds.get(), 0);
    assert_eq!(rt.state.diff_builds.get(), 0);
}

#[test]
fn keeps_list_window_keeps_nested_virtual_rows_when_sibling_list_scrolls() {
    struct TwoLists {
        counter: Tracked<u32>,
        builds_a: Rc<Cell<usize>>,
        builds_b: Rc<Cell<usize>>,
        builds_b_inner: Rc<Cell<usize>>,
    }

    fn view(s: &TwoLists, _: &mut Cx<TwoLists>) -> El {
        col().w_full().h_full().children([
            region("hdr", || text(format!("c={}", *s.counter)).h(20.0).font(TextStyle::new(12.0, 400.0))),
            region("both", || {
                row().w_full().grow(1.0).min_h(0.0).children([
                    col().key("sc-a").grow(1.0).h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                        col().key("la").w_full().growth(GrowthSpec::default()).virtual_rows(
                            200,
                            24.0,
                            |_: &TwoLists, i| Cow::Owned(format!("a-{i}")),
                            |s: &TwoLists, i| {
                                s.builds_a.set(s.builds_a.get() + 1);
                                text(format!("A {i}")).h(24.0).font(TextStyle::new(12.0, 400.0))
                            },
                        ),
                    ),
                    col().key("sc-b").grow(1.0).h_full().scroll(ScrollSpec { stick_bottom: false }).child(
                        col().key("lb").w_full().growth(GrowthSpec::default()).virtual_rows(
                            20,
                            100.0,
                            |_: &TwoLists, i| Cow::Owned(format!("b-{i}")),
                            |s: &TwoLists, i| {
                                s.builds_b.set(s.builds_b.get() + 1);
                                if i == 0 {
                                    return col()
                                        .key("bi-vp")
                                        .w_full()
                                        .h(100.0)
                                        .scroll(ScrollSpec { stick_bottom: false })
                                        .child(
                                            col()
                                                .key("bi")
                                                .w_full()
                                                .growth(GrowthSpec::default())
                                                .virtual_rows(
                                                    120,
                                                    20.0,
                                                    |_: &TwoLists, j| Cow::Owned(format!("bi-{j}")),
                                                    |s: &TwoLists, j| {
                                                        s.builds_b_inner.set(s.builds_b_inner.get() + 1);
                                                        text(format!("BI {j}")).h(20.0).font(TextStyle::new(11.0, 400.0))
                                                    },
                                                ),
                                        );
                                }
                                text(format!("B {i}")).h(30.0).font(TextStyle::new(12.0, 400.0))
                            },
                        ),
                    ),
                ])
            }),
        ])
    }

    let mut rt = Runtime::new(
        TwoLists {
            counter: Tracked::new(0),
            builds_a: Rc::new(Cell::new(0)),
            builds_b: Rc::new(Cell::new(0)),
            builds_b_inner: Rc::new(Cell::new(0)),
        },
        view,
        (520.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let la_path = find_virtual_ending(&rt, "/la");
    let bi_path = find_virtual_ending(&rt, "/bi");
    let sa_id = rt.tree.path_ids[rt.commit.virtuals[&la_path].scroll_path.as_str()];

    // Warm-up Rebuild after settle's Remount overscan fills records `flattened_lists` for `la` and `lb`.
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);

    // Scroll sibling list A + bump counter on the same frame so `both` expands and `lb` runs
    // `keeps_list_window` while hosting nested `bi`.
    rt.state.builds_a.set(0);
    rt.state.builds_b.set(0);
    rt.state.builds_b_inner.set(0);
    rt.scroll.scrolls.get_mut(&sa_id).unwrap().offset = 1800.0;
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.builds_a.get() > 0, "scrolled sibling list A rebuilt");
    assert_eq!(rt.state.builds_b.get(), 0, "keeps_list_window must keep stationary list B with nested list");
    assert_eq!(rt.state.builds_b_inner.get(), 0, "nested list inside kept list B must not rebuild");
    assert!(rt.commit.virtuals.contains_key(&bi_path), "nested list B-inner stayed live");

    // Now settle (+ warm-up Rebuild) and scroll `bi` + bump counter: `lb` & `bi` must rebuild while sibling `la` stays kept.
    settle(&mut rt);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    let sbi_id = rt.tree.path_ids[rt.commit.virtuals[&bi_path].scroll_path.as_str()];
    rt.state.builds_a.set(0);
    rt.state.builds_b.set(0);
    rt.state.builds_b_inner.set(0);
    rt.scroll.scrolls.get_mut(&sbi_id).unwrap().offset = 1100.0;
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.builds_a.get(), 0, "stationary sibling list A kept when B's nested list scrolled");
    assert!(rt.state.builds_b_inner.get() > 0, "scrolled nested list B-inner rebuilt");
    assert!(rt.commit.virtuals[&bi_path].range.start > 15);
}

#[test]
fn nested_virtual_rows_known_heights_all_none_and_unversioned_keys_invalidate() {
    struct State {
        counter: Tracked<u32>,
        use_tall: Tracked<bool>,
        key_gen: Tracked<u32>,
        outer_builds: Rc<Cell<usize>>,
        heights_builds: Rc<Cell<usize>>,
        keys_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            region("hdr", || text(format!("c={}", *s.counter)).h(20.0).font(TextStyle::new(12.0, 400.0))),
            region("pane", || {
                col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("outer").w_full().growth(GrowthSpec::default()).virtual_rows(
                        2,
                        100.0,
                        |_: &State, i| Cow::Owned(format!("r-{i}")),
                        |s: &State, i| {
                            s.outer_builds.set(s.outer_builds.get() + 1);
                            if i == 0 {
                                col().key("h-vp").w_full().h(100.0).scroll(ScrollSpec { stick_bottom: false }).child(
                                    col()
                                        .key("h-inner")
                                        .w_full()
                                        .growth(GrowthSpec::default())
                                        .virtual_rows(
                                            80,
                                            20.0,
                                            |_: &State, j| Cow::Owned(format!("h-{j}")),
                                            |s: &State, j| {
                                                s.heights_builds.set(s.heights_builds.get() + 1);
                                                text(format!("H {j}")).h(20.0).font(TextStyle::new(11.0, 400.0))
                                            },
                                        )
                                        .virtual_row_heights(|s: &State, _| if *s.use_tall { Some(60.0) } else { None })
                                        .virtual_row_heights_version(1),
                                )
                            } else {
                                col().key("k-vp").w_full().h(100.0).scroll(ScrollSpec { stick_bottom: false }).child(
                                    col()
                                        .key("k-inner")
                                        .w_full()
                                        .growth(GrowthSpec::default())
                                        .virtual_rows(
                                            10,
                                            20.0,
                                            |s: &State, j| Cow::Owned(format!("kg-{}-{j}", *s.key_gen)),
                                            |s: &State, j| {
                                                s.keys_builds.set(s.keys_builds.get() + 1);
                                                text(format!("K {j}")).h(20.0).font(TextStyle::new(11.0, 400.0))
                                            },
                                        ),
                                )
                            }
                        },
                    ),
                )
            }),
        ])
    }

    let mut rt = Runtime::new(
        State {
            counter: Tracked::new(0),
            use_tall: Tracked::new(false),
            key_gen: Tracked::new(0),
            outer_builds: Rc::new(Cell::new(0)),
            heights_builds: Rc::new(Cell::new(0)),
            keys_builds: Rc::new(Cell::new(0)),
        },
        view,
        (400.0, 280.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let h_path = find_virtual_ending(&rt, "/h-inner");
    let k_path = find_virtual_ending(&rt, "/k-inner");
    assert!(!rt.commit.virtuals[&h_path].has_known_heights(), "all-None callback leaves known vec empty");
    let extent_before = rt.commit.virtuals[&h_path].extent();

    // Warm-up Rebuild after settle's Remount overscan fills so flattened cache is recorded.
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);

    // Unrelated commit keeps everything (even with versioned all-None virtual_row_heights!).
    rt.state.outer_builds.set(0);
    rt.state.heights_builds.set(0);
    rt.state.keys_builds.set(0);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0);
    assert_eq!(rt.state.heights_builds.get(), 0);
    assert_eq!(rt.state.keys_builds.get(), 0);

    // Flip `use_tall` without bumping `virtual_row_heights_version`: stamp read change must invalidate.
    rt.update(|s, _| *s.use_tall = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.commit.virtuals[&h_path].has_known_heights(), "flipping Tracked read in virtual_row_heights must re-sync");
    assert!(rt.commit.virtuals[&h_path].extent() > extent_before + 1000.0);

    // Unrelated commit while `use_tall == true` keeps again.
    settle(&mut rt);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    rt.state.outer_builds.set(0);
    rt.state.heights_builds.set(0);
    rt.state.keys_builds.set(0);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0);
    assert_eq!(rt.state.heights_builds.get(), 0);
    assert_eq!(rt.state.keys_builds.get(), 0);

    // Bump `key_gen` (read only by `k-inner`'s unversioned key closure): must invalidate and rekey.
    rt.update(|s, _| *s.key_gen = 1);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.keys_builds.get() > 0, "unversioned nested key change must invalidate");
    assert_eq!(rt.commit.virtuals[&k_path].keys[0], "kg-1-0");
}

#[test]
fn deeply_nested_three_levels_keep_and_offscreen_focus_rebuilds_and_outer_sticky_invalidates() {
    struct State {
        counter: Tracked<u32>,
        deep_note: Tracked<u32>,
        sticky_outer: Tracked<bool>,
        edit: Tracked<TextEdit>,
        outer_builds: Rc<Cell<usize>>,
        mid_builds: Rc<Cell<usize>>,
        deep_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let sticky = *s.sticky_outer;
        col().w_full().h_full().children([
            region("hdr", || text(format!("c={}", *s.counter)).h(20.0).font(TextStyle::new(12.0, 400.0))),
            col().key("root-vp").w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: sticky }).child(
                region("tl", || {
                    col().w_full().growth(GrowthSpec::default()).virtual_rows(
                        2,
                        180.0,
                        |_: &State, i| Cow::Owned(format!("o-{i}")),
                        |s: &State, i| {
                            s.outer_builds.set(s.outer_builds.get() + 1);
                            if i == 0 {
                                col().w_full().h(140.0).scroll(ScrollSpec { stick_bottom: false }).child(
                                    col().key("mid").w_full().growth(GrowthSpec::default()).virtual_rows(
                                        4,
                                        60.0,
                                        |_: &State, m| Cow::Owned(format!("m-{m}")),
                                        |s: &State, m| {
                                            s.mid_builds.set(s.mid_builds.get() + 1);
                                            if m == 0 {
                                                col().w_full().child(
                                                    col().key("deep").w_full().growth(GrowthSpec::default()).virtual_rows(
                                                        120,
                                                        20.0,
                                                        |_: &State, d| Cow::Owned(format!("d-{d}")),
                                                        |s: &State, d| {
                                                            s.deep_builds.set(s.deep_builds.get() + 1);
                                                            if d == 0 {
                                                                let note = *s.deep_note;
                                                                row().h(20.0).children([
                                                                    text(format!("Deep={note}")).font(TextStyle::new(11.0, 400.0)).color(Color::WHITE),
                                                                    text_input(&s.edit, TextStyle::new(11.0, 400.0))
                                                                        .key("deep-inp")
                                                                        .label("Deep input")
                                                                        .w(100.0)
                                                                        .on_edit(|s: &mut State| &mut *s.edit),
                                                                ])
                                                            } else {
                                                                text(format!("D {d}")).h(20.0).font(TextStyle::new(11.0, 400.0))
                                                            }
                                                        },
                                                    ),
                                                )
                                            } else {
                                                text(format!("M {m}")).h(24.0).font(TextStyle::new(11.0, 400.0))
                                            }
                                        },
                                    ),
                                )
                            } else {
                                col().w_full().child(
                                    col().key("shared-inner").w_full().growth(GrowthSpec::default()).virtual_rows(
                                        10,
                                        20.0,
                                        |_: &State, k| Cow::Owned(format!("s-{k}")),
                                        |_: &State, k| text(format!("S {k}")).h(20.0).font(TextStyle::new(11.0, 400.0)),
                                    ),
                                )
                            }
                        },
                    )
                }),
            ),
        ])
    }

    let mut rt = Runtime::new(
        State {
            counter: Tracked::new(0),
            deep_note: Tracked::new(1),
            sticky_outer: Tracked::new(false),
            edit: Tracked::new(TextEdit::new("hi")),
            outer_builds: Rc::new(Cell::new(0)),
            mid_builds: Rc::new(Cell::new(0)),
            deep_builds: Rc::new(Cell::new(0)),
        },
        view,
        (460.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let deep_path = find_virtual_ending(&rt, "/deep");
    let mid_path = find_virtual_ending(&rt, "/mid");
    assert!(rt.commit.virtuals[&deep_path].nested, "deep shares mid's scroll viewport");
    assert!(!rt.commit.virtuals[&mid_path].nested, "mid owns its own scroll viewport");

    // Warm-up Rebuild after settle's Remount overscan fills records the flattened slice.
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);

    // Unrelated commit keeps all 3 levels.
    rt.state.outer_builds.set(0);
    rt.state.mid_builds.set(0);
    rt.state.deep_builds.set(0);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0);
    assert_eq!(rt.state.mid_builds.get(), 0);
    assert_eq!(rt.state.deep_builds.get(), 0);
    assert!(rt.commit.virtuals.contains_key(&deep_path));

    // Changing a Tracked read inside the 3rd-level list invalidates cleanly.
    rt.update(|s, _| *s.deep_note = 9);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.deep_builds.get() > 0);
    assert!(has_text(&rt, "Deep=9"));

    // Toggling `stick_bottom` on the outer scroll viewport outside the cached region invalidates.
    settle(&mut rt);
    rt.state.outer_builds.set(0);
    rt.update(|s, _| *s.sticky_outer = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.outer_builds.get() > 0, "outer scroll stick_bottom toggle must invalidate kept nested list");

    // Focus the input inside `deep` row d-0, scroll `mid-vp` far down so d-0 unmounts, then
    // trigger an unrelated Rebuild commit and confirm typing still updates the offscreen input.
    settle(&mut rt);
    rt.update(|s, _| *s.sticky_outer = false);
    settle(&mut rt);
    assert!(rt.find("deep-inp").is_some(), "deep-inp visible");
    rt.click("deep-inp");
    rt.frame(1.0 / 60.0);
    let mid_scroll_id = rt.tree.path_ids[rt.commit.virtuals[&mid_path].scroll_path.as_str()];
    rt.scroll.scrolls.get_mut(&mid_scroll_id).unwrap().offset = 1800.0;
    settle(&mut rt);
    assert!(rt.find("deep-inp").is_none(), "deep-inp scrolled offscreen");

    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text("Z".into()), mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(
        rt.state.edit.text.contains('Z'),
        "offscreen focused input inside nested virtual_rows must still accept typing: {:?}",
        rt.state.edit.text,
    );

    assert_eq!(std::mem::size_of::<El>(), 160);
    assert!(std::mem::size_of::<crate::Tx>() <= 400);
}

#[test]
fn nested_virtual_rows_inside_plain_memo_updates_on_raw_tracked_change() {
    struct State {
        counter: Tracked<u32>,
        live_val: Tracked<u32>,
        inner_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            region("hdr", || text(format!("c={}", *s.counter)).h(20.0).font(TextStyle::new(12.0, 400.0))),
            region("tl", || {
                col().w_full().grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(
                    col().key("outer").w_full().growth(GrowthSpec::default()).virtual_rows(
                        2,
                        100.0,
                        |_: &State, i| Cow::Owned(format!("o-{i}")),
                        |_: &State, i| {
                            if i == 0 {
                                // Plain `memo` pauses `Tracked` recording (`RowSource::tracked == false`).
                                memo("plain-card", 0u32, || {
                                    col().w_full().h(100.0).scroll(ScrollSpec { stick_bottom: false }).child(
                                        col().key("inner").w_full().growth(GrowthSpec::default()).virtual_rows(
                                            4,
                                            20.0,
                                            |_: &State, j| Cow::Owned(format!("r-{j}")),
                                            |s: &State, j| {
                                                s.inner_builds.set(s.inner_builds.get() + 1);
                                                let v = if j == 0 { *s.live_val } else { 0 };
                                                text(format!("Live={v}")).h(20.0).font(TextStyle::new(11.0, 400.0))
                                            },
                                        ),
                                    )
                                })
                            } else {
                                text("Other").h(30.0).font(TextStyle::new(11.0, 400.0))
                            }
                        },
                    ),
                )
            }),
        ])
    }

    let mut rt = Runtime::new(
        State {
            counter: Tracked::new(0),
            live_val: Tracked::new(1),
            inner_builds: Rc::new(Cell::new(0)),
        },
        view,
        (400.0, 260.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert!(has_text(&rt, "Live=1"));

    rt.state.inner_builds.set(0);
    rt.update(|s, _| *s.live_val = 99);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.inner_builds.get() > 0, "untracked nested RowSource inside plain memo must not be reused across Tracked change");
    assert!(has_text(&rt, "Live=99"), "nested virtual_rows inside plain memo must reflect updated Tracked value");
}

#[test]
fn shared_scroll_cross_axis_bound_change_invalidates_nested_known_heights_same_frame() {
    struct State {
        counter: Tracked<u32>,
        vp_w: Tracked<f32>,
        outer_builds: Rc<Cell<usize>>,
        inner_builds: Rc<Cell<usize>>,
        height_calls: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let w = *s.vp_w;
        col().w_full().h_full().children([
            region("hdr", || text(format!("c={}", *s.counter)).h(20.0).font(TextStyle::new(12.0, 400.0))),
            col().key("shared-vp").w(w).grow(1.0).min_h(0.0).scroll(ScrollSpec { stick_bottom: false }).child(
                region("tl", || {
                    col().w_full().growth(GrowthSpec::default()).virtual_rows(
                        1,
                        100.0,
                        |_: &State, _| Cow::Borrowed("o-0"),
                        |s: &State, _| {
                            s.outer_builds.set(s.outer_builds.get() + 1);
                            col().w_full().child(
                                col()
                                    .key("shared-h")
                                    .w_full()
                                    .growth(GrowthSpec::default())
                                    .virtual_rows(
                                        12,
                                        20.0,
                                        |_: &State, j| Cow::Owned(format!("sh-{j}")),
                                        |s: &State, j| {
                                            s.inner_builds.set(s.inner_builds.get() + 1);
                                            text(format!("SH {j}")).h(20.0).font(TextStyle::new(11.0, 400.0))
                                        },
                                    )
                                    .virtual_row_heights(|s: &State, _| {
                                        s.height_calls.set(s.height_calls.get() + 1);
                                        Some(24.0)
                                    })
                                    .virtual_row_heights_version(1),
                            )
                        },
                    )
                }),
            ),
        ])
    }

    let mut rt = Runtime::new(
        State {
            counter: Tracked::new(0),
            vp_w: Tracked::new(400.0),
            outer_builds: Rc::new(Cell::new(0)),
            inner_builds: Rc::new(Cell::new(0)),
            height_calls: Rc::new(Cell::new(0)),
        },
        view,
        (480.0, 300.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);

    // Unrelated commit keeps outer, inner, and known-heights stamp.
    rt.state.outer_builds.set(0);
    rt.state.inner_builds.set(0);
    rt.state.height_calls.set(0);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0);
    assert_eq!(rt.state.inner_builds.get(), 0);
    assert_eq!(rt.state.height_calls.get(), 0);

    // Non-relayout explicit width change on the shared outer scroll container must invalidate on
    // frame N (not frame N+1).
    rt.update(|s, _| *s.vp_w = 280.0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.height_calls.get() > 0, "shared outer scroll cross-axis bound change must re-sync virtual_row_heights on frame N");
}

#[test]
fn nested_independent_pinned_virtual_rows_keeps_deferred_fill_across_outer_keep_check() {
    struct State {
        counter: Tracked<u32>,
        tab: Tracked<usize>,
        outer_builds: Rc<Cell<usize>>,
        inner_builds: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().children([
            region("hdr", || text(format!("c={}", *s.counter)).h(20.0).font(TextStyle::new(12.0, 400.0))),
            region("pane", || {
                col()
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("outer")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                10,
                                320.0,
                                |_: &State, i| Cow::Owned(format!("o-{i}")),
                                |s: &State, i| {
                                    s.outer_builds.set(s.outer_builds.get() + 1);
                                    if i == 0 {
                                        let tab = *s.tab;
                                        return col()
                                            .key(format!("inner-scroll-{tab}"))
                                            .w_full()
                                            .h(300.0)
                                            .scroll(ScrollSpec { stick_bottom: true })
                                            .child(
                                                col()
                                                    .key(format!("inner-{tab}"))
                                                    .w_full()
                                                    .growth(GrowthSpec::default())
                                                    .virtual_rows(
                                                        100,
                                                        30.0,
                                                        move |_: &State, j| Cow::Owned(format!("t{tab}-r{j}")),
                                                        move |s: &State, j| {
                                                            s.inner_builds.set(s.inner_builds.get() + 1);
                                                            text(format!("T{tab} R{j}")).h(30.0).font(TextStyle::new(11.0, 400.0))
                                                        },
                                                    ),
                                            );
                                    }
                                    text(format!("Outer {i}")).h(32.0).font(TextStyle::new(11.0, 400.0))
                                },
                            ),
                    )
            }),
        ])
    }

    let mut rt = Runtime::new(
        State {
            counter: Tracked::new(0),
            tab: Tracked::new(0),
            outer_builds: Rc::new(Cell::new(0)),
            inner_builds: Rc::new(Cell::new(0)),
        },
        view,
        (480.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Switch nested pinned tab with tx.settle(): Frame 1 mounts visible (90..100) + guard (89).
    rt.update(|s, tx| {
        *s.tab = 1;
        tx.settle();
    });
    assert!(rt.frame(1.0 / 120.0), "nested pinned list schedules incremental fill");
    let inner_path = find_virtual_ending(&rt, "/inner-1");
    assert_eq!(rt.commit.virtuals[&inner_path].range, 89..100);
    assert!(rt.commit.virtuals[&inner_path].has_deferred_overscan_fill());

    // Non-committing content_height probe must not consume nested OverscanFill::Deferred.
    assert!(rt.content_height() > 0.0);
    assert!(rt.commit.virtuals[&inner_path].has_deferred_overscan_fill());

    // Unrelated commit exercises keeps_windows -> precheck_nested / verify_nested_lists:
    // outer must not swallow the nested list's deferred fill, and inner advances by 0.5 vp (5 rows).
    rt.update(|s, _| *s.counter += 1);
    let anim_mid = rt.frame(1.0 / 120.0);
    assert_eq!(rt.commit.virtuals[&inner_path].range, 84..100, "nested pinned list advances incrementally across keep check");
    assert!(rt.commit.virtuals[&inner_path].has_deferred_overscan_fill());
    assert!(anim_mid, "nested pinned fill continues after unrelated commit");

    // Drive remaining frames to settle at the full 32-row floor (68..100).
    for _ in 0..10 {
        if !rt.frame(1.0 / 120.0) { break; }
    }
    assert_eq!(rt.commit.virtuals[&inner_path].range, 68..100);
    assert!(!rt.commit.virtuals[&inner_path].has_deferred_overscan_fill());
    assert_eq!(rt.commit.virtuals[&inner_path].unfilled(0.0, true), 0);

    // Once settled, unrelated commits keep both outer and nested pinned lists with 0 rebuilds.
    rt.state.outer_builds.set(0);
    rt.state.inner_builds.set(0);
    rt.update(|s, _| *s.counter += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.outer_builds.get(), 0, "settled outer list stays kept");
    assert_eq!(rt.state.inner_builds.get(), 0, "settled nested pinned list stays kept");
}
