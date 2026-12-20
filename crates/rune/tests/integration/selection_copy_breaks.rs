//! `El::copy_breaks` and `El::copy_prefix`: a group's copy leaves the newlines its texts ask for
//! between them, the larger of the two, and puts a text's prefix before it when the copy takes it
//! from its start along with other texts or covers the element's whole copied text. A partial copy
//! of one text alone goes without its prefix.

use rune::{Cx, El, Env, Runtime, TextStyle, col, text};
use crate::support::{command, drag, glyphs, tick, wait};

fn view(_: &(), _: &mut Cx<()>) -> El {
    let style = TextStyle::new(14.0, 400.0).lh(20.0);
    let t = |content: &str, key: &str| text(content.to_owned()).key(key).font(style).w_full().selectable(true);
    col().w_full().h_full().padding(10.0)
        .child(col().key("group").w(400.0).gap(12.0).selection_group(true)
            .child(t("first para", "a").copy_breaks(2, 2))
            .child(t("one", "i0").copy_prefix("- "))
            .child(t("two", "i1").copy_prefix("- "))
            .child(t("plain", "p")))
}

fn runtime() -> (Runtime<()>, rune::clipboard::MemoryClipboard) {
    let mut rt = Runtime::new((), view, (500.0, 500.0), Env::new(true, 2.0));
    rt.frame(0.0);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    (rt, clipboard)
}

fn before(g: (f32, f32)) -> (f32, f32) { (g.0 - 3.0, g.1) }
fn after(g: (f32, f32)) -> (f32, f32) { (g.0 + 3.0, g.1) }

#[test]
fn copy_leaves_the_breaks_and_prefixes_texts_ask_for() {
    let (mut rt, clipboard) = runtime();
    let a = glyphs(&rt, "a");
    let p = glyphs(&rt, "p");
    // Glyphs skip spaces: a[5] is the "p" of "para".
    drag(&mut rt, before(a[5]), after(p[1]));
    assert_eq!(rt.selected_text().as_deref(), Some("para\n\n- one\n- two\npl"));
    command(&mut rt, 'c');
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some("para\n\n- one\n- two\npl"));
}

#[test]
fn a_whole_single_text_keeps_its_prefix_and_partial_goes_without() {
    let (mut rt, _) = runtime();
    let one = glyphs(&rt, "i0");
    let two = glyphs(&rt, "i1");
    // Whole single text keeps its copy_prefix.
    drag(&mut rt, (two[0].0 - 1.0, two[0].1), after(two[2]));
    assert_eq!(rt.selected_text().as_deref(), Some("- two"));
    wait(&mut rt);
    rt.update(|_, tx| tx.clear_text_selection());
    tick(&mut rt);
    // Partial single text (from start or from inside) drops its copy_prefix.
    drag(&mut rt, (two[0].0 - 1.0, two[0].1), after(two[1]));
    assert_eq!(rt.selected_text().as_deref(), Some("tw"));
    wait(&mut rt);
    rt.update(|_, tx| tx.clear_text_selection());
    tick(&mut rt);
    drag(&mut rt, before(two[1]), after(two[2]));
    assert_eq!(rt.selected_text().as_deref(), Some("wo"));
    wait(&mut rt);
    // Across items starting mid-word: first drops its prefix, second keeps it.
    drag(&mut rt, before(one[1]), after(two[2]));
    assert_eq!(rt.selected_text().as_deref(), Some("ne\n- two"));
}

fn finish_incremental_copy<S: 'static>(rt: &Runtime<S>, max_rows: usize) -> String {
    let mut job = rt.begin_selection_copy().expect("begin_selection_copy");
    let mut steps = 0;
    loop {
        steps += 1;
        assert!(steps < 500, "incremental copy did not finish");
        match rt.step_selection_copy(&mut job, rune::SelectionCopyBudget::rows(max_rows)) {
            rune::SelectionCopyStep::Pending(_) => {}
            rune::SelectionCopyStep::Complete(res) => return res.text().to_owned(),
            rune::SelectionCopyStep::Invalidated(why) => panic!("unexpected invalidation: {why:?}"),
        }
    }
}

#[test]
fn mounted_drag_preserves_blank_lines_including_copy_breaks_and_truncate() {
    struct Cfg {
        breaks: Option<(u8, u8)>,
        truncate: bool,
    }
    fn doc_view(cfg: &Cfg, _: &mut Cx<Cfg>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mk = |content: &str, key: &str| {
            let mut t = text(content.to_owned()).key(key).font(style).selectable(true);
            t = if cfg.truncate { t.truncate() } else { t.w_full() };
            if let Some((b, a)) = cfg.breaks {
                t = t.copy_breaks(b, a);
            }
            t
        };
        col().w_full().h_full().padding(10.0).child(
            col()
                .key("group")
                .w(400.0)
                .selection_group(true)
                .child(mk("Welcome. Read it.", "l0"))
                .child(mk("", "l1"))
                .child(mk("An unresolved link", "l2")),
        )
    }

    for cfg in [
        Cfg { breaks: None, truncate: false },
        Cfg { breaks: Some((0, 2)), truncate: false },
        Cfg { breaks: None, truncate: true },
    ] {
        let mut rt = Runtime::new(cfg, doc_view, (500.0, 300.0), Env::new(true, 2.0));
        rt.frame(0.0);
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);

        let g0 = glyphs(&rt, "l0");
        let g2 = glyphs(&rt, "l2");
        drag(&mut rt, before(g0[0]), after(*g2.last().unwrap()));

        let expected = "Welcome. Read it.\n\nAn unresolved link";
        assert_eq!(rt.selected_text().as_deref(), Some(expected));
        assert_eq!(rt.selection().unwrap().text(), expected);
        assert_eq!(rt.selection().unwrap().texts().len(), 2, "empty row must not enter TextSelection::texts()");
        assert_eq!(finish_incremental_copy(&rt, 4), expected);
        command(&mut rt, 'c');
        assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(expected));
    }
}

#[test]
fn multiple_consecutive_blank_lines_and_custom_copy_breaks() {
    struct Cfg {
        lines: Vec<&'static str>,
        first_after: u8,
    }
    fn list_view(cfg: &Cfg, _: &mut Cx<Cfg>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut g = col().key("group").w(400.0).selection_group(true);
        for (i, &line) in cfg.lines.iter().enumerate() {
            let mut t = text(line).key(format!("l{i}")).font(style).w_full().selectable(true);
            if i == 0 && cfg.first_after > 0 {
                t = t.copy_breaks(0, cfg.first_after);
            }
            g = g.child(t);
        }
        col().w_full().h_full().padding(10.0).child(g)
    }

    // ["A", "", "", "B"] -> "A\n\n\nB"
    let mut rt = Runtime::new(
        Cfg { lines: vec!["A", "", "", "B"], first_after: 0 },
        list_view,
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    let ga = glyphs(&rt, "l0");
    let gb = glyphs(&rt, "l3");
    drag(&mut rt, before(ga[0]), after(gb[0]));
    assert_eq!(rt.selected_text().as_deref(), Some("A\n\n\nB"));
    assert_eq!(finish_incremental_copy(&rt, 4), "A\n\n\nB");

    // copy_breaks(0, 3) on "A" with one empty row -> "A\n\n\nB"
    let mut rt3 = Runtime::new(
        Cfg { lines: vec!["A", "", "B"], first_after: 3 },
        list_view,
        (400.0, 300.0),
        Env::new(true, 2.0),
    );
    rt3.frame(0.0);
    let ga = glyphs(&rt3, "l0");
    let gb = glyphs(&rt3, "l2");
    drag(&mut rt3, before(ga[0]), after(gb[0]));
    assert_eq!(rt3.selected_text().as_deref(), Some("A\n\n\nB"));
    assert_eq!(finish_incremental_copy(&rt3, 4), "A\n\n\nB");
}

#[test]
fn virtual_rows_drag_and_unmounted_blank_lines_across_all_copy_modes() {
    use rune::{GrowthSpec, ScrollSpec, VirtualSelectionEndpoint};

    struct App {
        lines: Vec<&'static str>,
    }
    const ROW_H: f32 = 24.0;
    fn virt_view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().key("root").size(400.0, 120.0).child(
            col()
                .key("scroll")
                .size(400.0, 120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_overscan(0.0, 0.0)
                        .virtual_rows(
                            s.lines.len(),
                            ROW_H,
                            |_: &App, i| format!("r{i:02}").into(),
                            move |s, i| {
                                col().w_full().h(ROW_H).child(
                                    text(s.lines[i])
                                        .key("t")
                                        .font(style)
                                        .truncate()
                                        .selectable(true),
                                )
                            },
                        ),
                ),
        )
    }

    // Exact #7054 drag on mounted virtual_rows.
    let mut rt_short = Runtime::new(
        App { lines: vec!["Welcome. Read it.", "", "An unresolved link"] },
        virt_view,
        (400.0, 120.0),
        Env::new(true, 2.0),
    );
    rt_short.frame(0.0);
    let clipboard = rune::clipboard::memory();
    rt_short.use_clipboard(&clipboard);
    let g0 = crate::support::glyphs_at(&rt_short, "root/scroll/rows/r00/t");
    let g2 = crate::support::glyphs_at(&rt_short, "root/scroll/rows/r02/t");
    drag(&mut rt_short, before(g0[0]), after(*g2.last().unwrap()));
    let expected_short = "Welcome. Read it.\n\nAn unresolved link";
    assert_eq!(rt_short.selected_text().as_deref(), Some(expected_short));
    assert_eq!(rt_short.selection().unwrap().text(), expected_short);
    command(&mut rt_short, 'c');
    assert_eq!(clipboard.text().as_deref().map(String::as_str), Some(expected_short));

    // Spanning mounted -> unmounted blank row(s) -> unmounted non-empty -> mounted end.
    let lines = vec![
        "Row 00", "", "Row 02", "Row 03", "", "", "Row 06", "Row 07", "", "Row 09", "", "Row 11",
    ];
    let mut rt = Runtime::new(App { lines }, virt_view, (400.0, 120.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("rows"));
    rt.frame(0.016);
    let expected = "Row 00\n\nRow 02\nRow 03\n\n\nRow 06\nRow 07\n\nRow 09\n\nRow 11";
    assert_eq!(rt.selected_text().as_deref(), Some(expected));
    assert_eq!(rt.selection().unwrap().text(), expected);
    assert_eq!(finish_incremental_copy(&rt, 2), expected);

    // Host virtual selection across the same unmounted blank rows.
    let list_path = "root/scroll/rows";
    let a = VirtualSelectionEndpoint::new(list_path, "r00", "t", 0);
    let b = VirtualSelectionEndpoint::new(list_path, "r11", "t", 6);
    assert_eq!(rt.virtual_selection_text(&a, &b).as_deref(), Some(expected));
    assert!(rt.set_virtual_selection(a, b));
    rt.frame(0.016);
    assert_eq!(rt.selected_text().as_deref(), Some(expected));
    assert_eq!(rt.selection().unwrap().text(), expected);
    assert_eq!(finish_incremental_copy(&rt, 2), expected);
}

#[test]
fn multi_virtual_list_incremental_copy_preserves_blank_lines() {
    use rune::{GrowthSpec, ScrollSpec};

    struct MultiApp {
        top: Vec<&'static str>,
        bottom: Vec<&'static str>,
    }
    const ROW_H: f32 = 24.0;
    fn multi_view(s: &MultiApp, _: &mut Cx<MultiApp>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().key("root").size(400.0, 120.0).child(
            col()
                .key("scroll")
                .size(400.0, 120.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("grp")
                        .w_full()
                        .selection_group(true)
                        .child(
                            col()
                                .key("list_a")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.0, 0.0)
                                .virtual_rows(
                                    s.top.len(),
                                    ROW_H,
                                    |_: &MultiApp, i| format!("a{i}").into(),
                                    move |s, i| {
                                        col().w_full().h(ROW_H).child(
                                            text(s.top[i]).key("t").font(style).w_full().selectable(true),
                                        )
                                    },
                                ),
                        )
                        .child(
                            col()
                                .key("list_b")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_overscan(0.0, 0.0)
                                .virtual_rows(
                                    s.bottom.len(),
                                    ROW_H,
                                    |_: &MultiApp, i| format!("b{i}").into(),
                                    move |s, i| {
                                        col().w_full().h(ROW_H).child(
                                            text(s.bottom[i]).key("t").font(style).w_full().selectable(true),
                                        )
                                    },
                                ),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(
        MultiApp {
            top: vec!["A0", "", "A2", "A3", "", "A5", "A6"],
            bottom: vec!["B0", "", "", "B3", "B4", "", "B6"],
        },
        multi_view,
        (400.0, 120.0),
        Env::new(true, 2.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("grp"));
    rt.frame(0.016);
    let expected = "A0\n\nA2\nA3\n\nA5\nA6\nB0\n\n\nB3\nB4\n\nB6";
    assert_eq!(rt.selected_text().as_deref(), Some(expected));
    assert_eq!(rt.selection().unwrap().text(), expected);
    assert_eq!(finish_incremental_copy(&rt, 2), expected);
}

#[test]
fn boundary_and_table_regression_guards_for_empty_texts() {
    use rune::{TouchSelectionHandle, row};

    // Leading/trailing empties: ["", "B", "", "C", ""] -> "B\n\nC"; ["", ""] -> None.
    struct LinesApp(Vec<&'static str>);
    fn lines_view(s: &LinesApp, _: &mut Cx<LinesApp>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let mut g = col().key("grp").w(320.0).selection_group(true);
        for (i, &l) in s.0.iter().enumerate() {
            g = g.child(text(l).key(format!("l{i}")).font(style).w_full().selectable(true));
        }
        col().w_full().h_full().child(g)
    }
    let mut rt_edges = Runtime::new(
        LinesApp(vec!["", "B", "", "C", ""]),
        lines_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_edges.frame(0.0);
    rt_edges.update(|_, tx| tx.select_all_text("grp"));
    rt_edges.frame(0.016);
    assert_eq!(rt_edges.selected_text().as_deref(), Some("B\n\nC"));
    assert_eq!(finish_incremental_copy(&rt_edges, 4), "B\n\nC");

    let mut rt_all_empty = Runtime::new(
        LinesApp(vec!["", ""]),
        lines_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_all_empty.frame(0.0);
    rt_all_empty.update(|_, tx| tx.select_all_text("grp"));
    rt_all_empty.frame(0.016);
    assert_eq!(rt_all_empty.selected_text(), None);

    // Non-empty byte-0 clamp: ["alpha", "", "omega"(0..0)] -> "alpha" (no trailing newline).
    let mut rt_clamp = Runtime::new(
        LinesApp(vec!["alpha", "", "omega"]),
        lines_view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_clamp.frame(0.0);
    rt_clamp.update(|_, tx| tx.select_all_text("grp"));
    rt_clamp.frame(0.016);
    let r2 = rt_clamp.presented("l2").expect("l2").0;
    assert!(rt_clamp.touch_handle_grab(TouchSelectionHandle::End, r2[0] + 200.0, r2[1] + 10.0));
    assert!(rt_clamp.touch_handle_drag(r2[0], r2[1] + 10.0));
    rt_clamp.touch_handle_release();
    assert_eq!(rt_clamp.selected_text().as_deref(), Some("alpha"));
    assert_eq!(finish_incremental_copy(&rt_clamp, 4), "alpha");

    // Empty [2, 2] block between [2, 2] paragraphs -> "Before.\n\nAfter.".
    fn para_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().w_full().h_full().child(
            col()
                .key("grp")
                .w(320.0)
                .selection_group(true)
                .child(text("Before.").key("p0").font(style).w_full().copy_breaks(2, 2).selectable(true))
                .child(text("").key("p1").font(style).w_full().copy_breaks(2, 2).selectable(true))
                .child(text("After.").key("p2").font(style).w_full().copy_breaks(2, 2).selectable(true)),
        )
    }
    let mut rt_para = Runtime::new((), para_view, (320.0, 200.0), Env::new(true, 1.0));
    rt_para.frame(0.0);
    rt_para.update(|_, tx| tx.select_all_text("grp"));
    rt_para.frame(0.016);
    assert_eq!(rt_para.selected_text().as_deref(), Some("Before.\n\nAfter."));

    // Table cells: leading empty cell, middle empty cell, and all-empty table row.
    fn table_view_1(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let cell = |s: &str| text(s).font(style).w(100.0).h(22.0).selectable(true);
        col().w_full().h_full().child(
            col()
                .key("grp")
                .w(320.0)
                .selection_group(true)
                .child(text("Before.").font(style).w_full().copy_breaks(2, 2).selectable(true))
                .child(row().w_full().child(cell("")).child(cell("West")).child(cell("Centre"))),
        )
    }
    let mut rt_t1 = Runtime::new((), table_view_1, (360.0, 200.0), Env::new(true, 1.0));
    rt_t1.frame(0.0);
    rt_t1.update(|_, tx| tx.select_all_text("grp"));
    rt_t1.frame(0.016);
    assert_eq!(rt_t1.selected_text().as_deref(), Some("Before.\n\nWest\tCentre"));

    fn table_view_2(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let cell = |s: &str| text(s).font(style).w(100.0).h(22.0).selectable(true);
        col().w_full().h_full().child(
            col()
                .key("grp")
                .w(320.0)
                .selection_group(true)
                .child(row().w_full().child(cell("North")).child(cell("")).child(cell("Centre"))),
        )
    }
    let mut rt_t2 = Runtime::new((), table_view_2, (360.0, 200.0), Env::new(true, 1.0));
    rt_t2.frame(0.0);
    rt_t2.update(|_, tx| tx.select_all_text("grp"));
    rt_t2.frame(0.016);
    assert_eq!(rt_t2.selected_text().as_deref(), Some("North\tCentre"));

    fn table_view_3(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        let cell = |s: &str| text(s).font(style).w(100.0).h(22.0).selectable(true);
        col().w_full().h_full().child(
            col()
                .key("grp")
                .w(320.0)
                .selection_group(true)
                .child(row().w_full().child(cell("A")).child(cell("B")))
                .child(row().w_full().child(cell("")).child(cell("")).child(cell("")))
                .child(row().w_full().child(cell("C")).child(cell("D"))),
        )
    }
    let mut rt_t3 = Runtime::new((), table_view_3, (360.0, 200.0), Env::new(true, 1.0));
    rt_t3.frame(0.0);
    rt_t3.update(|_, tx| tx.select_all_text("grp"));
    rt_t3.frame(0.016);
    assert_eq!(rt_t3.selected_text().as_deref(), Some("A\tB\n\nC\tD"));
}

#[test]
fn uncopied_row_does_not_insert_phantom_blank_line_and_tight_byte_cap_never_panics() {
    fn uncopied_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().w_full().h_full().child(
            col()
                .key("grp")
                .w(320.0)
                .selection_group(true)
                .child(text("Alpha").key("a").font(style).w_full().selectable(true))
                .child(
                    text("CHROME")
                        .key("u")
                        .font(style)
                        .w_full()
                        .uncopied(0..6)
                        .selectable(true),
                )
                .child(text("Beta").key("b").font(style).w_full().selectable(true)),
        )
    }

    let mut rt = Runtime::new((), uncopied_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_all_text("grp"));
    rt.frame(0.016);
    assert_eq!(
        rt.selected_text().as_deref(),
        Some("Alpha\nBeta"),
        "fully .uncopied(..) non-empty row must not insert a phantom blank line"
    );
    assert_eq!(finish_incremental_copy(&rt, 4), "Alpha\nBeta");

    // Bounded copy where max_bytes < copy_prefix.len() on a partial single-piece selection must not panic.
    fn prefix_view(_: &(), _: &mut Cx<()>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().w_full().h_full().child(
            text("hello world")
                .key("item")
                .font(style)
                .w(320.0)
                .copy_prefix("• ")
                .selectable(true),
        )
    }

    let mut rt_pref = Runtime::new((), prefix_view, (320.0, 120.0), Env::new(true, 1.0));
    rt_pref.frame(0.0);
    rt_pref.update(|_, tx| tx.select_text("item", 0..5));
    rt_pref.frame(0.016);
    for cap in [0usize, 1, 2, 3, 4] {
        let mut job = rt_pref
            .begin_selection_copy()
            .expect("begin_selection_copy")
            .with_max_bytes(cap);
        match rt_pref.step_selection_copy(&mut job, rune::SelectionCopyBudget::rows(4)) {
            rune::SelectionCopyStep::Complete(res) => {
                assert!(res.byte_limit_reached(), "cap={cap} must mark byte_limit_reached");
                assert!(res.text().len() <= cap, "cap={cap} exceeded limit: {:?}", res.text());
            }
            other => panic!("cap={cap}: unexpected step {other:?}"),
        }
    }
}

#[test]
fn offscreen_collapsed_clipping_ancestor_around_empty_text_matches_mounted_copy() {
    use rune::{GrowthSpec, ScrollSpec};

    struct App {
        rows: usize,
        viewport_h: f32,
        live_h: rune::Live<f32>,
    }
    const ROW_H: f32 = 24.0;
    fn parity_view(s: &App, _: &mut Cx<App>) -> El {
        let style = TextStyle::new(14.0, 400.0).lh(20.0);
        col().key("root").size(360.0, s.viewport_h).child(
            col()
                .key("scroll")
                .size(360.0, s.viewport_h)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .key("rows")
                        .w_full()
                        .growth(GrowthSpec::default())
                        .selection_group(true)
                        .virtual_overscan(0.0, 0.0)
                        .virtual_rows(
                            s.rows,
                            ROW_H,
                            |_: &App, i| format!("r{i:02}").into(),
                            move |s, i| {
                                if i == 5 {
                                    // Collapsed zero-height clipping ancestor around an empty selectable text node:
                                    // must be excluded both when mounted and when walked offscreen.
                                    col().w_full().h(ROW_H).child(
                                        col()
                                            .w_full()
                                            .h(0.0)
                                            .clip_rounded(0.0)
                                            .child(text("").key("hidden_empty").font(style).w_full().selectable(true)),
                                    )
                                } else if i == 6 {
                                    // `.max_h(0.0)` clamps even positive `.live_height(..)` and `.h(..)` to 0 -> collapsed both mounted and offscreen.
                                    col().w_full().h(ROW_H).child(
                                        col()
                                            .w_full()
                                            .h(ROW_H)
                                            .live_height(&s.live_h)
                                            .max_h(0.0)
                                            .clip_rounded(0.0)
                                            .child(text("").key("max_h_zero").font(style).w_full().selectable(true)),
                                    )
                                } else if i == 7 {
                                    // `.h(0.0).min_h(24.0)`: CSS/Taffy min overrides base/max -> visible both mounted and offscreen!
                                    col().w_full().h(ROW_H).child(
                                        col()
                                            .w_full()
                                            .h(0.0)
                                            .min_h(ROW_H)
                                            .clip_rounded(0.0)
                                            .child(text("min-floor-visible").key("min_vis").font(style).w_full().selectable(true)),
                                    )
                                } else if i == 8 {
                                    // Visible empty row: must still preserve a blank line both mounted and offscreen.
                                    col().w_full().h(ROW_H).child(
                                        text("").key("blank").font(style).truncate().selectable(true),
                                    )
                                } else {
                                    col().w_full().h(ROW_H).child(
                                        text(format!("line-{i:02}"))
                                            .key("t")
                                            .font(style)
                                            .w_full()
                                            .selectable(true),
                                    )
                                }
                            },
                        ),
                ),
        )
    }

    // All 11 rows mounted (viewport 360 >= 11 * 24 = 264).
    let mut rt_mounted = Runtime::new(
        App { rows: 11, viewport_h: 360.0, live_h: rune::Live::new(ROW_H) },
        parity_view,
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    rt_mounted.frame(0.0);
    rt_mounted.update(|_, tx| tx.select_all_text("rows"));
    rt_mounted.frame(0.016);
    let mounted_text = rt_mounted.selected_text().expect("mounted selected_text");
    assert_eq!(
        mounted_text,
        "line-00\nline-01\nline-02\nline-03\nline-04\nmin-floor-visible\n\nline-09\nline-10",
        "mounted copy must skip .h(0.0) and .live_height(+).max_h(0.0) collapsed clips, keep .h(0.0).min_h(24.0), and preserve visible blank row"
    );

    // Rows 5..10 unmounted (viewport 72 -> only first 3 rows mounted).
    let mut rt_offscreen = Runtime::new(
        App { rows: 11, viewport_h: 72.0, live_h: rune::Live::new(ROW_H) },
        parity_view,
        (360.0, 72.0),
        Env::new(true, 1.0),
    );
    rt_offscreen.frame(0.0);
    rt_offscreen.update(|_, tx| tx.select_all_text("rows"));
    rt_offscreen.frame(0.016);
    assert_eq!(
        rt_offscreen.selected_text().as_deref(),
        Some(mounted_text.as_str()),
        "offscreen copy must match mounted copy for .h(0.0), .live_height(+).max_h(0.0), and .h(0.0).min_h(24.0) clipping ancestors"
    );
    assert_eq!(finish_incremental_copy(&rt_offscreen, 2), mounted_text);
}
