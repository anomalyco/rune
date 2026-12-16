//! Parser parity regression tests for `rune-markdown` (matching `pulldown-cmark` 0.13 and
//! CommonMark §4.7 / GFM edge cases).

use rune_markdown::{Event, MAX_NESTING_DEPTH, Options, Parser, Tag, TagEnd};

fn body_rows(src: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut in_row = false;
    let mut in_cell = false;
    let mut cur_row: Vec<String> = Vec::new();
    let mut cur_cell = String::new();
    for ev in Parser::new_ext(src, Options::ENABLE_TABLES) {
        match ev {
            Event::Start(Tag::TableRow) => {
                in_row = true;
                cur_row.clear();
            }
            Event::End(TagEnd::TableRow) => {
                in_row = false;
                rows.push(core::mem::take(&mut cur_row));
            }
            Event::Start(Tag::TableCell) if in_row => {
                in_cell = true;
                cur_cell.clear();
            }
            Event::End(TagEnd::TableCell) if in_row => {
                in_cell = false;
                cur_row.push(core::mem::take(&mut cur_cell));
            }
            Event::Text(s) | Event::Code(s) if in_cell => cur_cell.push_str(&s),
            _ => {}
        }
    }
    rows
}

#[test]
fn table_autocomplete_cap_counts_only_padded_cells() {
    const COLS: usize = 1024;
    const FULL_ROWS: usize = 257;
    const MAX_AUTO: usize = 1 << 18;

    let mut header = "|a".repeat(COLS);
    header.push_str("|\n");
    let mut delim = "|-".repeat(COLS);
    delim.push_str("|\n");
    let mut empty_row = "|".repeat(COLS + 1);
    empty_row.push('\n');
    let mut tail_row = "|".repeat(COLS);
    tail_row.push_str("tail|\n");

    let mut src = String::with_capacity(
        header.len() + delim.len() + empty_row.len() * (FULL_ROWS - 1) + tail_row.len() + 8,
    );
    src.push_str(&header);
    src.push_str(&delim);
    for _ in 0..(FULL_ROWS - 1) {
        src.push_str(&empty_row);
    }
    src.push_str(&tail_row);
    // A trailing short row must still be padded to all COLS because real cells do not
    // consume the 262,144 autocompleted-cell budget.
    src.push_str("|last|\n");

    let mut cells = 0usize;
    let mut depth = 0usize;
    let mut saw_tail = false;
    let mut saw_last = false;
    for ev in Parser::new_ext(&src, Options::ENABLE_TABLES) {
        match ev {
            Event::Start(Tag::TableCell) => {
                cells += 1;
                depth += 1;
            }
            Event::End(TagEnd::TableCell) => {
                depth -= 1;
            }
            Event::Text(t) if t == "tail" => saw_tail = true,
            Event::Text(t) if t == "last" => saw_last = true,
            _ => {}
        }
    }
    assert_eq!(depth, 0);
    assert!(saw_tail, "actual cell past 262,144 real cells must not be dropped");
    assert!(saw_last, "actual cell in trailing short row must not be dropped");
    assert_eq!(cells, (1 + FULL_ROWS + 1) * COLS);

    // Conversely, automatically padded missing cells are capped at MAX_AUTO while every
    // real cell present in each row is still emitted.
    const SHORT_ROWS: usize = 300;
    let mut short_src = String::with_capacity(header.len() + delim.len() + SHORT_ROWS * 4);
    short_src.push_str(&header);
    short_src.push_str(&delim);
    for _ in 0..SHORT_ROWS {
        short_src.push_str("|x|\n");
    }

    let mut short_cells = 0usize;
    let mut real_x = 0usize;
    let mut short_depth = 0usize;
    for ev in Parser::new_ext(&short_src, Options::ENABLE_TABLES) {
        match ev {
            Event::Start(Tag::TableCell) => {
                short_cells += 1;
                short_depth += 1;
            }
            Event::End(TagEnd::TableCell) => {
                short_depth -= 1;
            }
            Event::Text(t) if t == "x" => real_x += 1,
            _ => {}
        }
    }
    assert_eq!(short_depth, 0);
    assert_eq!(real_x, SHORT_ROWS);
    assert_eq!(short_cells, COLS + SHORT_ROWS + MAX_AUTO);
}

#[test]
fn empty_task_list_markers_at_eol_and_eof() {
    let basic = "- [x]\n- [ ]";
    let basic_marks: Vec<_> = Parser::new_ext(basic, Options::ENABLE_TASKLISTS)
        .filter_map(|e| match e {
            Event::TaskListMarker(done) => Some(done),
            _ => None,
        })
        .collect();
    assert_eq!(basic_marks, vec![true, false]);

    let src = "- [x]\n- [ ]\n- [X]\r\n- [x]   \n- [ ]";
    let mut markers = Vec::new();
    for (ev, range) in Parser::new_ext(src, Options::ENABLE_TASKLISTS).into_offset_iter() {
        match ev {
            Event::TaskListMarker(done) => markers.push((done, &src[range])),
            Event::Text(t) => panic!("unexpected text event {t:?} in empty task list"),
            _ => {}
        }
    }
    assert_eq!(
        markers,
        vec![
            (true, "[x]"),
            (false, "[ ]"),
            (true, "[X]"),
            (true, "[x]"),
            (false, "[ ]"),
        ]
    );

    // Adjacent non-whitespace and `[~]` must remain ordinary list text.
    let non_tasks = "- [x]text\n- [~]\n- [x][ref]\n\n[ref]: /u\n";
    let bad_count = Parser::new_ext(non_tasks, Options::ENABLE_TASKLISTS)
        .filter(|e| matches!(e, Event::TaskListMarker(_)))
        .count();
    assert_eq!(bad_count, 0);

    // A continuation line after `- [x]\n` stays the item's body text.
    let cont: Vec<_> = Parser::new_ext("- [x]\n  body\n", Options::ENABLE_TASKLISTS).collect();
    assert!(cont.contains(&Event::TaskListMarker(true)));
    assert!(cont.iter().any(|e| matches!(e, Event::Text(t) if t == "body")));
}

#[test]
fn table_double_backslash_before_pipe_matches_pulldown_cmark() {
    let src = "| A | B |\n| - | - |\n| a \\\\| b | c |\n";
    assert_eq!(body_rows(src), vec![vec!["a | b".to_owned(), "c".to_owned()]]);

    let code_src = "| A | B |\n| - | - |\n| `a\\\\|b` | `c\\|d` |\n";
    let codes: Vec<_> = Parser::new_ext(code_src, Options::ENABLE_TABLES)
        .filter_map(|e| match e {
            Event::Code(c) => Some(c.into_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(codes, vec!["a\\|b", "c|d"]);

    let trailing = "| A |\n| - |\n| a \\\\|\n";
    assert_eq!(body_rows(trailing), vec![vec!["a |".to_owned()]]);

    let header_escaped = "| H \\\\| 1 | H2 |\n| - | - |\n| x | y |\n";
    assert_eq!(body_rows(header_escaped), vec![vec!["x".to_owned(), "y".to_owned()]]);

    let unclosed = "| A | B |\n| - | - |\n| `a\\\\|b |\n";
    assert_eq!(body_rows(unclosed), vec![vec!["`a|b".to_owned(), String::new()]]);
}

#[test]
fn reference_labels_use_unicode_full_case_folding() {
    let src = concat!(
        "[\u{03A3}] [\u{03C3}] [\u{03C2}] ",
        "[\u{1E9E}] [\u{00DF}] [SS] ",
        "[\u{FB01}] [FI] ",
        "[\u{0130}] [i\u{0307}] [I\u{0307}] ",
        "[\u{017F}] [S] ",
        "[\u{00B5}] [\u{039C}] ",
        "[\u{212A}] [k] ",
        "[\u{1FB2}] [\u{1FBA}\u{0399}] ",
        "[\u{FB03}] [FFI] ",
        "[\u{13A0}] [\u{AB70}] ",
        "[\u{1F88}] [\u{1F80}]\n\n",
        "[\u{03C2}]: /sigma\n",
        "[ss]: /sharp\n",
        "[fi]: /lig-fi\n",
        "[i\u{0307}]: /dotted-i\n",
        "[s]: /long-s\n",
        "[\u{03BC}]: /mu\n",
        "[K]: /kelvin\n",
        "[\u{1F70}\u{03B9}]: /greek-iota\n",
        "[ffi]: /lig-ffi\n",
        "[\u{13A0}]: /cherokee\n",
        "[\u{1F00}\u{03B9}]: /greek-alpha-iota\n",
    );

    let parser = Parser::new(src);
    assert_eq!(
        parser.reference_definitions().get("\u{03A3}").map(|d| d.dest.as_ref()),
        Some("/sigma"),
    );
    assert_eq!(
        parser.reference_definitions().get("\u{1E9E}").map(|d| d.dest.as_ref()),
        Some("/sharp"),
    );

    let urls: Vec<_> = parser
        .filter_map(|e| match e {
            Event::Start(Tag::Link { dest_url, .. }) => Some(dest_url.into_owned()),
            _ => None,
        })
        .collect();
    assert_eq!(
        urls,
        vec![
            "/sigma",
            "/sigma",
            "/sigma",
            "/sharp",
            "/sharp",
            "/sharp",
            "/lig-fi",
            "/lig-fi",
            "/dotted-i",
            "/dotted-i",
            "/dotted-i",
            "/long-s",
            "/long-s",
            "/mu",
            "/mu",
            "/kelvin",
            "/kelvin",
            "/greek-iota",
            "/greek-iota",
            "/lig-ffi",
            "/lig-ffi",
            "/cherokee",
            "/cherokee",
            "/greek-alpha-iota",
            "/greek-alpha-iota",
        ],
    );
}

#[test]
fn new_ext_with_max_block_depth_overrides_default_cap() {
    let mut src = "> ".repeat(600);
    src.push_str("leaf");

    let count_quotes = |parser: Parser<'_>| {
        parser
            .filter(|e| matches!(e, Event::Start(Tag::BlockQuote(_))))
            .count()
    };
    assert_eq!(count_quotes(Parser::new_ext(&src, Options::empty())), MAX_NESTING_DEPTH);
    assert_eq!(count_quotes(Parser::new_ext_with_max_block_depth(&src, Options::empty(), 1024)), 600);
}
