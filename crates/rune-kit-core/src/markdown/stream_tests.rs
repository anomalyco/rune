use super::*;

/// Every inline's text (and code block's), in order, a newline between them.
fn shown(blocks: &[Block]) -> String {
    fn walk(blocks: &[Block], out: &mut Vec<String>) {
        for b in blocks {
            match b {
                Block::Para(i) | Block::Heading(_, i) => out.push(i.text.clone()),
                Block::List { items, .. } => items.iter().for_each(|i| walk(i, out)),
                Block::Quote(inner) => walk(inner, out),
                Block::Table(t) => {
                    out.extend(t.head.iter().map(|i| i.text.clone()));
                    // A row still arriving is padded with empty cells.
                    for row in &t.rows {
                        let n = row.iter().rposition(|i| !i.text.is_empty()).map_or(0, |n| n + 1);
                        out.extend(row[..n].iter().map(|i| i.text.clone()));
                    }
                }
                Block::Code(c) | Block::Diff(c) | Block::Mermaid(c) => out.push(c.clone()),
                Block::Image { alt, .. } => out.push(alt.clone()),
                Block::Rule => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(blocks, &mut out);
    out.join("\n")
}

/// The text under `style` in the first inline.
fn styled(blocks: &[Block], style: Style) -> Vec<String> {
    let Some(Block::Para(i) | Block::Heading(_, i)) = blocks.first() else { return Vec::new() };
    i.spans.iter().filter(|s| s.2 == style).map(|s| i.text[s.0 as usize..s.1 as usize].to_owned()).collect()
}

fn stream(src: &str) -> Vec<Block> {
    parse_streaming(src, true).0
}

fn prefixes(doc: &str) -> impl Iterator<Item = &str> {
    (1..=doc.len()).filter(|&i| doc.is_char_boundary(i)).map(|i| &doc[..i])
}

/// Streamed a byte at a time, each string's text is the start of the whole text: no marker
/// shows and then goes, and no word changes.
#[test]
fn an_open_span_never_shows_its_markers() {
    for doc in [
        "…and **Settings › Appearance**…",
        "Open **Settings › Appearance** to change it.",
        "**Note:** run `cargo test` and *then* ~~not~~ this.",
        "Mix **bold _and em_** end, an __under__ and `` a`b `` here.",
        "# Heading with **bold**\n\nSee https://example.com/a_b_c and 2 * 3 = 6, snake_case_name.",
        "- item **one**\n- item `two`\n\n> quoted *em*",
        "| a | **b** |\n|---|---|\n| `c` | *d* |",
        "See [the **docs**](https://example.com/a_b \"t\") and ![a chart](x.png), then *[more](y)*.",
        "- [ ] todo\n- [x] done",
    ] {
        // An image becomes its own block when its URL arrives; compare the characters,
        // not the whitespace around that block.
        let visible = |s: String| if doc.contains("![") { s.split_whitespace().collect::<String>() } else { s };
        let whole = visible(shown(&parse(doc)));
        for src in prefixes(doc) {
            let text = visible(shown(&stream(src)));
            assert!(whole.starts_with(&text), "{src:?} shows {text:?}, not the start of {whole:?}");
        }
    }
}

#[test]
fn an_open_span_draws_as_it_will_end() {
    assert_eq!(styled(&stream("…and **Settings ›"), Style::Strong), ["Settings ›"]);
    assert_eq!(styled(&stream("…and **Settings › Appearance*"), Style::Strong), ["Settings › Appearance"], "a closer half typed");
    assert_eq!(styled(&stream("an _important"), Style::Em), ["important"]);
    assert_eq!(styled(&stream("was ~~old"), Style::Strike), ["old"]);
    assert_eq!(styled(&stream("**bold _and em"), Style::Em), ["and em"]);
    assert_eq!(styled(&stream("**bold _and em"), Style::Strong), ["bold and em"]);
    let blocks = stream("Run `cargo te");
    assert_eq!(styled(&blocks, Style::Code), ["cargo te"]);
    assert_eq!(shown(&blocks), format!("Run {}cargo te", super::super::parser::OPEN), "no padding after a span still arriving");
    let Block::Table(t) = &stream("| a | b |\n|---|---|\n| c | **d")[0] else { panic!() };
    assert_eq!(t.rows[0][1].spans.iter().map(|s| s.2).collect::<Vec<_>>(), [Style::Strong], "in a cell still arriving");
}

#[test]
fn a_link_still_arriving_draws_as_a_link() {
    for src in ["see [the do", "see [the docs]", "see [the docs](", "see [the docs](https://ex", "see [the docs](https://example.com \"Ti"] {
        let blocks = stream(src);
        assert_eq!(shown(&blocks), if src.ends_with("do") { "see the do" } else { "see the docs" }, "{src:?}");
        assert_eq!(styled(&blocks, Style::Link), [if src.ends_with("do") { "the do" } else { "the docs" }], "{src:?}");
    }
    assert_eq!(styled(&stream("[**bold"), Style::Strong), ["bold"], "an open span inside its text");
    assert_eq!(shown(&stream("see ![a ch")), "see a ch", "an image shows its alt text");
    // A `[` that isn't a link's shows as written once that's known, and a word's own never hides.
    assert_eq!(shown(&stream("cite [1] here")), "cite [1] here");
    assert_eq!(shown(&stream("xs[0")), "xs[0");
}

#[test]
fn markers_at_the_very_end_wait_for_the_next_character() {
    assert_eq!(shown(&stream("…and **")), "…and");
    assert_eq!(shown(&stream("…and *")), "…and");
    assert_eq!(shown(&stream("use `")), "use");
    assert_eq!(shown(&stream("**`")), "");
    assert_eq!(shown(&stream("a **b** _")), "a b");
    // Those that can't open stay: a word's own `_` or `*`, and `*` between spaces.
    assert_eq!(shown(&stream("snake_")), "snake_");
    assert_eq!(shown(&stream("2*")), "2*");
    assert_eq!(shown(&stream("2 * ")), "2 *");
    assert_eq!(shown(&stream("2 * 3")), "2 * 3");
    assert_eq!(shown(&stream("takes ~5 min")), "takes ~5 min", "one `~` isn't a strike");
}

#[test]
fn single_tildes_stay_literal_and_double_tildes_strike() {
    let cases: [(&str, &str, &[&str], &[&str]); 5] = [
        (
            "Items 1~5 are fine. Check **real footage 1~2 clips** before release.",
            "Items 1~5 are fine. Check real footage 1~2 clips before release.",
            &["real footage 1~2 clips"],
            &[],
        ),
        ("~one~", "~one~", &[], &[]),
        ("~~two~~", "two", &[], &["two"]),
        ("a ~~~three~~~ b", "a ~~~three~~~ b", &[], &[]),
        ("**real ~~1~2~~ clips**", "real 1~2 clips", &["real 1~2 clips"], &["1~2"]),
    ];
    for (src, want_text, want_strong, want_strike) in cases {
        for blocks in [parse(src), stream(src)] {
            assert_eq!(shown(&blocks), want_text, "{src:?}");
            assert_eq!(styled(&blocks, Style::Strong), want_strong, "{src:?}");
            assert_eq!(styled(&blocks, Style::Strike), want_strike, "{src:?}");
        }
    }

    let partial = stream("Items 1~5 are fine. Check **real footage 1~2");
    assert_eq!(shown(&partial), "Items 1~5 are fine. Check real footage 1~2");
    assert_eq!(styled(&partial, Style::Strong), ["real footage 1~2"]);
    assert!(styled(&partial, Style::Strike).is_empty());
}

#[test]
fn a_lone_star_becomes_a_bullet_without_showing() {
    assert_eq!(shown(&stream("Steps:\n\n*")), "Steps:");
    assert!(matches!(&stream("Steps:\n\n* one")[1], Block::List { .. }));
    assert_eq!(styled(&stream("* one"), Style::Em), Vec::<String>::new());
}

#[test]
fn a_finished_paragraph_keeps_its_markers() {
    for src in ["a **b\n\nc", "a **b\n\n", "| x | **y |\n|---|---|\n| z |", "```\na **b\n", "# a **b\n"] {
        assert_eq!(stream(src), parse(src), "{src:?}");
    }
}

#[test]
fn a_header_line_waits_until_it_is_a_table() {
    for src in ["| File", "| File |", "| File |\n", "| File |\n|", "Intro\n\n| File", "Intro\n| File | Change |"] {
        let blocks = stream(src);
        assert!(blocks.iter().all(|b| !shown(std::slice::from_ref(b)).contains("File")), "{src:?} draws {blocks:?}");
    }
    assert!(matches!(&stream("| File | Change")[0], Block::Table(t) if t.head.len() == 2), "two cells draw as the header");
    assert!(matches!(&stream("| File |\n|---|\n")[0], Block::Table(_)), "a one-column table once its delimiter row ends");
    assert!(matches!(&stream("| a | *")[0], Block::Table(t) if t.head.len() == 2), "a marker left out doesn't undo the header");
    assert_eq!(shown(&stream("| a | *")), "a\n", "and its cell waits, empty");
    // Shown as a paragraph once it's known not to be a table.
    assert!(matches!(&stream("| File\nis a word")[0], Block::Para(_)));
    assert!(matches!(&stream("| File\n| Change")[0], Block::Para(_)));
    assert!(matches!(&stream("| File\n\n")[0], Block::Para(_)));
    assert!(matches!(&stream("| File |\n| Change |\n")[0], Block::Para(i) if i.text.contains("Change")));
    // A row of a table, or a line of code, isn't held.
    assert!(matches!(&stream("| a | b |\n|---|---|\n| c")[0], Block::Table(t) if t.rows.len() == 1));
    assert!(matches!(&stream("```\n| File")[0], Block::Code(c) if c == "| File"));
}

#[test]
fn a_streamed_table_comes_in_as_a_table() {
    let doc = "| File | Change |\n|---|---|\n| a.rs | x |";
    for src in prefixes(doc) {
        let blocks = stream(src);
        assert!(blocks.iter().all(|b| matches!(b, Block::Table(_))), "{src:?} draws {blocks:?}");
    }
}

/// A stream's string parses the same grown from its last block as whole.
#[test]
fn a_stream_grows_its_parse_like_a_whole_one() {
    let doc = "Intro with **bold\nacross lines** and `code`.\n\n| File | Change |\n|---|---|\n| a.rs | **x** |\n\n- an _item\n- more\n\nlast *words";
    for src in prefixes(doc) {
        let (blocks, sources, tasks, starts, maps) = stream_cached(src);
        let (want, want_sources, want_tasks, _, want_starts, want_maps) = parse_streaming(src, true);
        assert_eq!(*blocks, want, "blocks of {src:?}");
        assert_eq!((&sources[..], &tasks[..], &starts[..], &maps[..]), (&want_sources[..], &want_tasks[..], &want_starts[..], &want_maps[..]), "{src:?}");
    }
}

/// `probe_doc_tail` and single-pass `parse_streaming_with_refs` must match the legacy two-pass
/// `parse_doc_tail`-first streaming parse bit-for-bit across all inline markers, tables, ref
/// defs, bidi code spans, code fences, and HTML dialects.
#[test]
fn probe_doc_tail_and_single_pass_streaming_match_reference_parse() {
    use super::super::parser::{PARSED_BYTES, Tail, parse_doc_tail, parse_doc_with_refs, probe_doc_tail};

    fn reference_streaming(src: &str, dialect: Dialect) -> (super::super::parser::ParsedDoc, bool, Option<usize>) {
        let (raw, tail, raw_has_ref_def) = parse_doc_tail(src, dialect);
        let raw_cols = columns(&raw);
        let end = held_table(src, tail, raw_cols > 0).unwrap_or(src.len());
        let (patch, patch_start) = match tail {
            Tail::Inline(start, scope) if start < end => {
                let p = close_tail(&src[start..end], start, scope);
                let at = p.is_some().then_some(start);
                (p, at)
            }
            _ => (None, None),
        };
        let Some(Patch { cut, closers, markers, code }) = patch else {
            return if end == src.len() {
                (raw, raw_has_ref_def, None)
            } else {
                let (doc, has_ref, _) = parse_doc_with_refs(&src[..end], dialect);
                (doc, raw_has_ref_def || has_ref, None)
            };
        };
        if !closers.is_empty() {
            let kept = src[..cut].trim_end();
            let view = [kept, closers.as_str()].concat();
            let (mut doc, has_ref, _) = parse_doc_with_refs(&view, dialect);
            let added = kept.len()..view.len();
            if !markers.iter().chain([&added]).any(|r| doc.5.iter().any(|m| shows(m, r))) {
                if code {
                    drop_closing_pad(&mut doc);
                }
                return (doc, raw_has_ref_def || has_ref, patch_start);
            }
        }
        let (doc, has_ref, _) = parse_doc_with_refs(&src[..cut], dialect);
        if columns(&doc) >= raw_cols {
            return (doc, raw_has_ref_def || has_ref, patch_start);
        }
        let with_pipe = [&src[..cut], "|"].concat();
        let (doc, pipe_has_ref, _) = parse_doc_with_refs(&with_pipe, dialect);
        if columns(&doc) >= raw_cols {
            (doc, raw_has_ref_def || pipe_has_ref, patch_start)
        } else {
            (raw, raw_has_ref_def, patch_start)
        }
    }

    let docs = [
        "Plain prose without any special markers at all.",
        "Open **bold**, _italic_, ~~strike~~, `inline code`, and `` a`b ``.",
        "Link [the **docs**](https://example.com/a_b \"Title\") and ![alt](img.png).",
        "[ref]: https://example.com\n\nSee [ref] and **open bold",
        "| Col A | Col B |\n|---|---|\n| `code` | **bold** |",
        "| a | *\n",
        "| File | Change",
        "| a \\| b | **c",
        "مرحبا `abc` و **نص عربي** و `مرحبا` هنا",
        "```rust\nlet x = a * b;\n// | not a table\n```",
        "<div>html</div>\n\nTrailing **open",
        "- item one\n- [x] done\n- item **two",
        "> quote with [partial link](https://ex",
    ];

    for dialect in [Dialect::default(), Dialect { html_as_text: true, ..Dialect::default() }] {
        for doc in docs {
            for src in prefixes(doc) {
                let (raw, raw_tail, raw_ref) = parse_doc_tail(src, dialect);
                let (p_tail, p_ref, p_cols, p_doc) = probe_doc_tail(src, dialect);
                assert_eq!((p_tail, p_ref, p_cols), (raw_tail, raw_ref, columns(&raw)), "probe_doc_tail mismatch for {src:?}");
                if let Some(doc) = p_doc {
                    assert_eq!(doc, raw, "probe_doc_tail fallback doc mismatch for {src:?}");
                }
                let got = parse_streaming_with_refs(src, dialect);
                let want = reference_streaming(src, dialect);
                assert_eq!(got, want, "single-pass streaming mismatch for {src:?} ({dialect:?})");
            }
        }
    }

    // Deep-nesting fallback (>250 quotes) returns `Some(doc)` from `probe_doc_tail` and reuses it
    // directly on unpatched input without building a second AST.
    let deep_plain = format!("{}deep *closed* text", "> ".repeat(260));
    let b0 = PARSED_BYTES.with(Cell::get);
    let deep_got = parse_streaming_with_refs(&deep_plain, Dialect::default());
    let deep_delta = PARSED_BYTES.with(Cell::get) - b0;
    assert_eq!(deep_delta, deep_plain.len(), "fallback_probe_doc_tail doc must be reused without reparsing");
    assert_eq!(deep_got, reference_streaming(&deep_plain, Dialect::default()));

    // Patched streaming input parses the AST once (view only), not twice (raw + view).
    let sample = "Hello **world";
    let b0 = PARSED_BYTES.with(Cell::get);
    let _ = parse_streaming_with_refs(sample, Dialect::default());
    let delta = PARSED_BYTES.with(Cell::get) - b0;
    assert_eq!(delta, "Hello **world**".len(), "patched streaming must build ParsedDoc AST once");

    // Thread-local scratch stays capped at STREAM_SCRATCH_CAP even after a >64 KiB streaming view.
    let huge = format!("{} **open", "a".repeat(STREAM_SCRATCH_CAP + 1024));
    let (doc, _, patch_start) = parse_streaming_with_refs(&huge, Dialect::default());
    assert!(patch_start.is_some());
    assert!(!doc.0.is_empty());
    STREAM_SCRATCH.with(|cell| {
        assert!(cell.borrow().as_ref().map_or(0, |s| s.view.capacity()) <= STREAM_SCRATCH_CAP);
    });
}

#[test]
fn unclosed_top_level_fence_fast_path_matches_probe() {
    use super::super::cache::is_unclosed_top_level_fence;
    use super::super::parser::{Tail, parse_doc_tail};

    assert!(is_unclosed_top_level_fence("```"));
    assert!(is_unclosed_top_level_fence("```rs"));
    assert!(is_unclosed_top_level_fence("```rs\n| not a table\n**open"));
    assert!(is_unclosed_top_level_fence("~~~py~info\n``\n```"));
    assert!(is_unclosed_top_level_fence("````md\n```\nstill open"));
    assert!(!is_unclosed_top_level_fence(""));
    assert!(!is_unclosed_top_level_fence("``"));
    assert!(!is_unclosed_top_level_fence(" ```rs\nindented"));
    assert!(!is_unclosed_top_level_fence("```a`b\nnot a fence"));
    assert!(!is_unclosed_top_level_fence("```rs\r\ncrlf"));
    assert!(!is_unclosed_top_level_fence("```rs\nok\r\n"));
    assert!(!is_unclosed_top_level_fence("```rs\nok\n```"));
    assert!(!is_unclosed_top_level_fence("```rs\nok\n```\n**open"));
    assert!(!is_unclosed_top_level_fence("```rs\nok\n    ```"));
    assert!(!is_unclosed_top_level_fence("```rs\nok\n> ```"));
    assert!(!is_unclosed_top_level_fence("```rs\nok\n\x0b```"));

    let docs = [
        "```rs\nlet x = a * b;\n| a | b\n$$\n",
        "~~~ts~x\nconst s = `hi`;\n~~~\n\n**open",
        "````md\n```rs\nfn f() {}\n```\n````\n",
        "```a`b\n**open",
        "```rs\nlet z = \"a\0b\";\n| pipe",
        "```rs\r\nlet x = 1;\r\n```\r\n**open",
        "```rs\n    ```\nmore\n```\n",
        " ```rs\nindented\n```\n",
    ];
    for dialect in [Dialect::default(), Dialect { html_as_text: true, ..Dialect::default() }] {
        for doc in docs {
            for src in prefixes(doc) {
                if is_unclosed_top_level_fence(src) {
                    let (raw, tail, raw_ref) = parse_doc_tail(src, dialect);
                    assert_eq!(tail, Tail::Code, "fast path must only fire for Tail::Code: {src:?}");
                    assert_eq!(held_table(src, tail, columns(&raw) > 0), None);
                    let got = parse_streaming_with_refs(src, dialect);
                    assert_eq!(got, (raw, raw_ref, None), "fast path mismatch for {src:?}");
                } else {
                    let got = parse_streaming_with_refs(src, dialect);
                    let (raw, tail, raw_ref) = parse_doc_tail(src, dialect);
                    if tail == Tail::Code && held_table(src, tail, columns(&raw) > 0).is_none() {
                        assert_eq!(got, (raw, raw_ref, None));
                    }
                }
            }
        }
    }
}
