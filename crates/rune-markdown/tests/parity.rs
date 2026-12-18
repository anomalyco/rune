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

fn collect_autolinks(src: &str, opts: Options) -> Vec<String> {
    Parser::new_ext(src, opts)
        .filter_map(|e| match e {
            Event::Start(Tag::Link {
                link_type: rune_markdown::LinkType::Autolink,
                dest_url,
                ..
            }) => Some(dest_url.into_owned()),
            _ => None,
        })
        .collect()
}

fn collect_text(src: &str, opts: Options) -> String {
    let mut out = String::new();
    for ev in Parser::new_ext(src, opts) {
        if let Event::Text(t) = ev {
            out.push_str(&t);
        }
    }
    out
}

#[test]
fn inline_html_comments_allow_double_hyphens_and_close_short_forms() {
    let html_events = |src: &str| -> Vec<String> {
        Parser::new(src)
            .filter_map(|e| match e {
                Event::InlineHtml(h) => Some(h.into_owned()),
                _ => None,
            })
            .collect()
    };

    assert_eq!(html_events("x <!-- foo -- bar --> y"), vec!["<!-- foo -- bar -->"]);
    assert_eq!(html_events("x <!-- a --- b --> y"), vec!["<!-- a --- b -->"]);
    assert_eq!(html_events("x <!-- a ---> y"), vec!["<!-- a --->"]);
    assert_eq!(html_events("x <!----> y"), vec!["<!---->"]);
    assert_eq!(html_events("x <!-----> y"), vec!["<!----->"]);

    assert_eq!(html_events("x <!--> foo -->"), vec!["<!-->"]);
    assert_eq!(collect_text("x <!--> foo -->", Options::empty()), "x  foo -->");
    assert_eq!(html_events("x <!---> foo -->"), vec!["<!--->"]);
    assert_eq!(collect_text("x <!---> foo -->", Options::empty()), "x  foo -->");
    assert_eq!(html_events("x <!-- a <!-- b -->"), vec!["<!-- a <!-- b -->"]);
    assert_eq!(html_events("x <!-- a <!-- b --> c -->"), vec!["<!-- a <!-- b -->"]);
    assert_eq!(collect_text("x <!-- a <!-- b --> c -->", Options::empty()), "x  c -->");
    assert_eq!(html_events("x <!--<!--> y"), vec!["<!--<!-->"]);

    assert!(html_events("x <!-- a -- b").is_empty());
    assert!(html_events("x <!-- a <!-- b").is_empty());
    let repeated = format!("x <!-- {}", "--".repeat(5_000));
    assert!(html_events(&repeated).is_empty());
}

#[test]
fn bare_url_cache_keeps_invalid_tokens_linear_and_recovers_valid_urls() {
    let opts = Options::ENABLE_AUTOLINKS;
    assert_eq!(collect_autolinks("(https://x/(https://good.example)", opts), vec!["https://good.example"]);
    assert_eq!(collect_autolinks("http://(http://(https://ok.example", opts), vec!["https://ok.example"]);
    assert_eq!(collect_autolinks("(https://bad),(https://good.example)", opts), vec!["https://good.example"]);
    assert_eq!(collect_autolinks("_www.a..b_www.good.example", opts), vec!["http://www.good.example"]);
    assert_eq!(collect_autolinks("_www.a_b_https://good.example", opts), vec!["https://good.example"]);

    let rep_www = format!("{}((https://tail.example", "_www.a_b".repeat(5_000));
    assert_eq!(collect_autolinks(&rep_www, opts), vec!["https://tail.example"]);
    let rep_scheme = format!("{} https://after.example", "(http://".repeat(5_000));
    assert_eq!(collect_autolinks(&rep_scheme, opts), vec!["https://after.example"]);
}

#[test]
fn smart_punctuation_preserves_urls_and_handles_dash_runs() {
    let opts = Options::ENABLE_SMART_PUNCTUATION | Options::ENABLE_AUTOLINKS;
    let src = "a--b https://example.com/a--b---c...d www.example.com/x--y ... <https://angle.example/p--q> https://example.com/foo's";
    assert_eq!(
        collect_autolinks(src, opts),
        vec![
            "https://example.com/a--b---c...d",
            "http://www.example.com/x--y",
            "https://angle.example/p--q",
            "https://example.com/foo's",
        ],
    );
    assert_eq!(
        collect_text(src, opts),
        "a\u{2013}b https://example.com/a--b---c...d www.example.com/x--y \u{2026} https://angle.example/p--q https://example.com/foo's",
    );
    assert_eq!(
        collect_autolinks("(https://example.com/a--b) [https://example.com/c---d]", opts),
        vec!["https://example.com/a--b", "https://example.com/c---d"],
    );
    assert_eq!(collect_autolinks("https://example.com/a--b...", opts), vec!["https://example.com/a--b"]);
    assert_eq!(collect_text("https://example.com/a--b...", opts), "https://example.com/a--b\u{2026}");
    assert_eq!(collect_text("\\-- -\\- \\... ..\\.", opts), "-- -- ... ...");
    assert_eq!(
        collect_text("<https://angle.example/a--b>", Options::ENABLE_SMART_PUNCTUATION),
        "https://angle.example/a--b",
    );

    let expected_runs = [
        (1usize, "-"),
        (2, "\u{2013}"),
        (3, "\u{2014}"),
        (4, "\u{2013}\u{2013}"),
        (5, "\u{2014}\u{2013}"),
        (6, "\u{2014}\u{2014}"),
        (7, "\u{2014}\u{2013}\u{2013}"),
        (8, "\u{2013}\u{2013}\u{2013}\u{2013}"),
        (9, "\u{2014}\u{2014}\u{2014}"),
        (10, "\u{2013}\u{2013}\u{2013}\u{2013}\u{2013}"),
    ];
    for (count, expected) in expected_runs {
        let line = format!("x {} y", "-".repeat(count));
        assert_eq!(collect_text(&line, Options::ENABLE_SMART_PUNCTUATION), format!("x {expected} y"));
    }

    let dash_offsets: Vec<_> = Parser::new_ext("x ---- y", Options::ENABLE_SMART_PUNCTUATION)
        .into_offset_iter()
        .filter_map(|(ev, r)| match ev {
            Event::Text(t) if t == "\u{2013}" => Some(r),
            _ => None,
        })
        .collect();
    assert_eq!(dash_offsets, vec![2..4, 4..6]);
}

#[test]
fn math_rejects_unescaped_inner_dollar_and_preserves_escapes() {
    let check_math = |src: &str, want_inline: &[&str], want_display: &[&str]| {
        let mut inline: Vec<String> = Vec::new();
        let mut display: Vec<String> = Vec::new();
        for ev in Parser::new_ext(src, Options::ENABLE_MATH) {
            match ev {
                Event::InlineMath(s) => inline.push(s.into_owned()),
                Event::DisplayMath(s) => display.push(s.into_owned()),
                _ => {}
            }
        }
        let got_inline: Vec<&str> = inline.iter().map(String::as_str).collect();
        let got_display: Vec<&str> = display.iter().map(String::as_str).collect();
        assert_eq!(got_inline.as_slice(), want_inline, "{src:?}");
        assert_eq!(got_display.as_slice(), want_display, "{src:?}");
    };

    check_math("$$ $ $$", &[], &[]);
    check_math("$$ 1 $ 2 $$", &[], &[]);
    check_math("$$a $ b$$", &[], &[]);
    check_math("$$a $ $$b$$", &[], &["b"]);
    check_math("$$a \\$ b$$", &[], &["a \\$ b"]);
    check_math("$$a \\\\ $ b$$", &[], &[]);
    check_math("$$a\\\\$ b$$", &["a\\\\"], &[]);
    check_math("$a $ b$", &[], &[]);
    check_math("$a \\$ b$", &["a \\$ b"], &[]);
    check_math("$5 and $x$", &["x"], &[]);
    check_math("$a$$b$", &["a", "b"], &[]);
    check_math("$$$$", &[], &[""]);
}

#[test]
fn backtick_index_handles_inline_and_overflow_run_lengths() {
    let codes = |src: &str| -> Vec<String> {
        Parser::new(src)
            .filter_map(|e| match e {
                Event::Code(c) => Some(c.into_owned()),
                _ => None,
            })
            .collect()
    };

    let t32 = "`".repeat(32);
    let t33 = "`".repeat(33);
    let mixed = format!("p `a` `` `b` `` {t32} c {t32} {t33} d {t33}");
    assert_eq!(codes(&mixed), vec!["a", "`b`", "c", "d"]);

    let overflow_then_small = format!("p {t33} x {t32} mid {t32} y");
    assert_eq!(codes(&overflow_then_small), vec!["mid"]);

    let overflow_then_unclosed = format!("p {t33} x {t32} y");
    assert!(codes(&overflow_then_unclosed).is_empty());

    assert_eq!(codes("p `` a `b` c"), vec!["b"]);

    let mut unclosed_small = String::from("p ");
    for k in 1..=32 {
        unclosed_small.push_str(&"`".repeat(k));
        unclosed_small.push(' ');
    }
    unclosed_small.push_str(&"x".repeat(5_000));
    assert!(codes(&unclosed_small).is_empty());
}

#[test]
fn table_autocomplete_cap_applies_across_multiple_tables_in_one_document() {
    const COLS: usize = 1024;
    const TABLES: usize = 4;
    const ROWS_PER_TABLE: usize = 100;
    const MAX_AUTO: usize = 1 << 18;

    let mut header = "|a".repeat(COLS);
    header.push_str("|\n");
    let mut delim = "|-".repeat(COLS);
    delim.push_str("|\n");

    let mut src = String::with_capacity(
        TABLES * (header.len() + delim.len() + ROWS_PER_TABLE * 4 + 1) + 32,
    );
    for _ in 0..TABLES {
        src.push_str(&header);
        src.push_str(&delim);
        for _ in 0..ROWS_PER_TABLE {
            src.push_str("|x|\n");
        }
        src.push('\n');
    }
    src.push_str("|h1|h2|\n|-|-|\n|p|\n|r|s|\n");

    let mut tables = 0usize;
    let mut cells = 0usize;
    let mut cur_table_cells = 0usize;
    let mut last_table_cells = 0usize;
    let mut depth = 0usize;
    let mut real_x = 0usize;
    let mut tail = Vec::new();
    for ev in Parser::new_ext(&src, Options::ENABLE_TABLES) {
        match ev {
            Event::Start(Tag::Table(_)) => {
                tables += 1;
                cur_table_cells = 0;
            }
            Event::End(TagEnd::Table) => {
                last_table_cells = cur_table_cells;
            }
            Event::Start(Tag::TableCell) => {
                cells += 1;
                cur_table_cells += 1;
                depth += 1;
            }
            Event::End(TagEnd::TableCell) => {
                depth -= 1;
            }
            Event::Text(t) if t == "x" => real_x += 1,
            Event::Text(t) if matches!(t.as_ref(), "p" | "r" | "s") => {
                tail.push(t.into_owned());
            }
            _ => {}
        }
    }
    assert_eq!(tables, TABLES + 1);
    assert_eq!(depth, 0);
    assert_eq!(real_x, TABLES * ROWS_PER_TABLE);
    assert_eq!(tail, vec!["p", "r", "s"]);
    assert_eq!(last_table_cells, 5);
    assert_eq!(cells, TABLES * (COLS + ROWS_PER_TABLE) + 5 + MAX_AUTO);
}

#[test]
fn unclosed_html_tag_with_quoted_gt_does_not_suppress_inner_tags_autolinks_or_angle_dests() {
    let inline_html = |src: &str| -> Vec<String> {
        Parser::new(src)
            .filter_map(|e| match e {
                Event::InlineHtml(h) => Some(h.into_owned()),
                _ => None,
            })
            .collect()
    };
    let inline_links = |src: &str| -> Vec<String> {
        Parser::new(src)
            .filter_map(|e| match e {
                Event::Start(Tag::Link {
                    link_type: rune_markdown::LinkType::Inline,
                    dest_url,
                    ..
                }) => Some(dest_url.into_owned()),
                _ => None,
            })
            .collect()
    };

    let dq = r#"<a title="<b>ok</b> <https://ex.com/a> [l](<https://ex.com/b>)""#;
    assert_eq!(inline_html(dq), vec!["<b>", "</b>"]);
    assert_eq!(collect_autolinks(dq, Options::empty()), vec!["https://ex.com/a"]);
    assert_eq!(inline_links(dq), vec!["https://ex.com/b"]);

    let sq = "<a title='<em>ok</em> <https://ex.com/c> [l](<https://ex.com/d>)' data-x=";
    assert_eq!(inline_html(sq), vec!["<em>", "</em>"]);
    assert_eq!(collect_autolinks(sq, Options::empty()), vec!["https://ex.com/c"]);
    assert_eq!(inline_links(sq), vec!["https://ex.com/d"]);

    let multi = r#"<a title="<i>1</i>" class="plain" "#;
    assert_eq!(inline_html(multi), vec!["<i>", "</i>"]);

    let no_gt = r#"<a title="<b <https://ex.com/x [l](<https://ex.com/y)" data-x="#;
    assert!(inline_html(no_gt).is_empty());
    assert!(collect_autolinks(no_gt, Options::empty()).is_empty());
    assert!(inline_links(no_gt).is_empty());
    assert!(inline_html(r#"<a title="<b <https://ex.com/x""#).is_empty());

    let adv = format!("<a x=\"{}>\"", "<b y=\"".repeat(4_000));
    assert_eq!(inline_html(&adv), vec![r#"<b y="<b y=">"#]);
}

#[test]
fn failed_angle_link_with_escaped_gt_does_not_suppress_autolinks_or_inline_html() {
    let inline_html = |src: &str| -> Vec<String> {
        Parser::new(src)
            .filter_map(|e| match e {
                Event::InlineHtml(h) => Some(h.into_owned()),
                _ => None,
            })
            .collect()
    };
    let inline_links = |src: &str| -> Vec<String> {
        Parser::new(src)
            .filter_map(|e| match e {
                Event::Start(Tag::Link {
                    link_type: rune_markdown::LinkType::Inline,
                    dest_url,
                    ..
                }) => Some(dest_url.into_owned()),
                _ => None,
            })
            .collect()
    };

    assert_eq!(
        collect_autolinks(r"[x](<https://example.com/\>", Options::empty()),
        vec![r"https://example.com/\"],
    );
    assert_eq!(
        collect_autolinks(r"[x](<https://example.com/\> )", Options::empty()),
        vec![r"https://example.com/\"],
    );
    assert_eq!(
        collect_autolinks(r"[x](<https://example.com/\\\>", Options::empty()),
        vec![r"https://example.com/\\\"],
    );
    assert_eq!(inline_html(r"[x](<a href=foo\>"), vec![r"<a href=foo\>"]);
    assert_eq!(inline_html(r"[x](<a href=foo\> )"), vec![r"<a href=foo\>"]);
    assert_eq!(inline_html(r"[x](<!DECL\>"), vec![r"<!DECL\>"]);
    assert_eq!(inline_html(r"[x](<!DECL\> )"), vec![r"<!DECL\>"]);

    // Without an escaped `>`, the shared angle-close watermark still suppresses both scanners.
    assert!(collect_autolinks("[x](<https://example.com/", Options::empty()).is_empty());
    assert!(inline_html("[x](<a href=foo").is_empty());
    assert!(inline_links("[x](<https://example.com/").is_empty());

    // Repeated failed angle destinations with `\>` stay linear without producing links or HTML,
    // while an escaped backslash `\\>` still closes the inline link destination.
    let rep_escaped = "[a](<x\\>".repeat(4_000);
    assert!(inline_links(&rep_escaped).is_empty());
    assert!(inline_html(&rep_escaped).is_empty());
    assert!(collect_autolinks(&rep_escaped, Options::empty()).is_empty());
    let long_escaped = format!("[a](<{}", "x\\>".repeat(4_000));
    assert!(inline_links(&long_escaped).is_empty());
    assert_eq!(
        inline_links(r"[x](<https://example.com/\\>)"),
        vec![r"https://example.com/\"],
    );
}

#[test]
fn multiline_next_line_refdef_title_with_table_delimiter_lines_preserves_title() {
    // Open double-quoted next-line title spanning repeated 1- and 2-column delimiter rows plus
    // escaped quotes must wait instead of truncating, then allow a trailing table after closing.
    let mut src = String::from("[a]: https://example.com\n\"line1\n");
    for _ in 0..200 {
        src.push_str("| - |\n\\\"\n| - | - |\n");
    }
    src.push_str("end\"\nH1 | H2\n| - | - |\n");
    let parser = Parser::new_ext(&src, Options::ENABLE_TABLES);
    let def = parser
        .reference_definitions()
        .get("a")
        .expect("next-line multi-line refdef");
    assert_eq!(def.dest.as_ref(), "https://example.com");
    let title = def
        .title
        .as_deref()
        .expect("title preserved across table delimiter rows");
    assert!(title.starts_with("line1\n| - |\n\"\n| - | - |\n"));
    assert!(title.ends_with("\nend"));
    assert_eq!(title.matches("| - | - |").count(), 200);
    let evs: Vec<_> = parser.collect();
    assert!(evs.iter().any(|e| matches!(e, Event::Start(Tag::Table(a)) if a.len() == 2)));

    for (open, close, label) in [('\'', '\'', "sq"), ('(', ')', "paren")] {
        let doc = format!("[{label}]: /{label}\n{open}first\n| - |\nlast{close}\n");
        let expected_dest = format!("/{label}");
        let mut p = Parser::new_ext(&doc, Options::ENABLE_TABLES);
        let d = p.reference_definitions().get(label).expect("refdef");
        assert_eq!(d.dest.as_ref(), expected_dest.as_str());
        assert_eq!(d.title.as_deref(), Some("first\n| - |\nlast"));
        assert!(!p.any(|e| matches!(e, Event::Start(Tag::Table(_)))));
    }

    // Unclosed next-line title stays linear across delimiter rows, never upgrades to a table,
    // and overrides `WaitByte` on close (EOF, blank line, drained prefix, Setext underline) to
    // fall back to `title: None`.
    let mut eof_unclosed = String::from("[eof]: /fallback\n\"never closed\n");
    for _ in 0..4_000 {
        eof_unclosed.push_str("| - |\n");
    }
    let eof_p = Parser::new_ext(&eof_unclosed, Options::ENABLE_TABLES);
    let eof_d = eof_p
        .reference_definitions()
        .get("eof")
        .expect("EOF fallback refdef");
    assert_eq!(eof_d.dest.as_ref(), "/fallback");
    assert!(eof_d.title.is_none());
    let eof_evs: Vec<_> = eof_p.collect();
    assert!(eof_evs.iter().any(|e| matches!(e, Event::Start(Tag::Paragraph))));
    assert!(!eof_evs.iter().any(|e| matches!(e, Event::Start(Tag::Table(_)))));

    let blank_p = Parser::new_ext(
        "[blk]: /blank\n\"still open\n| - |\n\nafter\n",
        Options::ENABLE_TABLES,
    );
    let bd = blank_p
        .reference_definitions()
        .get("blk")
        .expect("blank-line fallback refdef");
    assert_eq!(bd.dest.as_ref(), "/blank");
    assert!(bd.title.is_none());

    let drained_p = Parser::new_ext("[ok]: /1\n[b]: /2\n\"open\n| - |\n", Options::ENABLE_TABLES);
    assert_eq!(
        drained_p.reference_definitions().get("ok").map(|d| d.dest.as_ref()),
        Some("/1"),
    );
    let dd = drained_p
        .reference_definitions()
        .get("b")
        .expect("drained EOF fallback refdef");
    assert_eq!(dd.dest.as_ref(), "/2");
    assert!(dd.title.is_none());

    let mut setext_p =
        Parser::new_ext("[stx]: /setext\n\"still open\n| - |\n===\n", Options::ENABLE_TABLES);
    let sd = setext_p
        .reference_definitions()
        .get("stx")
        .expect("setext fallback refdef");
    assert_eq!(sd.dest.as_ref(), "/setext");
    assert!(sd.title.is_none());
    assert!(setext_p.any(|e| matches!(
        e,
        Event::Start(Tag::Heading {
            level: rune_markdown::HeadingLevel::H1,
            ..
        })
    )));

    let mut invalid_p = Parser::new_ext(
        "[inv]: /inv\n\"open\n| - |\nclose\" trailing\n| - |\n",
        Options::ENABLE_TABLES,
    );
    let id = invalid_p
        .reference_definitions()
        .get("inv")
        .expect("invalid title fallback refdef");
    assert_eq!(id.dest.as_ref(), "/inv");
    assert!(id.title.is_none());
    assert!(!invalid_p.any(|e| matches!(e, Event::Start(Tag::Table(_)))));
}

#[test]
fn single_line_open_refdef_title_does_not_upgrade_to_table_while_waiting() {
    let mut p = Parser::new_ext("[a]: /u \"open\n| - |\nclose\"", Options::ENABLE_TABLES);
    let def = p.reference_definitions().get("a").expect("same-line multi-line refdef");
    assert_eq!(def.dest.as_ref(), "/u");
    assert_eq!(def.title.as_deref(), Some("open\n| - |\nclose"));
    assert!(!p.any(|e| matches!(e, Event::Start(Tag::Table(_)))));

    let mut piped =
        Parser::new_ext("[b]: /v \"open | x\n| - | - |\nclose\"", Options::ENABLE_TABLES);
    let b_def = piped.reference_definitions().get("b").expect("piped same-line refdef");
    assert_eq!(b_def.dest.as_ref(), "/v");
    assert_eq!(b_def.title.as_deref(), Some("open | x\n| - | - |\nclose"));
    assert!(!piped.any(|e| matches!(e, Event::Start(Tag::Table(_)))));

    let mut unclosed = Parser::new_ext("[c]: /w \"open\n| - |\n", Options::ENABLE_TABLES);
    assert!(unclosed.reference_definitions().get("c").is_none());
    assert!(!unclosed.any(|e| matches!(e, Event::Start(Tag::Table(_)))));
}

#[test]
fn tables_interrupt_paragraph_is_opt_in_and_preserves_refdefs() {
    use rune_markdown::root_table_rows;

    let has_tbl = |evs: &[Event<'_>]| evs.iter().any(|e| matches!(e, Event::Start(Tag::Table(_))));
    let has_para = |evs: &[Event<'_>]| {
        evs.iter()
            .any(|e| matches!(e, Event::Start(Tag::Paragraph)))
    };
    let src = "Intro\n| a | b |\n|---|---|\n| 1 | 2 |\n";
    let opt = Options::ENABLE_TABLES | Options::TABLES_INTERRUPT_PARAGRAPH;
    let strict_opts = [
        Options::ENABLE_TABLES,
        Options::all(),
        Options::TABLES_INTERRUPT_PARAGRAPH,
    ];
    for strict in strict_opts {
        let evs: Vec<_> = Parser::new_ext(src, strict).collect();
        assert!(!has_tbl(&evs), "{strict:?}");
        assert!(root_table_rows(src, strict, MAX_NESTING_DEPTH).is_empty());
    }

    let pairs: Vec<_> = Parser::new_ext(src, opt).into_offset_iter().collect();
    let p_start = pairs
        .iter()
        .any(|p| p == &(Event::Start(Tag::Paragraph), 0..5));
    let p_end = pairs
        .iter()
        .any(|p| p == &(Event::End(TagEnd::Paragraph), 0..5));
    let t_start = pairs
        .iter()
        .any(|(e, r)| matches!(e, Event::Start(Tag::Table(a)) if a.len() == 2) && *r == (6..36));
    assert!(p_start && p_end && t_start, "{pairs:?}");
    assert_eq!(root_table_rows(src, opt, MAX_NESTING_DEPTH), vec![26..35]);

    let no_pipe: Vec<_> = Parser::new_ext("Intro\nNot a header\n|---|\n", opt).collect();
    assert!(!has_tbl(&no_pipe));

    // Leading refdefs drain cleanly; open multi-line refdef titles still wait.
    let p_ref = Parser::new_ext("[a]: /u\n| a | b |\n|---|---|\n", opt);
    assert_eq!(
        p_ref.reference_definitions().get("a").map(|d| &*d.dest),
        Some("/u")
    );
    let ref_evs: Vec<_> = p_ref.collect();
    assert!(!has_para(&ref_evs) && has_tbl(&ref_evs));

    let p_both = Parser::new_ext("[a]: /u\nIntro\n| a | b |\n|---|---|\n", opt);
    assert_eq!(
        p_both.reference_definitions().get("a").map(|d| &*d.dest),
        Some("/u")
    );
    let both_evs: Vec<_> = p_both.collect();
    assert!(has_para(&both_evs) && has_tbl(&both_evs));

    let p_open = Parser::new_ext("[a]: /u\n\"open\n| a | b |\n|---|---|\nclose\"", opt);
    let title = p_open
        .reference_definitions()
        .get("a")
        .and_then(|d| d.title.as_deref());
    assert_eq!(title, Some("open\n| a | b |\n|---|---|\nclose"));
    let open_evs: Vec<_> = p_open.collect();
    assert!(!has_tbl(&open_evs));
}
