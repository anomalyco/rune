//! Deterministic unit tests for issue #4142:
//! - Public `Runtime::touch_selection_snapshot` and `touch_handle_{grab,drag,release}` APIs
//!   (including unmounted virtual endpoints, viewport zoom scaling, and folded summaries).
//! - Byte-0 clamp fix in `drag_selectable_handle_view` for adjacent vs non-adjacent mounted and
//!   unmounted rows (including empty middle rows and custom `copy_breaks`).
//! - Per-list opt-in `El::virtual_selection_skip_eager(true)` vs default eager `#1888` behavior.
//! - Pull-based `Runtime::begin_selection_copy` / `step_selection_copy` across scroll frames,
//!   live prepend/append, `El::selection_copy` / `selection_copy_html`, `virtual_document_copy`,
//!   typed invalidation reasons, and separate row (10,000) and byte (4 MiB) caps.
use std::cell::Cell;

use crate::{
    Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, SelectionCopyBudget, SelectionCopyInvalidated,
    SelectionCopyStep, TextStyle, TouchSelectionHandle, TouchSelectionKind, Tx, col, row, text,
};

thread_local! {
    static BUILT_ROWS: Cell<usize> = const { Cell::new(0) };
}

fn reset_built() {
    BUILT_ROWS.set(0);
}

fn built_count() -> usize {
    BUILT_ROWS.get()
}

fn scroll_to_y<S: 'static>(rt: &mut Runtime<S>, key: &str, y: f32) {
    let k = key.to_owned();
    rt.update(move |_, tx| tx.scroll_to_y(&k, y));
    rt.frame(0.016);
    rt.frame(0.016);
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.presented(key)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .0
}

#[test]
fn size_invariants_el_and_tx() {
    assert_eq!(std::mem::size_of::<El>(), 192, "El must remain 192 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew past 400 bytes: {}",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn public_touch_handles_select_all_unmounted_and_trim_both_ends_with_folded_summary() {
    struct App {
        count: usize,
    }
    const ROW_H: f32 = 30.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(320.0, 240.0).child(
            col()
                .key("scroll")
                .size(320.0, 240.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("transcript")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_rows(
                            s.count,
                            ROW_H,
                            |_: &App, i| format!("row-{i:03}").into(),
                            move |_, i| {
                                BUILT_ROWS.set(BUILT_ROWS.get() + 1);
                                if i % 10 == 3 {
                                    // Folded entry: visible summary only; hidden detail must stay excluded.
                                    col()
                                        .w_full()
                                        .h(ROW_H)
                                        .child(
                                            text(format!("summary-{i:03}"))
                                                .key("body")
                                                .font(style)
                                                .selectable(true),
                                        )
                                        .child(
                                            text(format!("hidden-opacity-{i:03}"))
                                                .font(style)
                                                .opacity(0.0)
                                                .selectable(true),
                                        )
                                        .child(
                                            text(format!("hidden-disabled-{i:03}"))
                                                .font(style)
                                                .selection_enabled(false)
                                                .selectable(true),
                                        )
                                } else {
                                    col().w_full().h(ROW_H).child(
                                        text(format!("line-{i:03} alpha beta"))
                                            .key("body")
                                            .font(style)
                                            .selectable(true),
                                    )
                                }
                            },
                        )
                        .virtual_overscan(0.0, 0.0)
                        .virtual_selection_skip_eager(true),
                ),
        )
    }

    let mut rt = Runtime::new(App { count: 100 }, view, (320.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("transcript"));
    rt.frame(0.016);

    // At top: start is visible, end (row-099) is unmounted and reported hidden without building rows.
    reset_built();
    let snap_top = rt.touch_selection_snapshot().expect("selectable range at top");
    assert_eq!(built_count(), 0, "touch_selection_snapshot must not build unmounted rows");
    assert_eq!(snap_top.kind, TouchSelectionKind::SelectableRange);
    assert!(!snap_top.editable);
    assert!(snap_top.can_copy);
    assert!(snap_top.start.visible, "top start handle should be visible");
    let end_top = snap_top.end.expect("range has end handle");
    assert!(!end_top.visible, "unmounted end handle should be reported invisible");

    // Trim Start down to row-002 (byte 0) while row-099 stays unmounted & pinned.
    let r2 = rect_of(&rt, "row-002/body");
    reset_built();
    assert!(rt.touch_handle_grab(TouchSelectionHandle::Start, snap_top.start.x, snap_top.start.top));
    assert!(rt.touch_handle_drag(r2[0], r2[1] + r2[3] * 0.5));
    rt.touch_handle_release();
    assert_eq!(built_count(), 0, "grab/drag/release must not build unmounted rows");

    let range_after_start = rt.virtual_document_selection().expect("virtual endpoints");
    assert_eq!(range_after_start.start().row_key(), "row-002");
    assert_eq!(range_after_start.start().byte_offset(), 0);
    assert_eq!(range_after_start.end().row_key(), "row-099");
    assert_eq!(range_after_start.end().byte_offset(), "line-099 alpha beta".len());

    // Scroll to bottom: start (row-002) is now unmounted, end (row-099) is visible.
    scroll_to_y(&mut rt, "scroll", 100.0 * ROW_H);
    reset_built();
    let snap_bot = rt.touch_selection_snapshot().expect("selectable range at bottom");
    assert_eq!(built_count(), 0);
    assert!(!snap_bot.start.visible, "unmounted start handle must be invisible");
    let end_bot = snap_bot.end.expect("end handle present");
    assert!(end_bot.visible, "mounted bottom end handle must be visible");

    // Trim End up to the end of row-097 while row-002 stays unmounted & pinned.
    let r97 = rect_of(&rt, "row-097/body");
    reset_built();
    assert!(rt.touch_handle_grab(TouchSelectionHandle::End, end_bot.x, end_bot.top));
    assert!(rt.touch_handle_drag(r97[0] + 300.0, r97[1] + r97[3] * 0.5));
    rt.touch_handle_release();
    assert_eq!(built_count(), 0);

    let range_final = rt.virtual_document_selection().expect("virtual endpoints after end trim");
    assert_eq!(range_final.start().row_key(), "row-002");
    assert_eq!(range_final.start().byte_offset(), 0);
    assert_eq!(range_final.end().row_key(), "row-097");
    assert_eq!(range_final.end().byte_offset(), "line-097 alpha beta".len());

    let expected: String = (2..=97)
        .map(|i| {
            if i % 10 == 3 {
                format!("summary-{i:03}")
            } else {
                format!("line-{i:03} alpha beta")
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut job = rt.begin_selection_copy().expect("copy job");
    let res = loop {
        match rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(16)) {
            SelectionCopyStep::Pending(_) => { rt.frame(0.016); }
            SelectionCopyStep::Complete(r) => break r,
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    };
    assert_eq!(res.text(), expected);
    assert!(!res.text().contains("hidden-opacity"));
    assert!(!res.text().contains("hidden-disabled"));
    assert_eq!(rt.selection().expect("sync selection").text(), expected);
}

#[test]
fn byte_zero_clamp_fix_mounted_adjacent_non_adjacent_and_empty_middle() {
    struct App {
        middle: &'static str,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .key("grp")
            .size(300.0, 120.0)
            .selection_group(true)
            .child(text("alpha").key("r0").font(style).w_full().h(24.0).selectable(true))
            .child(text(s.middle).key("r1").font(style).w_full().h(24.0).selectable(true))
            .child(text("omega").key("r2").font(style).w_full().h(24.0).selectable(true))
    }

    // Non-empty middle row: byte-0 clamp must NOT fire across non-adjacent rows.
    let mut rt = Runtime::new(App { middle: "middle" }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("grp"));
    rt.frame(0.016);

    let r0 = rect_of(&rt, "r0");
    let r1 = rect_of(&rt, "r1");
    let r2 = rect_of(&rt, "r2");

    // Drag Start to end of r0 (byte 5), keeping End at r2:5.
    assert!(rt.touch_handle_grab(TouchSelectionHandle::Start, r0[0], r0[1] + 10.0));
    assert!(rt.touch_handle_drag(r0[0] + 250.0, r0[1] + 10.0));
    rt.touch_handle_release();
    assert_eq!(rt.selected_text().as_deref(), Some("middle\nomega"));

    // Now drag End to byte 0 of r2 while fixed Start is r0:5 (at end of r0).
    // Before #4142 fix, `at == 0 && fixed >= h_len` wrongly clamped r2 to byte 1 ("o").
    assert!(rt.touch_handle_grab(TouchSelectionHandle::End, r2[0] + 200.0, r2[1] + 10.0));
    assert!(rt.touch_handle_drag(r2[0], r2[1] + 10.0));
    rt.touch_handle_release();
    assert_eq!(rt.selected_text().as_deref(), Some("middle"));

    // Switch handle to Start (now fixed End is r2:0). Drag Start to r0:0 then back to r0:5.
    // Before #4142 fix, `at >= len && fixed == 0` wrongly clamped r0 back to byte 4 ("a").
    assert!(rt.touch_handle_grab(TouchSelectionHandle::Start, r0[0] + 250.0, r0[1] + 10.0));
    assert!(rt.touch_handle_drag(r0[0], r0[1] + 10.0));
    assert_eq!(rt.selected_text().as_deref(), Some("alpha\nmiddle"));
    assert!(rt.touch_handle_drag(r0[0] + 250.0, r0[1] + 10.0));
    rt.touch_handle_release();
    assert_eq!(rt.selected_text().as_deref(), Some("middle"));

    // Adjacent clamp still holds: dragging Start to end of r1 while fixed End is r2:0 must clamp
    // to the last char of r1 ("e") so selection never collapses to empty.
    assert!(rt.touch_handle_grab(TouchSelectionHandle::Start, r0[0] + 250.0, r0[1] + 10.0));
    assert!(rt.touch_handle_drag(r1[0] + 250.0, r1[1] + 10.0));
    rt.touch_handle_release();
    assert_eq!(rt.selected_text().as_deref(), Some("e"));

    // Empty middle row: non-adjacent rows with ONLY empty text between them must still clamp!
    let mut rt_empty = Runtime::new(App { middle: "" }, view, (300.0, 120.0), Env::new(true, 1.0));
    rt_empty.frame(0.0);
    rt_empty.update(|_, tx| tx.select_all_text("grp"));
    rt_empty.frame(0.016);
    let er0 = rect_of(&rt_empty, "r0");
    let er2 = rect_of(&rt_empty, "r2");
    assert!(rt_empty.touch_handle_grab(TouchSelectionHandle::End, er2[0] + 200.0, er2[1] + 10.0));
    assert!(rt_empty.touch_handle_drag(er2[0], er2[1] + 10.0));
    rt_empty.touch_handle_release();
    assert_eq!(rt_empty.selected_text().as_deref(), Some("alpha"));
    assert!(rt_empty.touch_handle_grab(TouchSelectionHandle::Start, er0[0], er0[1] + 10.0));
    assert!(rt_empty.touch_handle_drag(er0[0] + 250.0, er0[1] + 10.0));
    rt_empty.touch_handle_release();
    assert_eq!(
        rt_empty.selected_text().as_deref(),
        Some("a"),
        "empty middle row must still clamp so selection cannot collapse"
    );
}

#[test]
fn byte_zero_unmounted_endpoint_preserved_across_handle_switch_and_separators() {
    struct App;
    const ROW_H: f32 = 30.0;
    fn view(_: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(320.0, 180.0).child(
            col()
                .key("scroll")
                .size(320.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_rows(
                            50,
                            ROW_H,
                            |_: &App, i| format!("row-{i:02}").into(),
                            move |_, i| {
                                BUILT_ROWS.set(BUILT_ROWS.get() + 1);
                                let mut t = text(format!("item-{i:02}"))
                                    .key("t")
                                    .font(style)
                                    .w_full()
                                    .selectable(true);
                                if i % 4 == 0 {
                                    t = t.copy_breaks(2, 1);
                                }
                                col().w_full().h(ROW_H).child(t)
                            },
                        )
                        .virtual_overscan(0.0, 0.0)
                        .virtual_selection_skip_eager(true),
                ),
        )
    }

    let mut rt = Runtime::new(App, view, (320.0, 180.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("list"));
    rt.frame(0.016);

    // Scroll so row-25 is visible and drag End to byte 0 of row-25.
    scroll_to_y(&mut rt, "scroll", 23.0 * ROW_H);
    let r25 = rect_of(&rt, "row-25/t");
    assert!(rt.touch_handle_grab(TouchSelectionHandle::End, r25[0] + 100.0, r25[1] + 10.0));
    assert!(rt.touch_handle_drag(r25[0], r25[1] + 10.0));
    rt.touch_handle_release();
    let vrange = rt.virtual_document_selection().expect("range at row-25:0");
    assert_eq!(vrange.end().row_key(), "row-25");
    assert_eq!(vrange.end().byte_offset(), 0);

    // Scroll back to top so row-25 unmounts while fixed at byte 0.
    scroll_to_y(&mut rt, "scroll", 0.0);
    assert!(rt.presented("row-25/t").is_none(), "row-25 should be unmounted");
    let snap = rt.touch_selection_snapshot().expect("snapshot with unmounted byte-0 end");
    assert!(snap.start.visible);
    assert!(!snap.end.unwrap().visible);

    // Switch moving handle to Start and drag to END of row-02 (non-adjacent to unmounted row-25:0).
    let r2 = rect_of(&rt, "row-02/t");
    reset_built();
    assert!(rt.touch_handle_grab(TouchSelectionHandle::Start, snap.start.x, snap.start.top));
    assert!(rt.touch_handle_drag(r2[0] + 280.0, r2[1] + 10.0));
    rt.touch_handle_release();
    assert_eq!(built_count(), 0, "handle switch + drag must not build unmounted rows");

    let after = rt.virtual_document_selection().expect("range after handle switch");
    assert_eq!(after.start().row_key(), "row-02");
    assert_eq!(after.start().byte_offset(), "item-02".len(), "must not clamp non-adjacent start");
    assert_eq!(after.end().row_key(), "row-25");
    assert_eq!(after.end().byte_offset(), 0, "must preserve unmounted byte-0 endpoint");

    // Expected exact bytes for rows 3..=24 (row-02:len and row-25:0 contribute 0 bytes) with copy_breaks(2, 1) on i % 4 == 0.
    let mut expected = String::new();
    for i in 3..=24 {
        if !expected.is_empty() {
            expected.push_str(if i % 4 == 0 { "\n\n" } else { "\n" });
        }
        expected.push_str(&format!("item-{i:02}"));
    }
    assert_eq!(rt.selection().unwrap().text(), expected);

    let mut job = rt.begin_selection_copy().expect("copy job");
    let copied = loop {
        match rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(5)) {
            SelectionCopyStep::Pending(_) => {}
            SelectionCopyStep::Complete(r) => break r,
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    };
    assert_eq!(copied.text(), expected);

    // Adjacent unmounted byte-0 end: scroll so row-24 is mounted and row-25 is just unmounted below.
    scroll_to_y(&mut rt, "scroll", 19.0 * ROW_H);
    assert!(rt.presented("row-24/t").is_some(), "row-24 mounted");
    assert!(rt.presented("row-25/t").is_none(), "row-25 unmounted");
    let r24 = rect_of(&rt, "row-24/t");
    assert!(rt.touch_handle_grab(TouchSelectionHandle::Start, r24[0], r24[1] + 10.0));
    assert!(rt.touch_handle_drag(r24[0] + 280.0, r24[1] + 10.0));
    rt.touch_handle_release();
    assert_eq!(
        rt.selected_text().as_deref(),
        Some("4"),
        "adjacent unmounted byte-0 end must still clamp start to last char"
    );
}

#[test]
fn opt_in_virtual_selection_skip_eager_preserves_default_and_skips_unmounted() {
    #[derive(Default)]
    struct App {
        skip_eager: bool,
        tx_text_len: usize,
        tx_truncated: bool,
        tx_range: Option<(String, String)>,
        change_events: Vec<(bool, bool, Option<(String, String)>)>,
    }
    const ROW_H: f32 = 30.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().size(300.0, 150.0).child(
            col()
                .key("scroll")
                .size(300.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_rows(
                            60,
                            ROW_H,
                            |_: &App, i| format!("k-{i:02}").into(),
                            move |_, i| {
                                BUILT_ROWS.set(BUILT_ROWS.get() + 1);
                                col().w_full().h(ROW_H).child(
                                    text(format!("row-text-{i:02}"))
                                        .key("t")
                                        .font(style)
                                        .selectable(true),
                                )
                            },
                        )
                        .virtual_overscan(0.0, 0.0)
                        .virtual_selection_skip_eager(s.skip_eager)
                        .on_selection_change(|s: &mut App, ch, tx| {
                            tx.live_only();
                            s.change_events.push((
                                ch.started(),
                                ch.selection().is_some(),
                                ch.virtual_document_selection().map(|r| {
                                    (r.start().row_key().to_owned(), r.end().row_key().to_owned())
                                }),
                            ));
                        }),
                ),
        )
    }

    // 1. Default (skip_eager = false) preserves eager #1888 semantics.
    let mut eager_rt = Runtime::new(App::default(), view, (300.0, 150.0), Env::new(true, 1.0));
    eager_rt.frame(0.0);
    eager_rt.update(|_, tx| tx.select_all_text("list"));
    eager_rt.frame(0.016);
    eager_rt.frame(0.016);
    eager_rt.update(|s, tx| {
        let sel = tx.text_selection().expect("default eager Tx::text_selection");
        s.tx_text_len = sel.texts().len();
        s.tx_truncated = sel.truncated();
    });
    assert_eq!(eager_rt.state.tx_text_len, 60);
    assert!(!eager_rt.state.tx_truncated);
    assert!(
        eager_rt.state.change_events.last().is_some_and(|e| e.1),
        "default on_selection_change still receives collected TextSelection"
    );

    // 2. Opt-in (skip_eager = true) avoids building unmounted rows in Tx and on_selection_change.
    let mut lazy_rt = Runtime::new(
        App { skip_eager: true, ..App::default() },
        view,
        (300.0, 150.0),
        Env::new(true, 1.0),
    );
    lazy_rt.frame(0.0);
    reset_built();
    lazy_rt.update(|_, tx| tx.select_all_text("list"));
    lazy_rt.frame(0.016);
    lazy_rt.frame(0.016);
    // Select All commits the 5 mounted rows + pins endpoint row-59 (7 builds), never the 50+ unmounted middle rows.
    assert!(built_count() < 12, "select_all should only touch mounted rows + endpoint, built {}", built_count());
    assert_eq!(
        lazy_rt.state.change_events,
        vec![(true, false, Some(("k-00".into(), "k-59".into())))],
        "on_selection_change must get endpoints without collected text"
    );

    reset_built();
    lazy_rt.update(|s, tx| {
        let sel = tx.text_selection().expect("mounted/pinned Tx::text_selection");
        s.tx_text_len = sel.texts().len();
        s.tx_truncated = sel.truncated();
        s.tx_range = tx
            .virtual_document_selection()
            .map(|r| (r.start().row_key().to_owned(), r.end().row_key().to_owned()));
    });
    assert_eq!(built_count(), 0, "ordinary update transaction must build 0 unmounted rows");
    assert!(lazy_rt.state.tx_text_len > 0 && lazy_rt.state.tx_text_len < 15);
    assert!(lazy_rt.state.tx_truncated, "skipped unmounted rows must flag truncated()");
    assert_eq!(lazy_rt.state.tx_range, Some(("k-00".into(), "k-59".into())));

    // Scrolling without moving endpoints must NOT emit spurious on_selection_change callbacks.
    let events_before_scroll = lazy_rt.state.change_events.len();
    scroll_to_y(&mut lazy_rt, "scroll", 20.0 * ROW_H);
    assert_eq!(lazy_rt.state.change_events.len(), events_before_scroll);

    // Full read via Runtime::selection() still builds and returns all 60 rows.
    let full = lazy_rt.selection().expect("full selection");
    assert_eq!(full.texts().len(), 60);
    assert!(!full.truncated());
}

#[test]
fn incremental_copy_steps_across_scroll_prepend_append_and_runs_hooks() {
    struct App {
        keys: Vec<String>,
        with_html_hook: bool,
    }
    const ROW_H: f32 = 30.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .selection_group(true)
            .virtual_rows(
                s.keys.len(),
                ROW_H,
                |s: &App, i| s.keys[i].as_str().into(),
                move |s: &App, i| {
                    BUILT_ROWS.set(BUILT_ROWS.get() + 1);
                    let k = &s.keys[i];
                    if i % 3 == 1 {
                        row().w_full().h(ROW_H).children([
                            text(format!("{k}-L")).key("l").font(style).w(100.0).selectable(true),
                            text(format!("{k}-R")).key("r").font(style).w(100.0).selectable(true),
                        ])
                    } else {
                        col().w_full().h(ROW_H).child(
                            text(format!("{k}-body"))
                                .key("b")
                                .font(style)
                                .copy_prefix("- ")
                                .selectable(true),
                        )
                    }
                },
            )
            .virtual_overscan(0.0, 0.0)
            .virtual_selection_skip_eager(true)
            .selection_copy(|sel| Some(format!("CUSTOM({}):\n{}", sel.texts().len(), sel.text())));
        if s.with_html_hook {
            list = list.selection_copy_html(|sel| Some(format!("<pre>{}</pre>", sel.text())));
        }
        col().size(300.0, 150.0).child(
            col()
                .key("scroll")
                .size(300.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let keys: Vec<String> = (0..40).map(|i| format!("r{i:02}")).collect();
    let mut rt = Runtime::new(
        App { keys, with_html_hook: true },
        view,
        (300.0, 150.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("list"));
    rt.frame(0.016);

    // Narrow to r05..=r34 using handles so we can test prepend BEFORE and append AFTER selection!
    scroll_to_y(&mut rt, "scroll", 5.0 * ROW_H);
    let r5 = rect_of(&rt, "r05/b");
    assert!(rt.touch_handle_grab(TouchSelectionHandle::Start, r5[0], r5[1] + 10.0));
    assert!(rt.touch_handle_drag(r5[0], r5[1] + 10.0));
    rt.touch_handle_release();
    scroll_to_y(&mut rt, "scroll", 31.0 * ROW_H);
    let r34 = rect_of(&rt, "r34/r");
    assert!(rt.touch_handle_grab(TouchSelectionHandle::End, r34[0] + 100.0, r34[1] + 10.0));
    assert!(rt.touch_handle_drag(r34[0] + 200.0, r34[1] + 10.0));
    rt.touch_handle_release();
    scroll_to_y(&mut rt, "scroll", 0.0);

    reset_built();
    let mut job = rt.begin_selection_copy().expect("begin copy job");
    assert_eq!(built_count(), 0, "begin_selection_copy must not build unmounted rows");

    // Zero budget yields Pending without advancing.
    assert!(matches!(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::new(0, 1024)),
        SelectionCopyStep::Pending(p) if p.rows_processed == 0 && p.total_rows == 30
    ));

    let mut pending_steps = 0usize;
    let res = loop {
        match rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(6)) {
            SelectionCopyStep::Pending(p) => {
                pending_steps += 1;
                if pending_steps == 1 {
                    // Scroll mid-copy.
                    scroll_to_y(&mut rt, "scroll", 15.0 * ROW_H);
                } else if pending_steps == 2 {
                    // Prepend rows before selection (r05..=r34 stays contiguous, shifted by +3 so
                    // i % 3 parity is preserved) and append rows after selection!
                    rt.update(|s, _| {
                        for k in ["pre-2", "pre-1", "pre-0"] {
                            s.keys.insert(0, k.into());
                        }
                        s.keys.push("post-0".into());
                    });
                    rt.frame(0.016);
                } else {
                    rt.frame(0.016);
                }
                assert!(p.rows_processed < p.total_rows);
            }
            SelectionCopyStep::Complete(r) => break r,
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    };
    assert!(pending_steps >= 4);
    assert!(!res.truncated());
    assert!(!res.row_limit_reached());
    assert!(!res.byte_limit_reached());

    let sync_sel = rt.selection().expect("sync selection");
    assert_eq!(res.selection().text(), sync_sel.text());
    assert_eq!(res.text(), format!("CUSTOM({}):\n{}", sync_sel.texts().len(), sync_sel.text()));
    assert_eq!(res.html(), Some(format!("<pre>{}</pre>", sync_sel.text()).as_str()));
    // Paths on result.selection() are relative to the enclosing `selection_copy` provider (`list`).
    assert!(res.selection().texts()[0].path().starts_with("r05/"));

    // Subsequent step reports Finished.
    assert_eq!(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::default()),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::Finished)
    );

    // Without selection_copy_html across unmounted rows, html() is None (matches copy_virtual_content).
    rt.update(|s, _| s.with_html_hook = false);
    rt.frame(0.016);
    let mut job2 = rt.begin_selection_copy().expect("job2");
    let res2 = match rt.step_selection_copy(&mut job2, SelectionCopyBudget::rows(100)) {
        SelectionCopyStep::Complete(r) => r,
        other => panic!("expected Complete, got {other:?}"),
    };
    assert!(res2.html().is_none(), "drawn copy_html stays None across unmounted rows");
}

#[test]
fn incremental_copy_invalidation_reasons_and_virtual_document_copy() {
    struct App {
        keys: Vec<String>,
        doc_rev: u64,
        doc_answer: Option<String>,
        use_doc_provider: bool,
    }
    const ROW_H: f32 = 30.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .selection_group(true)
            .virtual_rows(
                s.keys.len(),
                ROW_H,
                |s: &App, i| s.keys[i].as_str().into(),
                move |s: &App, i| {
                    BUILT_ROWS.set(BUILT_ROWS.get() + 1);
                    col().w_full().h(ROW_H).child(
                        text(format!("val-{}", s.keys[i]))
                            .key("t")
                            .font(style)
                            .selectable(true),
                    )
                },
            )
            .virtual_overscan(0.0, 0.0)
            .virtual_selection_skip_eager(true);
        if s.use_doc_provider {
            let answer = s.doc_answer.clone();
            list = list.virtual_document_copy(s.doc_rev, move |_| answer.clone());
        }
        col().size(300.0, 120.0).child(
            col()
                .key("scroll")
                .size(300.0, 120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let make_keys = || (0..30).map(|i| format!("k{i:02}")).collect::<Vec<_>>();
    let mut rt = Runtime::new(
        App { keys: make_keys(), doc_rev: 1, doc_answer: None, use_doc_provider: false },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.begin_selection_copy().is_none(), "no selection -> None");

    // 1. SelectionCleared
    rt.update(|_, tx| tx.select_all_text("list"));
    rt.frame(0.016);
    let mut job = rt.begin_selection_copy().unwrap();
    assert!(matches!(rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(3)), SelectionCopyStep::Pending(_)));
    rt.update(|_, tx| tx.clear_text_selection());
    rt.frame(0.016);
    assert_eq!(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(3)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::SelectionCleared)
    );

    // 2. EndpointsMoved (dragging Start by 1 row)
    rt.update(|_, tx| tx.select_all_text("list"));
    rt.frame(0.016);
    let mut job = rt.begin_selection_copy().unwrap();
    assert!(matches!(rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(3)), SelectionCopyStep::Pending(_)));
    let r1 = rect_of(&rt, "k01/t");
    assert!(rt.touch_handle_grab(TouchSelectionHandle::Start, r1[0], r1[1]));
    assert!(rt.touch_handle_drag(r1[0], r1[1] + 10.0));
    rt.touch_handle_release();
    assert_eq!(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(3)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::EndpointsMoved)
    );

    // 3. VirtualKeysChanged (even AFTER frame() runs prune_text_selection() and clears selection!)
    rt.update(|_, tx| tx.select_all_text("list"));
    rt.frame(0.016);
    let mut job = rt.begin_selection_copy().unwrap();
    assert!(matches!(rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(3)), SelectionCopyStep::Pending(_)));
    rt.update(|s, _| s.keys[15] = "k15-mutated".into());
    rt.frame(0.016);
    assert_eq!(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(3)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    // 4. virtual_document_copy provider shortcut (returns Some without building unmounted rows)
    rt.update(|s, _| {
        s.keys = make_keys();
        s.use_doc_provider = true;
        s.doc_answer = Some("fast-doc-copy".into());
    });
    rt.frame(0.016);
    rt.update(|_, tx| tx.select_all_text("list"));
    rt.frame(0.016);
    reset_built();
    let mut job = rt.begin_selection_copy().unwrap();
    let doc_res = match rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(2)) {
        SelectionCopyStep::Complete(r) => r,
        other => panic!("expected Complete from provider, got {other:?}"),
    };
    assert_eq!(built_count(), 0);
    assert_eq!(doc_res.text(), "fast-doc-copy");
    assert!(doc_res.html().is_none());

    // 5. virtual_document_copy revision bump invalidates as VirtualKeysChanged (when declining)
    rt.update(|s, _| s.doc_answer = None);
    rt.frame(0.016);
    let mut job = rt.begin_selection_copy().unwrap();
    assert!(matches!(rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(3)), SelectionCopyStep::Pending(_)));
    rt.update(|s, _| s.doc_rev = 2);
    rt.frame(0.016);
    assert_eq!(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(3)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );
}

#[test]
fn incremental_copy_row_cap_and_byte_cap_separately_with_frames_between_steps() {
    struct App {
        count: usize,
        payload: String,
    }
    const ROW_H: f32 = 24.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(12.0, 400.0).lh(16.0);
        col().size(300.0, 120.0).child(
            col()
                .key("scroll")
                .size(300.0, 120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("list")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_rows(
                            s.count,
                            ROW_H,
                            |_: &App, i| format!("r{i}").into(),
                            move |s: &App, i| {
                                let content = if s.payload.is_empty() {
                                    format!("{i}")
                                } else {
                                    format!("{i:03}:{}", s.payload)
                                };
                                col().w_full().h(ROW_H).child(
                                    text(content).key("t").font(style).selectable(true),
                                )
                            },
                        )
                        .virtual_overscan(0.0, 0.0)
                        .virtual_selection_skip_eager(true),
                ),
        )
    }

    // A. Default 10,000 unbuilt-row cap (with 10,025 short rows -> well below 4 MiB).
    let mut row_rt = Runtime::new(
        App { count: 10_025, payload: String::new() },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    row_rt.frame(0.0);
    row_rt.update(|_, tx| tx.select_all_text("list"));
    row_rt.frame(0.016);

    let mut row_job = row_rt.begin_selection_copy().expect("row cap job");
    let mut row_frames = 0usize;
    let row_res = loop {
        match row_rt.step_selection_copy(&mut row_job, SelectionCopyBudget::rows(2_500)) {
            SelectionCopyStep::Pending(p) => {
                assert_eq!(p.total_rows, 10_025);
                row_rt.frame(0.016);
                row_frames += 1;
            }
            SelectionCopyStep::Complete(r) => break r,
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    };
    assert!(row_frames >= 3, "should yield multiple times to let event loop draw");
    assert!(row_res.truncated());
    assert!(row_res.row_limit_reached(), "row cap must be flagged");
    assert!(!row_res.byte_limit_reached(), "byte cap must NOT be flagged");
    assert_eq!(row_res.selection().text(), row_rt.selection().unwrap().text());

    // B. Default 4 MiB byte cap (200 rows * ~32 KiB = ~6.4 MiB -> well below 10,000 rows).
    let payload = "é".repeat(16 * 1024); // 32 KiB multi-byte UTF-8 per row
    let mut byte_rt = Runtime::new(
        App { count: 200, payload },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    byte_rt.frame(0.0);
    byte_rt.update(|_, tx| tx.select_all_text("list"));
    byte_rt.frame(0.016);

    let mut byte_job = byte_rt.begin_selection_copy().expect("byte cap job");
    let mut byte_frames = 0usize;
    let byte_res = loop {
        match byte_rt.step_selection_copy(&mut byte_job, SelectionCopyBudget::bytes(512 * 1024)) {
            SelectionCopyStep::Pending(_) => {
                byte_rt.frame(0.016);
                byte_frames += 1;
            }
            SelectionCopyStep::Complete(r) => break r,
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    };
    assert!(byte_frames >= 6, "should yield multiple times on byte budget");
    assert!(byte_res.truncated());
    assert!(!byte_res.row_limit_reached(), "row cap must NOT be flagged");
    assert!(byte_res.byte_limit_reached(), "byte cap must be flagged");
    assert!(byte_res.selection().text().len() <= 4 * 1024 * 1024);
    assert_eq!(byte_res.selection().text(), byte_rt.selection().unwrap().text());

    // C. Tiny per-step byte budget smaller than a single row still makes forward progress, and
    //    custom with_max_bytes / with_max_unbuilt_rows overrides work cleanly.
    let mut tiny_job = byte_rt
        .begin_selection_copy()
        .unwrap()
        .with_max_bytes(1024);
    let tiny_res = match byte_rt.step_selection_copy(&mut tiny_job, SelectionCopyBudget::bytes(1)) {
        SelectionCopyStep::Complete(r) => r,
        other => panic!("single row exceeds 1024-byte cap so step 1 completes: {other:?}"),
    };
    assert!(tiny_res.truncated() && tiny_res.byte_limit_reached() && !tiny_res.row_limit_reached());
    assert!(tiny_res.text().len() <= 1024);
}