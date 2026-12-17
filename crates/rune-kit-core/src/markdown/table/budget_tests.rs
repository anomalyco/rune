//! Regression tests verifying sparse Markdown tables omit absent trailing cells and non-windowed
//! tables enforce [`MAX_TABLE_RENDERED_CELLS`] while preserving alignment, normal tables,
//! windowed tables, and [`TablePlan`].

use std::fmt::Write as _;

use rune::{Color, Cx, Env, Runtime, ScrollSpec, col};

use super::*;

fn make_header(cols: usize) -> String {
    let mut s = String::from("|");
    for c in 0..cols {
        write!(s, " h{c} |").unwrap();
    }
    s.push_str("\n|");
    for _ in 0..cols {
        s.push_str("---|");
    }
    s.push('\n');
    s
}

fn run_eager(src: &str, style: MarkdownStyle, width: f32, scroll_wide: bool) -> Runtime<(String, MarkdownStyle, f32, bool)> {
    let mut rt = Runtime::new(
        (src.to_owned(), style, width, scroll_wide),
        |(doc, st, w, sw): &(String, MarkdownStyle, f32, bool), _| {
            col().w(*w).child(Markdown::new(doc.as_str()).scroll_wide(*sw).render(st).key("md"))
        },
        (width.max(400.0), 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn find_text<S>(rt: &Runtime<S>, needle: &str) -> bool {
    rt.elements().iter().any(|e| e.text.as_deref() == Some(needle))
}

#[test]
fn sparse_wide_table_omits_trailing_cells_and_caps_eager_rows() {
    const COLS: usize = 128;
    const ROWS: usize = 2_000;
    let mut src = make_header(COLS);
    for _ in 0..ROWS {
        src.push_str("|a|\n");
    }

    let (blocks, ..) = parser::parse_doc_with(&src, Dialect::default());
    let [Block::Table(t)] = blocks.as_slice() else {
        panic!("expected one table block");
    };
    assert_eq!(t.align.len(), COLS);
    assert_eq!(t.rows.len(), ROWS, "row count must remain exact for split/window metadata");
    assert!(t.rows.iter().all(|r| r.len() == 1), "absent trailing cells must not be padded");

    let expected_rows = (MAX_TABLE_RENDERED_CELLS / COLS).max(1);
    let expected_omitted = ROWS - expected_rows;

    for style in [
        MarkdownStyle::neutral(true),
        MarkdownStyle::neutral(true).table_body(Color::BLACK, 4.0, &[]),
    ] {
        let rt = run_eager(&src, style, 640.0, false);
        let els = rt.elements();
        assert_eq!(els.iter().filter(|e| e.role == "columnheader").count(), COLS);
        assert_eq!(els.iter().filter(|e| e.role == "cell").count(), expected_rows + 1);
        assert_eq!(els.iter().filter(|e| e.key.as_deref() == Some("ct")).count(), expected_rows);
        assert!(els.iter().any(|e| e.key.as_deref() == Some("trunc")));
        assert!(find_text(&rt, &format!("… {expected_omitted} more rows")));
    }
}

#[test]
fn dense_wide_table_caps_eager_rendered_cells() {
    const COLS: usize = 128;
    const ROWS: usize = 200;
    let mut src = make_header(COLS);
    let mut row = String::from("|");
    for _ in 0..COLS {
        row.push_str("x|");
    }
    row.push('\n');
    for _ in 0..ROWS {
        src.push_str(&row);
    }

    let expected_rows = (MAX_TABLE_RENDERED_CELLS / COLS).max(1);
    let expected_omitted = ROWS - expected_rows;
    let rt = run_eager(&src, MarkdownStyle::neutral(true), 640.0, false);
    let els = rt.elements();
    let cell_count = els.iter().filter(|e| e.role == "cell").count();
    assert_eq!(cell_count, expected_rows * COLS + 1);
    assert!(cell_count <= MAX_TABLE_RENDERED_CELLS + 1);
    assert!(els.iter().any(|e| e.key.as_deref() == Some("trunc")));
    assert!(find_text(&rt, &format!("… {expected_omitted} more rows")));
}

#[test]
fn interior_empty_cell_stays_aligned_while_trailing_cells_collapse_to_spacer() {
    let src = "| A | B | C |\n|---|---|---|\n| a | | c |\n| a |\n| | |\n";
    let (blocks, ..) = parser::parse_doc_with(src, Dialect::default());
    let [Block::Table(t)] = blocks.as_slice() else {
        panic!("expected one table block");
    };
    assert_eq!(t.rows.len(), 3);
    assert_eq!(t.rows[0].len(), 3, "interior empty cell must be preserved");
    assert_eq!(t.rows[1].len(), 1, "trailing absent cells must be omitted");
    assert!(t.rows[2].is_empty(), "all-empty row trims to zero stored cells while keeping the row");

    for (scroll_wide, style) in [
        (false, MarkdownStyle::neutral(true)),
        (true, MarkdownStyle::neutral(true).text_width(400.0)),
    ] {
        let rt = run_eager(src, style, 400.0, scroll_wide);
        let els = rt.elements();
        let by_suffix = |suf: &str| els.iter().find(|e| e.path.ends_with(suf));

        assert!(by_suffix("/r0/c1").is_some(), "interior empty cell element preserved (scroll_wide={scroll_wide})");
        assert!(by_suffix("/r0/ct").is_none());
        let th2 = by_suffix("/th/c2").expect("th/c2");
        let r0c2 = by_suffix("/r0/c2").expect("r0/c2");
        assert!(
            (th2.rect[0] - r0c2.rect[0]).abs() <= 1.0,
            "r0/c2 must align with th/c2: {:?} vs {:?}",
            r0c2.rect,
            th2.rect
        );

        assert!(by_suffix("/r1/c0").is_some());
        assert!(by_suffix("/r1/ct").is_some(), "trailing spacer reserves remaining columns");
        assert!(by_suffix("/r1/c1").is_none());
        assert!(by_suffix("/r1/c2").is_none());

        let r2c0 = by_suffix("/r2/c0").expect("all-empty row keeps c0 for line height");
        assert!(r2c0.rect[3] > 0.0, "all-empty row must retain positive height: {:?}", r2c0.rect);
        assert!(by_suffix("/r2/c1").is_none());
    }
}

#[test]
fn normal_table_renders_all_rows_without_truncation() {
    let mut src = make_header(4);
    for i in 0..20 {
        writeln!(src, "| a{i} | b{i} | c{i} | d{i} |").unwrap();
    }
    let rt = run_eager(&src, MarkdownStyle::neutral(true), 600.0, false);
    let els = rt.elements();
    assert_eq!(els.iter().filter(|e| e.role == "cell").count(), 80);
    assert!(els.iter().any(|e| e.key.as_deref() == Some("r19")));
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("trunc")));
}

#[test]
fn windowed_and_table_plan_keep_sparse_wide_tables_bounded() {
    const COLS: usize = 128;
    const ROWS: usize = 200;
    let mut src = make_header(COLS);
    for _ in 0..ROWS {
        src.push_str("|a|\n");
    }
    let style = MarkdownStyle::neutral(true);

    let mut rt = Runtime::new(
        (src.clone(), style.clone()),
        |(doc, st): &(String, MarkdownStyle), _: &mut Cx<(String, MarkdownStyle)>| {
            col()
                .key("vp")
                .size(480.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(doc.as_str()).windowed(true).render(st).key("md"))
        },
        (480.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);
    let els = rt.elements();
    assert!(els.iter().any(|e| e.key.as_deref() == Some("vrows")));
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("trunc")));
    assert!(els.iter().filter(|e| e.role == "cell").count() < 200);

    let plan = Markdown::new(src).table_plan(0, &style).expect("table plan");
    assert_eq!(plan.body_row_count(), ROWS);
    let mut prt = Runtime::new(
        plan,
        |p: &TablePlan, _: &mut Cx<TablePlan>| col().w(600.0).child(p.wrap_rows(p.render_body_row(150))),
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
    prt.frame(0.0);
    assert_eq!(prt.elements().iter().filter(|e| e.role == "cell").count(), 1);
}
