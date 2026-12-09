use super::contains_ref_def;
use super::super::super::{
    Block, Dialect, InputEdit, InputTransform, PARSES, STREAMS, parse_doc, parse_streaming_with,
    stream_cached_with_meta, stream_cached_with_transform,
};

fn parses() -> (usize, usize) {
    PARSES.with(std::cell::Cell::get)
}

#[test]
fn ignores_bracket_colon_in_fenced_code_blocks_indented_code_and_prose() {
    for src in [
        "",
        "plain paragraph with no brackets",
        "arr[0]: value",
        "const m = { [key]: value };",
        "inline `[ref]: https://example.com` span",
        "`[ref]: https://example.com`",
        "\\[ref]: https://example.com",
        "![alt]: https://example.com",
        "[text](https://example.com) and arr[0]: value",
        "- [x] done: arr[0]: value",
        "[]: https://example.com",
        "[   \t ]: https://example.com",
        "[\n   ]: https://example.com",
        "[a[b]: https://example.com",
        "[a\\]: https://example.com",
        "[a\\\\[b]: https://example.com",
        "[a] : https://example.com",
        "[multi\n\nline]: https://example.com",
        "[unclosed\n===\nbar]: https://example.com",
        "```\n[foo]: https://example.com\n```",
        "```ts\nconst m = { [key]: value };\n[ERROR]: message\n```",
        "```rust\nlet x = arr[0]: usize;\n[foo]: https://example.com",
        "~~~\n[foo]: https://example.com\n~~~",
        "~~~~markdown\n~~~\n[foo]: https://example.com\n~~~\n~~~~",
        "```\n``` not a closing fence\n[foo]: https://example.com\n```",
        "```\n    ```\n[foo]: https://example.com\n```",
        "```\r\n[foo]: https://example.com\r\n```\r\n",
        "> ```\n> [foo]: https://example.com\n> ```",
        "- item\n  ```\n  [foo]: https://example.com\n\n  [bar]: https://example.com\n  ```",
        "[unclosed\n```\n[foo]: https://example.com\n```",
        "    [foo]: https://example.com",
        "\t[foo]: https://example.com",
        "   \t[foo]: https://example.com",
        ">     [foo]: https://example.com",
        "-     [foo]: https://example.com",
        "-\t\t[foo]: https://example.com",
        "100. item\n\n         [foo]: https://example.com",
        "* * *\n\n    [foo]: https://example.com",
    ] {
        assert!(!contains_ref_def(src.as_bytes()), "unexpected ref-def match for {src:?}");
    }
}

#[test]
fn detects_genuine_ref_def_candidates_across_containers_escapes_and_multiline_labels() {
    for src in [
        "[ref]: https://example.com",
        " [ref]: https://example.com",
        "  [ref]: https://example.com",
        "   [ref]: https://example.com",
        "[ref]:https://example.com",
        "[ref]:\nhttps://example.com",
        "[ref]:",
        "> [ref]: https://example.com",
        ">[ref]: https://example.com",
        ">    [ref]: https://example.com",
        ">\t[ref]: https://example.com",
        "> > [ref]: https://example.com",
        "- [ref]: https://example.com",
        "* [ref]: https://example.com",
        "+ [ref]: https://example.com",
        "- [x]: https://example.com",
        "1. [ref]: https://example.com",
        "10) [ref]: https://example.com",
        "-    [ref]: https://example.com",
        "-\t[ref]: https://example.com",
        "- item\n\n  [ref]: https://example.com",
        "100. item\n\n     [ref]: https://example.com",
        "- outer\n  - inner\n\n    [ref]: https://example.com",
        "> - item\n>\n>   [ref]: https://example.com",
        "[multi\nline]: https://example.com",
        "[multi\n    line]: https://example.com",
        "[\nline]: https://example.com",
        "[multi\r\nline]: https://example.com\r\n",
        "> [multi\n> line]: https://example.com",
        "> [multi\nline]: https://example.com",
        "- [multi\n  line]: https://example.com",
        "[a\n2. b]: https://example.com",
        "[a\\]b]: https://example.com",
        "[a\\[b]: https://example.com",
        "[a\\\\]: https://example.com",
        "[a\\\\\\]]: https://example.com",
        "[a\\\n]: https://example.com",
        "[a\\]\n]: https://example.com",
        "```\n[fake]: https://example.com\n```\n[real]: https://example.com",
        "~~~\n[fake]: https://example.com\n~~~   \n[real]: https://example.com",
        "```inline```\n\n[real]: https://example.com",
        "    ```\n[real]: https://example.com",
        "> ```\n> [fake]: https://example.com\n\n[real]: https://example.com",
        "> ```\n> [fake]: https://example.com\n[real]: https://example.com",
        "> - > ```\n>\n>   [real]: https://example.com",
        "- item\n  ```\n  [fake]: https://example.com\n\n[real]: https://example.com",
        "[unclosed\n===\n[real]: https://example.com",
    ] {
        assert!(contains_ref_def(src.as_bytes()), "missed ref-def candidate for {src:?}");
    }
}

#[test]
fn streaming_stays_incremental_after_code_block_and_prose_bracket_colon() {
    let mut doc = String::from(
        "refdef-stream-repro:\n\n```ts\nconst m = { [key]: value };\n[foo]: https://example.com\n```\n\n\
         ~~~\n[bar]: https://example.com\n~~~\n\n    [indented]: https://example.com\n\n\
         Inline arr[0]: value and `[code]: https://example.com`.\n\n",
    );
    for i in 0..45 {
        doc.push_str(&format!("Paragraph {i} with **bold** and `code` and xs[{i}]: ok.\n\n"));
    }

    let before = parses();
    let step = 40;
    let mut at = 0;
    while at < doc.len() {
        at = (at + step).min(doc.len());
        let (parsed, _) = stream_cached_with_meta(&doc[..at], Dialect::default());
        if at == doc.len() {
            assert_eq!(*parsed.0, parse_doc(&doc, true).0);
        }
    }
    let (whole, tail) = (parses().0 - before.0, parses().1 - before.1);
    assert!(whole <= 2, "expected incremental streaming without full reparses: whole={whole}, tail={tail}");
    assert!(tail > 30, "expected tail extension on streamed chunks: whole={whole}, tail={tail}");
    STREAMS.with_borrow(|c| {
        assert!(!c.peek(&doc, Dialect::default()).unwrap().has_ref_def);
    });
}

#[test]
fn streaming_inside_open_fence_with_bracket_colon_extends_incrementally() {
    let dialect = Dialect::default();
    let p1 = "refdef-open-fence: intro paragraph.\n\n```ts\nconst a = 1;\n";
    stream_cached_with_meta(p1, dialect);
    let before = parses();

    let p2 = format!("{p1}const m = {{ [key]: value }};\n");
    stream_cached_with_meta(&p2, dialect);
    let p3 = format!("{p2}[foo]: https://example.com\n");
    stream_cached_with_meta(&p3, dialect);
    let p4 = format!("{p3}```\n\nAfter fence.\n");
    stream_cached_with_meta(&p4, dialect);
    let p5 = format!("{p4}\nSecond paragraph after fence.\n");
    let (final_doc, _) = stream_cached_with_meta(&p5, dialect);

    let (whole, tail) = (parses().0 - before.0, parses().1 - before.1);
    assert_eq!((whole, tail), (0, 4), "open fence chunks should extend in place");
    assert_eq!(*final_doc.0, parse_streaming_with(&p5, dialect).0);
}

#[test]
fn streaming_resets_has_ref_def_when_log_line_stops_being_valid_definition() {
    let dialect = Dialect::default();
    // Single-token destination makes `[ERROR]: connection` momentarily valid in CommonMark.
    let s1 = "refdef-log-reset: see [ERROR].\n\n[ERROR]: connection";
    let (d1, _) = stream_cached_with_meta(s1, dialect);
    let Block::Para(p1) = &d1.0[0] else { panic!("expected para, got {:?}", d1.0[0]) };
    assert_eq!(p1.links.len(), 1);
    STREAMS.with_borrow(|c| assert!(c.peek(s1, dialect).unwrap().has_ref_def));

    // Appending a second unquoted word turns it back into plain prose and clears `has_ref_def`.
    let s2 = "refdef-log-reset: see [ERROR].\n\n[ERROR]: connection timed out\n\nsettled.\n";
    let (d2, _) = stream_cached_with_meta(s2, dialect);
    let Block::Para(p2) = &d2.0[0] else { panic!("expected para, got {:?}", d2.0[0]) };
    assert!(p2.links.is_empty(), "link must un-resolve once line stops being a ref def");
    STREAMS.with_borrow(|c| assert!(!c.peek(s2, dialect).unwrap().has_ref_def));

    let before = parses();
    let s3 = format!("{s2}\nfollowing paragraph.\n");
    stream_cached_with_meta(&s3, dialect);
    assert_eq!((parses().0 - before.0, parses().1 - before.1), (0, 1));
}

#[test]
fn streaming_late_genuine_ref_defs_fall_back_to_full_parse() {
    let dialect = Dialect::default();
    let cases = [
        (
            "split label/colon across chunk boundary",
            "refdef-late-split: see [ref].\n\nmiddle.\n\n[ref",
            "refdef-late-split: see [ref].\n\nmiddle.\n\n[ref]: https://split.example\n",
            "ref",
            "https://split.example",
        ),
        (
            "destination on next line",
            "refdef-late-nextline: see [ref].\n\nmiddle.\n\n[ref]:\n",
            "refdef-late-nextline: see [ref].\n\nmiddle.\n\n[ref]:\nhttps://next.example\n",
            "ref",
            "https://next.example",
        ),
        (
            "multi-line label split across chunks",
            "refdef-late-ml: see [multi line].\n\nmiddle.\n\n[multi\n",
            "refdef-late-ml: see [multi line].\n\nmiddle.\n\n[multi\nline]: https://ml.example\n",
            "multi line",
            "https://ml.example",
        ),
        (
            "blockquote reference definition",
            "refdef-late-bq: see [qref].\n\nmiddle.\n",
            "refdef-late-bq: see [qref].\n\nmiddle.\n\n> [qref]: https://bq.example\n",
            "qref",
            "https://bq.example",
        ),
        (
            "backticks inside HTML block before ref def (parser safety net)",
            "refdef-late-html: see [h].\n\nmiddle.\n",
            "refdef-late-html: see [h].\n\nmiddle.\n\n<div>\n```\n</div>\n\n[h]: https://html.example\n",
            "h",
            "https://html.example",
        ),
    ];

    for (label, s1, s2, want_text, want_url) in cases {
        stream_cached_with_meta(s1, dialect);
        let before = parses();
        let (doc, _) = stream_cached_with_meta(s2, dialect);
        assert_eq!(
            (parses().0 - before.0, parses().1 - before.1),
            (1, 0),
            "{label}: expected full re-parse"
        );
        assert_eq!(*doc.0, parse_streaming_with(s2, dialect).0, "{label}: matches whole parse");
        let Block::Para(p) = &doc.0[0] else { panic!("{label}: expected para, got {:?}", doc.0[0]) };
        assert_eq!(p.links.len(), 1, "{label}: expected resolved reference link");
        assert_eq!(&p.text[p.links[0].0..p.links[0].1], want_text, "{label}");
        assert_eq!(p.links[0].2, want_url, "{label}");
        STREAMS.with_borrow(|c| {
            assert!(c.peek(s2, dialect).unwrap().has_ref_def, "{label}: has_ref_def should latch true");
        });
    }
}

#[test]
fn transform_synthesized_code_fence_bracket_colon_stays_incremental() {
    let dialect = Dialect::default();
    let t = InputTransform::new(|s| {
        s.match_indices("@@CODE@@")
            .map(|(at, m)| InputEdit::new(at..at + m.len(), "```ts\nconst x = { [k]: v };\n```"))
            .collect()
    })
    .key(4900u64);

    let s1 = "refdef-xf-code: intro.\n\nmiddle.\n";
    let s2 = "refdef-xf-code: intro.\n\nmiddle.\n\n@@CODE@@\n";
    stream_cached_with_transform(s1, dialect, Some(&t));
    let before = parses();
    stream_cached_with_transform(s2, dialect, Some(&t));
    assert_eq!((parses().0 - before.0, parses().1 - before.1), (0, 1));
    STREAMS.with_borrow(|c| {
        assert!(!c.peek_with_transform(s2, dialect, &t).unwrap().has_ref_def);
    });
}

#[test]
fn deeply_nested_containers_conservatively_bail_out() {
    let at_cap = format!("{}x\narr[0]: v", "1. ".repeat(super::MAX_CONTAINER_DEPTH));
    assert!(!contains_ref_def(at_cap.as_bytes()));

    let over_cap_lists = format!("{}x\narr[0]: v", "1. ".repeat(super::MAX_CONTAINER_DEPTH + 1));
    assert!(contains_ref_def(over_cap_lists.as_bytes()));

    let deep_lists = format!("{}x\n{}y\narr[0]: v", "1. ".repeat(512), " ".repeat(1536));
    assert!(contains_ref_def(deep_lists.as_bytes()));

    let over_cap_quotes = format!("{}x\narr[0]: v", "> ".repeat(super::MAX_CONTAINER_DEPTH + 1));
    assert!(contains_ref_def(over_cap_quotes.as_bytes()));

    let deep_no_marker = format!("{}x\n", "1. ".repeat(512));
    assert!(!contains_ref_def(deep_no_marker.as_bytes()));
}
