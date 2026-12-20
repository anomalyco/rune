//! Headless tests for [`Markdown::windowed`] large GFM table body windowing (`> 32` rows).

use std::fmt::Write as _;
use std::sync::Arc;

use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, VirtualSelectionEndpoint};

use super::*;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn make_table(rows: usize, prefix: &str, wide: bool) -> String {
    let mut out = if wide {
        String::from(
            "| IdentifierColumnWideHeader | PrimaryMetricColumnWide | NotesAndDescriptionColumnWide |\n\
             | :--- | :---: | ---: |\n",
        )
    } else {
        String::from("| Key | Value | Score |\n| :--- | :---: | ---: |\n")
    };
    for i in 0..rows {
        if wide {
            writeln!(
                out,
                "| {prefix}id-{i:03}-unbreakable-wide-token | {prefix}val-{i:03}-wide-payload | {i} |"
            )
            .unwrap();
        } else {
            writeln!(out, "| {prefix}row-{i} | {prefix}val-{i} | {i} |").unwrap();
        }
    }
    out
}

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|child| find_a11y(child, key))
}

fn find_a11y_by_role<'a>(node: &'a rune::rune_json::Value, role: &str) -> Option<&'a rune::rune_json::Value> {
    if node["role"] == role {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|child| find_a11y_by_role(child, role))
}

fn copy_cmd<S: 'static>(rt: &mut Runtime<S>) -> String {
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    clipboard.text().expect("clipboard text").to_string()
}

#[test]
fn windowed_false_and_small_tables_stay_eager_while_large_tables_window() {
    let style = MarkdownStyle::neutral(true).table_full_width(true).text_width(360.0);

    // 32 rows (<= WINDOW_TABLE_MIN_ROWS) with windowed(true) stays eager.
    let small_src = make_table(window::WINDOW_TABLE_MIN_ROWS, "", false);
    let mut small_rt = Runtime::new(
        (small_src, style.clone()),
        |(src, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(src.as_str()).windowed(true).render(s).key("md"))
        },
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut small_rt);
    let small_els = small_rt.elements();
    assert!(!small_els.iter().any(|e| e.key.as_deref() == Some("vrows")));
    assert_eq!(small_els.iter().filter(|e| e.role == "row").count(), window::WINDOW_TABLE_MIN_ROWS + 1);
    assert!(small_els.iter().any(|e| e.key.as_deref() == Some("r31")));

    // 80 rows with windowed(false) (default) stays eager.
    let large_src = make_table(80, "", false);
    let mut eager_rt = Runtime::new(
        (large_src.clone(), style.clone()),
        |(src, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(src.as_str()).windowed(false).render(s).key("md"))
        },
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut eager_rt);
    let eager_els = eager_rt.elements();
    assert!(!eager_els.iter().any(|e| e.key.as_deref() == Some("vrows")));
    assert_eq!(eager_els.iter().filter(|e| e.role == "row").count(), 81);
    assert!(eager_els.iter().any(|e| e.key.as_deref() == Some("r79")));

    // 80 rows with windowed(true) mounts only visible rows + overscan.
    let mut win_rt = Runtime::new(
        (large_src, style),
        |(src, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(src.as_str()).windowed(true).render(s).key("md"))
        },
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut win_rt);
    let win_els = win_rt.elements();
    let vrows = win_els.iter().find(|e| e.key.as_deref() == Some("vrows")).expect("vrows mounted");
    assert_eq!(vrows.role, "rowgroup");
    assert!(win_els.iter().any(|e| e.key.as_deref() == Some("th")));
    assert!(win_els.iter().any(|e| e.key.as_deref() == Some("r0")));
    assert!(!win_els.iter().any(|e| e.key.as_deref() == Some("r79")));
    let mounted_rows = win_els.iter().filter(|e| e.role == "row").count();
    assert!((2..81).contains(&mounted_rows), "expected windowed subset, got {mounted_rows}");
}

#[test]
fn windowed_wide_table_preserves_scroll_x_and_takes_remount_on_vertical_scroll() {
    struct State {
        src: String,
        style: MarkdownStyle,
        views: Rc<Cell<usize>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(320.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(s.src.as_str())
                        .key("doc")
                        .scroll_wide(true)
                        .windowed(true)
                        .render(&s.style),
                ),
        )
    }

    let style = MarkdownStyle::neutral(true)
        .text_width(320.0)
        .table_scroll_bar(Color::WHITE, Color::WHITE);
    let views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State { src: make_table(100, "", true), style, views: Rc::clone(&views) },
        view,
        (320.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let els0 = rt.elements();
    assert!(els0.iter().any(|e| e.key.as_deref() == Some("th")));
    assert!(els0.iter().any(|e| e.key.as_deref() == Some("r0")));
    assert!(!els0.iter().any(|e| e.key.as_deref() == Some("r99")));

    let views_before = views.get();
    let rebuilds_before = rt.stats.rebuilds;
    let remounts_before = rt.stats.remounts;

    for _ in 0..14 {
        rt.wheel(160.0, 90.0, -180.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);

    assert_eq!(views.get(), views_before, "vertical wheel scroll must run 0 view rebuilds");
    assert_eq!(rt.stats.rebuilds, rebuilds_before, "vertical wheel scroll must record 0 full rebuilds");
    assert!(rt.stats.remounts > remounts_before, "vertical wheel scroll must take CommitKind::Remount");

    let els1 = rt.elements();
    assert!(!els1.iter().any(|e| e.key.as_deref() == Some("r0")), "top rows should evict after scrolling down");
    assert!(
        els1.iter().any(|e| e.key.as_deref().is_some_and(|k| k.strip_prefix('r').and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n >= 20))),
        "deeper body rows should mount after scrolling down",
    );

    // Independent horizontal scroll on the table's `.scroll_x()` wrapper still works.
    rt.wheel_xy(160.0, 90.0, -120.0, 0.0);
    settle(&mut rt);
    let (hx, _) = rt.scroll_offset_f64("scroll").expect("table scroll_x state");
    assert!(hx > 0.0, "horizontal scroll_x wrapper must scroll independently: hx={hx}");
}

#[test]
fn streaming_row_append_preserves_measured_heights_without_jumping() {
    struct StreamState {
        src: AppendableSource,
        style: MarkdownStyle,
        views: Rc<Cell<usize>>,
    }

    fn view(s: &StreamState, _: &mut Cx<StreamState>) -> El {
        s.views.set(s.views.get() + 1);
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::for_stream(s.src.stream_key())
                        .key("stream-doc")
                        .streaming_motion(true)
                        .windowed(true)
                        .render_str(&s.style, s.src.as_str()),
                ),
        )
    }

    let kit = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&kit).table_card(&kit).text_width(360.0);
    let views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        StreamState {
            src: AppendableSource::with_text(42, make_table(80, "", false)),
            style,
            views: Rc::clone(&views),
        },
        view,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Scroll into the middle of the table so rows around r20 are measured and visible.
    rt.update(|_, tx| tx.scroll_to_y("vp", 600.0));
    settle(&mut rt);

    let (_, y_before) = rt.scroll_offset_f64("vp").expect("vertical scroll state");
    assert!(y_before > 100.0, "expected scrolled position, got {y_before}");
    let anchor = rt
        .elements()
        .into_iter()
        .find(|e| {
            e.role == "row"
                && e.key.as_deref().is_some_and(|k| k.starts_with('r'))
                && e.rect[1] >= 0.0
                && e.rect[1] < 180.0
        })
        .expect("visible body row before append");
    let anchor_key = anchor.key.clone().unwrap();

    // Append row 80 (`80 -> 81` rows): existing measured heights and scroll position stay rock solid.
    rt.update(|s, _| s.src.append("| row-80 | val-80 | 80 |\n"));
    settle(&mut rt);

    let (_, y_after) = rt.scroll_offset_f64("vp").expect("vertical scroll state after append");
    assert!(
        (y_after - y_before).abs() < 0.5,
        "streaming row append must not jump scroll offset: before={y_before}, after={y_after}"
    );
    let anchor_after = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(anchor_key.as_str()))
        .expect("anchor row still mounted after append");
    assert!(
        (anchor_after.rect[1] - anchor.rect[1]).abs() < 0.5
            && (anchor_after.rect[3] - anchor.rect[3]).abs() < 0.5,
        "measured row rect changed across append: before={:?}, after={:?}",
        anchor.rect,
        anchor_after.rect
    );

    // Even with `live_cols` (`streaming_motion(true)`) active, vertical wheel scroll remounts cleanly.
    let views_before = views.get();
    let remounts_before = rt.stats.remounts;
    for _ in 0..8 {
        rt.wheel(180.0, 90.0, -160.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert_eq!(views.get(), views_before, "live_cols windowed table must not trigger DirectInGrowth rebuilds");
    assert!(rt.stats.remounts > remounts_before, "live_cols windowed table must take CommitKind::Remount");
}

#[test]
fn card_mode_and_non_card_mode_preserve_chrome_rules_and_stationary_card_bg() {
    let kit = Kit::neutral(false);
    let src = make_table(60, "", true);

    // 1. Card mode with wide horizontal scroll: `tbc` clips, stationary `tb` spans `tbc` Y bounds.
    let card_style = MarkdownStyle::from_kit(&kit).table_card(&kit).text_width(360.0);
    let mut card_rt = Runtime::new(
        (src.clone(), card_style),
        |(doc, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(doc.as_str()).scroll_wide(true).windowed(true).render(s).key("md"))
        },
        (360.0, 200.0),
        Env::new(false, 1.0),
    );
    settle(&mut card_rt);
    let els = card_rt.elements();
    let tbc = els.iter().find(|e| e.key.as_deref() == Some("tbc")).expect("tbc mounted");
    let tb = els.iter().find(|e| e.key.as_deref() == Some("tb")).expect("stationary card_bg mounted");
    assert!(tbc.clips, "tbc must clip rounded corners");
    assert!(
        (tb.rect[1] - tbc.rect[1]).abs() < 0.5 && (tb.rect[3] - tbc.rect[3]).abs() < 0.5,
        "stationary card_bg must span tbc vertical bounds: tb={:?} tbc={:?}",
        tb.rect,
        tbc.rect
    );
    let r0 = els.iter().find(|e| e.key.as_deref() == Some("r0")).expect("r0 mounted");
    let r1 = els.iter().find(|e| e.key.as_deref() == Some("r1")).expect("r1 mounted");
    assert!(r0.border_color.is_none(), "first windowed card row omits top hairline rule");
    assert!(r1.border_color.is_some(), "subsequent windowed card rows carry top hairline rule");
    assert!(!els.iter().any(|e| matches!(e.key.as_deref(), Some("s0" | "s-end"))));

    card_rt.update(|_, tx| tx.scroll_to_bottom_instant("vp"));
    settle(&mut card_rt);
    let r59 = card_rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("r59"))
        .expect("last card row mounted at bottom");
    assert!(r59.border_color.is_some(), "last windowed card row carries its top hairline rule");

    // 2. Non-card mode without outline (`ring.is_none()`): per-row rules bundled + closing `s-end` below `vrows`.
    let plain_no_ring = MarkdownStyle::neutral(false).table_outline(None).table_full_width(true).text_width(360.0);
    let mut no_ring_rt = Runtime::new(
        (make_table(60, "", false), plain_no_ring),
        |(doc, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(doc.as_str()).windowed(true).render(s).key("md"))
        },
        (360.0, 200.0),
        Env::new(false, 1.0),
    );
    settle(&mut no_ring_rt);
    let els = no_ring_rt.elements();
    assert!(els.iter().any(|e| e.key.as_deref() == Some("s0")), "s0 bundled with r0");
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("s59")), "s59 unmounted with r59");
    let vrows = els.iter().find(|e| e.key.as_deref() == Some("vrows")).expect("vrows");
    let s_end = els.iter().find(|e| e.key.as_deref() == Some("s-end")).expect("closing rule below vrows");
    assert!(
        s_end.rect[1] >= vrows.rect[1] + vrows.rect[3] - 0.5,
        "s-end must sit below vrows: s_end={:?}, vrows={:?}",
        s_end.rect,
        vrows.rect
    );
    no_ring_rt.update(|_, tx| tx.scroll_to_bottom_instant("vp"));
    settle(&mut no_ring_rt);
    let els_bot = no_ring_rt.elements();
    assert!(els_bot.iter().any(|e| e.key.as_deref() == Some("s59")));
    assert!(els_bot.iter().any(|e| e.key.as_deref() == Some("r59")));

    // 3. Non-card mode with outline (`ring.is_some()`): per-row rules present, no `s-end`.
    let plain_ring = MarkdownStyle::neutral(false).table_full_width(true).text_width(360.0);
    let mut ring_rt = Runtime::new(
        (make_table(60, "", false), plain_ring),
        |(doc, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(doc.as_str()).windowed(true).render(s).key("md"))
        },
        (360.0, 200.0),
        Env::new(false, 1.0),
    );
    settle(&mut ring_rt);
    let els_ring = ring_rt.elements();
    assert!(els_ring.iter().any(|e| e.key.as_deref() == Some("s0")));
    assert!(!els_ring.iter().any(|e| e.key.as_deref() == Some("s-end")));
}

#[test]
fn aria_reports_exact_row_count_column_count_and_row_indices() {
    let kit = Kit::neutral(true);
    let cases = [
        ("plain-flex", MarkdownStyle::neutral(true).table_full_width(true), false),
        ("plain-fixed", MarkdownStyle::neutral(true).table_full_width(true).text_width(360.0), true),
        ("card-flex", MarkdownStyle::from_kit(&kit).table_card(&kit), false),
        ("card-fixed", MarkdownStyle::from_kit(&kit).table_card(&kit).text_width(360.0), true),
    ];
    let src = make_table(50, "", false);

    for (label, style, scroll_wide) in cases {
        let mut rt = Runtime::new(
            (src.clone(), style, scroll_wide),
            |(doc, s, wide): &(String, MarkdownStyle, bool), _| {
                col()
                    .key("vp")
                    .size(360.0, 180.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(Markdown::new(doc.as_str()).scroll_wide(*wide).windowed(true).render(s).key("md"))
            },
            (360.0, 180.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);

        let top_tree = rt.accessibility_json();
        let table = find_a11y_by_role(&top_tree, "table").unwrap_or_else(|| panic!("{label}: missing table"));
        assert_eq!(table["rowCount"], 51, "{label}: rowCount");
        assert_eq!(table["columnCount"], 3, "{label}: columnCount");
        assert_eq!(find_a11y(&top_tree, "th").unwrap()["rowIndex"], 1, "{label}: header rowIndex");
        assert_eq!(find_a11y(&top_tree, "r0").unwrap()["rowIndex"], 2, "{label}: r0 rowIndex");
        assert_eq!(find_a11y(&top_tree, "r1").unwrap()["rowIndex"], 3, "{label}: r1 rowIndex");
        assert_eq!(find_a11y(find_a11y(&top_tree, "th").unwrap(), "c0").unwrap()["columnIndex"], 1, "{label}: th c0");
        assert_eq!(find_a11y(find_a11y(&top_tree, "r0").unwrap(), "c2").unwrap()["columnIndex"], 3, "{label}: r0 c2");
        assert!(find_a11y(&top_tree, "r49").is_none(), "{label}: r49 should start unmounted");

        rt.update(|_, tx| tx.scroll_to_bottom_instant("vp"));
        settle(&mut rt);

        let bot_tree = rt.accessibility_json();
        let table_bot = find_a11y_by_role(&bot_tree, "table").unwrap();
        assert_eq!(table_bot["rowCount"], 51, "{label}: rowCount at bottom");
        assert_eq!(table_bot["columnCount"], 3, "{label}: columnCount at bottom");
        assert_eq!(find_a11y(&bot_tree, "r49").unwrap()["rowIndex"], 51, "{label}: r49 rowIndex");
        assert_eq!(find_a11y(find_a11y(&bot_tree, "r49").unwrap(), "c1").unwrap()["columnIndex"], 2, "{label}: r49 c1");
    }
}

#[test]
fn non_windowed_table_reports_row_column_counts_and_indices() {
    let kit = Kit::neutral(true);
    let cases = [
        ("plain-flex", MarkdownStyle::neutral(true).table_full_width(true), false),
        ("plain-fixed", MarkdownStyle::neutral(true).table_full_width(true).text_width(360.0), true),
        ("card-flex", MarkdownStyle::from_kit(&kit).table_card(&kit), false),
        ("card-fixed", MarkdownStyle::from_kit(&kit).table_card(&kit).text_width(360.0), true),
    ];
    let src = "| Col A | Col B |\n|---|---|\n| Val 1 | Val 2 |\n| Val 3 | Val 4 |\n";

    for (label, style, scroll_wide) in cases {
        let mut rt = Runtime::new(
            (src, style, scroll_wide),
            |(doc, s, wide): &(&str, MarkdownStyle, bool), _| {
                col().size(360.0, 240.0).child(Markdown::new(*doc).scroll_wide(*wide).windowed(false).render(s).key("md"))
            },
            (360.0, 240.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);

        let tree = rt.accessibility_json();
        let table = find_a11y_by_role(&tree, "table").unwrap_or_else(|| panic!("{label}: missing table"));
        assert_eq!(table["rowCount"], 3, "{label}: rowCount");
        assert_eq!(table["columnCount"], 2, "{label}: columnCount");
        for (row_key, want_row) in [("th", 1), ("r0", 2), ("r1", 3)] {
            let row = find_a11y(&tree, row_key).unwrap_or_else(|| panic!("{label}: missing {row_key}"));
            assert_eq!(row["rowIndex"], want_row, "{label}: {row_key} rowIndex");
            assert_eq!(find_a11y(row, "c0").unwrap()["columnIndex"], 1, "{label}: {row_key} c0");
            assert_eq!(find_a11y(row, "c1").unwrap()["columnIndex"], 2, "{label}: {row_key} c1");
        }
    }
}

#[test]
fn selection_and_copy_across_unmounted_rows_and_cross_table() {
    let style = MarkdownStyle::neutral(false).table_full_width(true).text_width(420.0);

    // 1. Whole-document Cmd+A / Cmd+C (both drawn text and copy_source) across unmounted rows.
    let single_src = format!("Intro paragraph\n\n{}\nOutro paragraph\n", make_table(80, "", false));
    for copy_src in [false, true] {
        let mut rt = Runtime::new(
            (single_src.clone(), style.clone(), copy_src),
            |(doc, s, raw): &(String, MarkdownStyle, bool), _| {
                col()
                    .key("vp")
                    .size(420.0, 180.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        Markdown::new(doc.as_str())
                            .selectable(true)
                            .copy_source(*raw)
                            .windowed(true)
                            .render(s)
                            .key("md"),
                    )
            },
            (420.0, 180.0),
            Env::new(false, 1.0),
        );
        settle(&mut rt);
        assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("r60")));

        rt.update(|_, tx| tx.select_all_text("md"));
        rt.frame(1.0 / 60.0);
        let copied = copy_cmd(&mut rt);
        if copy_src {
            assert_eq!(copied, single_src);
        } else {
            assert!(copied.contains("Intro paragraph"), "{copied}");
            assert!(copied.contains("Key\tValue\tScore"), "{copied}");
            assert!(copied.contains("row-0\tval-0\t0"), "{copied}");
            assert!(copied.contains("row-60\tval-60\t60"), "{copied}");
            assert!(copied.contains("row-79\tval-79\t79"), "{copied}");
            assert!(copied.contains("Outro paragraph"), "{copied}");
        }

        // Partial host-driven virtual selection spanning unmounted body rows copies drawn cells.
        if !copy_src {
            let vrows_path = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("vrows"))
                .expect("vrows path")
                .path;
            let start = VirtualSelectionEndpoint::new(&vrows_path, "vr1", "r1/c0/#0", 0);
            let end = VirtualSelectionEndpoint::new(&vrows_path, "vr60", "r60/c2/#0", "60".len());
            assert!(rt.set_virtual_selection(start, end));
            let partial = copy_cmd(&mut rt);
            assert!(partial.starts_with("row-1\tval-1\t1"), "{partial}");
            assert!(partial.contains("row-40\tval-40\t40"), "{partial}");
            assert!(partial.ends_with("row-60\tval-60\t60"), "{partial}");
            assert!(!partial.contains("row-0\t"), "{partial}");
            assert!(!partial.contains("row-61\t"), "{partial}");
        }
    }

    // 2. Cross-table selection across two sibling windowed tables with both ends unmounted.
    let two_tables_src = format!(
        "Before tables\n\n{}\nBetween tables\n\n{}\nAfter tables\n",
        make_table(60, "a-", false),
        make_table(60, "b-", false),
    );
    let mut rt = Runtime::new(
        (two_tables_src, style),
        |(doc, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(420.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(doc.as_str())
                        .selectable(true)
                        .windowed(true)
                        .render(s)
                        .key("md"),
                )
        },
        (420.0, 180.0),
        Env::new(false, 1.0),
    );
    settle(&mut rt);

    // Scroll to the middle paragraph so Table 1's head and Table 2's tail are both unmounted.
    rt.update(|_, tx| tx.scroll_to_y("vp", 1800.0));
    settle(&mut rt);
    let mid_els = rt.elements();
    assert!(!mid_els.iter().any(|e| e.text.as_deref() == Some("a-row-0")));
    assert!(!mid_els.iter().any(|e| e.text.as_deref() == Some("b-row-59")));

    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    let copied = copy_cmd(&mut rt);
    assert!(copied.contains("Before tables"), "{copied}");
    assert!(copied.contains("a-row-0\ta-val-0\t0"), "{copied}");
    assert!(copied.contains("a-row-59\ta-val-59\t59"), "{copied}");
    assert!(copied.contains("Between tables"), "{copied}");
    assert!(copied.contains("b-row-0\tb-val-0\t0"), "{copied}");
    assert!(copied.contains("b-row-59\tb-val-59\t59"), "{copied}");
    assert!(copied.contains("After tables"), "{copied}");
}

#[test]
fn windowed_works_across_all_markdown_constructors_and_shares_row_height_estimate() {
    let style = MarkdownStyle::neutral(true).table_full_width(true).text_width(360.0);
    let src = make_table(60, "", false);
    let shared: Arc<str> = Arc::from(src.as_str());
    let stream = AppendableSource::with_text(99, src.clone());

    for mode in 0..4u8 {
        let mut rt = Runtime::new(
            (src.clone(), Arc::clone(&shared), stream.clone(), style.clone(), mode),
            |(owned, shared, stream, s, mode): &(String, Arc<str>, AppendableSource, MarkdownStyle, u8), _| {
                let md = match mode {
                    0 => Markdown::new(owned.as_str()).windowed(true).render(s),
                    1 => Markdown::from_shared(Arc::clone(shared)).windowed(true).render(s),
                    2 => Markdown::borrowed().windowed(true).render_str(s, owned.as_str()),
                    _ => Markdown::for_stream(stream.stream_key()).windowed(true).render_str(s, stream.as_str()),
                };
                col()
                    .key("vp")
                    .size(360.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(md.key("md"))
            },
            (360.0, 160.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        let els = rt.elements();
        assert!(els.iter().any(|e| e.key.as_deref() == Some("vrows")), "mode {mode} must window");
        assert!(!els.iter().any(|e| e.key.as_deref() == Some("r59")), "mode {mode} must keep tail unmounted");
    }

    // Shared `estimate_table_row_height` powers `TablePlan::estimate_row_height` consistently.
    let wrap_src = concat!(
        "| Col | Notes |\n",
        "| --- | --- |\n",
        "| a | A long description with many words that wraps across multiple lines when the column narrows |\n",
    );
    let plan = Markdown::new(wrap_src).table_plan(0, &style).unwrap();
    assert!(plan.estimate_row_height(0, 180.0) > plan.estimate_row_height(0, 1200.0));
    assert!(plan.estimate_row_height(0, f32::NAN).is_finite());
}

#[test]
fn streaming_800_to_801_append_avoids_doc_clone_and_measures_o1() {
    struct BigStreamState {
        src: AppendableSource,
        style: MarkdownStyle,
    }

    fn view(s: &BigStreamState, _: &mut Cx<BigStreamState>) -> El {
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::for_stream(s.src.stream_key())
                        .key("big-stream")
                        .windowed(true)
                        .render_str(&s.style, s.src.as_str()),
                ),
        )
    }

    let style = MarkdownStyle::neutral(true).table_full_width(true).text_width(360.0);
    let mut rt = Runtime::new(
        BigStreamState { src: AppendableSource::with_text(77, make_table(800, "", false)), style },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // 1. Open row token arrival (`800` settled + 1 open): 0 Parsed clones, 0 settled rows re-measured.
    cache::reset_table_tail_clones();
    rt.update(|s, _| s.src.append("| row-800 | val-800"));
    settle(&mut rt);
    assert_eq!(cache::table_tail_clones(), 0, "windowed closures must not bump Parsed strong count");
    assert_eq!(measure::last_sampled_body_rows(), 0, "open tail tokens must measure 0 settled rows");

    // 2. Finish row 800 (`800 -> 801` settled rows): 0 Parsed clones, O(1) incremental measurement (<= 1 row).
    cache::reset_table_tail_clones();
    rt.update(|s, _| s.src.append(" | 800 |\n"));
    settle(&mut rt);
    assert_eq!(cache::table_tail_clones(), 0, "800 -> 801 append must mutate Parsed in place without cloning");
    assert!(
        measure::last_sampled_body_rows() <= 1,
        "800 -> 801 append must measure only the newly settled row, measured {}",
        measure::last_sampled_body_rows()
    );

    // 3. Append another complete row (`801 -> 802`): still 0 Parsed clones and <= 1 measured row.
    cache::reset_table_tail_clones();
    rt.update(|s, _| s.src.append("| row-801 | val-801 | 801 |\n"));
    settle(&mut rt);
    assert_eq!(cache::table_tail_clones(), 0, "801 -> 802 append must mutate Parsed in place");
    assert!(
        measure::last_sampled_body_rows() <= 1,
        "801 -> 802 append must stay O(1), measured {}",
        measure::last_sampled_body_rows()
    );
}

#[test]
fn same_width_content_edit_invalidates_unmounted_row_estimates() {
    struct EditState {
        src: String,
        style: MarkdownStyle,
    }

    fn view(s: &EditState, _: &mut Cx<EditState>) -> El {
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(320.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(s.src.as_str()).key("edit-doc").windowed(true).render(&s.style)),
        )
    }

    let style = MarkdownStyle::neutral(true).table_full_width(true).text_width(320.0);
    // Seed row 0 with a cell wider than the edited row 50 (including a wider longest word) so
    // editing row 50 leaves every solved column width bit-for-bit identical.
    let mut initial = String::from(
        "| Key | Value | Score |\n| :--- | :---: | ---: |\n\
         | row-0 | supercalifragilistic anchoring sentence that already sets the maximum column natural width well past every later body row in this table | 0 |\n",
    );
    for i in 1..60 {
        writeln!(initial, "| row-{i} | val-{i} | {i} |").unwrap();
    }
    let mut rt = Runtime::new(
        EditState { src: initial.clone(), style },
        view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let els0 = rt.elements();
    assert!(!els0.iter().any(|e| e.key.as_deref() == Some("r50")), "row 50 must start unmounted");
    let c1_w_before = els0.iter().find(|e| e.path.ends_with("/r1/c1")).expect("r1/c1").rect[2];
    let h_before = els0.iter().find(|e| e.key.as_deref() == Some("vrows")).expect("vrows").rect[3];

    // Edit unmounted row 50 to wrap across several lines while keeping every column width identical.
    let edited = initial.replacen(
        "| row-50 | val-50 | 50 |",
        "| row-50 | one two three four five six seven eight nine ten eleven twelve thirteen fourteen fifteen sixteen seventeen eighteen nineteen twenty | 50 |",
        1,
    );
    assert_ne!(edited, initial);
    rt.update(|s, _| s.src = edited);
    settle(&mut rt);

    let els1 = rt.elements();
    assert!(!els1.iter().any(|e| e.key.as_deref() == Some("r50")), "row 50 stays unmounted");
    let c1_w_after = els1.iter().find(|e| e.path.ends_with("/r1/c1")).expect("r1/c1").rect[2];
    assert!((c1_w_after - c1_w_before).abs() < 0.01, "column widths must remain identical");
    let h_after = els1.iter().find(|e| e.key.as_deref() == Some("vrows")).expect("vrows").rect[3];
    assert!(
        h_after > h_before + 20.0,
        "same-width content edit must invalidate unmounted row estimates: before={h_before}, after={h_after}"
    );
}

#[test]
fn card_mode_append_keeps_prev_last_row_height_and_updates_vrows_estimate_cleanly() {
    struct CardStream {
        src: AppendableSource,
        style: MarkdownStyle,
    }

    fn view(s: &CardStream, _: &mut Cx<CardStream>) -> El {
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::for_stream(s.src.stream_key())
                        .key("card-stream")
                        .windowed(true)
                        .render_str(&s.style, s.src.as_str()),
                ),
        )
    }

    let kit = Kit::neutral(false);
    let style = MarkdownStyle::from_kit(&kit).table_card(&kit).text_width(360.0);
    let font = style.table_font.unwrap_or(style.body);
    let expected_row_h = font.line_px() + 2.0 * style.table_pad[1] + 1.0;

    let mut rt = Runtime::new(
        CardStream { src: AppendableSource::with_text(88, make_table(80, "", false)), style },
        view,
        (360.0, 180.0),
        Env::new(false, 1.0),
    );
    settle(&mut rt);

    let els0 = rt.elements();
    assert!(!els0.iter().any(|e| e.key.as_deref() == Some("r79")), "row 79 starts unmounted");
    let h_before = els0.iter().find(|e| e.key.as_deref() == Some("vrows")).expect("vrows").rect[3];

    // Append row 80 (`80 -> 81`): `vrows` grows by exactly one card row including its top divider.
    rt.update(|s, _| s.src.append("| row-80 | val-80 | 80 |\n"));
    settle(&mut rt);
    let h_after = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("vrows")).expect("vrows").rect[3];
    assert!(
        ((h_after - h_before) - expected_row_h).abs() <= 1.5,
        "card append must add one full row + divider height cleanly: delta={}, expected={expected_row_h}",
        h_after - h_before
    );

    // Scroll to the bottom: row 79 and row 80 both carry their top hairline and match height.
    rt.update(|_, tx| tx.scroll_to_bottom_instant("vp"));
    settle(&mut rt);
    let els_bot = rt.elements();
    let r79 = els_bot.iter().find(|e| e.key.as_deref() == Some("r79")).expect("r79 mounted");
    let r80 = els_bot.iter().find(|e| e.key.as_deref() == Some("r80")).expect("r80 mounted");
    assert!(r79.border_color.is_some());
    assert!(r80.border_color.is_some());
    assert!(
        (r79.rect[3] - r80.rect[3]).abs() < 0.5,
        "previous last row and appended row must match heights: r79={:?}, r80={:?}",
        r79.rect,
        r80.rect
    );
}

#[test]
fn windowed_gfm_table_append_under_bottom_pinned_growth_all_variants() {
    use rune::GrowthSpec;

    struct State {
        src: String,
        style: MarkdownStyle,
        with_tail: bool,
    }

    const VIEW_W: f32 = 480.0;
    const VIEW_H: f32 = 240.0;
    const DT: f64 = 1.0 / 60.0;

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut feed = col().key("feed").w_full().growth(GrowthSpec::default()).child(
            col().key("msg").w_full().child(
                Markdown::new(s.src.as_str()).key("md").windowed(true).render(&s.style),
            ),
        );
        if s.with_tail {
            feed = feed.child(el().key("tail").w_full().h(64.0));
        }
        col().key("vp").size(VIEW_W, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(feed)
    }

    for card in [false, true] {
        for with_tail in [false, true] {
            let label = format!("table_card={card}_tail={with_tail}");
            let style = if card {
                let kit = crate::Kit::neutral(true);
                MarkdownStyle::from_kit(&kit)
                    .table_card(&kit)
                    .table_full_width(true)
                    .text_width(VIEW_W)
            } else {
                MarkdownStyle::neutral(true)
                    .table_full_width(true)
                    .text_width(VIEW_W)
            };
            let mut rt = Runtime::new(
                State { src: make_table(2, "init-", false), style, with_tail },
                view,
                (VIEW_W, VIEW_H),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            for _ in 0..30 {
                if !rt.frame(DT) {
                    break;
                }
            }

            rt.update(|s, tx| {
                s.src = make_table(100, "grow-", false);
                tx.animated();
            });

            for f in 0..660 {
                let anim = rt.frame(DT);
                let els = rt.elements();
                let md_exiting = els.iter().filter(|e| e.exiting && e.path.contains("/md")).count();
                assert_eq!(md_exiting, 0, "{label} frame {f}: expected 0 exiting ghosts under md");

                let vrows = els
                    .iter()
                    .find(|e| !e.exiting && e.key.as_deref() == Some("vrows"))
                    .unwrap_or_else(|| panic!("{label} frame {f}: expected vrows mounted"));
                let mounted_rows: Vec<_> = els
                    .iter()
                    .filter(|e| {
                        !e.exiting
                            && e.path
                                .strip_prefix(&vrows.path)
                                .and_then(|rest| rest.strip_prefix('/'))
                                .is_some_and(|tail| !tail.is_empty() && !tail.contains('/'))
                    })
                    .collect();
                assert!(
                    mounted_rows.len() <= 40,
                    "{label} frame {f}: mounted vrows {} exceeded bound 40",
                    mounted_rows.len()
                );

                if vrows.visible[3] > 1.0 {
                    let vis_rows: Vec<_> = mounted_rows
                        .iter()
                        .copied()
                        .filter(|e| e.visible[3] > 0.0 && e.opacity > 0.01)
                        .collect();
                    assert!(
                        !vis_rows.is_empty(),
                        "{label} frame {f}: blank table frame! vrows visible={:?} rect={:?}",
                        vrows.visible,
                        vrows.rect
                    );
                    if vrows.visible[3] >= 40.0 {
                        let vis_top = vrows.visible[1];
                        let vis_bot = vrows.visible[1] + vrows.visible[3];
                        let rows_top = vis_rows.iter().map(|e| e.visible[1]).fold(f32::INFINITY, f32::min);
                        let rows_bot = vis_rows
                            .iter()
                            .map(|e| e.visible[1] + e.visible[3])
                            .fold(f32::NEG_INFINITY, f32::max);
                        assert!(
                            rows_top <= vis_top + 28.0 && rows_bot >= vis_bot - 28.0,
                            "{label} frame {f}: uncovered gap in vrows visible=[{vis_top:.1}..{vis_bot:.1}] rows=[{rows_top:.1}..{rows_bot:.1}]"
                        );
                    }
                }
                if !anim && f > 60 {
                    break;
                }
            }

            let final_key = if card { "r99" } else { "vr99" };
            let els = rt.elements();
            assert!(
                els.iter().any(|e| !e.exiting && e.key.as_deref() == Some(final_key) && e.visible[3] > 0.0),
                "{label}: settled bottom-pinned table must show final row {final_key}"
            );
        }
    }
}

#[test]
fn streaming_row_estimates_reuse_cache_and_invalidate_on_style_change() {
    struct State {
        src: AppendableSource,
        style: MarkdownStyle,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("vp").size(360.0, 180.0).scroll(ScrollSpec { stick_bottom: false }).child(
            Markdown::for_stream(s.src.stream_key())
                .key("est-stream")
                .windowed(true)
                .render_str(&s.style, s.src.as_str()),
        )
    }
    let style = MarkdownStyle::neutral(true).table_full_width(true).text_width(360.0);
    let mut initial = make_table(60, "", false);
    initial.push_str("| row-60 | a");
    let mut rt = Runtime::new(
        State { src: AppendableSource::with_text(101, initial), style },
        view,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Growing the open trailing row bumps `est_epoch` without changing column widths:
    // settled rows 0..60 hit `TableEstCache`, recomputing only the single open row.
    for tok in [" b", " c", " d"] {
        window::reset_estimate_computes();
        rt.update(|s, _| s.src.append(tok));
        settle(&mut rt);
        assert!(
            window::estimate_computes() <= 1,
            "open-tail token {tok:?} recomputed {} rows",
            window::estimate_computes()
        );
    }

    // Changing padding invalidates `TableEstCache` and updates `vrows` total height.
    let h_before = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("vrows")).unwrap().rect[3];
    window::reset_estimate_computes();
    rt.update(|s, _| s.style = s.style.clone().table_cell_padding(10.0, 14.0));
    settle(&mut rt);
    assert!(window::estimate_computes() >= 20, "style change must recompute unmounted rows");
    let h_after = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("vrows")).unwrap().rect[3];
    assert!(h_after > h_before + 400.0, "padded vrows must grow: before={h_before}, after={h_after}");
}