//! Deterministic unit tests for the embedding-host virtual-list text selection bridge (`#4291`).

use std::cell::Cell;
use std::cmp::Ordering;

use crate::{
    Cx, Direction, El, Env, GrowthSpec, Runtime, ScrollSpec, SelectionCopyBudget,
    SelectionCopyInvalidated, SelectionCopyStep, TextEdit, TextStyle, TouchSelectionKind, Tx,
    VirtualDocumentEndpoint, VirtualEndpointState, VirtualSelectionAffinity,
    VirtualSelectionEndpoint, VirtualSelectionQuery, col, row, text, text_input,
};

thread_local! {
    static BUILT: Cell<usize> = const { Cell::new(0) };
    static BUILT_FAR: Cell<bool> = const { Cell::new(false) };
}

fn reset_built() {
    BUILT.set(0);
    BUILT_FAR.set(false);
}

fn built() -> usize {
    BUILT.get()
}

fn scroll_to_y<S: 'static>(rt: &mut Runtime<S>, key: &str, y: f32) {
    let k = key.to_owned();
    rt.update(move |_, tx| tx.scroll_to_y(&k, y));
    rt.frame(0.016);
    rt.frame(0.016);
}

fn step_all<S: 'static>(
    rt: &Runtime<S>,
    job: &mut crate::SelectionCopyJob,
    budget: SelectionCopyBudget,
) -> (crate::SelectionCopyResult, usize) {
    let mut steps = 0;
    loop {
        steps += 1;
        assert!(steps < 500, "incremental copy did not terminate");
        match rt.step_selection_copy(job, budget) {
            SelectionCopyStep::Pending(_) => {}
            SelectionCopyStep::Complete(res) => return (res, steps),
            SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    }
}

#[test]
fn size_invariants_hold() {
    assert_eq!(std::mem::size_of::<El>(), 192, "El must remain 192 bytes");
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew past 400 bytes: {}",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn acceptance_mounted_to_unmounted_preserves_text_input_focus() {
    struct App {
        composer: TextEdit,
        rows: Vec<String>,
    }
    const ROW_H: f32 = 28.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col()
            .key("root")
            .size(320.0, 260.0)
            .child(
                col()
                    .key("scroll")
                    .size(320.0, 200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("transcript")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .selection_group(true)
                            .virtual_rows(
                                s.rows.len(),
                                ROW_H,
                                |_: &App, i| format!("msg-{i:03}").into(),
                                move |s, i| {
                                    BUILT.set(BUILT.get() + 1);
                                    if i == 50 { BUILT_FAR.set(true); }
                                    text(s.rows[i].clone())
                                        .font(style)
                                        .w_full()
                                        .h(ROW_H)
                                        .selectable(true)
                                },
                            ),
                    ),
            )
            .child(
                text_input(&s.composer, style)
                    .key("composer")
                    .w_full()
                    .h(40.0)
                    .on_edit(|s: &mut App| &mut s.composer),
            )
    }

    let mut composer = TextEdit::new("draft reply");
    composer.focused = true;
    composer.set_selection(0, 5);
    let rows: Vec<String> = (0..60).map(|i| format!("Message line {i:03} content")).collect();
    let mut rt = Runtime::new(
        App { composer, rows: rows.clone() },
        view,
        (320.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.focus("composer", false));
    rt.frame(0.016);
    assert_eq!(rt.focused_key().as_deref(), Some("composer"), "composer must start focused");

    // 1. Set a selection from mounted row 1 to unmounted row 50 without building row 50.
    let list_path = "root/scroll/transcript";
    let anchor = VirtualSelectionEndpoint::new(list_path, "msg-001", "", 8); // "line 001 content"
    let focus = VirtualSelectionEndpoint::new(list_path, "msg-050", "", 12); // "Message line"
    reset_built();
    let rev0 = rt.virtual_selection_revision();
    assert!(rt.set_virtual_selection(anchor.clone(), focus.clone()));
    assert_eq!(built(), 0, "set_virtual_selection must not build unmounted rows");
    assert!(rt.virtual_selection_revision() > rev0);
    assert!(
        rt.core().commit.virtuals[list_path].selection.pins.rows().is_empty(),
        "host selection must not pin unmounted rows for per-commit rebuild"
    );
    assert_eq!(rt.focused_key().as_deref(), Some("composer"));

    // Committing another frame still must not build unmounted row 50 or move focus.
    reset_built();
    rt.frame(0.016);
    assert!(!BUILT_FAR.get(), "commit must not build unmounted host selection endpoint row 50");
    assert_eq!(
        built(),
        rt.core().commit.virtuals[list_path].mounted_indices().count(),
        "commit must only build mounted window rows, never unmounted host pins"
    );
    assert_eq!(rt.focused_key().as_deref(), Some("composer"));

    let read_back = rt.virtual_selection().expect("host selection active");
    assert_eq!(read_back.anchor, anchor);
    assert_eq!(read_back.focus, focus);
    assert_eq!(read_back.backward, Some(false));
    assert!(read_back.host_owned);

    // 2. Read geometry for both ends: near mounted, far unmounted.
    let g_start = rt.virtual_selection_endpoint_geometry(&anchor, VirtualSelectionAffinity::Downstream);
    let geo_start = g_start.ready().expect("row 1 should be mounted");
    assert!(geo_start.visible);
    assert!(geo_start.caret_rect[2] > 0.0 && geo_start.caret_rect[3] > 0.0);
    assert!(geo_start.line_rect[2] > 0.0 && geo_start.line_rect[3] > 0.0);
    assert_eq!(geo_start.direction, Direction::Ltr);
    assert_eq!(geo_start.clamped_byte_offset, 8);

    assert_eq!(
        rt.virtual_selection_endpoint_geometry(&focus, VirtualSelectionAffinity::Upstream),
        VirtualSelectionQuery::Unmounted
    );

    let rg_before = rt.virtual_selection_range_geometry(&anchor, &focus);
    assert_eq!(rg_before.start_state, VirtualEndpointState::Mounted);
    assert_eq!(rg_before.end_state, VirtualEndpointState::Unmounted);
    assert!(!rg_before.backward);
    assert!(!rg_before.rects.is_empty());
    assert!(rg_before.rects.first().unwrap().contains_start);
    assert!(rg_before.rects.iter().all(|r| !r.contains_end));

    // 3. Scroll far row 50 into view and read its rect.
    scroll_to_y(&mut rt, "scroll", 50.0 * ROW_H - 100.0);
    assert_eq!(rt.focused_key().as_deref(), Some("composer"));
    assert_eq!(
        rt.virtual_selection_endpoint_geometry(&anchor, VirtualSelectionAffinity::Downstream),
        VirtualSelectionQuery::Unmounted
    );
    let geo_end = rt
        .virtual_selection_endpoint_geometry(&focus, VirtualSelectionAffinity::Upstream)
        .ready()
        .expect("row 50 should now be mounted");
    assert!(geo_end.visible);
    assert!(geo_end.caret_rect[1] >= 0.0 && geo_end.caret_rect[1] < 200.0);

    let rg_after = rt.virtual_selection_range_geometry(&anchor, &focus);
    assert_eq!(rg_after.start_state, VirtualEndpointState::Unmounted);
    assert_eq!(rg_after.end_state, VirtualEndpointState::Mounted);
    assert!(rg_after.rects.iter().all(|r| !r.contains_start));
    assert!(rg_after.rects.last().unwrap().contains_end);

    // 4. Copy the selection and compare byte-for-byte against independent expected text.
    let mut expected = String::from(&rows[1][8..]);
    for r in &rows[2..50] {
        expected.push('\n');
        expected.push_str(r);
    }
    expected.push('\n');
    expected.push_str(&rows[50][..12]);

    assert_eq!(rt.selected_text().as_deref(), Some(expected.as_str()));
    assert_eq!(rt.virtual_selection_text(&anchor, &focus).as_deref(), Some(expected.as_str()));
    assert_eq!(rt.virtual_selection_text(&focus, &anchor).as_deref(), Some(expected.as_str()));

    let mut job = rt.begin_selection_copy().expect("incremental copy job");
    let (res, steps) = step_all(&rt, &mut job, SelectionCopyBudget::rows(10));
    assert!(steps >= 5);
    assert_eq!(res.text(), expected);
    assert!(!res.truncated());

    // 5. Clear the selection and verify composer kept focus throughout.
    let rev_before_clear = rt.virtual_selection_revision();
    assert!(rt.clear_virtual_selection());
    assert!(rt.virtual_selection().is_none());
    assert!(rt.virtual_selection_revision() > rev_before_clear);
    assert!(!rt.clear_virtual_selection(), "second clear is a no-op");
    assert_eq!(rt.virtual_selection_revision(), rev_before_clear + 1);
    assert_eq!(rt.focused_key().as_deref(), Some("composer"), "composer must keep focus throughout");
}

#[test]
fn hit_test_single_root_nested_children_clipping_and_zoom() {
    struct App {
        nested: bool,
        zoom: f32,
    }
    const ROW_H: f32 = 40.0;
    fn view(s: &App, cx: &mut Cx<App>) -> El {
        cx.zoom(s.zoom);
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let nested = s.nested;
        col()
            .key("root")
            .size(300.0, 200.0)
            .pt(20.0)
            .child(
                col()
                    .key("scroll")
                    .size(260.0, 100.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .selection_group(true)
                            .virtual_rows(
                                20,
                                ROW_H,
                                |_: &App, i| format!("r{i}").into(),
                                move |_, i| {
                                    if nested {
                                        col()
                                            .w_full()
                                            .h(ROW_H)
                                            .child(
                                                text(format!("Title {i}"))
                                                    .key("title")
                                                    .font(style)
                                                    .h(18.0)
                                                    .selectable(true),
                                            )
                                            .child(
                                                row()
                                                    .key("cells")
                                                    .h(20.0)
                                                    .child(
                                                        text(format!("Left {i}"))
                                                            .key("left")
                                                            .w(120.0)
                                                            .font(style)
                                                            .selectable(true),
                                                    )
                                                    .child(
                                                        text(format!("Right {i}"))
                                                            .key("right")
                                                            .w(120.0)
                                                            .font(style)
                                                            .selectable(true),
                                                    ),
                                            )
                                    } else {
                                        text(format!("Single root row {i}"))
                                            .font(style)
                                            .w_full()
                                            .h(ROW_H)
                                            .selectable(true)
                                    }
                                },
                            ),
                    ),
            )
    }

    // Single-text row root (`child_path == ""`).
    let mut rt = Runtime::new(
        App { nested: false, zoom: 1.0 },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Above scroll viewport (inside padding pt(20)) -> None.
    assert!(rt.virtual_selection_hit_test("list", 10.0, 5.0).is_none());
    // Below scroll viewport (y > 120, even though overscan rows are mounted there) -> None.
    assert!(rt.virtual_selection_hit_test("list", 10.0, 140.0).is_none());
    // Non-finite coords -> None.
    assert!(rt.virtual_selection_hit_test("list", f32::NAN, 30.0).is_none());
    // Right of scroll clip -> None.
    assert!(rt.virtual_selection_hit_test("list", 280.0, 30.0).is_none());

    let hit0 = rt
        .virtual_selection_hit_test("list", 24.0, 32.0)
        .expect("should hit row 0");
    assert_eq!(hit0.endpoint.list_path(), "root/scroll/list");
    assert_eq!(hit0.endpoint.row_key(), "r0");
    assert_eq!(hit0.endpoint.child_path(), "");
    assert!(hit0.endpoint.byte_offset() > 0);
    assert_eq!(hit0.direction, Direction::Ltr);

    // Round-trip through endpoint geometry under zoom = 1.5.
    rt.update(|s, _| s.zoom = 1.5);
    rt.frame(0.016);
    let geo_zoomed = rt
        .virtual_selection_endpoint_geometry(&hit0.endpoint, hit0.affinity)
        .ready()
        .expect("row 0 mounted");
    assert!(geo_zoomed.visible);
    // Caret Y should be scaled by 1.5 (scroll starts at view y=20 -> window y=30).
    assert!(geo_zoomed.caret_rect[1] >= 29.0, "got {:?}", geo_zoomed.caret_rect);
    let hit_zoomed = rt
        .virtual_selection_hit_test(
            "list",
            geo_zoomed.caret_rect[0] + 1.0,
            geo_zoomed.caret_rect[1] + geo_zoomed.caret_rect[3] * 0.5,
        )
        .expect("should hit zoomed row 0");
    assert_eq!(hit_zoomed.endpoint.row_key(), "r0");
    assert_eq!(hit_zoomed.endpoint.child_path(), "");

    // Nested multi-child rows (`child_path` non-empty) + tab-separated horizontal cells.
    rt.update(|s, _| {
        s.zoom = 1.0;
        s.nested = true;
    });
    rt.frame(0.016);
    let hit_title = rt
        .virtual_selection_hit_test("list", 15.0, 28.0)
        .expect("hit title");
    assert_eq!(hit_title.endpoint.row_key(), "r0");
    assert_eq!(hit_title.endpoint.child_path(), "title");

    let hit_left = rt
        .virtual_selection_hit_test("list", 15.0, 48.0)
        .expect("hit left cell");
    assert_eq!(hit_left.endpoint.child_path(), "cells/left");

    let hit_right = rt
        .virtual_selection_hit_test("list", 145.0, 48.0)
        .expect("hit right cell");
    assert_eq!(hit_right.endpoint.child_path(), "cells/right");

    // Ordering inside mounted row.
    assert_eq!(
        rt.compare_virtual_endpoints(&hit_title.endpoint, &hit_left.endpoint),
        VirtualSelectionQuery::Ready(Ordering::Less)
    );
    assert_eq!(
        rt.compare_virtual_endpoints(&hit_right.endpoint, &hit_left.endpoint),
        VirtualSelectionQuery::Ready(Ordering::Greater)
    );

    // Ordering inside unmounted row: distinct child_path -> Unmounted, same child_path -> byte order.
    let u_left = VirtualSelectionEndpoint::new("root/scroll/list", "r18", "cells/left", 1);
    let u_right = VirtualSelectionEndpoint::new("root/scroll/list", "r18", "cells/right", 4);
    let u_left_end = u_left.clone().with_byte_offset(5);
    reset_built();
    assert_eq!(
        rt.compare_virtual_endpoints(&u_left, &u_right),
        VirtualSelectionQuery::Unmounted
    );
    assert_eq!(
        rt.compare_virtual_endpoints(&u_left, &u_left_end),
        VirtualSelectionQuery::Ready(Ordering::Less)
    );
    assert_eq!(
        rt.compare_virtual_endpoints(&hit_title.endpoint, &u_right),
        VirtualSelectionQuery::Ready(Ordering::Less)
    );
    assert_eq!(built(), 0, "ordering must not build unmounted rows");

    // Copying reversed distinct children in the same unmounted row joins horizontal cells with `\t`.
    assert!(rt.set_virtual_selection(u_right.clone(), u_left.clone()));
    assert_eq!(rt.virtual_selection().unwrap().backward, None);
    assert_eq!(rt.selected_text().as_deref(), Some("eft 18\tRigh"));
    let mut job = rt.begin_selection_copy().expect("job for same unmounted row");
    let (res, _) = step_all(&rt, &mut job, SelectionCopyBudget::rows(4));
    assert_eq!(res.text(), "eft 18\tRigh");
    assert!(res.selection().backward());
}

#[test]
fn stale_reused_keys_utf8_clamping_and_backward_middle_rects() {
    struct App {
        keys: Vec<String>,
        texts: Vec<String>,
        drop_child: Option<String>,
    }
    const ROW_H: f32 = 30.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().key("root").size(300.0, 120.0).child(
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
                            s.keys.len(),
                            ROW_H,
                            |s: &App, i| s.keys[i].clone().into(),
                            move |s, i| {
                                let k = &s.keys[i];
                                if s.drop_child.as_deref() == Some(k.as_str()) {
                                    col().w_full().h(ROW_H).child(
                                        text("other")
                                            .key("other")
                                            .font(style)
                                            .selectable(true),
                                    )
                                } else {
                                    col().w_full().h(ROW_H).child(
                                        text(s.texts[i].clone())
                                            .key("body")
                                            .font(style)
                                            .selectable(true),
                                    )
                                }
                            },
                        ),
                ),
        )
    }

    let keys: Vec<String> = (0..40).map(|i| format!("k{i}")).collect();
    let texts: Vec<String> = (0..40).map(|i| format!("café 🌍 row {i}")).collect();
    let mut rt = Runtime::new(
        App { keys, texts, drop_child: None },
        view,
        (300.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let lp = "root/scroll/list";

    // Mid-char offset on mounted row ("café": 'é' is bytes 3..5; offset 4 clamps to 3).
    let a = VirtualSelectionEndpoint::new(lp, "k0", "body", 4);
    let b = VirtualSelectionEndpoint::new(lp, "k0", "body", 999);
    assert!(rt.set_virtual_selection(b.clone(), a.clone())); // backward!
    let sel = rt.virtual_selection().unwrap();
    assert_eq!(sel.backward, Some(true));
    assert_eq!(sel.focus.byte_offset(), 3, "mid-UTF-8 byte must floor to char boundary");
    assert_eq!(sel.anchor.byte_offset(), "café 🌍 row 0".len());
    assert_eq!(rt.selected_text().as_deref(), Some("é 🌍 row 0"));

    // Mid-char offset on UNMOUNTED row: held symbolically, clamped safely on copy AND on mount.
    let u0 = VirtualSelectionEndpoint::new(lp, "k2", "body", 4);
    let u1 = VirtualSelectionEndpoint::new(lp, "k35", "body", 8); // inside '🌍' (bytes 6..10)
    assert!(rt.set_virtual_selection(u1.clone(), u0.clone()));
    assert_eq!(rt.virtual_selection().unwrap().backward, Some(true));
    let copied = rt.selected_text().expect("copy clamps unmounted UTF-8");
    assert!(copied.starts_with("é 🌍 row 2\n"));
    assert!(copied.ends_with("\ncafé "));

    // Two unmounted endpoints bracketing mounted middle rows: middle rows still get highlight rects.
    scroll_to_y(&mut rt, "scroll", 18.0 * ROW_H);
    let mid_geo = rt.virtual_selection_range_geometry(&u1, &u0);
    assert_eq!(mid_geo.start_state, VirtualEndpointState::Unmounted);
    assert_eq!(mid_geo.end_state, VirtualEndpointState::Unmounted);
    assert!(mid_geo.backward);
    assert!(!mid_geo.rects.is_empty(), "mounted middle rows must emit highlight rects");
    assert!(mid_geo.rects.iter().all(|r| !r.contains_start && !r.contains_end));

    // Prepending rows keeps selection valid and refreshes row_index.
    let rev_before_prepend = rt.virtual_selection_revision();
    rt.update(|s, _| {
        s.keys.insert(0, "pre0".into());
        s.texts.insert(0, "prepended".into());
    });
    rt.frame(0.016);
    assert!(rt.virtual_selection().is_some());
    assert_eq!(rt.virtual_selection_revision(), rev_before_prepend);
    let doc_sel = rt.virtual_document_selection().unwrap();
    assert_eq!(doc_sel.start().row_index(), 3); // k2 shifted from 2 -> 3
    assert_eq!(doc_sel.end().row_index(), 36); // k35 shifted from 35 -> 36
    assert!(doc_sel.backward());

    // Reusing key k35 with shorter content clamps byte_offset on mount and bumps revision.
    rt.update(|s, _| {
        let idx = s.keys.iter().position(|k| k == "k35").unwrap();
        s.texts[idx] = "hi".into();
    });
    let rev_before_mount = rt.virtual_selection_revision();
    scroll_to_y(&mut rt, "scroll", 36.0 * ROW_H - 60.0);
    let sel_clamped = rt.virtual_selection().expect("reused key must stay selected");
    assert_eq!(sel_clamped.anchor.byte_offset(), 2);
    assert!(rt.virtual_selection_revision() > rev_before_mount);

    // Dropping child_path on mounted row clears selection and bumps revision.
    let rev_before_child_drop = rt.virtual_selection_revision();
    rt.update(|s, _| s.drop_child = Some("k35".into()));
    rt.frame(0.016);
    assert!(rt.virtual_selection().is_none());
    assert!(rt.virtual_selection_revision() > rev_before_child_drop);
    assert_eq!(
        rt.virtual_selection_endpoint_geometry(&u1, VirtualSelectionAffinity::Downstream),
        VirtualSelectionQuery::Missing
    );

    // Removing row_key from list drops active selection, bumps revision, and reports Missing.
    let a_live = VirtualSelectionEndpoint::new(lp, "k1", "body", 0);
    let b_overscan = VirtualSelectionEndpoint::new(lp, "k30", "body", 2);
    let b_live = VirtualSelectionEndpoint::new(lp, "k5", "body", 2);
    assert!(rt.set_virtual_selection(a_live.clone(), b_live.clone()));
    let rev_before_remove = rt.virtual_selection_revision();
    rt.update(|s, _| {
        let idx = s.keys.iter().position(|k| k == "k1").unwrap();
        s.keys.remove(idx);
        s.texts.remove(idx);
    });
    rt.frame(0.016);
    assert!(rt.virtual_selection().is_none());
    assert!(rt.virtual_selection_revision() > rev_before_remove);
    assert_eq!(
        rt.virtual_selection_endpoint_geometry(&a_live, VirtualSelectionAffinity::Downstream),
        VirtualSelectionQuery::Missing
    );
    assert_eq!(
        rt.virtual_selection_endpoint_geometry(&b_live, VirtualSelectionAffinity::Downstream),
        VirtualSelectionQuery::Unmounted
    );
    let overscan_geo = rt
        .virtual_selection_endpoint_geometry(&b_overscan, VirtualSelectionAffinity::Downstream)
        .ready()
        .expect("k30 is mounted in overscan above viewport");
    assert!(!overscan_geo.visible);
    assert_eq!(overscan_geo.caret_rect, [0.0; 4]);
    let missing_rg = rt.virtual_selection_range_geometry(&a_live, &b_live);
    assert!(missing_rg.has_missing());
    assert_eq!(missing_rg.start_state, VirtualEndpointState::Missing);
    assert_eq!(missing_rg.end_state, VirtualEndpointState::Unmounted);
    assert!(missing_rg.rects.is_empty());
}

#[test]
fn hide_ui_flag_virtual_document_copy_and_copy_invalidation() {
    struct App {
        composer: TextEdit,
        keys: Vec<String>,
        doc_rev: u64,
    }
    const ROW_H: f32 = 28.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let rev = s.doc_rev;
        col()
            .key("root")
            .size(300.0, 220.0)
            .child(
                col()
                    .key("scroll")
                    .size(300.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .selection_group(true)
                            .virtual_document_copy(rev, move |range| {
                                Some(format!(
                                    "doc(r{rev}):{}:{}..{}:{}",
                                    range.start().row_key(),
                                    range.start().byte_offset(),
                                    range.end().row_key(),
                                    range.end().byte_offset()
                                ))
                            })
                            .virtual_rows(
                                s.keys.len(),
                                ROW_H,
                                |s: &App, i| s.keys[i].clone().into(),
                                move |s, i| {
                                    BUILT.set(BUILT.get() + 1);
                                    text(format!("row-{}", s.keys[i]))
                                        .font(style)
                                        .w_full()
                                        .h(ROW_H)
                                        .selectable(true)
                                },
                            ),
                    ),
            )
            .child(
                text_input(&s.composer, style)
                    .key("composer")
                    .w_full()
                    .h(40.0)
                    .on_edit(|s: &mut App| &mut s.composer),
            )
    }

    let mut composer = TextEdit::new("hello field");
    composer.set_selection(0, 5);
    let keys: Vec<String> = (0..50).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(
        App { composer, keys, doc_rev: 7 },
        view,
        (300.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let lp = "root/scroll/list";
    let doc_a = VirtualDocumentEndpoint::new(0, "r0", "", 1);
    let doc_b = VirtualDocumentEndpoint::new(1, "r1", "", 3);
    let ep_a = VirtualSelectionEndpoint::from_document_endpoint(lp, &doc_a);
    let ep_b = VirtualSelectionEndpoint::from_document_endpoint(lp, &doc_b);
    assert_eq!(ep_a.to_document_endpoint(0), doc_a);
    assert!(rt.set_virtual_selection(ep_a.clone(), ep_b.clone()));

    // Before hiding: painted_selection_ranges & selectable touch_selection_snapshot are active.
    assert!(!rt.core().painted_selection_ranges().is_empty());
    assert_eq!(
        rt.touch_selection_snapshot().map(|s| s.kind),
        Some(TouchSelectionKind::SelectableRange)
    );

    // Hide Rune's selectable highlight & handles for `list`.
    assert!(rt.set_virtual_selection_ui_hidden("list", true));
    assert!(rt.virtual_selection_ui_hidden("list"));
    assert!(rt.core().painted_selection_ranges().is_empty());
    assert!(rt.touch_selection_snapshot().is_none());
    // Focusing composer still shows the text field's own touch selection snapshot!
    rt.update(|s, tx| {
        s.composer.focused = true;
        s.composer.set_selection(0, 5);
        tx.focus("composer", false);
    });
    rt.frame(0.016);
    assert_eq!(
        rt.touch_selection_snapshot().map(|s| s.kind),
        Some(TouchSelectionKind::FieldRange)
    );

    // Un-hiding restores painted highlight on a new host selection.
    assert!(rt.set_virtual_selection_ui_hidden("list", false));
    assert!(!rt.virtual_selection_ui_hidden("list"));
    let ep_far = VirtualSelectionEndpoint::new(lp, "r45", "", 4);
    assert!(rt.set_virtual_selection(ep_a.clone(), ep_far.clone()));
    assert!(!rt.core().painted_selection_ranges().is_empty());

    // `virtual_document_copy` runs with 0 unmounted row builds.
    reset_built();
    assert_eq!(
        rt.virtual_selection_text(&ep_a, &ep_far).as_deref(),
        Some("doc(r7):r0:1..r45:4")
    );
    let mut job = rt.begin_selection_copy().expect("doc copy job");
    let (res, _) = step_all(&rt, &mut job, SelectionCopyBudget::rows(2));
    assert_eq!(res.text(), "doc(r7):r0:1..r45:4");
    assert_eq!(built(), 0, "virtual_document_copy must not build unmounted rows");
    assert_eq!(
        rt.step_selection_copy(&mut job, SelectionCopyBudget::rows(1)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::Finished)
    );

    // Invalidations: EndpointsMoved, SelectionCleared, VirtualKeysChanged.
    let mut job_move = rt.begin_selection_copy().unwrap();
    assert!(rt.set_virtual_selection(ep_a.clone(), ep_far.clone().with_byte_offset(2)));
    assert_eq!(
        rt.step_selection_copy(&mut job_move, SelectionCopyBudget::rows(1)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::EndpointsMoved)
    );

    let mut job_keys = rt.begin_selection_copy().unwrap();
    rt.update(|s, _| { s.keys.remove(10); });
    rt.frame(0.016);
    assert_eq!(
        rt.step_selection_copy(&mut job_keys, SelectionCopyBudget::rows(1)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::VirtualKeysChanged)
    );

    let mut job_clear = rt.begin_selection_copy().unwrap();
    assert!(rt.clear_virtual_selection());
    assert_eq!(
        rt.step_selection_copy(&mut job_clear, SelectionCopyBudget::rows(1)),
        SelectionCopyStep::Invalidated(SelectionCopyInvalidated::SelectionCleared)
    );
}

#[test]
fn rtl_direction_and_host_edge_scroll_without_mutating_selection() {
    struct App {
        wrap_scroll: bool,
    }
    const ROW_H: f32 = 40.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let vlist = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                40,
                ROW_H,
                |_: &App, i| format!("r{i}").into(),
                move |_, i| {
                    if i == 0 {
                        text("مرحبا بالعالم")
                            .dir(Direction::Rtl)
                            .font(style)
                            .w_full()
                            .h(ROW_H)
                            .selectable(true)
                    } else {
                        text(format!("row {i:02}"))
                            .font(style)
                            .w_full()
                            .h(ROW_H)
                            .selectable(true)
                    }
                },
            );
        if s.wrap_scroll {
            col().key("root").size(260.0, 120.0).child(
                col().key("group").size(260.0, 120.0).selection_group(true).child(
                    col()
                        .key("scroll")
                        .size(260.0, 120.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .child(vlist),
                ),
            )
        } else {
            col().key("root").size(260.0, 120.0).child(
                col()
                    .key("scroll")
                    .size(260.0, 120.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(vlist.selection_group(true)),
            )
        }
    }

    for wrap_scroll in [false, true] {
        let mut rt = Runtime::new(
            App { wrap_scroll },
            view,
            (260.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let group_key = if wrap_scroll { "group" } else { "list" };
        let list_path = if wrap_scroll {
            "root/group/scroll/list"
        } else {
            "root/scroll/list"
        };

        let rtl_ep = VirtualSelectionEndpoint::new(list_path, "r0", "", 0);
        let rtl_geo = rt
            .virtual_selection_endpoint_geometry(&rtl_ep, VirtualSelectionAffinity::Downstream)
            .ready()
            .expect("rtl row mounted");
        assert_eq!(rtl_geo.direction, Direction::Rtl);

        let anchor = VirtualSelectionEndpoint::new(list_path, "r1", "", 0);
        let focus = VirtualSelectionEndpoint::new(list_path, "r2", "", 3);
        assert!(rt.set_virtual_selection(anchor.clone(), focus.clone()));
        let sel_rev = rt.virtual_selection_revision();

        // Start host edge scroll near bottom edge (inside 24 pt HANDLE_EDGE_MARGIN of h=120).
        let st0 = rt.virtual_selection_edge_scroll_update(group_key, 80.0, 118.0);
        assert!(st0.active, "edge scroll should activate near bottom edge (wrap={wrap_scroll})");

        // Updating selection while dragging must keep host edge scroll running.
        let focus2 = VirtualSelectionEndpoint::new(list_path, "r2", "", 4);
        assert!(rt.set_virtual_selection(anchor.clone(), focus2.clone()));
        assert!(rt.virtual_selection_edge_scroll_status().active);
        let sel_rev_after = rt.virtual_selection_revision();
        assert!(sel_rev_after > sel_rev);

        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
        let status = rt.virtual_selection_edge_scroll_status();
        assert!(status.revision > st0.revision, "edge scroll must advance revision");
        assert!(status.delta[1] > 0.0, "expected downward scroll delta, got {:?}", status.delta);

        // Selection MUST NOT be mutated by Rune's edge scroll (`Effect::Extend` skipped).
        assert_eq!(rt.virtual_selection_revision(), sel_rev_after);
        let cur = rt.virtual_selection().unwrap();
        assert_eq!((cur.anchor, cur.focus), (anchor, focus2));

        // Update consumes accumulated delta.
        let consumed = rt.virtual_selection_edge_scroll_update(group_key, 80.0, 118.0);
        assert!(consumed.delta[1] > 0.0);
        assert_eq!(rt.virtual_selection_edge_scroll_status().delta, [0.0, 0.0]);

        // Stop halts edge scrolling.
        rt.virtual_selection_edge_scroll_stop();
        assert!(!rt.virtual_selection_edge_scroll_status().active);
        let rev_stopped = rt.virtual_selection_edge_scroll_status().revision;
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.virtual_selection_edge_scroll_status().revision, rev_stopped);
    }
}
#[test]
fn soft_wrap_affinity_collapsed_selection_copy_hook_and_rejections() {
    struct App {
        grouped: bool,
    }
    const ROW_H: f32 = 60.0;
    fn view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .selection_group(s.grouped)
            .selection_copy(|sel| Some(format!("CUSTOM:{}", sel.text())))
            .selection_copy_html(|sel| Some(format!("<b>{}</b>", sel.text())))
            .virtual_rows(
                20,
                ROW_H,
                |_: &App, i| format!("r{i}").into(),
                move |_, i| {
                    let body = if i == 0 {
                        "alpha bravo charlie delta echo foxtrot".to_owned()
                    } else {
                        format!("item {i}")
                    };
                    text(body).font(style).wrap().w(110.0).h(ROW_H).selectable(true)
                },
            );
        col().key("root").size(160.0, 140.0).child(
            col()
                .key("scroll")
                .size(160.0, 140.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let mut rt = Runtime::new(
        App { grouped: true },
        view,
        (160.0, 140.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let lp = "root/scroll/list";

    // Rejections: mismatched list paths, missing list, missing row_key, missing mounted child_path.
    let ok0 = VirtualSelectionEndpoint::new(lp, "r0", "", 0);
    let ok1 = VirtualSelectionEndpoint::new(lp, "r15", "", 4);
    assert!(!rt.set_virtual_selection(
        ok0.clone(),
        VirtualSelectionEndpoint::new("root/scroll/other", "r0", "", 2)
    ));
    assert!(!rt.set_virtual_selection(
        ok0.clone(),
        VirtualSelectionEndpoint::new(lp, "missing", "", 0)
    ));
    assert!(!rt.set_virtual_selection(
        VirtualSelectionEndpoint::new(lp, "r0", "nope", 0),
        ok1.clone()
    ));

    // Collapsed range reads back cleanly, yields empty range rects & empty virtual_selection_text.
    let collapsed = VirtualSelectionEndpoint::new(lp, "r0", "", 6);
    assert!(rt.set_virtual_selection(collapsed.clone(), collapsed.clone()));
    assert_eq!(rt.virtual_selection().unwrap().backward, Some(false));
    assert!(rt.virtual_selection_range_geometry(&collapsed, &collapsed).rects.is_empty());
    assert_eq!(rt.virtual_selection_text(&collapsed, &collapsed).as_deref(), Some(""));
    assert!(rt.begin_selection_copy().is_none());

    // Soft-wrap affinity: find a wrap boundary byte where Upstream and Downstream carets sit on different lines.
    let sample = "alpha bravo charlie delta echo foxtrot";
    let mut found_wrap = false;
    for byte in 1..sample.len() {
        let ep = VirtualSelectionEndpoint::new(lp, "r0", "", byte);
        let up = rt
            .virtual_selection_endpoint_geometry(&ep, VirtualSelectionAffinity::Upstream)
            .ready()
            .unwrap();
        let dn = rt
            .virtual_selection_endpoint_geometry(&ep, VirtualSelectionAffinity::Downstream)
            .ready()
            .unwrap();
        if (dn.line_rect[1] - up.line_rect[1]).abs() > 5.0 {
            assert_eq!(up.affinity, VirtualSelectionAffinity::Upstream);
            assert_eq!(dn.affinity, VirtualSelectionAffinity::Downstream);
            found_wrap = true;
            break;
        }
    }
    assert!(found_wrap, "expected a soft-wrap boundary with distinct Upstream/Downstream line rects");

    // Enclosing `selection_copy` / `selection_copy_html` hooks run via incremental copy across unmounted rows.
    assert!(rt.set_virtual_selection(
        VirtualSelectionEndpoint::new(lp, "r1", "", 0),
        VirtualSelectionEndpoint::new(lp, "r15", "", 4),
    ));
    let mut job = rt.begin_selection_copy().unwrap();
    let (res, _) = step_all(&rt, &mut job, SelectionCopyBudget::rows(5));
    assert!(res.text().starts_with("CUSTOM:item 1\n"));
    assert!(res.text().ends_with("\nitem"));
    assert!(res.html().unwrap().starts_with("<b>item 1\n"));

    // Cross-row selection rejected when `selection_group` is off, while same-element still works.
    rt.update(|s, _| s.grouped = false);
    rt.frame(0.016);
    assert!(rt.virtual_selection().is_none(), "turning off selection_group drops cross-row selection");
    assert!(!rt.set_virtual_selection(ok0.clone(), ok1));
    assert!(rt.set_virtual_selection(
        VirtualSelectionEndpoint::new(lp, "r0", "", 0),
        VirtualSelectionEndpoint::new(lp, "r0", "", 5),
    ));
    assert_eq!(rt.selected_text().as_deref(), Some("alpha"));
}
