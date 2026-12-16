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

#[test]
fn list_boundary_interruption_matches_commonmark_and_pulldown_cmark() {
    // Switching list type/delimiter at an enclosing list boundary closes the inner blocks
    // even when the new ordered list starts past 1 (CommonMark §5.3 Example 302).
    let quoted = "> - one\n> - [x] two\n>   - nested\n> 3. third\n";
    let lists: Vec<_> = Parser::new_ext(quoted, Options::ENABLE_TASKLISTS)
        .filter_map(|e| match e {
            Event::Start(Tag::List(start)) => Some(start),
            _ => None,
        })
        .collect();
    assert_eq!(lists, vec![None, None, Some(3)]);

    // Inside a quote, `3. third` is a sibling of the outer unordered list (list depth 1),
    // not nested inside `- nested` (list depth 2).
    let mut list_depth = 0usize;
    let mut third_depth = None;
    for ev in Parser::new_ext(quoted, Options::ENABLE_TASKLISTS) {
        match ev {
            Event::Start(Tag::List(_)) => list_depth += 1,
            Event::End(TagEnd::List(_)) => list_depth -= 1,
            Event::Text(t) if t == "third" => third_depth = Some(list_depth),
            _ => {}
        }
    }
    assert_eq!(third_depth, Some(1));

    // CommonMark §5.3 Example 302: `1. foo\n2. bar\n3) baz\n` starts a second ordered list at 3.
    let ex302: Vec<_> = Parser::new("1. foo\n2. bar\n3) baz\n")
        .filter_map(|e| match e {
            Event::Start(Tag::List(start)) => Some(start),
            _ => None,
        })
        .collect();
    assert_eq!(ex302, vec![Some(1), Some(3)]);

    // Still inside item 1's own container (`all_matched`), `2)` cannot interrupt the paragraph.
    let indented = Parser::new("1. first\n   2) not nested\n")
        .filter(|e| matches!(e, Event::Start(Tag::List(_))))
        .count();
    assert_eq!(indented, 1);
}

#[test]
fn crlf_inline_and_block_html_ranges_match_pulldown_cmark() {
    use std::borrow::Cow;

    // Plain multi-line CRLF inline HTML borrows verbatim so `text.len() == range.len()`.
    let inl_src = "hello <span\r\nclass=\"a\">x</span>";
    let inl_tags: Vec<_> = Parser::new(inl_src)
        .into_offset_iter()
        .filter_map(|(e, r)| match e {
            Event::InlineHtml(h) => Some((h, r)),
            _ => None,
        })
        .collect();
    assert_eq!(inl_tags.len(), 2);
    assert!(matches!(&inl_tags[0].0, Cow::Borrowed("<span\r\nclass=\"a\">")));
    assert_eq!(inl_tags[0].1, 6..23);
    assert_eq!(&inl_src[inl_tags[0].1.clone()], "<span\r\nclass=\"a\">");

    // Quoted multi-line CRLF inline HTML strips the `> ` container prefix without leaking it.
    let q_src = "> hello <span\r\n> class=\"a\">x</span>";
    let q_open = Parser::new(q_src)
        .find_map(|e| match e {
            Event::InlineHtml(h) if h.starts_with("<span") => Some(h.into_owned()),
            _ => None,
        })
        .expect("expected inline html open tag");
    assert_eq!(q_open, "<span\nclass=\"a\">");

    // HTML blocks split CRLF lines into content + `\n` slices, skipping `\r` like `pulldown-cmark`.
    let blk_src = "<div>\r\nhello\r\n</div>\r\n";
    let blk_html: Vec<_> = Parser::new(blk_src)
        .into_offset_iter()
        .filter_map(|(e, r)| match e {
            Event::Html(h) => Some((h, r)),
            _ => None,
        })
        .collect();
    assert_eq!(
        blk_html,
        vec![
            (Cow::Borrowed("<div>"), 0..5),
            (Cow::Borrowed("\n"), 6..7),
            (Cow::Borrowed("hello"), 7..12),
            (Cow::Borrowed("\n"), 13..14),
            (Cow::Borrowed("</div>"), 14..20),
            (Cow::Borrowed("\n"), 21..22),
        ],
    );
}

#[test]
fn table_cell_ranges_preserve_raw_pipe_delimited_slices() {
    let src = "| a | b |\n|---|---|\n| $x$ | $y$ |\n|z|\n";
    let mut cell_ranges = Vec::new();
    let mut text_ranges = Vec::new();
    for (ev, r) in Parser::new_ext(src, Options::ENABLE_TABLES).into_offset_iter() {
        match ev {
            Event::Start(Tag::TableCell) => cell_ranges.push((&src[r.clone()], r)),
            Event::Text(t) if t == "$x$" => text_ranges.push(r),
            _ => {}
        }
    }
    assert_eq!(cell_ranges[2].0, " $x$ ");
    assert_eq!(cell_ranges[3].0, " $y$ ");
    assert_eq!(text_ranges.len(), 1);
    assert!(cell_ranges[2].1.start < text_ranges[0].start);
    assert!(text_ranges[0].end < cell_ranges[2].1.end);
    // Tight cell without padding spans its own characters; autocompleted trailing cell is empty.
    assert_eq!(cell_ranges[4].0, "z");
    assert!(cell_ranges[5].1.is_empty());

    // Final cell without a closing pipe retains trailing whitespace before CR/LF.
    let open_end = "a | b  \n---|---\nx | y\t \r\n| p | q |  \n";
    let open_cells: Vec<_> = Parser::new_ext(open_end, Options::ENABLE_TABLES)
        .into_offset_iter()
        .filter_map(|(ev, r)| matches!(ev, Event::Start(Tag::TableCell)).then_some(&open_end[r]))
        .collect();
    assert_eq!(open_cells, vec!["a ", " b  ", "x ", " y\t ", " p ", " q "]);
}

#[test]
fn bare_autolinks_coalesce_unmatched_delimiters_and_brackets() {
    let src = "visit (https://en.wikipedia.org/wiki/Rust_(lang)), https://ex.org/a_b_(c) and https://ex.org/p[0].";
    let urls: Vec<_> = Parser::new_ext(src, Options::ENABLE_AUTOLINKS)
        .filter_map(|e| match e {
            Event::Start(Tag::Link { link_type: rune_markdown::LinkType::Autolink, dest_url, .. }) => {
                Some(dest_url.into_owned())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        urls,
        vec![
            "https://en.wikipedia.org/wiki/Rust_(lang)",
            "https://ex.org/a_b_(c)",
            "https://ex.org/p[0]",
        ],
    );

    let bracketed = "[https://example.com] [https://example.com/path] https://example.com/a[0] [https://example.com/a[0]]";
    let bracket_urls: Vec<_> = Parser::new_ext(bracketed, Options::ENABLE_AUTOLINKS)
        .filter_map(|e| match e {
            Event::Start(Tag::Link { link_type: rune_markdown::LinkType::Autolink, dest_url, .. }) => {
                Some(dest_url.into_owned())
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        bracket_urls,
        vec![
            "https://example.com",
            "https://example.com/path",
            "https://example.com/a[0]",
            "https://example.com/a[0]",
        ],
    );
}
