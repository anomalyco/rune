use std::cell::Cell;
use std::rc::Rc;

use rune::{Env, Key, KeyEvent, Mods, Runtime, col};

use super::super::deep_tail::deep_tail_may_have_ref_def;
use super::{REF_DEF_SCAN_BYTES, ScanState, contains_ref_def, scan_from, scan_from_detail};
use crate::Kit;
use crate::markdown::cache::{
    CACHE, HASHED_SRC_BYTES, PARSES, REPARSED_BLOCKS, STREAMS, doc_cached, stream_cached_with_meta,
    stream_cached_with_transform,
};
use crate::markdown::parser::parse_doc_with;
use crate::markdown::stream::parse_streaming_with;
use crate::markdown::{Block, Case, Dialect, InputEdit, InputTransform, Markdown, find_with};

fn scan_byte_by_byte(bytes: &[u8]) -> (ScanState, bool) {
    let mut state = ScanState::default();
    let mut found = false;
    for chunk in bytes.chunks(1) {
        let (next, completed, _) = scan_from_detail(state, chunk);
        state = next;
        if completed {
            found = true;
        }
    }
    let (_, _, eof_hit) = scan_from_detail(state, b"");
    (state, found || eof_hit)
}

fn first_para_links(blocks: &[Block]) -> Vec<&str> {
    match blocks.first() {
        Some(Block::Para(inl)) => inl.links.iter().map(|l| l.2.as_str()).collect(),
        other => panic!("expected first block to be Para, got {other:?}"),
    }
}

fn assert_stream_matches_whole(src: &str, streaming: bool) {
    let dialect = Dialect::default();
    for end in (1..=src.len()).filter(|&i| src.is_char_boundary(i)) {
        let prefix = &src[..end];
        let (got, want) = if streaming {
            (stream_cached_with_meta(prefix, dialect).0, parse_streaming_with(prefix, dialect))
        } else {
            (doc_cached(prefix), parse_doc_with(prefix, dialect))
        };
        assert_eq!(*got.0, want.0, "blocks mismatch (streaming={streaming}) at {prefix:?}");
        assert_eq!(&*got.1, &want.1[..], "sources mismatch (streaming={streaming}) at {prefix:?}");
        assert_eq!(&*got.2, &want.2[..], "tasks mismatch (streaming={streaming}) at {prefix:?}");
        assert_eq!(&*got.3, &want.4[..], "starts mismatch (streaming={streaming}) at {prefix:?}");
        assert_eq!(&*got.4, &want.5[..], "maps mismatch (streaming={streaming}) at {prefix:?}");
        let cuts = if streaming {
            STREAMS.with_borrow(|c| c.peek(prefix, dialect).expect("stream entry").cuts.clone())
        } else {
            CACHE.with_borrow(|c| c.peek(prefix, dialect).expect("cache entry").cuts.clone())
        };
        assert_eq!(&*cuts, &want.3[..], "cuts mismatch (streaming={streaming}) at {prefix:?}");
    }
}

#[test]
fn scanner_rejects_fences_indented_inline_code_prose_and_invalid_defs() {
    let non_defs = [
        // Fenced backtick and tilde code blocks with `]:` and column-0 ref-like lines.
        "```rust\nmatch x { [a]: 1, [b, c]: 2 }\n[foo]: https://example.com\n```\n",
        "```ts\nconst m = { [key]: value };\n[key]: value\n```\n",
        "```python\nd[k]: int = 1\n[x]: /y\n```\n",
        "~~~yaml\n[ERROR]: something\n[foo]: https://example.com\n~~~\n",
        "   ```json\n{\"a\": [1], \"b\": \"[c]: d\"}\n   ```\n",
        // Longer outer fence containing shorter inner fences.
        "````md\n```\n[foo]: https://example.com\n```\n````\n",
        // Tilde fence containing backtick fence and backtick in info string.
        "~~~md`info\n```\n[foo]: https://example.com\n~~~\n",
        // Closing fence invalidated by trailing text or 4-space indentation.
        "```\n[a]: /url\n``` not-a-closer\n[b]: /url\n```\n",
        "```\n[a]: /url\n    ```\n[b]: /url\n```\n",
        // Fences inside blockquotes and lists.
        "> ```ts\n> [foo]: https://example.com\n> ```\n",
        "> > ~~~\n> > [foo]: https://example.com\n> > ~~~\n",
        "- ```rust\n  [foo]: https://example.com\n  ```\n",
        // Mid-line prose and bracket expressions.
        "see array[i]: value\n",
        "foo[bar]: baz\n",
        "match x { [a]: 1 }\n",
        "{\"a\": [1]}\n",
        "[a] [b]: https://example.com\n",
        "-[foo]: https://example.com\n",
        "1.[foo]: https://example.com\n",
        // Inline backtick code spans (single-line and multi-line).
        "`[foo]: https://example.com`\n",
        "``[foo]: https://example.com``\n",
        "```[foo]: https://example.com```\n",
        "Look at `multi-line\n[foo]: https://example.com`\n",
        "Look at ``code `still` open\n[foo]: https://example.com``\n",
        // 4-space and tab indented code blocks.
        "    [foo]: https://example.com\n",
        "\t[foo]: https://example.com\n",
        "  \t[foo]: https://example.com\n",
        ">     [foo]: https://example.com\n",
        "   >\t\t[foo]: https://example.com\n",
        "-     [foo]: https://example.com\n",
        "- item\n\n      [foo]: https://example.com\n",
        "100. item\n\n    [foo]: https://example.com\n",
        // Invalid labels, missing destinations, and non-definition log lines.
        "[]: https://example.com\n",
        "[   ]: https://example.com\n",
        "[   \n   ]: https://example.com\n",
        "[a[b]: https://example.com\n",
        "[foo\\]: https://example.com\n",
        "[foo\n\nbar]: https://example.com\n",
        "[ERROR]: failed to connect to server\n",
        "[INFO]: listening on port 8080\n",
        "[foo]:\n",
        "[foo]:   ",
        "[foo]:\n\nhttps://example.com\n",
        "[foo]:\r\n\r\nhttps://example.com\r\n",
        "[foo]: <unclosed",
        "[foo]: <unclosed\n",
        "[foo]: <a<b\n",
        "[foo]: <url>extra\n",
        // Label or inline code interrupted by a fenced code block or setext underline.
        "[foo\n```rust\nbar]: https://example.com\n```\n",
        "[unclosed\n===\nbar]: https://example.com\n",
        "Look at `x\n```rust\n[foo]: https://example.com\n```\n",
        "Look at `x\n~~~\n[foo]: https://example.com\n~~~\n",
        // Blockquote exit resets list indent; 4+ spaces past list inside quote stays indented code.
        "> - item\n\n    [code]: https://example.com\n",
        "> - item\n>\n>       [code]: https://example.com\n",
        // Multi-line inline code inside matching blockquote still masks `]:`.
        "> Look at `multi-line\n> [foo]: https://example.com`\n",
    ];
    for case in non_defs {
        assert!(!contains_ref_def(case.as_bytes()), "unexpected false positive on {case:?}");
        let (bulk_state, bulk_hit) = scan_from(ScanState::default(), case.as_bytes());
        let (split_state, split_hit) = scan_byte_by_byte(case.as_bytes());
        assert_eq!(split_state, bulk_state, "byte-split state diverged on {case:?}");
        assert_eq!(split_hit, bulk_hit, "byte-split hit diverged on {case:?}");
    }

    // CommonMark §4.7 caps link labels at 999 characters.
    let too_long = format!("[{}]: https://example.com\n", "a".repeat(1000));
    assert!(!contains_ref_def(too_long.as_bytes()), "1000-char label must be rejected");
}

#[test]
fn scanner_accepts_valid_commonmark_ref_defs_and_split_crlf() {
    let valid_defs = [
        "[foo]: https://example.com",
        "[foo]: https://example.com\n",
        " [foo]: /url",
        "  [foo]: /url",
        "   [foo]: /url\n",
        "> [foo]: /url\n",
        ">[foo]: /url\n",
        "   >   [foo]: /url\n",
        "> > [foo]: /url\n",
        ">\t[foo]: /url\n",
        "  >\t[foo]: /url\n",
        "- [foo]: /url\n",
        "* [foo]: /url\n",
        "+ [foo]: /url\n",
        "-    [foo]: /url\n",
        "1. [foo]: /url\n",
        "1) [foo]: /url\n",
        "100. item\n\n     [foo]: /url\n",
        "- item\n\n    [foo]: /url\n",
        "[foo\nbar]: /url\n",
        "[foo\n    bar]: /url\n",
        "> [foo\n> bar]: /url\n",
        "[foo\n`bar`]: /url\n",
        "[foo]:\n/url\n",
        "[foo]:\n/url",
        "> [foo]:\n> /url\n",
        "[foo]:\r\n/url\r\n",
        "[foo]: <>",
        "[foo]: <a b>\n",
        "[foo]: <a\\>b>\n",
        "[foo]: /url \"title\"\n",
        "[foo]: /url 'title'\n",
        "[foo]: /url (title)\n",
        "[foo\\]]: /url\n",
        "[foo\\\\]: /url\n",
        "[foo\\[b]: /url\n",
        "[\\\n]: /url\n",
        "[`foo`]: /url\n",
        "```rust\nlet x = 1;\n```\n[foo]: /url\n",
        "~~~\n[a]: /ignored\n~~~\n\n[foo]: /url\n",
        "> ```rust\n> code\n[foo]: /url\n",
        "> ```rust\n> code\n\n[foo]: /url\n",
        "- ```rust\n  code\n[foo]: /url\n",
        "```a`b\n[foo]: /url\n",
        "# Heading `unclosed\n[foo]: /url\n",
        "Look at `unclosed\n\n[foo]: /url\n",
        "[unclosed\n===\n[real]: /url\n",
        "[unclosed\n# Heading\n[real]: /url\n",
        "[a\n2. b]: /url\n",
        "[a\\\n]: /url\n",
        "[a\\]\n]: /url\n",
        "- outer\n  - inner\n\n    [ref]: /url\n",
        "> - item\n>\n>   [ref]: /url\n",
        "> - > ```\n>\n>   [real]: /url\n",
        // Fence parity & invalid backtick fence info strings.
        "Look at ```unclosed\n```rust\nlet x = 1;\n```\n[foo]: /url\n",
        "```a```\n> [foo]: /url\n",
        // List indent across blockquotes, nested list dedent, and 2-4 space marker indent.
        "> > - ```\n> >   code\n> > [ref]: /url\n",
        "> - item\n>\n>     [ref]: /url\n",
        "100. a\n     - b\n\n     [ref]: /url\n",
        "- a\n  - b\n    - c\n\n    [ref]: /url\n",
        "-    item\n\n      [ref]: /url\n",
        // Block interruptions in InlineCodeNewline, LabelNewline, LabelLineFence, and AfterColon.
        "Look at `unclosed\n> [real]: /url\n",
        "Look at `unclosed\n- [real]: /url\n",
        "Look at `unclosed\n1. [real]: /url\n",
        "Look at `unclosed\n# Heading\n[real]: /url\n",
        "Look at `unclosed\n***\n[real]: /url\n",
        "Look at `unclosed\n===\n[real]: /url\n",
        "[not a label\n> [real]: /url\n",
        "[not a label\n- [real]: /url\n",
        "[not a label\n1. [real]: /url\n",
        "[not a label\n***\n[real]: /url\n",
        "[not a label\n___\n[real]: /url\n",
        "[foo]:\n> [bar]: /url\n",
        "[foo\n```a`b]: /url\n",
    ];
    for case in valid_defs {
        assert!(contains_ref_def(case.as_bytes()), "missed valid ref def on {case:?}");
        let (bulk_state, bulk_hit) = scan_from(ScanState::default(), case.as_bytes());
        let (split_state, split_hit) = scan_byte_by_byte(case.as_bytes());
        assert_eq!(split_state, bulk_state, "byte-split state diverged on {case:?}");
        assert_eq!(split_hit, bulk_hit, "byte-split hit diverged on {case:?}");
    }

    // 999-character label is the maximum allowed by CommonMark §4.7.
    let max_ok = format!("[{}]: /url\n", "a".repeat(999));
    assert!(contains_ref_def(max_ok.as_bytes()), "999-char label must be accepted");

    // Split CRLF directly between `\r` and `\n` in `[foo]:\r\n/url`.
    let (s1, hit1) = scan_from(ScanState::default(), b"[foo]:\r");
    assert!(!hit1);
    let (_, hit2) = scan_from(s1, b"\n/url");
    assert!(hit2, "split CRLF between `:` and destination must match");
}

#[test]
fn streaming_fenced_code_with_bracket_colon_stays_incremental() {
    let dialect = Dialect::default();
    let mut full = String::from(concat!(
        "Intro paragraph before code.\n\n",
        "```rust\n",
        "fn classify(xs: &[u8]) -> usize {\n",
        "    match xs {\n",
        "        [a]: _ => *a as usize,\n",
        "[col0]: /not-a-ref-def,\n",
        "    }\n",
        "}\n",
        "```\n\n",
        "```ts\n",
        "const map = { [key]: value, [other]: 42 };\n",
        "```\n\n",
        "~~~python\n",
        "table[idx]: str = 'ok'\n",
        "[py]: https://example.com\n",
        "~~~\n\n",
    ));
    for i in 0..60 {
        full.push_str(&format!("Paragraph {i:02} describing `array[i]: value` and **bold** text.\n\n"));
    }

    let before_parses = PARSES.with(Cell::get);
    let before_scan = REF_DEF_SCAN_BYTES.with(Cell::get);
    let before_hash = HASHED_SRC_BYTES.with(Cell::get);

    let mut settled_b0 = None;
    let mut end = 0usize;
    let step = 41usize;
    while end < full.len() {
        end = (end + step).min(full.len());
        while !full.is_char_boundary(end) {
            end += 1;
        }
        let (_, meta) = stream_cached_with_meta(&full[..end], dialect);
        if meta.len() >= 5 {
            match &settled_b0 {
                None => settled_b0 = Some(meta[0].clone()),
                Some(prev) => assert!(Rc::ptr_eq(prev, &meta[0]), "settled block 0 must keep Rc identity at end={end}"),
            }
        }
    }

    let after_parses = PARSES.with(Cell::get);
    let whole = after_parses.0 - before_parses.0;
    let tail = after_parses.1 - before_parses.1;
    let scanned = REF_DEF_SCAN_BYTES.with(Cell::get) - before_scan;
    let hashed = HASHED_SRC_BYTES.with(Cell::get) - before_hash;

    assert!(whole <= 3, "fenced `]:` must not stall incremental streaming (whole={whole}, tail={tail})");
    assert!(tail > 80, "expected steady incremental tail extensions (whole={whole}, tail={tail})");
    assert!(
        scanned <= full.len() * 3,
        "ref-def scanner must be O(N) total across ticks, scanned={scanned}, len={}",
        full.len()
    );
    assert!(
        hashed <= full.len() * 3,
        "incremental cache key hasher must be O(N) total across ticks, hashed={hashed}, len={}",
        full.len()
    );

    STREAMS.with_borrow(|c| {
        let entry = c.peek(&full, dialect).expect("final stream entry cached");
        assert!(!entry.has_ref_def, "fenced/inline `]:` must not latch has_ref_def");
    });

    // Exact redraw must hit the cache (proving incremental DefaultHasher matches fresh hash).
    let redraw_before = PARSES.with(Cell::get);
    let (doc, _) = stream_cached_with_meta(&full, dialect);
    assert_eq!(PARSES.with(Cell::get), redraw_before, "exact redraw must hit STREAMS cache");
    assert_eq!(*doc.0, parse_streaming_with(&full, dialect).0);
}

#[test]
fn prose_inline_code_indented_code_and_log_lines_stay_incremental() {
    let dialect = Dialect::default();
    let mut full = String::from(concat!(
        "Lead paragraph.\n\nSecond intro.\n\n",
        "Mid-line prose: see array[i]: value and foo[bar]: baz and {\"a\": [1]}.\n\n",
        "Inline code: `[foo]: https://example.com` and ``[bar]: /url``.\n\n",
        "    [indented]: https://example.com\n\n",
        "[ERROR]: failed to connect to server\n\n",
    ));
    for i in 0..30 {
        full.push_str(&format!("Follow-up {i:02} with match x {{ [a]: 1 }}.\n\n"));
    }

    let before = PARSES.with(Cell::get);
    let mut pos = 0usize;
    let chunks = [
        "Lead paragraph.\n\nSecond intro.\n\n",
        "Mid-line prose: see array[i]: value and foo[bar]: baz and {\"a\": [1]}.\n\n",
        "Inline code: `[foo]: https://example.com` and ``[bar]: /url``.\n\n",
        "    [indented]: https://example.com\n\n",
        "[ERROR]: failed to connect to server\n\n",
    ];
    for ch in chunks {
        pos += ch.len();
        stream_cached_with_meta(&full[..pos], dialect);
    }
    while pos < full.len() {
        pos = (pos + 45).min(full.len());
        stream_cached_with_meta(&full[..pos], dialect);
    }
    let after = PARSES.with(Cell::get);
    assert_eq!(after.0 - before.0, 1, "only initial chunk should full-parse");
    assert!(after.1 - before.1 > 20, "all subsequent chunks should extend incrementally");

    // A log line that briefly looks like `[ERROR]: failed` latches, then un-latches on ` to connect`.
    let p1 = "See [ERROR].\n\nMiddle.\n\n";
    let p2 = "See [ERROR].\n\nMiddle.\n\n[ERROR]: failed";
    let p3 = "See [ERROR].\n\nMiddle.\n\n[ERROR]: failed to connect\n\n";
    let p4 = "See [ERROR].\n\nMiddle.\n\n[ERROR]: failed to connect\n\nNext paragraph.\n\n";
    stream_cached_with_meta(p1, dialect);
    let (d2, _) = stream_cached_with_meta(p2, dialect);
    assert_eq!(first_para_links(&d2.0), vec!["failed"]);
    STREAMS.with_borrow(|c| assert!(c.peek(p2, dialect).unwrap().has_ref_def));

    let (d3, _) = stream_cached_with_meta(p3, dialect);
    assert!(first_para_links(&d3.0).is_empty(), "invalidated log line must drop resolved link");
    STREAMS.with_borrow(|c| assert!(!c.peek(p3, dialect).unwrap().has_ref_def));

    let b = PARSES.with(Cell::get);
    stream_cached_with_meta(p4, dialect);
    let a = PARSES.with(Cell::get);
    assert_eq!((a.0 - b.0, a.1 - b.1), (0, 1), "streaming resumes incrementally after un-latch");
}

#[test]
fn real_ref_defs_and_split_appends_trigger_full_reparse_and_resolve_links() {
    let dialect = Dialect::default();
    let cases = [
        ("Visit [foo].\n\nMiddle.\n\n", "[foo]: https://example.com\n", "https://example.com"),
        ("Visit [foo].\n\nMiddle.\n\n", "   [foo]: /indented3\n", "/indented3"),
        ("Visit [foo].\n\nMiddle.\n\n", "> [foo]: /quoted\n", "/quoted"),
        ("Visit [foo bar].\n\nMiddle.\n\n", "[foo\nbar]: /multiline\n", "/multiline"),
        ("Visit [foo\\]].\n\nMiddle.\n\n", "[foo\\]]: /escaped\n", "/escaped"),
        ("Visit [foo].\n\n100. item\n\n", "     [foo]: /ordered-list\n", "/ordered-list"),
        ("Visit [foo].\n\n```rust\nlet x = 1;\n", "```\n\n[foo]: /after-fence\n", "/after-fence"),
        ("Visit [foo].\n\n> ```rust\n> let x = 1;\n", "[foo]: /after-quote-fence\n", "/after-quote-fence"),
        ("Visit [foo].\n\nMiddle.\n\n", "[foo]: /stripped-star *", "/stripped-star"),
        ("Visit [h].\n\nMiddle.\n", "\n<div>\n```\n</div>\n\n[h]: https://html.example\n", "https://html.example"),
    ];
    for (prefix, suffix, want_url) in cases {
        let (d0, _) = stream_cached_with_meta(prefix, dialect);
        assert!(first_para_links(&d0.0).is_empty(), "link unresolved before suffix for {want_url}");

        let full = format!("{prefix}{suffix}");
        let before = PARSES.with(Cell::get);
        let (d1, _) = stream_cached_with_meta(&full, dialect);
        let after = PARSES.with(Cell::get);
        assert_eq!(after.0 - before.0, 1, "expected full reparse for {want_url}");
        assert_eq!(after.1 - before.1, 0, "must not count discarded tail parse for {want_url}");
        assert_eq!(first_para_links(&d1.0), vec![want_url], "failed to resolve {want_url}");
        assert_eq!(*d1.0, parse_streaming_with(&full, dialect).0, "mismatch for {want_url}");
    }

    // Split token stream: `[foo]` + `:` + ` ` + `/url` stays incremental until `/url` arrives.
    let pieces = ["Link [tok].\n\nMiddle block.\n\n", "[tok]", ":", " ", "/split-url"];
    let mut acc = String::new();
    let mut last_before_url = (0, 0);
    for (idx, piece) in pieces.iter().enumerate() {
        acc.push_str(piece);
        if idx == pieces.len() - 1 {
            last_before_url = PARSES.with(Cell::get);
        }
        let (doc, _) = stream_cached_with_meta(&acc, dialect);
        if idx < pieces.len() - 1 {
            assert!(first_para_links(&doc.0).is_empty());
        } else {
            assert_eq!(first_para_links(&doc.0), vec!["/split-url"]);
        }
    }
    let end_parses = PARSES.with(Cell::get);
    assert_eq!(end_parses.0 - last_before_url.0, 1, "destination completion must full-reparse");
    assert_eq!(end_parses.1 - last_before_url.1, 0, "pre-screen skips wasted tail parse");

    // Split destination on next line (`[nl]:\r` + `\n/next`).
    let mut crlf = String::from("Link [nl].\n\nMiddle.\n\n");
    stream_cached_with_meta(&crlf, dialect);
    crlf.push_str("[nl]:\r");
    stream_cached_with_meta(&crlf, dialect);
    crlf.push_str("\n/next");
    let (doc, _) = stream_cached_with_meta(&crlf, dialect);
    assert_eq!(first_para_links(&doc.0), vec!["/next"]);
}

#[test]
fn byte_by_byte_equivalence_for_cached_and_streaming_parses() {
    let docs = [
        "See [a].\n\n```ts\nconst x = { [a]: 1 };\n[a]: /fake\n```\n\n[a]: /real\n",
        "See [m n] and `[m n]: /fake`.\n\n> [m\n> n]: /quote-ml\n",
        "See [e].\n\n~~~rust\n[e]: /in-tilde\n~~~\n\n    [e]: /indented\n\n[e]: /after\n",
        "See [s].\n\npara line\n[s]: /cannot-interrupt\n\n# Heading `open\n[s]: /after-heading\n",
        "See [log].\n\nMid.\n\n[log]: temp then invalid\n\nTail `arr[0]: v`.\n",
        "See [q].\n\n> ```\n> [q]: /in-q\n[q]: /out-q\n",
        "See [star].\n\nMid.\n\n[star]: /url *\n",
    ];
    for doc in docs {
        assert_stream_matches_whole(doc, false);
        assert_stream_matches_whole(doc, true);
    }
}

#[test]
fn deep_tail_nested_list_skips_midline_bracket_colon_and_catches_real_ref_defs() {
    let dialect = Dialect::default();
    let mut base = String::from("Ref [deep].\n\n");
    for depth in 0..256 {
        for _ in 0..depth {
            base.push_str("  ");
        }
        base.push_str("- n\n");
    }
    let indent = "  ".repeat(256);
    for i in 0..70 {
        base.push_str(&format!("{indent}- item {i}\n"));
    }

    stream_cached_with_meta(&base, dialect);
    STREAMS.with_borrow(|c| {
        assert!(c.peek(&base, dialect).unwrap().eof_deep_tail.is_some(), "fixture must enter DeepTail");
    });

    // Mid-line `]:` and inline code stay on the DeepTail fast path (no full reparse).
    let mut grown = base.clone();
    let before = PARSES.with(Cell::get);
    let before_blocks = REPARSED_BLOCKS.with(Cell::get);
    for line in [
        format!("{indent}- see array[i]: value\n"),
        format!("{indent}- const m = {{ [key]: value }}\n"),
        format!("{indent}- `[deep]: https://fake.test`\n"),
    ] {
        grown.push_str(&line);
        let (doc, _) = stream_cached_with_meta(&grown, dialect);
        assert!(first_para_links(&doc.0).is_empty());
    }
    let after = PARSES.with(Cell::get);
    assert_eq!(after, before, "mid-line `]:` inside DeepTail must keep DeepTail fast path");
    assert_eq!(REPARSED_BLOCKS.with(Cell::get) - before_blocks, 3);

    // Direct helper rejects mid-line `]:` and accepts line-start & next-line destinations.
    let probe = format!("{indent}foo[bar]: baz\n");
    assert!(!deep_tail_may_have_ref_def(probe.as_bytes(), 0, 0));
    let next_line_probe = format!("{indent}[deep]:  \n{indent}https://deep.test\n");
    let nl = next_line_probe.find('\n').unwrap() + 1;
    assert!(deep_tail_may_have_ref_def(next_line_probe.as_bytes(), 0, nl));

    // 999-char multi-line CRLF label must not fail due to counting `\r`.
    let crlf_999 = format!("[{}\r\n{}]: https://deep.test\r\n", "a".repeat(499), "b".repeat(499));
    assert!(deep_tail_may_have_ref_def(crlf_999.as_bytes(), 0, 0));

    // 4+-space indented `>`-only continuation line inside a label is not a blank line.
    let indented_gt = "[a\n    >\n    b]: /url\n";
    assert!(deep_tail_may_have_ref_def(indented_gt.as_bytes(), 0, 0));

    // A real ref def split across `[deep]:\n` + URL inside DeepTail must resolve `[deep]`.
    let mut split_ref = base.clone();
    split_ref.push_str(&format!("{indent}- [deep]:\n"));
    stream_cached_with_meta(&split_ref, dialect);
    split_ref.push_str(&format!("{indent}  https://deep.test/split\n"));
    let (resolved_split, _) = stream_cached_with_meta(&split_ref, dialect);
    assert_eq!(first_para_links(&resolved_split.0), vec!["https://deep.test/split"]);

    // Same-line real ref def inside DeepTail also resolves `[deep]`.
    let mut same_line = base;
    same_line.push_str(&format!("{indent}- [deep]: https://deep.test/inline\n"));
    let (resolved_same, _) = stream_cached_with_meta(&same_line, dialect);
    assert_eq!(first_para_links(&resolved_same.0), vec!["https://deep.test/inline"]);
}

#[test]
fn input_transform_fenced_bracket_colon_stays_incremental_while_real_ref_def_reparses() {
    let dialect = Dialect::default();
    let code_t = InputTransform::new(|s| {
        s.match_indices("@@CODE@@")
            .map(|(at, m)| InputEdit::new(at..at + m.len(), "```ts\nconst x = { [k]: v };\n```"))
            .collect()
    })
    .key(901u64);

    let s1 = "Lead text.\n\nMiddle block.\n\n";
    let s2 = "Lead text.\n\nMiddle block.\n\n@@CODE@@\n\n";
    let s3 = "Lead text.\n\nMiddle block.\n\n@@CODE@@\n\nAfter code.\n\n";
    stream_cached_with_transform(s1, dialect, Some(&code_t));
    let before = PARSES.with(Cell::get);
    stream_cached_with_transform(s2, dialect, Some(&code_t));
    stream_cached_with_transform(s3, dialect, Some(&code_t));
    let after = PARSES.with(Cell::get);
    assert_eq!((after.0 - before.0, after.1 - before.1), (0, 2));
    STREAMS.with_borrow(|c| {
        assert!(!c.peek_with_transform(s3, dialect, &code_t).unwrap().has_ref_def);
    });

    // Transform that introduces a real reference definition still falls back cleanly.
    let ref_t = InputTransform::new(|s| {
        s.match_indices("@@REF@@")
            .map(|(at, m)| InputEdit::new(at..at + m.len(), "[tref]: https://example.com/t"))
            .collect()
    })
    .key(902u64);

    let r1 = "See [tref].\n\nMiddle.\n\n";
    let r2 = "See [tref].\n\nMiddle.\n\n@@REF@@\n";
    stream_cached_with_transform(r1, dialect, Some(&ref_t));
    let (rd2, _, _) = stream_cached_with_transform(r2, dialect, Some(&ref_t));
    assert_eq!(first_para_links(&rd2.0), vec!["https://example.com/t"]);
}

#[test]
fn long_open_fence_keeps_ref_def_scan_and_key_hash_linear() {
    let dialect = Dialect::default();
    let mut full = String::from("Intro one.\n\nIntro two.\n\n```ts\n");
    let mut breaks = vec![full.len()];
    for i in 0..120 {
        full.push_str(&format!("const row_{i:03} = {{ [key_{i:03}]: value_{i:03}, [k]: v }};\n"));
        breaks.push(full.len());
    }
    full.push_str("```\n\nSettled after fence.\n");
    breaks.push(full.len());

    let before_parses = PARSES.with(Cell::get);
    let before_scan = REF_DEF_SCAN_BYTES.with(Cell::get);
    let before_hash = HASHED_SRC_BYTES.with(Cell::get);
    for end in breaks {
        stream_cached_with_meta(&full[..end], dialect);
    }
    let after_parses = PARSES.with(Cell::get);
    let scanned = REF_DEF_SCAN_BYTES.with(Cell::get) - before_scan;
    let hashed = HASHED_SRC_BYTES.with(Cell::get) - before_hash;

    assert!(after_parses.0 - before_parses.0 <= 2, "open fence must not full-reparse");
    assert!(after_parses.1 - before_parses.1 >= 120, "each line in open fence must extend tail");
    assert!(
        scanned <= full.len() * 2,
        "resumable eof_scan must stay O(N) inside a long open fence (scanned={scanned}, len={})",
        full.len()
    );
    assert!(
        hashed <= full.len() * 2,
        "incremental cache key hasher must stay O(N) inside a long open fence (hashed={hashed}, len={})",
        full.len()
    );
}

#[test]
fn html_block_fence_resyncs_eof_scan_and_incremental_key_hash_matches_lookup() {
    let dialect = Dialect::default();
    let s1 = "See [h].\n\nMiddle.\n\n";
    let s2 = "See [h].\n\nMiddle.\n\n<div>\n```\n</div>\n\nSettled para.\n\n";
    let s3 = "See [h].\n\nMiddle.\n\n<div>\n```\n</div>\n\nSettled para.\n\n[h]: https://html.example\n";
    stream_cached_with_meta(s1, dialect);
    stream_cached_with_meta(s2, dialect);
    STREAMS.with_borrow(|c| {
        assert!(!c.peek(s2, dialect).unwrap().eof_scan.in_fence(), "eof_scan must resync after HTML block");
    });
    let before = PARSES.with(Cell::get);
    let (doc, _) = stream_cached_with_meta(s3, dialect);
    let after = PARSES.with(Cell::get);
    assert_eq!(after.0 - before.0, 1, "resynced scanner must trigger full reparse directly");
    assert_eq!(after.1 - before.1, 0, "resynced scanner avoids wasted tail parse");
    assert_eq!(first_para_links(&doc.0), vec!["https://html.example"]);

    // Verify chunk-invariant DefaultHasher matches fresh LookupKey::build across arbitrary splits.
    use super::super::key::{CacheLookup, LookupKey, finish_key_hash, prefix_spot_match, write_src_bytes};
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher;
    let builder = RandomState::new();
    let sample = "alpha beta gamma [key]: value `code` 日本語\n\nsecond block";
    let want = LookupKey::build(&builder, sample, dialect, Some((7, 11))).as_key().3;
    for split in [0, 1, 7, 8, 9, 15, 16, sample.len() - 1, sample.len()] {
        let mut h = builder.build_hasher();
        write_src_bytes(&mut h, &sample.as_bytes()[..split]);
        write_src_bytes(&mut h, &sample.as_bytes()[split..]);
        assert_eq!(finish_key_hash(h, dialect, Some((7, 11))), want, "split={split}");
    }
    assert!(!prefix_spot_match(b"short", b"longer_prefix"));
    assert!(std::mem::size_of::<ScanState>() <= 24);
}

#[test]
fn raw_offsets_find_and_copy_source_match_whole_parse_with_bracket_colon_and_lists() {
    let dialect = Dialect::default();
    let src = concat!(
        "# Header\n\n",
        "```rust\nmatch v { [x]: x + 1 }\n```\n\n",
        "- [ ] top task with `arr[0]: int`\n",
        "  - [x] nested task with foo[bar]: baz\n\n",
        "    [not_a_ref]: https://example.com\n\n",
        "Final target word.\n",
    );

    // Populate STREAMS incrementally before comparing with whole parse.
    for end in (1..=src.len()).step_by(17).chain([src.len()]) {
        if src.is_char_boundary(end) {
            stream_cached_with_meta(&src[..end], dialect);
        }
    }
    let (streamed, _) = stream_cached_with_meta(src, dialect);
    let whole = parse_streaming_with(src, dialect);
    assert_eq!(*streamed.0, whole.0);
    assert_eq!(&*streamed.2, &whole.2[..], "task byte offsets");
    assert_eq!(&*streamed.3, &whole.4[..], "block start byte offsets");
    assert_eq!(&*streamed.4, &whole.5[..], "span maps");

    let target_at = src.find("target").unwrap();
    let hits = find_with(src, "target", Case::Sensitive, dialect);
    let want = target_at..target_at + "target".len();
    assert_eq!(hits.last().unwrap().as_slice(), std::slice::from_ref(&want));

    // Verify copy_source(true) via Runtime copies the raw source verbatim.
    let mut rt = Runtime::new(
        src.to_owned(),
        |s: &String, _| {
            col().w(600.0).child(
                Markdown::new(s.as_str())
                    .streaming(true)
                    .selectable(true)
                    .copy_source(true)
                    .build(&Kit::neutral(true))
                    .key("md"),
            )
        },
        (600.0, 2000.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(2.0 / 60.0);
    let copied = clipboard.text().map(|t| t.to_string()).unwrap_or_default();
    assert_eq!(copied.trim_end(), src.trim_end(), "copy_source must preserve raw Markdown verbatim");
}
