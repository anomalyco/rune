//! Tests for width-independent Markdown memoization (`text_width` drag survival), streaming open
//! `Block::Diff` per-settled-line memoization, and single-pass `atoms()` merging.

use std::fmt::Write as _;

use rune::{Cx, Env, Runtime, ScrollSpec};

use super::render::{
    atoms_of, diff_line_builds, memo_lookups, reset_diff_line_builds, reset_memo_lookups,
};
use super::*;

type ElemSnap = (String, Option<String>, &'static str, Option<String>, Color, Option<Color>);

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn snapshot<S: 'static>(rt: &Runtime<S>) -> Vec<ElemSnap> {
    rt.elements()
        .into_iter()
        .map(|e| (e.path, e.key, e.role, e.text, e.fill, e.text_color))
        .collect()
}

#[test]
fn width_drag_preserves_settled_prose_list_quote_diff_and_inner_code_card_memos() {
    // 1. Public `Hash` on `MarkdownStyle` still distinguishes `text_width`, while `base_hash()`
    // ignores it so width-independent settled blocks survive resize drags.
    let s_wide = MarkdownStyle::neutral(true).text_width(640.0);
    let s_narrow = MarkdownStyle::neutral(true).text_width(320.0);
    let s_none = MarkdownStyle::neutral(true);
    assert_ne!(hash_of(&s_wide), hash_of(&s_narrow));
    assert_ne!(hash_of(&s_wide), hash_of(&s_none));
    let md_stub = Markdown::new("hi");
    let base_of = |st: &MarkdownStyle| {
        let r = test_renderer(&md_stub, st, Rc::default(), Rc::default());
        memo::with_renderer(&r, || r.base_hash())
    };
    assert_eq!(base_of(&s_wide), base_of(&s_narrow));
    assert_eq!(base_of(&s_wide), base_of(&s_none));

    // 2. `PreBlock::has_table()` and packed `PreItem` (`dir` + `has_table`) propagate accurately.
    let meta_src = concat!(
        "Plain paragraph.\n\n",
        "> | A | B |\n> |---|---|\n> | 1 | 2 |\n\n",
        "- plain\n- \u{05E9}\u{05DC}\u{05D5}\u{05DD}\n\n  | A | B |\n  |---|---|\n  | 1 | 2 |\n\n- 123\n",
    );
    let (blocks, _, _, _, _, maps) = parse_doc_with(meta_src, Dialect::default());
    let pres: Vec<_> =
        blocks.iter().enumerate().map(|(i, b)| memo::precompute_block(b, maps.get(i))).collect();
    assert!(!pres[0].has_table());
    assert!(pres[1].has_table(), "quote wrapping a table must report has_table");
    assert!(pres[2].has_table(), "list wrapping a table must report has_table");
    assert_eq!(pres[2].items()[0].dir(), Some(rune::Direction::Ltr));
    assert!(!pres[2].items()[0].has_table());
    assert_eq!(pres[2].items()[1].dir(), Some(rune::Direction::Rtl));
    assert!(pres[2].items()[1].has_table());
    assert_eq!(pres[2].items()[2].dir(), None);
    assert!(!pres[2].items()[2].has_table());

    // 3. Static `can_cache` root memo survives width drags without tables, and misses with `|`.
    const STATIC_PROSE: &str =
        "# Title\n\nPlain prose.\n\n- a\n- b\n\n> quote\n\n```diff\n-old\n+new\n```\n";
    let mut static_rt = Runtime::new(
        640.0f32,
        |w: &f32, _: &mut Cx<f32>| {
            let st = MarkdownStyle::neutral(true).text_width(*w);
            col().w(*w).child(Markdown::new(STATIC_PROSE).render(&st).key("md"))
        },
        (700.0, 500.0),
        Env::new(true, 1.0),
    );
    static_rt.frame(0.0);
    RENDERS.with(|n| n.set(0));
    reset_block_builds();
    for w in [580.0, 520.0, 440.0, 360.0] {
        static_rt.update(move |s, _| *s = w);
        static_rt.frame(1.0 / 60.0);
    }
    assert_eq!(RENDERS.with(Cell::get), 0, "table-free static doc must hit root memo on width drag");
    assert_eq!(block_builds(), 0);

    const STATIC_TABLE: &str = "| A | B |\n|---|---|\n| alpha | beta |\n";
    let mut static_tbl_rt = Runtime::new(
        640.0f32,
        |w: &f32, _: &mut Cx<f32>| {
            let st = MarkdownStyle::neutral(true).text_width(*w);
            col().w(*w).child(Markdown::new(STATIC_TABLE).scroll_wide(true).render(&st).key("md"))
        },
        (700.0, 500.0),
        Env::new(true, 1.0),
    );
    static_tbl_rt.frame(0.0);
    RENDERS.with(|n| n.set(0));
    static_tbl_rt.update(|s, _| *s = 240.0);
    static_tbl_rt.frame(1.0 / 60.0);
    assert!(RENDERS.with(Cell::get) > 0, "static doc with table must re-render on width change");

    // 4. Streaming doc with settled prose, list, quote, diff, and unkeyed `code_frame`:
    // `code_frame` re-runs to observe `overflows()`, while prose/list/quote/inner diff/inner code
    // card all hit their memo caches (0 block builds).
    const STREAM_DOC: &str = concat!(
        "# Heading\n\n",
        "Settled paragraph with **bold** words.\n\n",
        "- Item one\n- Item two\n\n",
        "> Settled quote with `inline` code.\n\n",
        "```diff\n-before\n+after\n```\n\n",
        "```rust\nlet very_long_identifier_name_that_exceeds_a_narrow_column_easily = 1234567890_u64;\n```\n\n",
        "Open trailing paragraph",
    );
    struct FrameState {
        width: f32,
        tick: usize,
        code_calls: Rc<Cell<usize>>,
        diff_calls: Rc<Cell<usize>>,
        overflow: Rc<Cell<bool>>,
    }
    let code_calls = Rc::new(Cell::new(0));
    let diff_calls = Rc::new(Cell::new(0));
    let overflow = Rc::new(Cell::new(false));
    let mut stream_rt = Runtime::new(
        FrameState {
            width: 1400.0,
            tick: 0,
            code_calls: code_calls.clone(),
            diff_calls: diff_calls.clone(),
            overflow: overflow.clone(),
        },
        |s: &FrameState, _: &mut Cx<FrameState>| {
            let _ = s.tick;
            let cc = s.code_calls.clone();
            let dc = s.diff_calls.clone();
            let ov = s.overflow.clone();
            let st = MarkdownStyle::neutral(true).text_width(s.width);
            col().w(s.width).child(
                Markdown::new(STREAM_DOC)
                    .streaming(true)
                    .streaming_motion(false)
                    .code_frame(move |card, cf| {
                        cc.set(cc.get() + 1);
                        ov.set(cf.overflows());
                        card
                    })
                    .diff_frame(move |card, _| {
                        dc.set(dc.get() + 1);
                        card
                    })
                    .render(&st)
                    .key("md"),
            )
        },
        (1440.0, 600.0),
        Env::new(true, 1.0),
    );
    stream_rt.frame(0.0);
    assert_eq!((code_calls.get(), diff_calls.get()), (1, 1));
    assert!(!overflow.get(), "code line fits at 1400 pt");

    for (w, want_overflow) in [(100.0, true), (1400.0, false)] {
        code_calls.set(0);
        diff_calls.set(0);
        reset_block_builds();
        stream_rt.update(move |s, _| s.width = w);
        stream_rt.frame(1.0 / 60.0);
        assert_eq!(code_calls.get(), 1, "code_frame must observe width {w}");
        assert_eq!(diff_calls.get(), 1, "diff_frame must still run while inner card stays cached");
        assert_eq!(overflow.get(), want_overflow, "overflow mismatch at width {w}");
        assert_eq!(block_builds(), 0, "settled blocks and inner code/diff cards must stay cached");
    }

    // Keyed `code_frame` stays cached at the same width and re-runs only the code block when
    // `text_width` changes so `CodeFrame::overflows()` never goes stale.
    let keyed_calls = Rc::new(Cell::new(0));
    let keyed_ov = Rc::new(Cell::new(false));
    let mut keyed_rt = Runtime::new(
        FrameState {
            width: 1400.0,
            tick: 0,
            code_calls: keyed_calls.clone(),
            diff_calls: Rc::new(Cell::new(0)),
            overflow: keyed_ov.clone(),
        },
        |s: &FrameState, _: &mut Cx<FrameState>| {
            let _ = s.tick;
            let cc = s.code_calls.clone();
            let ov = s.overflow.clone();
            let st = MarkdownStyle::neutral(true).text_width(s.width);
            col().w(s.width).child(
                Markdown::new(STREAM_DOC)
                    .streaming(true)
                    .streaming_motion(false)
                    .code_frame(move |card, cf| {
                        cc.set(cc.get() + 1);
                        ov.set(cf.overflows());
                        card
                    })
                    .code_frame_key(7u64)
                    .render(&st)
                    .key("md"),
            )
        },
        (1440.0, 600.0),
        Env::new(true, 1.0),
    );
    keyed_rt.frame(0.0);
    assert_eq!(keyed_calls.get(), 1);
    assert!(!keyed_ov.get());

    keyed_calls.set(0);
    reset_block_builds();
    keyed_rt.update(|s, _| s.tick += 1);
    keyed_rt.frame(1.0 / 60.0);
    assert_eq!((keyed_calls.get(), block_builds()), (0, 0), "same width keeps keyed code_frame memo");

    keyed_calls.set(0);
    reset_block_builds();
    keyed_rt.update(|s, _| s.width = 100.0);
    keyed_rt.frame(1.0 / 60.0);
    assert_eq!(keyed_calls.get(), 1, "keyed code_frame must invalidate on text_width change");
    assert!(keyed_ov.get(), "keyed code_frame must observe overflow at 100 pt");
    assert!(
        (1..=2).contains(&block_builds()),
        "only the keyed code block (not settled prose/list/quote/diff) should rebuild: {}",
        block_builds(),
    );

    // 5. Settled `Block::Table` (and only its chunk) still rebuilds on `text_width` change.
    let mut chunk_doc = String::new();
    for i in 0..(render::LEAF_SIZE - 1) {
        writeln!(chunk_doc, "Chunk zero paragraph {i}.\n").unwrap();
    }
    chunk_doc.push_str("| WideHeaderOne | WideHeaderTwo |\n|---|---|\n| alpha-value | beta-value |\n\n");
    for i in 0..render::LEAF_SIZE {
        writeln!(chunk_doc, "Chunk one paragraph {i}.\n").unwrap();
    }
    chunk_doc.push_str("Streaming tail");
    let mut chunk_rt = Runtime::new(
        (chunk_doc, 640.0f32),
        |(src, w): &(String, f32), _: &mut Cx<(String, f32)>| {
            let st = MarkdownStyle::neutral(true).text_width(*w);
            col().w(*w).child(
                Markdown::new(src.as_str())
                    .streaming(true)
                    .streaming_motion(false)
                    .scroll_wide(true)
                    .render(&st)
                    .key("md"),
            )
        },
        (700.0, 900.0),
        Env::new(true, 1.0),
    );
    chunk_rt.frame(0.0);
    reset_block_builds();
    reset_memo_lookups();
    chunk_rt.update(|s, _| s.1 = 220.0);
    chunk_rt.frame(1.0 / 60.0);
    assert_eq!(memo_lookups(), 2, "c0 (with table) and c1 (plain) both resolve as leaf chunks");
    assert!(
        (render::LEAF_SIZE..2 * render::LEAF_SIZE).contains(&block_builds()),
        "only table-bearing chunk c0 should rebuild, got {}",
        block_builds(),
    );

    // Nested table inside a blockquote also invalidates on `text_width` change.
    let mut qtbl_rt = Runtime::new(
        600.0f32,
        |w: &f32, _: &mut Cx<f32>| {
            let st = MarkdownStyle::neutral(true).text_width(*w);
            col().w(*w).child(
                Markdown::new("> | K | V |\n> |---|---|\n> | 1 | 2 |\n\nTail")
                    .streaming(true)
                    .streaming_motion(false)
                    .scroll_wide(true)
                    .render(&st)
                    .key("md"),
            )
        },
        (640.0, 400.0),
        Env::new(true, 1.0),
    );
    qtbl_rt.frame(0.0);
    reset_block_builds();
    qtbl_rt.update(|s, _| *s = 220.0);
    qtbl_rt.frame(1.0 / 60.0);
    assert!(block_builds() >= 1, "blockquote containing a table must rebuild on width change");

    // 6. `.windowed(true)` refreshes its root/estimates on `text_width` change while preserving
    // mounted settled non-table block memos.
    let mut short_win = String::new();
    for i in 0..48 {
        writeln!(short_win, "Short block {i:02}.\n").unwrap();
    }
    let mut win_rt = Runtime::new(
        (short_win, 640.0f32),
        |(src, w): &(String, f32), _: &mut Cx<(String, f32)>| {
            let st = MarkdownStyle::neutral(true).text_width(*w);
            col()
                .key("vp")
                .size(*w, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(src.as_str()).windowed(true).render(&st).key("md"))
        },
        (700.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut win_rt);
    RENDERS.with(|n| n.set(0));
    reset_block_builds();
    win_rt.update(|s, _| s.1 = 480.0);
    settle(&mut win_rt);
    assert!(RENDERS.with(Cell::get) > 0, "windowed doc must miss root memo to refresh estimates");
    assert_eq!(block_builds(), 0, "mounted settled non-table blocks must stay memoized");

    // 7. Single-pass `atoms()` matches sort-then-merge for empty, sorted, and out-of-order spans.
    let plain = Inline { text: "plain".into(), spans: vec![(0, 5, Style::Strong)], links: vec![] };
    assert!(atoms_of(&plain).is_empty());
    let sorted = Inline {
        text: "0123456789abcdef".into(),
        spans: vec![
            (1, 2, Style::CodePad),
            (2, 5, Style::Code),
            (5, 6, Style::CodePad),
            (8, 12, Style::Link),
            (8, 10, Style::Code),
            (14, 16, Style::Em),
        ],
        links: vec![],
    };
    assert_eq!(atoms_of(&sorted), vec![1..6, 8..12]);
    let unsorted = Inline {
        text: "0123456789abcdef".into(),
        spans: vec![
            (4, 6, Style::Code),
            (6, 9, Style::CodePad),
            (2, 5, Style::Link),
            (11, 13, Style::Code),
            (0, 1, Style::Link),
        ],
        links: vec![],
    };
    assert_eq!(atoms_of(&unsorted), vec![0..1, 2..9, 11..13]);
}

#[test]
fn streaming_open_diff_fence_builds_only_changed_tail_lines() {
    let mut lines: Vec<String> = Vec::with_capacity(120);
    lines.push("diff --git a/src/lib.rs b/src/lib.rs".into());
    lines.push("index 1111111..2222222 100644".into());
    lines.push("--- a/src/lib.rs".into());
    lines.push("+++ b/src/lib.rs".into());
    lines.push("@@ -1,60 +1,60 @@".into());
    for i in 5..120 {
        let line = if i == 50 || i == 90 {
            String::new()
        } else {
            match i % 5 {
                0 => format!("+added line {i:03} payload_value"),
                1 => format!("-removed line {i:03} payload_value"),
                2 => format!(" context line {i:03} payload_value"),
                3 => format!("@@ -{i},2 +{i},2 @@ hunk_header"),
                _ => format!("+tab\tline {i:03} payload_value"),
            }
        };
        lines.push(line);
    }

    struct DiffState {
        src: String,
        width: f32,
        wrap_anywhere: bool,
    }
    let view = |s: &DiffState, _: &mut Cx<DiffState>| {
        let st = MarkdownStyle::neutral(true).text_width(s.width);
        col().w(s.width).child(
            Markdown::new(s.src.as_str())
                .streaming(true)
                .streaming_motion(false)
                .wrap_anywhere(s.wrap_anywhere)
                .render(&st)
                .key("md"),
        )
    };

    let initial = format!("```diff\n{}\n", lines[0]);
    let mut rt = Runtime::new(
        DiffState { src: initial, width: 640.0, wrap_anywhere: false },
        view,
        (700.0, 2400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    for (i, line) in lines.iter().enumerate().skip(1) {
        if line.is_empty() {
            // Both `pulldown-cmark` 0.13 and `rune-markdown` close unclosed fences with
            // `Event::End(TagEnd::CodeBlock)`, so `push_code` pops only the final `\n`:
            // a blank line settles/caches line `i - 1` and emits the new empty tail line `i`.
            reset_diff_line_builds();
            rt.update(|s, _| s.src.push('\n'));
            rt.frame(1.0 / 60.0);
            if i >= 32 {
                assert_eq!(diff_line_builds(), 2, "blank line {i} should cache previous tail and build new empty tail");
            }
            continue;
        }
        let mid = line.len() / 2;
        let (head, tail) = line.split_at(mid);
        let head_owned = head.to_owned();
        let tail_owned = tail.to_owned();

        reset_diff_line_builds();
        rt.update(move |s, _| s.src.push_str(&head_owned));
        rt.frame(1.0 / 60.0);
        if i == 32 {
            assert_eq!(diff_line_builds(), 33, "crossing > 32 lines populates 32 cached rows + tail");
        } else if i > 32 {
            assert_eq!(
                diff_line_builds(),
                2,
                "line {i} head should build only previous tail and new tail",
            );
        }

        reset_diff_line_builds();
        rt.update(move |s, _| s.src.push_str(&tail_owned));
        rt.frame(1.0 / 60.0);
        if i >= 32 {
            assert_eq!(diff_line_builds(), 1, "line {i} token append must rebuild only the tail line");
        }

        reset_diff_line_builds();
        rt.update(|s, _| s.src.push('\n'));
        rt.frame(1.0 / 60.0);
        if i >= 32 {
            assert_eq!(diff_line_builds(), 1, "line {i} newline must rebuild only the tail line");
        }
    }

    // Width drag keeps all 119 settled lines cached; only the trailing line builds.
    reset_diff_line_builds();
    rt.update(|s, _| s.width = 400.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(diff_line_builds(), 1, "settled diff lines must survive text_width drag");

    rt.update(|s, _| s.width = 640.0);
    rt.frame(1.0 / 60.0);

    // Exact flat `col -> row("l{n}")` tree and full parity with a one-shot render while open.
    assert!(rt.duplicate_keys().is_empty());
    let streamed_open = snapshot(&rt);
    assert_eq!(
        streamed_open.iter().find(|e| e.0 == "#0/md/b0").map(|e| e.2),
        Some("code"),
    );
    for n in 0..lines.len() {
        let want = format!("#0/md/b0/l{n}");
        assert!(
            streamed_open.iter().any(|e| e.0 == want),
            "missing flat diff row {want}",
        );
    }

    let mut open_src = String::from("```diff\n");
    for line in &lines {
        writeln!(open_src, "{line}").unwrap();
    }
    let mut oneshot_open_rt = Runtime::new(
        DiffState { src: open_src.clone(), width: 640.0, wrap_anywhere: false },
        view,
        (700.0, 2400.0),
        Env::new(true, 1.0),
    );
    oneshot_open_rt.frame(0.0);
    assert_eq!(streamed_open, snapshot(&oneshot_open_rt), "streamed open diff must match one-shot");

    // Toggling `wrap_anywhere` updates `base_hash()` and invalidates all 120 diff lines.
    reset_diff_line_builds();
    rt.update(|s, _| s.wrap_anywhere = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(diff_line_builds(), 120, "wrap_anywhere change must rebuild all diff lines");

    // Closing the fence matches a fresh one-shot closed render.
    rt.update(|s, _| s.src.push_str("```\n"));
    rt.frame(1.0 / 60.0);
    let closed_src = format!("{open_src}```\n");
    let mut oneshot_closed_rt = Runtime::new(
        DiffState { src: closed_src, width: 640.0, wrap_anywhere: true },
        view,
        (700.0, 2400.0),
        Env::new(true, 1.0),
    );
    oneshot_closed_rt.frame(0.0);
    assert_eq!(snapshot(&rt), snapshot(&oneshot_closed_rt), "closed diff must match one-shot");
}

#[test]
fn direction_auto_escaped_math_fence_and_inline_text_width_invalidation() {
    // 1. All four `Option<rune::Direction>` variants (including `Auto`) round-trip with `has_table`.
    for dir in [
        None,
        Some(rune::Direction::Ltr),
        Some(rune::Direction::Rtl),
        Some(rune::Direction::Auto),
    ] {
        for has_table in [false, true] {
            let item = memo::PreItem::new(
                (1, 2),
                0,
                dir,
                has_table,
                Box::default(),
                (0, 0, 0),
                Box::default(),
            );
            assert_eq!(item.dir(), dir);
            assert_eq!(item.has_table(), has_table);
        }
    }

    // 2. Entity-encoded and backslash-escaped fence labels count as potential math fences, while
    // plain `rust`/`diff` fences whose bodies contain `&` or `\` keep hitting the root memo.
    assert!(renderers::may_have_math_fence("```m&#97;th\nx + 1\n```\n"));
    assert!(renderers::may_have_math_fence("```\\math\nx + 1\n```\n"));
    assert!(renderers::may_have_math_fence("~~~l&#x61;tex\nx + 1\n~~~\n"));
    assert!(!renderers::may_have_math_fence("```rust\nlet x = &y;\nlet s = \"\\math\";\n```\n"));
    assert!(!renderers::may_have_math_fence("```diff\n-old & a\n+new\n```\n"));

    const RUST_AMP: &str = "```rust\nlet resize_amp_x = &y;\n```\n";
    let mut rust_rt = Runtime::new(
        640.0f32,
        |w: &f32, _: &mut Cx<f32>| {
            let st = MarkdownStyle::neutral(true).text_width(*w);
            col().w(*w).child(Markdown::new(RUST_AMP).render(&st).key("md"))
        },
        (700.0, 300.0),
        Env::new(true, 1.0),
    );
    rust_rt.frame(0.0);
    RENDERS.with(|n| n.set(0));
    rust_rt.update(|s, _| *s = 320.0);
    rust_rt.frame(1.0 / 60.0);
    assert_eq!(RENDERS.with(Cell::get), 0, "rust fence with `&` in body must still hit root memo");

    #[cfg(feature = "math")]
    {
        const ENTITY_MATH: &str = "```m&#97;th\nx + 1\n```\n";
        let mut math_rt = Runtime::new(
            640.0f32,
            |w: &f32, _: &mut Cx<f32>| {
                let st = MarkdownStyle::neutral(true).text_width(*w);
                col().w(*w).child(Markdown::new(ENTITY_MATH).render(&st).key("md"))
            },
            (700.0, 300.0),
            Env::new(true, 1.0),
        );
        math_rt.frame(0.0);
        RENDERS.with(|n| n.set(0));
        math_rt.update(|s, _| *s = 240.0);
        math_rt.frame(1.0 / 60.0);
        assert!(
            RENDERS.with(Cell::get) > 0,
            "entity-encoded math fence must bypass root memo on width change",
        );
    }

    // 3. Memoizable `on_inline_text` hooks observe `ctx.style().text_width`, so settled blocks and
    // table cells stay cached at the same width and invalidate when `text_width` changes.
    let s_wide = MarkdownStyle::neutral(true).text_width(640.0);
    let md_inl = Markdown::new("hi").on_inline_text(|_, _| InlineDecorations::new());
    let r_inl = test_renderer(&md_inl, &s_wide, Rc::default(), Rc::default());
    assert!(r_inl.block_reads_text_width(0, false));

    struct InlineState {
        width: f32,
        tick: usize,
        para_calls: Rc<Cell<usize>>,
        para_seen: Rc<Cell<Option<u32>>>,
        cell_calls: Rc<Cell<usize>>,
        cell_seen: Rc<Cell<Option<u32>>>,
    }
    let para_calls = Rc::new(Cell::new(0));
    let para_seen = Rc::new(Cell::new(None));
    let cell_calls = Rc::new(Cell::new(0));
    let cell_seen = Rc::new(Cell::new(None));
    let mut inl_rt = Runtime::new(
        InlineState {
            width: 640.0,
            tick: 0,
            para_calls: para_calls.clone(),
            para_seen: para_seen.clone(),
            cell_calls: cell_calls.clone(),
            cell_seen: cell_seen.clone(),
        },
        |s: &InlineState, _: &mut Cx<InlineState>| {
            let _ = s.tick;
            let pc = s.para_calls.clone();
            let ps = s.para_seen.clone();
            let cc = s.cell_calls.clone();
            let cs = s.cell_seen.clone();
            let st = MarkdownStyle::neutral(true).text_width(s.width);
            col().w(s.width).child(
                Markdown::new(
                    "Settled inline width.\n\n| H | B |\n|---|---|\n| CellVal | x |\n\nTail",
                )
                .streaming(true)
                .streaming_motion(false)
                .on_inline_text_key(1u64)
                .on_inline_text(move |ctx, content| {
                    if content.starts_with("Settled inline width") {
                        pc.set(pc.get() + 1);
                        ps.set(ctx.style().text_width.map(f32::to_bits));
                    } else if content.contains("CellVal") {
                        cc.set(cc.get() + 1);
                        cs.set(ctx.style().text_width.map(f32::to_bits));
                    }
                    InlineDecorations::new()
                })
                .render(&st)
                .key("md"),
            )
        },
        (700.0, 300.0),
        Env::new(true, 1.0),
    );
    inl_rt.frame(0.0);
    assert_eq!((para_calls.get(), para_seen.get()), (1, Some(640.0f32.to_bits())));
    assert!(cell_calls.get() >= 1 && cell_seen.get() == Some(640.0f32.to_bits()));

    para_calls.set(0);
    cell_calls.set(0);
    inl_rt.update(|s, _| s.tick += 1);
    inl_rt.frame(1.0 / 60.0);
    assert_eq!(para_calls.get(), 0, "same text_width keeps memoized inline-text paragraph");
    assert_eq!(cell_calls.get(), 0, "same text_width keeps memoized inline-text table cell");

    para_calls.set(0);
    cell_calls.set(0);
    inl_rt.update(|s, _| s.width = 320.0);
    inl_rt.frame(2.0 / 60.0);
    assert_eq!((para_calls.get(), para_seen.get()), (1, Some(320.0f32.to_bits())));
    assert!(cell_calls.get() >= 1 && cell_seen.get() == Some(320.0f32.to_bits()));
}
