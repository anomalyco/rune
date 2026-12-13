//! Headless tests for outermost-first `TreeOrder`, multi-list & nested virtual selection
//! (`collect_virtual_selection` and `Cmd+A` / `virtual_span_under`), nested `RowSource` on-demand
//! expansion, nearest-common-list `virtual_document_copy`, and `VirtualDocumentCopyRange` size.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use super::EndRef;
use crate::{
    Cx, El, Env, GrowthSpec, Key, KeyEvent, Mods, Runtime, ScrollSpec, SelectionCopyBudget,
    SelectionCopyStep, TextStyle, VirtualDocumentCopyRange, col, row, text,
};

fn font() -> TextStyle {
    TextStyle::new(13.0, 400.0).lh(20.0)
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..40 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn command<S: 'static>(rt: &mut Runtime<S>, c: char) {
    rt.key(KeyEvent { key: Key::Command(c), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
}

#[test]
fn virtual_document_copy_range_size_stays_within_128_bytes() {
    assert!(
        std::mem::size_of::<VirtualDocumentCopyRange>() <= 128,
        "VirtualDocumentCopyRange grew to {} bytes (> 128)",
        std::mem::size_of::<VirtualDocumentCopyRange>()
    );
}

#[test]
fn outermost_first_tree_order_never_inverts_nested_table_vs_offscreen_outer_row() {
    struct State;

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let f = font();
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(400.0)
                .h(140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("blocks")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_overscan(0.0, 0.0)
                        .virtual_rows(
                            20,
                            40.0,
                            |_: &State, i| Cow::Owned(format!("b{i}")),
                            move |_: &State, i| {
                                if i == 2 {
                                    col().w_full().child(
                                        col()
                                            .key("tbl")
                                            .w_full()
                                            .growth(GrowthSpec::default())
                                            .virtual_overscan(0.0, 0.0)
                                            .virtual_rows(
                                                6,
                                                20.0,
                                                |_: &State, r| Cow::Owned(format!("tr{r}")),
                                                move |_: &State, r| {
                                                    text(format!("cell-2-{r}"))
                                                        .key("cell")
                                                        .h(20.0)
                                                        .font(f)
                                                        .selectable(true)
                                                },
                                            ),
                                    )
                                } else {
                                    text(format!("block-{i}"))
                                        .key("body")
                                        .h(40.0)
                                        .font(f)
                                        .selectable(true)
                                }
                            },
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(State, view, (400.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Scroll so outer row 2 (with its nested table) is mounted while outer rows 0 and 10 are offscreen.
    rt.update(|_, tx| tx.scroll_to_y("vp", 80.0));
    settle(&mut rt);

    let outer_path = rt
        .commit
        .virtuals
        .keys()
        .find(|p| p.ends_with("/blocks"))
        .expect("outer virtual list")
        .clone();
    let outer_range = rt.commit.virtuals[&outer_path].range.clone();
    assert!(outer_range.contains(&2), "row 2 must be mounted: {outer_range:?}");
    assert!(!outer_range.contains(&0), "row 0 must be offscreen: {outer_range:?}");
    assert!(!outer_range.contains(&10), "row 10 must be offscreen: {outer_range:?}");

    let (core, app) = rt.split_mut();
    core.pin_offscreen_row(&app, &outer_path, 0);
    core.pin_offscreen_row(&app, &outer_path, 10);

    let off0 = core.resolve_end(&format!("{outer_path}/b0"), None).expect("offscreen row 0");
    let cell2 = core
        .resolve_end(&format!("{outer_path}/b2/tbl/tr0"), None)
        .expect("mounted nested table cell in row 2");
    let off10 = core.resolve_end(&format!("{outer_path}/b10"), None).expect("offscreen row 10");

    assert!(matches!(off0, EndRef::Offscreen(..)));
    assert!(matches!(cell2, EndRef::Mounted(..)));
    assert!(matches!(off10, EndRef::Offscreen(..)));

    assert!(
        core.tree_order(off0) < core.tree_order(cell2),
        "outer row 0 must precede nested table cell in outer row 2"
    );
    assert!(
        core.tree_order(cell2) < core.tree_order(off10),
        "mounted nested table cell in outer row 2 must precede offscreen outer row 10"
    );
}

#[test]
fn multi_list_cmd_a_and_collect_across_para_table_a_para_table_b() {
    const TABLE_ROWS: usize = 30;
    struct State;

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let f = font();
        let make_table = |key: &'static str, tag: &'static str| {
            col().key(format!("{key}_x")).w(360.0).scroll_x().child(
                col()
                    .key(key)
                    .w(420.0)
                    .growth(GrowthSpec::default())
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows(
                        TABLE_ROWS,
                        24.0,
                        move |_: &State, i| Cow::Owned(format!("{tag}{i}")),
                        move |_: &State, i| {
                            row().w(420.0).h(24.0).children([
                                text(format!("{tag}L-{i:02}")).key("c0").w(210.0).font(f).selectable(true),
                                text(format!("{tag}R-{i:02}")).key("c1").w(210.0).font(f).selectable(true),
                            ])
                        },
                    ),
            )
        };
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(360.0)
                .h(200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col().key("doc").w_full().selection_group(true).children([
                        text("Intro paragraph").key("p0").h(24.0).font(f).selectable(true),
                        make_table("tbl_a", "A"),
                        text("Middle paragraph").key("p1").h(24.0).font(f).selectable(true),
                        make_table("tbl_b", "B"),
                    ]),
                ),
        )
    }

    let mut rt = Runtime::new(State, view, (360.0, 200.0), Env::new(true, 1.0));
    let clipboard = crate::clipboard::memory();
    rt.use_clipboard(&clipboard);
    settle(&mut rt);

    // Scroll into the middle paragraph so Table A's head and Table B's tail are both unmounted.
    rt.update(|_, tx| tx.scroll_to_y("vp", 680.0));
    settle(&mut rt);

    let a_path = rt.commit.virtuals.keys().find(|p| p.ends_with("/tbl_a")).unwrap().clone();
    let b_path = rt.commit.virtuals.keys().find(|p| p.ends_with("/tbl_b")).unwrap().clone();
    assert!(rt.commit.virtuals[&a_path].range.start > 0, "Table A head must be unmounted");
    assert!(
        rt.commit.virtuals[&b_path].range.end < TABLE_ROWS,
        "Table B tail must be unmounted: {:?}",
        rt.commit.virtuals[&b_path].range
    );

    // Cmd+A (`select_all_text`) must span from Intro paragraph through the unmounted last row of Table B.
    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(1.0 / 60.0);

    let mut expected = vec!["Intro paragraph".to_owned()];
    for i in 0..TABLE_ROWS {
        expected.push(format!("AL-{i:02}\tAR-{i:02}"));
    }
    expected.push("Middle paragraph".to_owned());
    for i in 0..TABLE_ROWS {
        expected.push(format!("BL-{i:02}\tBR-{i:02}"));
    }
    let expected = expected.join("\n");

    assert_eq!(rt.selected_text().as_deref(), Some(expected.as_str()));
    command(&mut rt, 'c');
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(expected.as_str()));
}

#[test]
fn unmounted_outer_row_expands_nested_row_source_on_cmd_a_and_copy() {
    struct State;

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let f = font();
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(400.0)
                .h(140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("outer")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_overscan(0.0, 0.0)
                        .virtual_rows(
                            20,
                            30.0,
                            |_: &State, i| Cow::Owned(format!("o{i}")),
                            move |_: &State, i| {
                                if i == 0 || i == 19 {
                                    col().w_full().child(
                                        col()
                                            .key("nested_tbl")
                                            .w_full()
                                            .growth(GrowthSpec::default())
                                            .virtual_overscan(0.0, 0.0)
                                            .virtual_rows(
                                                3,
                                                20.0,
                                                move |_: &State, r| Cow::Owned(format!("n{i}_{r}")),
                                                move |_: &State, r| {
                                                    text(format!("nested-{i}-{r}"))
                                                        .key("cell")
                                                        .h(20.0)
                                                        .font(f)
                                                        .selectable(true)
                                                },
                                            ),
                                    )
                                } else {
                                    text(format!("outer-{i}")).key("body").h(30.0).font(f).selectable(true)
                                }
                            },
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(State, view, (400.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Scroll to the middle so both row 0 and row 19 (which contain nested RowSource tables) are unmounted.
    rt.update(|_, tx| tx.scroll_to_y("vp", 300.0));
    settle(&mut rt);

    let outer_path = rt.commit.virtuals.keys().find(|p| p.ends_with("/outer")).unwrap().clone();
    let range = rt.commit.virtuals[&outer_path].range.clone();
    assert!(!range.contains(&0) && !range.contains(&19), "both outer endpoint rows must be unmounted: {range:?}");

    rt.update(|_, tx| tx.select_all_text("outer"));
    rt.frame(1.0 / 60.0);

    let mut expected = vec![
        "nested-0-0".to_owned(),
        "nested-0-1".to_owned(),
        "nested-0-2".to_owned(),
    ];
    for i in 1..19 {
        expected.push(format!("outer-{i}"));
    }
    expected.extend([
        "nested-19-0".to_owned(),
        "nested-19-1".to_owned(),
        "nested-19-2".to_owned(),
    ]);
    let expected = expected.join("\n");

    assert_eq!(rt.selected_text().as_deref(), Some(expected.as_str()));
}

#[test]
fn document_copy_resolves_common_enclosing_virtual_list_for_nested_and_outer_endpoints() {
    struct State {
        copied: Rc<RefCell<Option<VirtualDocumentCopyRange>>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let f = font();
        let copied = Rc::clone(&s.copied);
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(400.0)
                .h(160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("doc")
                        .w_full()
                        .selection_group(true)
                        .virtual_document_copy(7, move |range| {
                            *copied.borrow_mut() = Some(range.clone());
                            Some(format!(
                                "DOC:{}:{}..{}",
                                range.list_path(),
                                range.start().row_key(),
                                range.end().row_key()
                            ))
                        })
                        .child(
                            col()
                                .key("blocks")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.0, 0.0)
                                .virtual_rows(
                                    25,
                                    32.0,
                                    |_: &State, i| Cow::Owned(format!("b{i}")),
                                    move |_: &State, i| {
                                        if i == 1 {
                                            col().w_full().child(
                                                col()
                                                    .key("tbl")
                                                    .w_full()
                                                    .growth(GrowthSpec::default())
                                                    .virtual_overscan(0.0, 0.0)
                                                    .virtual_rows(
                                                        5,
                                                        20.0,
                                                        |_: &State, r| Cow::Owned(format!("tr{r}")),
                                                        move |_: &State, r| {
                                                            text(format!("tbl-cell-{r}"))
                                                                .key("cell")
                                                                .h(20.0)
                                                                .font(f)
                                                                .selectable(true)
                                                        },
                                                    ),
                                            )
                                        } else {
                                            text(format!("para-{i}"))
                                                .key("body")
                                                .h(32.0)
                                                .font(f)
                                                .selectable(true)
                                        }
                                    },
                                ),
                        ),
                ),
        )
    }

    let copied = Rc::new(RefCell::new(None));
    let mut rt = Runtime::new(
        State { copied: Rc::clone(&copied) },
        view,
        (400.0, 160.0),
        Env::new(true, 1.0),
    );
    let clipboard = crate::clipboard::memory();
    rt.use_clipboard(&clipboard);
    settle(&mut rt);

    let outer_path = rt.commit.virtuals.keys().find(|p| p.ends_with("/blocks")).unwrap().clone();
    assert!(rt.commit.virtuals[&outer_path].range.contains(&1));
    assert!(!rt.commit.virtuals[&outer_path].range.contains(&20));

    // Select from a mounted cell inside nested `tbl` (in outer row `b1`) to offscreen outer row `b20`.
    {
        let (core, app) = rt.split_mut();
        core.pin_offscreen_row(&app, &outer_path, 20);
        let cell = core
            .resolve_end(&format!("{outer_path}/b1/tbl/tr0"), None)
            .expect("nested cell");
        let off20 = core
            .resolve_end(&format!("{outer_path}/b20"), None)
            .expect("offscreen row 20");
        core.select_span_ends(cell, off20);
    }

    let range = rt
        .virtual_document_selection()
        .expect("nested-to-outer selection must resolve against common outer virtual list");
    assert_eq!(range.revision(), 7);
    assert_eq!(range.list_path(), "blocks");
    assert!(!range.backward());
    assert_eq!(range.start().row_index(), 1);
    assert_eq!(range.start().row_key(), "b1");
    assert_eq!(range.start().child_path(), "tbl/tr0");
    assert_eq!(range.end().row_index(), 20);
    assert_eq!(range.end().row_key(), "b20");
    assert_eq!(range.end().child_path(), "");

    command(&mut rt, 'c');
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("DOC:blocks:b1..b20"));
    assert!(copied.borrow().is_some());
}

#[test]
fn multi_list_incremental_copy_steps_budgeted_and_honors_caller_caps() {
    const TABLE_ROWS: usize = 20;
    struct State;

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let f = font();
        let make_table = |key: &'static str, tag: &'static str| {
            col().key(format!("{key}_x")).w(360.0).scroll_x().child(
                col()
                    .key(key)
                    .w(420.0)
                    .growth(GrowthSpec::default())
                    .virtual_overscan(0.0, 0.0)
                    .virtual_rows(
                        TABLE_ROWS,
                        24.0,
                        move |_: &State, i| Cow::Owned(format!("{tag}{i}")),
                        move |_: &State, i| {
                            row().w(420.0).h(24.0).children([
                                text(format!("{tag}L-{i:02}")).key("c0").w(210.0).font(f).selectable(true),
                                text(format!("{tag}R-{i:02}")).key("c1").w(210.0).font(f).selectable(true),
                            ])
                        },
                    ),
            )
        };
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(360.0)
                .h(180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col().key("doc").w_full().selection_group(true).children([
                        text("Intro").key("p0").h(24.0).font(f).selectable(true),
                        make_table("tbl_a", "A"),
                        text("Mid").key("p1").h(24.0).font(f).selectable(true),
                        make_table("tbl_b", "B"),
                    ]),
                ),
        )
    }

    let mut rt = Runtime::new(State, view, (360.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_y("vp", 460.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.select_all_text("doc"));
    rt.frame(1.0 / 60.0);

    let expected = rt.selected_text().expect("selected text");

    // 1. Step-by-step budget yields multiple Pending steps across both tables before completing.
    let mut job = rt.begin_selection_copy().expect("multi-list incremental copy job");
    let mut pending_steps = 0usize;
    let mut prev_rows = 0usize;
    let completed = loop {
        match rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(5)) {
            SelectionCopyStep::Pending(p) => {
                pending_steps += 1;
                assert_eq!(p.total_rows, TABLE_ROWS * 2);
                assert!(p.rows_processed >= prev_rows);
                prev_rows = p.rows_processed;
            }
            SelectionCopyStep::Complete(res) => break res,
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    };
    assert!(pending_steps >= 4, "multi-list copy must advance incrementally, got {pending_steps} pending steps");
    assert_eq!(completed.text(), expected.as_str());
    assert!(!completed.truncated());

    // 2. Caller unbuilt-row cap stops early with row_limit_reached().
    let mut row_capped = rt
        .begin_selection_copy()
        .expect("row-capped job")
        .with_max_unbuilt_rows(4);
    let row_res = loop {
        match rt.step_selection_copy(&mut row_capped, SelectionCopyBudget::rows(2)) {
            SelectionCopyStep::Pending(_) => {}
            SelectionCopyStep::Complete(res) => break res,
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    };
    assert!(row_res.truncated() && row_res.row_limit_reached() && !row_res.byte_limit_reached());
    assert!(row_res.text().len() < expected.len());

    // 3. Caller byte cap stops early with byte_limit_reached().
    let mut byte_capped = rt
        .begin_selection_copy()
        .expect("byte-capped job")
        .with_max_bytes(48);
    let byte_res = loop {
        match rt.step_selection_copy(&mut byte_capped, SelectionCopyBudget::rows(4)) {
            SelectionCopyStep::Pending(_) => {}
            SelectionCopyStep::Complete(res) => break res,
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    };
    assert!(byte_res.truncated() && byte_res.byte_limit_reached());
    assert!(byte_res.text().len() <= 48);
}

#[test]
fn nested_row_source_pin_survives_remount() {
    struct State;

    fn view(_: &State, _: &mut Cx<State>) -> El {
        let f = font();
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w(400.0)
                .h(140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("outer")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_overscan(0.0, 0.0)
                        .virtual_rows(
                            30,
                            30.0,
                            |_: &State, i| Cow::Owned(format!("o{i}")),
                            move |_: &State, i| {
                                if i == 0 {
                                    col().w_full().child(
                                        col()
                                            .key("nested_tbl")
                                            .w_full()
                                            .growth(GrowthSpec::default())
                                            .virtual_overscan(0.0, 0.0)
                                            .virtual_rows(
                                                3,
                                                20.0,
                                                |_: &State, r| Cow::Owned(format!("n{r}")),
                                                move |_: &State, r| {
                                                    text(format!("nested-0-{r}"))
                                                        .h(20.0)
                                                        .font(f)
                                                        .selectable(true)
                                                },
                                            ),
                                    )
                                } else {
                                    text(format!("outer-{i}")).h(30.0).font(f).selectable(true)
                                }
                            },
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(State, view, (400.0, 140.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_y("vp", 360.0));
    settle(&mut rt);

    // Pin row 0's nested RowSource via Cmd+A while scrolled away.
    rt.update(|_, tx| tx.select_all_text("outer"));
    rt.frame(1.0 / 60.0);
    let before = rt.selected_text().expect("selected text before remount");
    assert!(before.starts_with("nested-0-0\nnested-0-1\nnested-0-2"));

    // Scroll via wheel to exercise `remount::apply_plan` pin re-collection on the Remount path.
    let rebuilds_before = rt.stats.rebuilds;
    let remounts_before = rt.stats.remounts;
    for _ in 0..4 {
        rt.wheel(200.0, 70.0, -90.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert_eq!(rt.stats.rebuilds, rebuilds_before, "wheel scroll must stay on CommitKind::Remount");
    assert!(rt.stats.remounts > remounts_before, "wheel scroll must execute remount");

    let after = rt.selected_text().expect("nested RowSource pin must survive remount");
    assert_eq!(after, before);
}