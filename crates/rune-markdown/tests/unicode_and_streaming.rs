//! Regression tests for CommonMark 0.31.2 Unicode flanking, zero-allocation line splitting
//! and CRLF/CR emission, UTF-8 footnote tab stops, alerts after reference definitions, and
//! Setext heading attributes in `rune-markdown`.

use std::borrow::Cow;
use std::ops::Range;

use rune_markdown::{
    BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, LinkDef, LinkType, MAX_NESTING_DEPTH,
    Options, Parser, ReferenceDefinitions, Tag, TagEnd, root_table_rows,
};

fn parse_checked(src: &str, opts: Options) -> Vec<(Event<'_>, Range<usize>)> {
    let events: Vec<_> = Parser::new_ext(src, opts).into_offset_iter().collect();
    let mut stack: Vec<TagEnd> = Vec::new();
    for (ev, range) in &events {
        assert!(
            range.start <= range.end && range.end <= src.len(),
            "out-of-bounds range {range:?} (len {}) for {ev:?}",
            src.len(),
        );
        assert!(
            src.is_char_boundary(range.start) && src.is_char_boundary(range.end),
            "non-char-boundary range {range:?} for {ev:?}",
        );
        match ev {
            Event::Start(tag) => stack.push(tag.to_end()),
            Event::End(end) => {
                assert_eq!(stack.pop(), Some(*end), "mismatched End({end:?}) in {events:?}");
            }
            _ => {}
        }
    }
    assert!(stack.is_empty(), "unclosed tags {stack:?} in {events:?}");
    events
}

#[test]
fn root_table_rows_skip_headers_and_nested_tables() {
    let src = concat!(
        "> Fruit | Price\n> --- | ---\n> Pear | 3\n\n",
        "| Item | Price |\r\n| --- | --- |\r\n| Café | 4 |\r\nTea | 3\r\n\r\n",
        "```\n| Item | Price |\n| --- | --- |\n| Cake | 2 |\n```\n\n",
        "Day | Hours\n--- | ---\n| Sat | 9",
    );
    let rows = root_table_rows(src, Options::ENABLE_TABLES, MAX_NESTING_DEPTH);
    let slices: Vec<_> = rows.iter().map(|r| &src[r.clone()]).collect();
    assert_eq!(slices, ["| Café | 4 |", "Tea | 3", "| Sat | 9"]);
    assert!(root_table_rows(src, Options::empty(), MAX_NESTING_DEPTH).is_empty());
}

fn event_rows(src: &str, opts: Options, limit: usize) -> Vec<Range<usize>> {
    let parser = Parser::new_ext_with_max_block_depth(src, opts, limit);
    let mut depth = 0;
    let mut rows = Vec::new();
    for (event, range) in parser.into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 1 && matches!(tag, Tag::TableRow) {
                    rows.push(range);
                }
                depth += 1;
            }
            Event::End(_) => depth -= 1,
            _ => {}
        }
    }
    rows
}

#[test]
fn root_table_rows_match_events_while_streaming() {
    let src = concat!(
        "Fruit | Price\r\n--- | ---\r\n| 🍐 | 3 |\r\n|\r\n\r\n",
        "- Day | Hours\n  --- | ---\n  | Mon | 9\n\n",
        "<div>\nA | B\n--- | ---\n| hidden |\n</div>\n\n",
        "[^1]: Item | Quantity\n    --- | ---\n    | Pears | 6\n\n",
        "Item | Quantity\r--- | ---\r  | Apples \\| pears | 6",
    );
    let tables = Options::ENABLE_TABLES;
    for opts in [tables, tables | Options::ENABLE_FOOTNOTES] {
        for (at, _) in src.char_indices().chain([(src.len(), '\0')]) {
            let prefix = &src[..at];
            assert_eq!(
                root_table_rows(prefix, opts, MAX_NESTING_DEPTH),
                event_rows(prefix, opts, MAX_NESTING_DEPTH),
                "{prefix:?}",
            );
        }
    }
}

#[test]
fn root_table_rows_respect_the_block_depth_limit() {
    // At the default limit the extra '>' starts a paragraph. Whether the
    // next line continues that paragraph changes the blocks at the root.
    let quotes = ">".repeat(MAX_NESTING_DEPTH + 1);
    let opts = Options::ENABLE_TABLES;
    for middle in ["", "<span>\n---\n"] {
        let src = format!("{quotes}\n{middle}a|b\n-|-\n|1|2|\n");
        let shallow = event_rows(&src, opts, MAX_NESTING_DEPTH);
        let deep = event_rows(&src, opts, 1024);
        assert_ne!(shallow, deep);
        assert_eq!(root_table_rows(&src, opts, MAX_NESTING_DEPTH), shallow);
        assert_eq!(root_table_rows(&src, opts, 1024), deep);
    }
}

fn events_only(src: &str, opts: Options) -> Vec<Event<'_>> {
    parse_checked(src, opts).into_iter().map(|(e, _)| e).collect()
}

fn has_emphasis(src: &str) -> bool {
    events_only(src, Options::empty())
        .iter()
        .any(|e| matches!(e, Event::Start(Tag::Emphasis)))
}

fn has_strong(src: &str) -> bool {
    events_only(src, Options::empty())
        .iter()
        .any(|e| matches!(e, Event::Start(Tag::Strong)))
}

#[test]
fn unicode_punctuation_and_symbol_flanking() {
    // Representative Unicode `P` (punctuation) and `S` (symbol) characters, including
    // currency/CJK/smart-quote chars and BMP/supplementary code points previously missed
    // by the coarse block-range table.
    let punct_and_symbols = [
        '\u{00A3}', // £ (Sc)
        '\u{20AC}', // € (Sc)
        '\u{00A7}', // § (Po)
        '\u{00A9}', // © (So)
        '\u{201C}', // “ (Pi)
        '\u{201D}', // ” (Pf)
        '\u{3002}', // 。 (Po)
        '\u{3001}', // 、 (Po)
        '\u{037E}', // ; (Po)
        '\u{061F}', // ؟ (Po)
        '\u{0964}', // । (Po)
        '\u{0E3F}', // ฿ (Sc)
        '\u{2295}', // ⊕ (Sm)
        '\u{2FFC}', // ⿼ (So, Unicode 15.1)
        '\u{31EF}', // ㇯ (So, Unicode 15.1)
        '\u{1F600}', // 😀 (So)
        '\u{1F980}', // 🦀 (So)
    ];

    for ch in punct_and_symbols {
        assert!(has_emphasis(&format!("{ch}_x_{ch}")), "expected em around U+{:04X}", ch as u32);
        assert!(has_emphasis(&format!("{ch}*x*{ch}")), "expected *em* around U+{:04X}", ch as u32);
        assert!(has_strong(&format!("{ch}**x**{ch}")), "expected **strong** around U+{:04X}", ch as u32);
        assert!(has_emphasis(&format!("*{ch}x*")), "expected leading *{ch}x* em");
        assert!(has_strong(&format!("**{ch}x**")), "expected leading **{ch}x** strong");
        assert!(
            !has_emphasis(&format!("a*{ch}b*")),
            "punctuation/symbol U+{:04X} must prevent intraword left-flanking",
            ch as u32,
        );
        assert!(
            !has_emphasis(&format!("a*{ch}*b")),
            "punctuation/symbol U+{:04X} must not open/close between word chars",
            ch as u32,
        );
        assert!(
            !has_strong(&format!("a**{ch}**b")),
            "punctuation/symbol U+{:04X} must not open/close strong between word chars",
            ch as u32,
        );
    }

    assert!(has_emphasis("“*hello*”"));
    assert!(has_strong("“**hello**”"));
    assert!(has_emphasis("a、*b*。"));
    assert!(!has_emphasis("a*“b”*c"));
    assert!(has_emphasis("*£10*"));
    assert!(has_strong("**€20**"));
    assert!(!has_emphasis("a*£10*"));

    // Non-P/S characters that previously fell inside coarse Latin-1 / letterlike / CJK
    // ranges must behave as ordinary non-punctuation characters.
    let non_punct = [
        '\u{00AA}', // ª (Lo)
        '\u{00AD}', // soft hyphen (Cf)
        '\u{00B2}', // ² (No)
        '\u{00B3}', // ³ (No)
        '\u{00B5}', // µ (Ll)
        '\u{00B9}', // ¹ (No)
        '\u{00BA}', // º (Lo)
        '\u{00BC}', // ¼ (No)
        '\u{211D}', // ℝ (Lu)
        '\u{3005}', // 々 (Lm)
    ];

    for ch in non_punct {
        assert!(
            !has_emphasis(&format!("{ch}_x_{ch}")),
            "non-punct U+{:04X} must not enable intraword `_` emphasis",
            ch as u32,
        );
        assert!(
            has_emphasis(&format!("a*{ch}b*")),
            "non-punct U+{:04X} must allow intraword `*` emphasis",
            ch as u32,
        );
        assert!(
            has_strong(&format!("a**{ch}b**")),
            "non-punct U+{:04X} must allow intraword `**` strong",
            ch as u32,
        );
    }
}

#[test]
fn unicode_whitespace_flanking_matches_commonmark_0312() {
    let zs_spaces = [
        '\u{00A0}', // NO-BREAK SPACE
        '\u{1680}', // OGHAM SPACE MARK
        '\u{2000}', // EN QUAD
        '\u{2003}', // EM SPACE
        '\u{200A}', // HAIR SPACE
        '\u{202F}', // NARROW NO-BREAK SPACE
        '\u{205F}', // MEDIUM MATHEMATICAL SPACE
        '\u{3000}', // IDEOGRAPHIC SPACE
    ];

    for ws in zs_spaces {
        assert!(!has_emphasis(&format!("*{ws}x*")), "Zs U+{:04X} blocks opening *", ws as u32);
        assert!(!has_strong(&format!("**{ws}x**")), "Zs U+{:04X} blocks opening **", ws as u32);
        assert!(has_emphasis(&format!("{ws}*x*{ws}")), "Zs U+{:04X} allows flanking *", ws as u32);
        assert!(has_strong(&format!("{ws}**x**{ws}")), "Zs U+{:04X} allows flanking **", ws as u32);
        assert!(has_emphasis(&format!("{ws}_x_{ws}")), "Zs U+{:04X} allows flanking _", ws as u32);
    }

    // CommonMark 0.31.2 §2.1 limits Unicode whitespace to `Zs` plus U+0009, U+000A, U+000C,
    // and U+000D (excluding U+000B, U+0085, U+2028, and U+2029).
    for ch in ['\u{000B}', '\u{0085}', '\u{2028}', '\u{2029}'] {
        assert!(has_emphasis(&format!("*{ch}x*")), "U+{:04X} is not CM whitespace", ch as u32);
        assert!(!has_emphasis(&format!("{ch}_x_{ch}")), "U+{:04X} is not CM whitespace", ch as u32);
    }
}

#[test]
fn standalone_cr_html_block_and_crlf_code_blocks_borrow_newlines() {
    let html_cr = "<div>\rhello\r</div>\r";
    let html_chunks: Vec<_> = parse_checked(html_cr, Options::empty())
        .into_iter()
        .filter_map(|(ev, r)| match ev {
            Event::Html(s) => Some((s, r)),
            _ => None,
        })
        .collect();
    assert_eq!(html_chunks.len(), 6);
    assert!(matches!(&html_chunks[0], (Cow::Borrowed("<div>"), r) if *r == (0..5)));
    assert!(matches!(&html_chunks[1], (Cow::Borrowed("\n"), r) if *r == (5..6)));
    assert!(matches!(&html_chunks[2], (Cow::Borrowed("hello"), r) if *r == (6..11)));
    assert!(matches!(&html_chunks[3], (Cow::Borrowed("\n"), r) if *r == (11..12)));
    assert!(matches!(&html_chunks[4], (Cow::Borrowed("</div>"), r) if *r == (12..18)));
    assert!(matches!(&html_chunks[5], (Cow::Borrowed("\n"), r) if *r == (18..19)));

    // Blank standalone-CR line inside a type-1 HTML block normalizes without allocation.
    let pre_cr = "<pre>\r\r</pre>\r";
    let pre_chunks: Vec<_> = parse_checked(pre_cr, Options::empty())
        .into_iter()
        .filter_map(|(ev, r)| match ev {
            Event::Html(s) => Some((s, r)),
            _ => None,
        })
        .collect();
    assert_eq!(pre_chunks.len(), 5);
    assert!(matches!(&pre_chunks[0], (Cow::Borrowed("<pre>"), r) if *r == (0..5)));
    assert!(matches!(&pre_chunks[1], (Cow::Borrowed("\n"), r) if *r == (5..6)));
    assert!(matches!(&pre_chunks[2], (Cow::Borrowed("\n"), r) if *r == (6..7)));
    assert!(matches!(&pre_chunks[3], (Cow::Borrowed("</pre>"), r) if *r == (7..13)));
    assert!(matches!(&pre_chunks[4], (Cow::Borrowed("\n"), r) if *r == (13..14)));

    // Mixed CRLF, CR, LF, and EOF without trailing newline in one HTML block.
    let html_mixed = "<div>\r\na\rb\nc\n</div>";
    let mixed_chunks: Vec<_> = parse_checked(html_mixed, Options::empty())
        .into_iter()
        .filter_map(|(ev, r)| match ev {
            Event::Html(s) => Some((s, r)),
            _ => None,
        })
        .collect();
    let mut joined = String::new();
    for (chunk, _) in &mixed_chunks {
        assert!(matches!(chunk, Cow::Borrowed(_)), "expected borrowed chunk, got {chunk:?}");
        joined.push_str(chunk);
    }
    assert_eq!(joined, "<div>\na\nb\nc\n</div>");

    // Fenced CRLF code block emits borrowed line slices and borrowed `"\n"` skipping `\r`.
    let code_crlf = "```\r\nfoo\r\n\r\nbar\r\n```\r\n";
    let crlf_code: Vec<_> = parse_checked(code_crlf, Options::empty())
        .into_iter()
        .filter_map(|(ev, r)| match ev {
            Event::Text(s) => Some((s, r)),
            _ => None,
        })
        .collect();
    assert_eq!(crlf_code.len(), 5);
    assert!(matches!(&crlf_code[0], (Cow::Borrowed("foo"), r) if *r == (5..8)));
    assert!(matches!(&crlf_code[1], (Cow::Borrowed("\n"), r) if *r == (9..10)));
    assert!(matches!(&crlf_code[2], (Cow::Borrowed("\n"), r) if *r == (11..12)));
    assert!(matches!(&crlf_code[3], (Cow::Borrowed("bar"), r) if *r == (12..15)));
    assert!(matches!(&crlf_code[4], (Cow::Borrowed("\n"), r) if *r == (16..17)));

    // Indented standalone-CR code block borrows both text and normalized `"\n"`.
    let code_cr = "    alpha\r    beta\r";
    let cr_code: Vec<_> = parse_checked(code_cr, Options::empty())
        .into_iter()
        .filter_map(|(ev, r)| match ev {
            Event::Text(s) => Some((s, r)),
            _ => None,
        })
        .collect();
    assert_eq!(cr_code.len(), 4);
    assert!(matches!(&cr_code[0], (Cow::Borrowed("alpha"), r) if *r == (4..9)));
    assert!(matches!(&cr_code[1], (Cow::Borrowed("\n"), r) if *r == (9..10)));
    assert!(matches!(&cr_code[2], (Cow::Borrowed("beta"), r) if *r == (14..18)));
    assert!(matches!(&cr_code[3], (Cow::Borrowed("\n"), r) if *r == (18..19)));

    // NUL replacement still owns the content slice while keeping the normalized `"\n"` borrowed.
    let code_nul = "```\r\na\0b\r\n```\r\n";
    let nul_code: Vec<_> = parse_checked(code_nul, Options::empty())
        .into_iter()
        .filter_map(|(ev, _)| match ev {
            Event::Text(s) => Some(s),
            _ => None,
        })
        .collect();
    assert_eq!(nul_code.len(), 2);
    assert!(matches!(&nul_code[0], Cow::Owned(s) if s == "a\u{FFFD}b"));
    assert!(matches!(&nul_code[1], Cow::Borrowed("\n")));
}

#[test]
fn line_splitting_handles_empty_mixed_and_blank_endings() {
    for empty in ["", "\n", "\r", "\r\n", "\r\r\n\n\r"] {
        assert!(parse_checked(empty, Options::empty()).is_empty());
    }

    let mixed = "one\ntwo\r\nthree\rfour";
    let evs = parse_checked(mixed, Options::empty());
    let breaks: Vec<_> = evs
        .iter()
        .filter_map(|(ev, r)| matches!(ev, Event::SoftBreak).then_some(r.clone()))
        .collect();
    assert_eq!(breaks, vec![3..4, 7..9, 14..15]);

    for split in ["a\r\rb", "a\r\r\nb", "a\n\rb"] {
        let paras = parse_checked(split, Options::empty())
            .iter()
            .filter(|(ev, _)| matches!(ev, Event::Start(Tag::Paragraph)))
            .count();
        assert_eq!(paras, 2, "expected 2 paragraphs for {split:?}");
    }
}

#[test]
fn segmap_borrows_static_newline_for_crlf_and_cr() {
    for nl in ["\r\n", "\r"] {
        let link = format!("[a](https://example.com \"{nl}\")");
        let evs = parse_checked(&link, Options::empty());
        assert!(
            evs.iter().any(|(ev, _)| matches!(
                ev,
                Event::Start(Tag::Link { title: Cow::Borrowed("\n"), .. })
            )),
            "expected borrowed single-newline title for {link:?}",
        );

        // Flatten an inline link at `MAX_NESTING_DEPTH` so `SegMap::emit_text` traverses
        // the synthesized newline segment across `nl`.
        let stars = "*".repeat(MAX_NESTING_DEPTH * 2);
        let deep = format!("{stars}[a](https://example.com{nl}\"t\"){stars}");
        let deep_evs = parse_checked(&deep, Options::empty());
        let mut saw_borrowed_nl = false;
        for (ev, range) in &deep_evs {
            if let Event::Text(text) = ev {
                assert!(
                    matches!(text, Cow::Borrowed(_)),
                    "unexpected owned text {text:?} for {nl:?}",
                );
                if matches!(text, Cow::Borrowed("\n")) {
                    assert_eq!(&deep[range.clone()], nl);
                    saw_borrowed_nl = true;
                }
            }
        }
        assert!(saw_borrowed_nl, "expected borrowed newline text event for {nl:?}");
    }
}

#[test]
fn utf8_footnote_labels_advance_tab_stops_by_char_count() {
    // Every 1-scalar label (`[^X]:`) occupies 5 columns regardless of UTF-8 byte width:
    // the following `\t` advances to column 8 (width 3); skipping 1 column leaves 2.
    // +1 space -> 3 columns (paragraph); +2 spaces -> 4 columns (indented code block).
    for label in ["a", "é", "日", "🦀"] {
        let para_src = format!("[^{label}]:\t foo\n");
        let para_evs = events_only(&para_src, Options::ENABLE_FOOTNOTES);
        assert!(
            para_evs.iter().any(|e| matches!(e, Event::Start(Tag::Paragraph))),
            "expected paragraph for label {label:?}: {para_evs:?}",
        );
        assert!(
            !para_evs.iter().any(|e| matches!(e, Event::Start(Tag::CodeBlock(_)))),
            "unexpected code block for label {label:?}: {para_evs:?}",
        );

        let code_src = format!("[^{label}]:\t  foo\n");
        let code_evs = events_only(&code_src, Options::ENABLE_FOOTNOTES);
        assert!(
            code_evs
                .iter()
                .any(|e| matches!(e, Event::Start(Tag::CodeBlock(CodeBlockKind::Indented)))),
            "expected indented code block for label {label:?}: {code_evs:?}",
        );
        assert!(
            code_evs.iter().any(|e| matches!(e, Event::Text(Cow::Borrowed("foo\n")))),
            "expected zero leading spaces in code block for label {label:?}: {code_evs:?}",
        );

        let two_tabs = format!("[^{label}]:\t\tfoo\n");
        let tab_evs = events_only(&two_tabs, Options::ENABLE_FOOTNOTES);
        assert!(
            tab_evs.iter().any(|e| matches!(e, Event::Text(t) if t == "  foo\n")),
            "expected two virtual spaces for double tab on label {label:?}: {tab_evs:?}",
        );
    }

    // 2-scalar label (`[^aé]:`) occupies 6 columns: tab -> 8 (width 2), skip 1 -> 1 left,
    // +3 spaces -> 4 columns (indented code block), matching `[^ab]:`.
    for label in ["ab", "aé"] {
        let src = format!("[^{label}]:\t   bar\n");
        let evs = events_only(&src, Options::ENABLE_FOOTNOTES);
        assert!(
            evs.iter().any(|e| matches!(e, Event::Text(Cow::Borrowed("bar\n")))),
            "expected indented code block for label {label:?}: {evs:?}",
        );
    }
}

#[test]
fn blockquote_alert_after_stripped_refdefs() {
    let single = "> [a]: https://example.com\n>\n> [!NOTE]\n> See [a].\n";
    let evs = events_only(single, Options::ENABLE_GFM);
    assert!(matches!(evs.first(), Some(Event::Start(Tag::BlockQuote(Some(BlockQuoteKind::Note))))));
    assert!(matches!(evs.last(), Some(Event::End(TagEnd::BlockQuote(Some(BlockQuoteKind::Note))))));
    assert!(evs.iter().any(|e| matches!(
        e,
        Event::Start(Tag::Link { dest_url, .. }) if dest_url == "https://example.com"
    )));

    let multi = "> [a]: /1\n>\n> [b]: /2\n>\n> [!TIP]\n> helpful\n";
    let multi_evs = events_only(multi, Options::ENABLE_GFM);
    assert!(matches!(
        multi_evs.first(),
        Some(Event::Start(Tag::BlockQuote(Some(BlockQuoteKind::Tip))))
    ));
    assert!(multi_evs.iter().any(|e| matches!(e, Event::Text(t) if t == "helpful")));

    let same_para = "> [a]: /1\n> [!WARNING]\n> watch out\n";
    let same_evs = events_only(same_para, Options::ENABLE_GFM);
    assert!(matches!(
        same_evs.first(),
        Some(Event::Start(Tag::BlockQuote(Some(BlockQuoteKind::Warning))))
    ));

    let bodyless = "> [a]: /1\n>\n> [!CAUTION]\n";
    assert_eq!(
        events_only(bodyless, Options::ENABLE_GFM),
        vec![
            Event::Start(Tag::BlockQuote(Some(BlockQuoteKind::Caution))),
            Event::End(TagEnd::BlockQuote(Some(BlockQuoteKind::Caution))),
        ],
    );

    // A live block before `[!NOTE]` prevents alert classification.
    let blocked = "> [a]: /1\n>\n> first\n>\n> [!NOTE]\n> second\n";
    assert!(matches!(
        events_only(blocked, Options::ENABLE_GFM).first(),
        Some(Event::Start(Tag::BlockQuote(None)))
    ));

    // Without `ENABLE_GFM`, the alert marker stays literal.
    assert!(matches!(
        events_only(single, Options::empty()).first(),
        Some(Event::Start(Tag::BlockQuote(None)))
    ));
}

#[test]
fn setext_heading_attributes_and_standalone_attr_line() {
    let opts = Options::ENABLE_HEADING_ATTRIBUTES;

    for src in [
        "Title {#intro .lead data-k=\"v\"}\n=====\n",
        "Title\n{#intro .lead data-k=\"v\"}\n=====\n",
        "Title\r\n{#intro .lead data-k=\"v\"}\r\n=====\r\n",
        "[r]: /u\nTitle\n{#intro .lead data-k=\"v\"}\n=====\n",
    ] {
        let evs = events_only(src, opts);
        assert_eq!(evs.len(), 3, "unexpected extra events for {src:?}: {evs:?}");
        assert!(matches!(
            &evs[0],
            Event::Start(Tag::Heading {
                level: HeadingLevel::H1,
                id: Some(Cow::Borrowed("intro")),
                classes,
                attrs,
            }) if classes.as_slice() == [Cow::Borrowed("lead")]
                && attrs.as_slice() == [(Cow::Borrowed("data-k"), Some(Cow::Borrowed("v")))]
        ));
        assert!(matches!(&evs[1], Event::Text(Cow::Borrowed("Title"))));
        assert_eq!(evs[2], Event::End(TagEnd::Heading(HeadingLevel::H1)));
    }

    // Trailing spaces before a standalone attribute line must not emit a `HardBreak`.
    let trailing = events_only("Sub  \n{#sub}\n---\n", opts);
    assert_eq!(trailing.len(), 3);
    assert!(matches!(
        &trailing[0],
        Event::Start(Tag::Heading { level: HeadingLevel::H2, id: Some(Cow::Borrowed("sub")), .. })
    ));
    assert!(matches!(&trailing[1], Event::Text(Cow::Borrowed("Sub"))));

    // Multi-line Setext heading with attributes on the last content line keeps its `SoftBreak`.
    let two_lines = events_only("Line 1\nLine 2 {#two}\n=====\n", opts);
    assert!(matches!(
        &two_lines[0],
        Event::Start(Tag::Heading { level: HeadingLevel::H1, id: Some(Cow::Borrowed("two")), .. })
    ));
    assert_eq!(two_lines.iter().filter(|e| matches!(e, Event::SoftBreak)).count(), 1);
    assert!(two_lines.iter().any(|e| matches!(e, Event::Text(t) if t == "Line 2")));

    // Attribute-only Setext heading emits an empty heading with no stray break or text.
    let empty_text = events_only("{#empty}\n---\n", opts);
    assert_eq!(empty_text.len(), 2);
    assert!(matches!(
        &empty_text[0],
        Event::Start(Tag::Heading { level: HeadingLevel::H2, id: Some(Cow::Borrowed("empty")), .. })
    ));

    // With `ENABLE_HEADING_ATTRIBUTES` disabled, `{#off}` remains part of the heading text.
    let disabled = events_only("Title\n{#off}\n=====\n", Options::empty());
    assert!(matches!(
        &disabled[0],
        Event::Start(Tag::Heading { level: HeadingLevel::H1, id: None, .. })
    ));
    assert!(disabled.iter().any(|e| matches!(e, Event::Text(t) if t == "{#off}")));
}

#[test]
fn inline_only_parser_and_reference_definitions_insert() {
    // ReferenceDefinitions::insert validates/normalizes labels, keeps first definition, rejects invalid.
    let mut defs = ReferenceDefinitions::new();
    let bad = LinkDef { dest: Cow::Borrowed("https://bad"), title: None, span: 0..0 };
    assert!(!defs.insert("   \t\n ", bad.clone()));
    assert!(!defs.insert("a[b", bad.clone()));
    assert!(!defs.insert("a]b", bad.clone()));
    assert!(!defs.insert(r"a\\[b", bad.clone()));
    assert!(!defs.insert(&"a".repeat(1_000), bad));
    assert!(defs.insert(
        r"a\[b\]",
        LinkDef { dest: Cow::Borrowed("https://example.com/esc"), title: None, span: 0..0 },
    ));
    assert!(defs.get(r"a\[b\]").is_some());
    assert!(Parser::new_inline_with_refs(r"[see][a\[b\]]", Options::empty(), &defs).any(|e| {
        matches!(e, Event::Start(Tag::Link { dest_url: Cow::Borrowed("https://example.com/esc"), .. }))
    }));
    assert!(defs.insert(
        "  Foo   BAR ",
        LinkDef {
            dest: Cow::Borrowed("https://example.com/first"),
            title: Some(Cow::Borrowed("Title")),
            span: 0..0,
        },
    ));
    assert!(!defs.insert(
        "foo bar",
        LinkDef { dest: Cow::Borrowed("https://example.com/second"), title: None, span: 0..0 },
    ));
    assert_eq!(defs.get("FOO bar").map(|d| d.dest.as_ref()), Some("https://example.com/first"));
    assert_eq!(defs.len(), 2);

    // Block-leading syntax stays purely inline (no block events emitted).
    for src in [
        "# hi",
        "- a",
        "---",
        "    code",
        "[x]: https://example.com",
        "```\n*em*",
    ] {
        let p = Parser::new_inline(src, Options::all());
        assert!(p.reference_definitions().is_empty());
        let evs: Vec<_> = p.into_offset_iter().collect();
        for (ev, r) in &evs {
            assert!(r.start <= r.end && r.end <= src.len());
            assert!(src.is_char_boundary(r.start) && src.is_char_boundary(r.end));
            assert!(
                !matches!(
                    ev,
                    Event::Start(
                        Tag::Paragraph
                            | Tag::Heading { .. }
                            | Tag::List(_)
                            | Tag::Item
                            | Tag::CodeBlock(_)
                            | Tag::BlockQuote(_)
                            | Tag::HtmlBlock
                            | Tag::Table(_)
                    ) | Event::Html(_)
                        | Event::Rule
                ),
                "unexpected block event {ev:?} for {src:?}",
            );
        }
    }
    let indented: Vec<_> = Parser::new_inline("    code", Options::empty()).collect();
    assert_eq!(indented, [Event::Text(Cow::Borrowed("    code"))]);

    // Reference links resolve via new_inline_with_refs, even after an unclosed HTML comment.
    let ref_src = "<!-- unclosed [Foo bar]";
    let p_ref = Parser::new_inline_with_refs(ref_src, Options::all(), &defs);
    assert!(p_ref.reference_definitions().is_empty());
    let ref_evs: Vec<_> = p_ref.collect();
    assert!(ref_evs.iter().any(|e| matches!(
        e,
        Event::Start(Tag::Link {
            link_type: LinkType::Shortcut,
            dest_url: Cow::Borrowed("https://example.com/first"),
            title: Cow::Borrowed("Title"),
            ..
        })
    )));

    // Footnote references remain literal in inline-only mode (no footnote definitions exist).
    let fn_evs: Vec<_> = Parser::new_inline("see [^1]", Options::ENABLE_FOOTNOTES).collect();
    assert!(!fn_evs.iter().any(|e| matches!(e, Event::FootnoteReference(_))));

    // CRLF and CR line endings preserve exact UTF-8 byte offsets; trailing newline adds no break.
    let crlf = "caf\u{00e9}\r\nbar";
    let crlf_evs: Vec<_> = Parser::new_inline(crlf, Options::empty()).into_offset_iter().collect();
    assert_eq!(
        crlf_evs,
        [
            (Event::Text(Cow::Borrowed("caf\u{00e9}")), 0..5),
            (Event::SoftBreak, 5..7),
            (Event::Text(Cow::Borrowed("bar")), 7..10),
        ]
    );
    let cr_hard = "a  \rb";
    let cr_evs: Vec<_> = Parser::new_inline(cr_hard, Options::empty()).into_offset_iter().collect();
    assert_eq!(
        cr_evs,
        [
            (Event::Text(Cow::Borrowed("a")), 0..1),
            (Event::HardBreak, 1..4),
            (Event::Text(Cow::Borrowed("b")), 4..5),
        ]
    );
    let trailing: Vec<_> = Parser::new_inline("hi\n", Options::empty()).into_offset_iter().collect();
    assert_eq!(trailing, [(Event::Text(Cow::Borrowed("hi")), 0..2)]);
    assert_eq!(Parser::new_inline("hi\r\n", Options::empty()).count(), 1);
    assert_eq!(Parser::new_inline("", Options::empty()).count(), 0);
}

#[test]
fn cjk_punctuation_allows_closing_emphasis_without_breaking_ascii_flanking() {
    assert_eq!(
        events_only("**这是重点。**后面接文字", Options::empty()),
        [
            Event::Start(Tag::Paragraph),
            Event::Start(Tag::Strong),
            Event::Text(Cow::Borrowed("这是重点。")),
            Event::End(TagEnd::Strong),
            Event::Text(Cow::Borrowed("后面接文字")),
            Event::End(TagEnd::Paragraph),
        ],
    );
    assert_eq!(
        events_only("**（测试）**文字", Options::empty()),
        [
            Event::Start(Tag::Paragraph),
            Event::Start(Tag::Strong),
            Event::Text(Cow::Borrowed("（测试）")),
            Event::End(TagEnd::Strong),
            Event::Text(Cow::Borrowed("文字")),
            Event::End(TagEnd::Paragraph),
        ],
    );
    assert_eq!(
        events_only("**a！**b", Options::empty()),
        [
            Event::Start(Tag::Paragraph),
            Event::Start(Tag::Strong),
            Event::Text(Cow::Borrowed("a！")),
            Event::End(TagEnd::Strong),
            Event::Text(Cow::Borrowed("b")),
            Event::End(TagEnd::Paragraph),
        ],
    );
    assert_eq!(
        events_only("*斜体，*继续", Options::empty()),
        [
            Event::Start(Tag::Paragraph),
            Event::Start(Tag::Emphasis),
            Event::Text(Cow::Borrowed("斜体，")),
            Event::End(TagEnd::Emphasis),
            Event::Text(Cow::Borrowed("继续")),
            Event::End(TagEnd::Paragraph),
        ],
    );

    // Common CJK/fullwidth closing and separating punctuation, plus typographic quotes before CJK.
    for src in [
        "**注意：**后面",
        "**问？**答",
        "**甲；**乙",
        "**一、**二",
        "**《书名》**说明",
        "**「引用」**说明",
        "**他说“好”**然后",
        "前面**这是重点。**后面",
        "**这是重点。** 后面接文字",
    ] {
        assert!(has_strong(src), "expected strong emphasis for {src:?}");
    }

    // GFM strikethrough also closes after CJK punctuation.
    let strike = events_only("~~删除。~~继续", Options::ENABLE_STRIKETHROUGH);
    assert!(
        strike
            .iter()
            .any(|e| matches!(e, Event::Start(Tag::Strikethrough))),
        "expected strikethrough for CJK punctuation close: {strike:?}",
    );

    // ASCII CommonMark 0.31.2 flanking, non-CJK smart quotes, and underscore rules stay intact.
    assert!(!has_strong("**foo.**bar"));
    assert!(!has_strong("**foo!**bar"));
    assert!(!has_emphasis("*foo,*bar"));
    assert!(!has_strong("**foo”**bar"));
    assert!(!has_strong("__这是重点。__后面"));
    assert!(!has_strong("a**。**b"));
}

#[test]
fn swar_inline_triggers_and_utf8_at_offsets_0_to_15() {
    for off in 0..16 {
        let raw_pad = "a".repeat(off);
        let sp_pad = if off == 0 {
            String::new()
        } else {
            format!("{} ", "a".repeat(off - 1))
        };

        let utf8 = format!("{raw_pad}caf\u{00e9}\u{00a0}日🦀tail");
        for opts in [Options::empty(), Options::all()] {
            let evs: Vec<_> = Parser::new_inline(&utf8, opts).into_offset_iter().collect();
            assert_eq!(evs.len(), 1);
            assert!(matches!(&evs[0].0, Event::Text(Cow::Borrowed(t)) if *t == utf8.as_str()));
            assert_eq!(evs[0].1, 0..utf8.len());
        }

        let punct = format!("{raw_pad},'():#%\"^");
        let p_evs: Vec<_> = Parser::new_inline(&punct, Options::all()).into_offset_iter().collect();
        assert_eq!(p_evs.len(), 1);
        assert!(matches!(&p_evs[0].0, Event::Text(Cow::Borrowed(t)) if *t == punct.as_str()));
        assert!(
            Parser::new_inline(&format!("{punct} *x*"), Options::empty())
                .any(|e| matches!(e, Event::Start(Tag::Emphasis)))
        );

        for sep in ["\n", "\r", "\r\n"] {
            let s = format!("{raw_pad}{sep}z");
            let evs: Vec<_> = Parser::new_inline(&s, Options::empty()).into_offset_iter().collect();
            assert!(evs.iter().any(|(e, r)| *e == Event::SoftBreak && *r == (off..off + sep.len())));
        }

        for disabled in ["~~x~~", "$x$", "...", "--"] {
            let s = format!("{raw_pad}{disabled}");
            let evs: Vec<_> = Parser::new_inline(&s, Options::empty()).collect();
            assert!(evs.len() == 1 && matches!(&evs[0], Event::Text(Cow::Borrowed(t)) if *t == s.as_str()));
        }

        for lead in ["", "\\! "] {
            let raw = format!("{lead}{raw_pad}");
            let sp = format!("{lead}{sp_pad}");

            let nul: String = Parser::new_inline(&format!("{raw}\0z"), Options::empty())
                .filter_map(|e| match e {
                    Event::Text(t) => Some(t.into_owned()),
                    _ => None,
                })
                .collect();
            assert!(nul.contains('\u{FFFD}') && !nul.contains('\0'));

            assert!(
                Parser::new_inline(&format!("{raw}\nz"), Options::empty())
                    .any(|e| e == Event::SoftBreak)
            );
            assert!(
                Parser::new_inline(&format!("{raw}![a](https://a.b)"), Options::empty())
                    .any(|e| matches!(e, Event::Start(Tag::Image { .. })))
            );
            assert!(
                Parser::new_inline(&format!("{raw}[t](https://a.b)"), Options::empty()).any(|e| {
                    matches!(e, Event::Start(Tag::Link { link_type: LinkType::Inline, .. }))
                })
            );
            assert!(
                Parser::new_inline(&format!("{lead}[{raw_pad}]()"), Options::empty()).any(|e| {
                    matches!(e, Event::Start(Tag::Link { link_type: LinkType::Inline, .. }))
                })
            );
            assert!(
                Parser::new_inline(&format!("{raw}<https://a.b>"), Options::empty()).any(|e| {
                    matches!(e, Event::Start(Tag::Link { link_type: LinkType::Autolink, .. }))
                })
            );
            assert!(
                Parser::new_inline(&format!("{raw}&amp;z"), Options::empty())
                    .any(|e| matches!(e, Event::Text(t) if t.as_ref() == "&"))
            );
            assert!(
                Parser::new_inline(&format!("{raw}`x`"), Options::empty())
                    .any(|e| matches!(e, Event::Code(t) if t.as_ref() == "x"))
            );
            assert!(
                Parser::new_inline(&format!("{sp}*x*"), Options::empty())
                    .any(|e| matches!(e, Event::Start(Tag::Emphasis)))
            );
            assert!(
                Parser::new_inline(&format!("{sp}_x_"), Options::empty())
                    .any(|e| matches!(e, Event::Start(Tag::Emphasis)))
            );
            assert!(
                Parser::new_inline(&format!("{sp}~~x~~"), Options::ENABLE_STRIKETHROUGH)
                    .any(|e| matches!(e, Event::Start(Tag::Strikethrough)))
            );
            assert!(
                Parser::new_inline(&format!("{sp}$x$"), Options::ENABLE_MATH)
                    .any(|e| matches!(e, Event::InlineMath(_)))
            );
            let escaped = format!("{raw}\\*z");
            let esc_evs: Vec<_> = Parser::new_inline(&escaped, Options::empty()).collect();
            assert!(!esc_evs.iter().any(|e| matches!(e, Event::Start(Tag::Emphasis))));
            assert!(esc_evs.iter().any(|e| matches!(e, Event::Text(t) if t.as_ref() == "*")));
            assert!(
                Parser::new_inline(&format!("{raw}..."), Options::ENABLE_SMART_PUNCTUATION)
                    .any(|e| matches!(e, Event::Text(t) if t.as_ref() == "\u{2026}"))
            );
            assert!(
                Parser::new_inline(&format!("{raw}--"), Options::ENABLE_SMART_PUNCTUATION)
                    .any(|e| matches!(e, Event::Text(t) if t.as_ref() == "\u{2013}"))
            );
        }
    }
}

#[test]
fn swar_bare_url_leads_at_offsets_0_to_15() {
    let cases = [
        ("http://a.b", "http://a.b"),
        ("HTTP://a.b", "HTTP://a.b"),
        ("https://a.b", "https://a.b"),
        ("HTTPS://a.b", "HTTPS://a.b"),
        ("www.a.b", "http://www.a.b"),
        ("WWW.a.b", "http://WWW.a.b"),
    ];
    for off in 0..16 {
        let pfx = if off == 0 {
            String::new()
        } else {
            format!("{} ", "a".repeat(off - 1))
        };
        for (url, dest) in cases {
            let s = format!("{pfx}{url}");
            let evs: Vec<_> =
                Parser::new_inline(&s, Options::ENABLE_AUTOLINKS).into_offset_iter().collect();
            assert!(evs.iter().any(|(e, r)| {
                matches!(
                    e,
                    Event::Start(Tag::Link {
                        link_type: LinkType::Autolink,
                        dest_url,
                        ..
                    }) if dest_url.as_ref() == dest
                ) && *r == (off..off + url.len())
            }));
        }

        let mixed = format!("{}hello World \u{00a0}日🦀 WWW.ok.example", "a".repeat(off));
        let start = mixed.len() - "WWW.ok.example".len();
        let m_evs: Vec<_> =
            Parser::new_inline(&mixed, Options::ENABLE_AUTOLINKS).into_offset_iter().collect();
        assert!(m_evs.iter().any(|(e, r)| {
            matches!(
                e,
                Event::Start(Tag::Link {
                    link_type: LinkType::Autolink,
                    dest_url,
                    ..
                }) if dest_url.as_ref() == "http://WWW.ok.example"
            ) && *r == (start..mixed.len())
        }));

        let no_lead = format!("{}v1.2.3", "a".repeat(off));
        assert!(
            !Parser::new_inline(&no_lead, Options::ENABLE_AUTOLINKS)
                .any(|e| matches!(e, Event::Start(Tag::Link { .. })))
        );
    }
}
