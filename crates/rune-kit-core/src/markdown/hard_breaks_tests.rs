//! Tests for `Markdown::hard_breaks`: inline contexts, hard-break parity, parse/memo cache
//! separation, streaming incremental reparse counts, and live-stream toggling.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Cx, Env, Runtime};

use super::*;

fn blocks(src: &str, hard_breaks: bool) -> Vec<Block> {
    parse_doc_with(src, Dialect { hard_breaks, ..Dialect::default() }).0
}

fn find_by_suffix<T: 'static>(rt: &Runtime<T>, suffix: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

#[test]
fn soft_breaks_in_every_inline_context_match_hard_breaks_and_default_stays_commonmark() {
    // 1. Plain paragraph (LF and CRLF) matches CommonMark hard break (two trailing spaces or backslash).
    let hard_spaces = blocks("First line  \nSecond line", false);
    let hard_backslash = blocks("First line\\\nSecond line", false);
    assert_eq!(blocks("First line\nSecond line", true), hard_spaces);
    assert_eq!(blocks("First line\r\nSecond line", true), hard_spaces);
    assert_eq!(blocks("First line\nSecond line", true), hard_backslash);
    assert_eq!(
        blocks("First line\nSecond line", false),
        vec![Block::Para(Inline { text: "First line Second line".into(), ..Inline::default() })],
        "default follows CommonMark soft break as space"
    );

    // 2. Emphasis, strong, strikethrough.
    for (soft, hard, expected_off) in [
        ("*alpha\nbeta*", "*alpha  \nbeta*", "alpha beta"),
        ("**alpha\nbeta**", "**alpha  \nbeta**", "alpha beta"),
        ("~~alpha\nbeta~~", "~~alpha  \nbeta~~", "alpha beta"),
    ] {
        assert_eq!(blocks(soft, true), blocks(hard, false), "hard_breaks(true) parity for {soft:?}");
        let off_blocks = blocks(soft, false);
        let [Block::Para(inl_off)] = off_blocks.as_slice() else { panic!() };
        assert_eq!(inl_off.text, expected_off, "default for {soft:?}");
    }

    // 3. Link text and bare autolink across soft break.
    assert_eq!(
        blocks("[first\nsecond](https://example.com)", true),
        blocks("[first  \nsecond](https://example.com)", false),
        "link text soft break matches hard break"
    );
    let link_blocks = blocks("[first\nsecond](https://example.com)", false);
    let [Block::Para(link_off)] = link_blocks.as_slice() else { panic!() };
    assert_eq!(link_off.text, "first second");
    let auto_blocks = blocks("See:\nhttps://example.com/a\nnext", true);
    let [Block::Para(auto_on)] = auto_blocks.as_slice() else { panic!() };
    assert_eq!(auto_on.text, "See:\nhttps://example.com/a\nnext");
    assert_eq!(auto_on.links, vec![(5, 26, "https://example.com/a".into())]);

    // 4. List items (bullet, ordered, task, nested).
    for (soft, hard) in [
        ("- one\n  two\n- three", "- one  \n  two\n- three"),
        ("1. first\n   second", "1. first  \n   second"),
        ("- [ ] todo\n  detail", "- [ ] todo  \n  detail"),
        ("- parent\n  - child\n    cont", "- parent\n  - child  \n    cont"),
    ] {
        assert_eq!(blocks(soft, true), blocks(hard, false), "list parity for {soft:?}");
        assert_ne!(blocks(soft, false), blocks(soft, true), "default differs for {soft:?}");
    }

    // 5. Block quotes (prefixed and lazy continuation) and QuoteFrame::text.
    assert_eq!(blocks("> line 1\n> line 2", true), blocks("> line 1  \n> line 2", false));
    assert_eq!(blocks("> line 1\nline 2", true), blocks("> line 1  \nline 2", false));
    let q_blocks = blocks("> line 1\n> line 2", false);
    let [Block::Quote(q_off)] = q_blocks.as_slice() else { panic!() };
    assert_eq!(q_off, &[Block::Para(Inline { text: "line 1 line 2".into(), ..Inline::default() })]);

    let captured: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        captured.clone(),
        |cap: &Rc<RefCell<Vec<String>>>, _: &mut Cx<Rc<RefCell<Vec<String>>>>| {
            let cap = cap.clone();
            col().w(400.0).child(
                Markdown::new("> first\n> second")
                    .hard_breaks(true)
                    .quote_frame(move |el, q| {
                        cap.borrow_mut().push(q.text.to_owned());
                        el
                    })
                    .render(&MarkdownStyle::neutral(true)),
            )
        },
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(captured.borrow().as_slice(), ["first\nsecond"]);

    // 6. Headings (Setext headings carry soft breaks; ATX heading ends at newline).
    assert_eq!(blocks("Line 1\nLine 2\n===", true), blocks("Line 1  \nLine 2\n===", false));
    assert_eq!(blocks("Line 1\nLine 2\n---", true), blocks("Line 1  \nLine 2\n---", false));
    let h_blocks = blocks("Line 1\nLine 2\n===", false);
    let [Block::Heading(1, h_off)] = h_blocks.as_slice() else { panic!() };
    assert_eq!(h_off.text, "Line 1 Line 2");
    assert_eq!(blocks("# Title\nNext", true), blocks("# Title\nNext", false));

    // 7. Table cells and tables beside soft-broken paragraphs.
    // GFM tables are row-per-line, so table structure is preserved; a hard break inside a cell
    // (or a table preceded by a soft-broken paragraph) matches across modes.
    let with_table = "Intro line 1\nIntro line 2\n\n| Col A | Col B |\n|---|---|\n| a | b |\n";
    let t_off = blocks(with_table, false);
    let t_on = blocks(with_table, true);
    assert_eq!(t_off.len(), 2);
    assert_eq!(t_on.len(), 2);
    assert_eq!(t_off[1], t_on[1], "table cells unchanged when no inline soft break");
    assert_eq!(t_on[0], Block::Para(Inline { text: "Intro line 1\nIntro line 2".into(), ..Inline::default() }));

    // A table cell whose Inline contains `\n` lays out on two lines (same path as hard break).
    let cell_table = Block::Table(Table {
        align: vec![Align::Start],
        head: vec![Inline { text: "H".into(), ..Inline::default() }],
        rows: vec![vec![Inline { text: "row 1\nrow 2".into(), ..Inline::default() }]],
        open: false,
    });
    let cell_single = Block::Table(Table {
        align: vec![Align::Start],
        head: vec![Inline { text: "H".into(), ..Inline::default() }],
        rows: vec![vec![Inline { text: "row 1 row 2".into(), ..Inline::default() }]],
        open: false,
    });
    let render_table = |blk: Block| {
        let mut rt = Runtime::new(
            blk,
            |b: &Block, _: &mut Cx<Block>| {
                let style = MarkdownStyle::neutral(true);
                let cfg = Markdown::new("").hard_breaks(true);
                let r = test_renderer(&cfg, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
                let blocks = std::slice::from_ref(b);
                let dirs = bidi::Dirs::new(blocks);
                col().w(400.0).child(r.blocks_with_dirs(blocks, None, &[BlockMap::None], &[], true, &dirs).key("md"))
            },
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        find_by_suffix(&rt, "md/b0/r0/c0").rect[3]
    };
    let h_multi = render_table(cell_table);
    let h_single = render_table(cell_single);
    assert!(h_multi > h_single * 1.4, "multiline table cell should be taller: {h_multi} vs {h_single}");

    // 8. Code spans and code blocks are NEVER turned into newlines.
    assert_eq!(blocks("`first\nsecond`", true), blocks("`first\nsecond`", false));
    let code_blocks = blocks("`first\nsecond`", true);
    let [Block::Para(code_span)] = code_blocks.as_slice() else { panic!() };
    assert!(!code_span.text.contains('\n'), "code span must not contain newline: {:?}", code_span.text);
    assert_eq!(blocks("```rust\nlet a = 1;\nlet b = 2;\n```", true), blocks("```rust\nlet a = 1;\nlet b = 2;\n```", false));
    assert_eq!(blocks("    indented 1\n    indented 2\n", true), blocks("    indented 1\n    indented 2\n", false));

    // 9. Break immediately after a lifted block image is still skipped (no leading newline).
    let after_img = blocks("![alt](pic.png)\nCaption line\nSecond caption", true);
    assert_eq!(after_img.len(), 2);
    assert!(matches!(&after_img[0], Block::Image { src, alt, .. } if src == "pic.png" && alt == "alt"));
    assert_eq!(
        after_img[1],
        Block::Para(Inline { text: "Caption line\nSecond caption".into(), ..Inline::default() }),
        "break right after image is skipped; subsequent soft break becomes newline"
    );
    let around_img = blocks("Before\n![alt](pic.png)\nAfter", true);
    assert_eq!(around_img.len(), 3);
    assert_eq!(around_img[0], Block::Para(Inline { text: "Before".into(), ..Inline::default() }));
    assert!(matches!(&around_img[1], Block::Image { .. }));
    assert_eq!(around_img[2], Block::Para(Inline { text: "After".into(), ..Inline::default() }));
}

#[test]
fn parse_cache_and_memo_keep_both_modes_separate_and_invalidate_on_toggle() {
    const SRC: &str = "Unique cache key line 1\nUnique cache key line 2";
    let src = SRC;

    // Side-by-side in one commit: both modes stay in CACHE and neither shows the other's result.
    let mut both = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let style = MarkdownStyle::neutral(true);
            col().w(480.0)
                .child(Markdown::new(SRC).hard_breaks(false).render(&style).key("off"))
                .child(Markdown::new(SRC).hard_breaks(true).render(&style).key("on"))
        },
        (480.0, 300.0),
        Env::new(true, 1.0),
    );
    both.frame(0.0);
    let el_off = find_by_suffix(&both, "off/b0");
    let el_on = find_by_suffix(&both, "on/b0");
    assert_eq!(el_off.text.as_deref(), Some("Unique cache key line 1 Unique cache key line 2"));
    assert_eq!(el_on.text.as_deref(), Some("Unique cache key line 1\nUnique cache key line 2"));
    assert!(el_on.rect[3] > el_off.rect[3] * 1.5, "hard_breaks(true) lays out two lines: off={:?} on={:?}", el_off.rect, el_on.rect);
    CACHE.with_borrow(|c| {
        assert!(c.peek(src, Dialect::default()).is_some(), "off mode cached");
        assert!(c.peek(src, Dialect { hard_breaks: true, ..Dialect::default() }).is_some(), "on mode cached");
    });

    // Toggling hard_breaks on a live non-streaming Runtime invalidates whole-doc memo (RENDERS).
    struct Toggle { doc: String, hard: bool, autolink: bool }
    fn toggle_view(s: &Toggle, _: &mut Cx<Toggle>) -> El {
        col().w(480.0).child(
            Markdown::new(s.doc.clone())
                .autolink(s.autolink)
                .hard_breaks(s.hard)
                .render(&MarkdownStyle::neutral(true))
                .key("md"),
        )
    }
    let mut rt = Runtime::new(
        Toggle { doc: "Toggle line 1\nToggle line 2".into(), hard: false, autolink: true },
        toggle_view,
        (480.0, 300.0),
        Env::new(true, 1.0),
    );
    RENDERS.with(|n| n.set(0));
    rt.frame(0.0);
    let r0 = RENDERS.with(Cell::get);
    assert_eq!(find_by_suffix(&rt, "md/b0").text.as_deref(), Some("Toggle line 1 Toggle line 2"));

    rt.update(|s, tx| { tx.instant(); s.hard = true; });
    rt.frame(1.0 / 60.0);
    assert!(RENDERS.with(Cell::get) > r0, "toggling hard_breaks must miss whole-doc memo");
    assert_eq!(find_by_suffix(&rt, "md/b0").text.as_deref(), Some("Toggle line 1\nToggle line 2"));

    // autolink(false) + hard_breaks(true) uses the cached parse path and still renders breaks.
    rt.update(|s, tx| {
        tx.instant();
        s.autolink = false;
        s.doc = "Plain\nhttps://example.com".into();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        find_by_suffix(&rt, "md/b0").text.as_deref().map(unpadded),
        Some("Plain\nhttps://example.com".into()),
    );
    assert!(rt.elements().iter().all(|e| e.role != "link"), "autolink(false) keeps URL plain");
}

#[test]
fn streaming_cache_reparses_same_blocks_on_append_and_fresh_parses_on_toggle() {
    // 1. Prefix-by-prefix streaming cache under hard_breaks(true) matches full streaming parse.
    let doc = "Intro **bold\nacross lines** and `code`.\n\n- item one\n  continued\n- item two\n\n> quoted\n> line\n\nlast *words\nstill open";
    let hard = Dialect { hard_breaks: true, ..Dialect::default() };
    for end in (1..=doc.len()).filter(|&i| doc.is_char_boundary(i)) {
        let src = &doc[..end];
        let ((blocks, sources, tasks, starts, maps), _) = stream_cached_with_meta(src, hard);
        let (want, want_sources, want_tasks, _, want_starts, want_maps) = parse_streaming_with(src, hard);
        assert_eq!(*blocks, want, "streaming hard_breaks(true) blocks for {src:?}");
        assert_eq!(
            (&sources[..], &tasks[..], &starts[..], &maps[..]),
            (&want_sources[..], &want_tasks[..], &want_starts[..], &want_maps[..]),
            "streaming hard_breaks(true) metadata for {src:?}"
        );
    }

    // 2. Prove with PARSES, REPARSED_BLOCKS and block_builds() that appending a line to a
    // multi-block stream re-parses the exact same number of blocks with hard_breaks off and on
    // (1 trailing block; 0 settled earlier blocks rebuilt).
    let measure_append = |hard_breaks: bool, tag: &str| -> ((usize, usize), usize, usize) {
        let base = format!(
            "Block {tag} zero\nwith break.\n\nBlock {tag} one\nwith break.\n\n- list {tag} a\n  more\n\n> quote {tag} a\n> quote {tag} b\n\nTail {tag} line 1\n"
        );
        let grown = format!("{base}Tail {tag} line 2\n");

        struct S { src: String, hard: bool }
        let mut rt = Runtime::new(
            S { src: base, hard: hard_breaks },
            |s: &S, _: &mut Cx<S>| {
                col().w(480.0).child(
                    Markdown::new(s.src.clone())
                        .streaming(true)
                        .hard_breaks(s.hard)
                        .render(&MarkdownStyle::neutral(true))
                        .key("md"),
                )
            },
            (480.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);

        let p0 = PARSES.get();
        let rb0 = REPARSED_BLOCKS.get();
        reset_block_builds();
        rt.update(|s, tx| { tx.instant(); s.src = grown.clone(); });
        rt.frame(1.0 / 60.0);
        let p1 = PARSES.get();
        let rb1 = REPARSED_BLOCKS.get();
        let builds = block_builds();

        let tail_text = find_by_suffix(&rt, "md/b4").text.unwrap_or_default();
        if hard_breaks {
            assert_eq!(tail_text, format!("Tail {tag} line 1\nTail {tag} line 2"));
        } else {
            assert_eq!(tail_text, format!("Tail {tag} line 1 Tail {tag} line 2"));
        }
        ((p1.0 - p0.0, p1.1 - p0.1), rb1 - rb0, builds)
    };

    let (parses_off, reparsed_off, builds_off) = measure_append(false, "off");
    let (parses_on, reparsed_on, builds_on) = measure_append(true, "on");
    assert_eq!(parses_off, (0, 1), "off: 0 whole parses, 1 incremental tail parse");
    assert_eq!(parses_on, (0, 1), "on: 0 whole parses, 1 incremental tail parse");
    assert_eq!(reparsed_off, 1, "off: only the trailing block is re-parsed");
    assert_eq!(reparsed_on, 1, "on: only the trailing block is re-parsed");
    assert_eq!(reparsed_on, reparsed_off, "re-parsed block count matches between off and on");
    assert_eq!(builds_off, 0, "off: earlier settled blocks hit memo cache");
    assert_eq!(builds_on, 0, "on: earlier settled blocks hit memo cache");

    // 3. Switching hard_breaks on a live stream does a fresh full parse (never reuses prefix
    // blocks parsed under the other mode) and updates earlier settled blocks immediately.
    struct Live { src: String, hard: bool }
    let mut live = Runtime::new(
        Live {
            src: "Live para one\nline two.\n\nLive tail line 1\n".into(),
            hard: false,
        },
        |s: &Live, _: &mut Cx<Live>| {
            col().w(480.0).child(
                Markdown::new(s.src.clone())
                    .streaming(true)
                    .hard_breaks(s.hard)
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 400.0),
        Env::new(true, 1.0),
    );
    live.frame(0.0);
    assert_eq!(find_by_suffix(&live, "md/b0").text.as_deref(), Some("Live para one line two."));

    // Flip hard_breaks ON while also appending text: must NOT extend the false-mode prefix!
    let p_before = PARSES.get();
    reset_block_builds();
    live.update(|s, tx| {
        tx.instant();
        s.hard = true;
        s.src.push_str("Live tail line 2\n");
    });
    live.frame(1.0 / 60.0);
    let p_after = PARSES.get();
    assert_eq!(p_after.0 - p_before.0, 1, "switching hard_breaks on a live stream triggers a fresh full parse");
    assert_eq!(p_after.1 - p_before.1, 0, "must not extend the previous mode's prefix blocks");
    assert!(block_builds() > 0, "earlier settled blocks rebuild under the new mode");
    assert_eq!(find_by_suffix(&live, "md/b0").text.as_deref(), Some("Live para one\nline two."));
    assert_eq!(find_by_suffix(&live, "md/b1").text.as_deref(), Some("Live tail line 1\nLive tail line 2"));

    STREAMS.with_borrow(|c| {
        assert!(c.peek("Live para one\nline two.\n\nLive tail line 1\nLive tail line 2\n", Dialect { hard_breaks: true, ..Dialect::default() }).is_some());
    });
}

#[test]
fn github_alerts_are_opt_in_and_render_titles_roles_and_quote_frame_kind() {
    use std::cell::RefCell;
    use std::rc::Rc;

    const SRC: &str = "> [!NOTE]\n> One\n\n> [!TIP]\n> Two\n\n> [!IMPORTANT]\n> Three\n\n> [!WARNING]\n> Four\n\n> [!CAUTION]\n> Five\n\n> [!FOO]\n> Plain";

    // Off by default: marker remains literal and no alert title is emitted.
    fn off_view(_: &(), _: &mut Cx<()>) -> El {
        let k = crate::Kit::neutral(true);
        col().w(400.0).child(Markdown::new(SRC).build(&k).key("md"))
    }
    let mut off = Runtime::new((), off_view, (400.0, 400.0), Env::new(true, 1.0));
    off.frame(0.0);
    assert!(off.elements().iter().all(|e| e.key.as_deref() != Some("alert-title")));

    // On: all five alert kinds render titles and expose role="note" + label, while [!FOO] stays plain.
    struct St { seen: Rc<RefCell<Vec<Option<AlertKind>>>> }
    fn on_view(s: &St, _: &mut Cx<St>) -> El {
        let k = crate::Kit::neutral(false);
        let seen_q = Rc::clone(&s.seen);
        col().w(400.0).child(
            Markdown::new(SRC)
                .alerts(true)
                .quote_frame(move |el, qf| {
                    seen_q.borrow_mut().push(qf.alert);
                    el
                })
                .build(&k)
                .key("md"),
        )
    }
    let mut on = Runtime::new(St { seen: Rc::default() }, on_view, (400.0, 600.0), Env::new(false, 1.0));
    on.frame(0.0);
    assert_eq!(
        *on.state.seen.borrow(),
        vec![
            Some(AlertKind::Note),
            Some(AlertKind::Tip),
            Some(AlertKind::Important),
            Some(AlertKind::Warning),
            Some(AlertKind::Caution),
            None,
        ],
    );
    let titles: Vec<String> = on
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref() == Some("alert-title"))
        .filter_map(|e| e.text)
        .collect();
    assert_eq!(titles, ["Note", "Tip", "Important", "Warning", "Caution"]);
}

#[test]
fn details_blocks_are_opt_in_fold_with_app_state_and_stay_open_when_streaming_unclosed() {
    const SRC: &str = "<details>\n<summary>Build log</summary>\n\nHidden **body**\n\n</details>\n\n<details open>\n<summary>Open log</summary>\n\nShown body\n\n</details>";

    // Off by default: no details-summary emitted.
    fn off_view(_: &(), _: &mut Cx<()>) -> El {
        let k = crate::Kit::neutral(true);
        col().w(400.0).child(Markdown::new(SRC).build(&k).key("md"))
    }
    let mut off = Runtime::new((), off_view, (400.0, 400.0), Env::new(true, 1.0));
    off.frame(0.0);
    assert!(off.elements().iter().all(|e| e.key.as_deref() != Some("details-summary")));

    // Dialect::details(true) without handler: both bodies show and summaries are not focusable buttons.
    fn passive_view(_: &(), _: &mut Cx<()>) -> El {
        let k = crate::Kit::neutral(true);
        col().w(400.0).child(Markdown::new(SRC).dialect(Dialect::new().details(true)).build(&k).key("md"))
    }
    let mut passive = Runtime::new((), passive_view, (400.0, 400.0), Env::new(true, 1.0));
    passive.frame(0.0);
    let p_els = passive.elements();
    assert_eq!(p_els.iter().filter(|e| e.key.as_deref() == Some("details-body")).count(), 2);
    assert!(p_els.iter().filter(|e| e.key.as_deref() == Some("details-summary")).all(|e| !e.focusable));

    // With Markdown::details: respects open_attr initially, toggles on press, updates expanded state.
    struct St {
        overrides: [Option<bool>; 2],
    }
    fn on_view(s: &St, _: &mut Cx<St>) -> El {
        let k = crate::Kit::neutral(true);
        let ov = s.overrides;
        col().w(400.0).child(
            Markdown::new(SRC)
                .details(
                    move |idx, open_attr| ov.get(idx).copied().flatten().unwrap_or(open_attr),
                    |st: &mut St, idx, open, _| {
                        if let Some(slot) = st.overrides.get_mut(idx) {
                            *slot = Some(open);
                        }
                    },
                )
                .build(&k)
                .key("md"),
        )
    }
    let mut rt = Runtime::new(St { overrides: [None, None] }, on_view, (400.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let els = rt.elements();
    let summaries: Vec<_> = els.iter().filter(|e| e.key.as_deref() == Some("details-summary")).collect();
    assert_eq!(summaries.len(), 2);
    assert_eq!(summaries[0].expanded, Some(false));
    assert_eq!(summaries[1].expanded, Some(true));
    assert!(summaries[0].focusable && summaries[1].focusable);
    assert_eq!(els.iter().filter(|e| e.key.as_deref() == Some("details-body")).count(), 1);

    // Toggle first open via state update -> both bodies render (not frozen by memo).
    rt.update(|s, _| s.overrides[0] = Some(true));
    rt.frame(0.016);
    assert_eq!(rt.elements().iter().filter(|e| e.key.as_deref() == Some("details-body")).count(), 2);

    // Unclosed <details> while streaming stays visible even when open() returns false.
    fn stream_view(_: &(), _: &mut Cx<()>) -> El {
        let k = crate::Kit::neutral(true);
        col().w(400.0).child(
            Markdown::new("<details>\n<summary>Live</summary>\n\nArriving text")
                .streaming(true)
                .details(|_, _| false, |_: &mut (), _, _, _| {})
                .build(&k)
                .key("md"),
        )
    }
    let mut sr = Runtime::new((), stream_view, (400.0, 400.0), Env::new(true, 1.0));
    sr.frame(0.0);
    assert_eq!(sr.elements().iter().filter(|e| e.key.as_deref() == Some("details-body")).count(), 1);
}

#[test]
fn html_breaks_are_opt_in_and_preserve_source_offsets_and_table_row_height() {
    // Off by default: <br> is dropped like other inline HTML.
    assert_eq!(
        parse_with("one<br>two", Dialect::new()),
        vec![Block::Para(Inline { text: "onetwo".into(), ..Inline::default() })],
    );

    let on = Dialect::new().html_breaks(true);
    // All <br> spellings and ASCII letter cases break the line.
    for tag in ["<br>", "<br/>", "<br />", "<BR>", "<Br/>", "<bR  />"] {
        let src = format!("one{tag}two");
        let parsed = parse_with(&src, on);
        assert_eq!(
            parsed,
            vec![Block::Para(Inline { text: "one\ntwo".into(), ..Inline::default() })],
            "tag={tag:?}",
        );
        let two_at = src.find("two").unwrap();
        assert_eq!(find_with(&src, "two", Case::Sensitive, on), vec![vec![two_at..two_at + 3]]);
    }

    // Works in headings, list items, and table cells; code spans and code blocks stay literal.
    let src = "# Top<br>Sub\n\n- a<br/>b\n\n| K | V |\n|---|---|\n| x | one<br />two |\n\n`a<br>b`\n\n```\nc<br>d\n```\n";
    let blocks = parse_with(src, on);
    assert!(matches!(&blocks[0], Block::Heading(1, i) if i.text == "Top\nSub"));
    assert!(matches!(&blocks[1], Block::List { items, .. } if matches!(&items[0][0], Block::Para(i) if i.text == "a\nb")));
    assert!(matches!(&blocks[2], Block::Table(t) if t.rows[0][1].text == "one\ntwo"));
    assert!(matches!(&blocks[3], Block::Para(i) if unpadded(&i.text) == "a<br>b"));
    assert!(matches!(&blocks[4], Block::Code(c) if c == "c<br>d"));

    // With html_as_text also on, <br> breaks the line and other tags (including </br>, <brx>) draw as text.
    let both = Dialect::new().html_breaks(true).html_as_text(true);
    let mixed = parse_with("a<br><span>b</span></br><brx>c", both);
    assert_eq!(
        mixed,
        vec![Block::Para(Inline { text: "a\n<span>b</span></br><brx>c".into(), ..Inline::default() })],
    );

    // Source offsets in a table cell stay exact for find_with and Markdown::rendered.
    let cell_src = "| K | V |\n|---|---|\n| x | alpha<br>beta |\n";
    let beta_at = cell_src.find("beta").unwrap();
    assert_eq!(find_with(cell_src, "beta", Case::Sensitive, on), vec![vec![beta_at..beta_at + 4]]);
    let rendered = Markdown::new(cell_src).html_breaks(true).rendered();
    assert_eq!(rendered.find(cell_src, "beta", Case::Sensitive), vec![vec![beta_at..beta_at + 4]]);

    // In a table cell, the row grows to fit the broken lines.
    fn table_view(_: &(), _: &mut Cx<()>) -> El {
        const TBL: &str = "| K | V |\n|---|---|\n| x | one<br>two<br>three |\n";
        let k = crate::Kit::neutral(true);
        col()
            .w(400.0)
            .child(Markdown::new(TBL).html_breaks(false).build(&k).key("tbl-br-off"))
            .child(Markdown::new(TBL).html_breaks(true).build(&k).key("tbl-br-on"))
    }
    let mut rt = Runtime::new((), table_view, (400.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let off_h = find_by_suffix(&rt, "tbl-br-off").rect[3];
    let on_h = find_by_suffix(&rt, "tbl-br-on").rect[3];
    assert!(on_h > off_h + 20.0, "table row must grow for <br> lines: off={off_h} on={on_h}");

    // Prefix-by-prefix streaming matches full streaming parse and ends equal to whole parse.
    for end in (1..=src.len()).filter(|&i| src.is_char_boundary(i)) {
        let prefix = &src[..end];
        let ((got, gs, gt, gst, gm), _) = stream_cached_with_meta(prefix, on);
        let (want, ws, wt, _, wst, wm) = parse_streaming_with(prefix, on);
        assert_eq!(*got, want, "streaming html_breaks blocks for {prefix:?}");
        assert_eq!((&gs[..], &gt[..], &gst[..], &gm[..]), (&ws[..], &wt[..], &wst[..], &wm[..]));
    }
    assert_eq!(*stream_cached_with_meta(src, on).0.0, blocks);
}

#[test]
fn footnotes_are_opt_in_ordered_by_first_use_and_preserve_maps_tasks_frames_and_streaming() {
    let on = Dialect::new().footnotes(true);
    let src = "[^unused]: Orphan note.\n\n[^second]: Second body.\n\nAlpha[^first] and[^second] and again[^FIRST] plus[^missing].\n\n[^first]: First body.\n";

    // Off by default: references and definitions remain literal text.
    let off_blocks = parse_with(src, Dialect::new());
    assert!(off_blocks.iter().all(|b| !matches!(b, Block::Rule)));
    assert!(matches!(&off_blocks[2], Block::Para(i) if i.text.contains("[^first]")));

    // On: numbered from 1 in order of first use (case-insensitive), repeated ref keeps its number,
    // undefined ref stays as written, definitions follow a trailing rule with unreferenced last.
    let (blocks, _, tasks, _, starts, _) = parse_doc_with(src, on);
    assert_eq!(blocks.len(), 3);
    assert!(matches!(&blocks[0], Block::Para(i) if i.text == "Alpha¹ and² and again¹ plus[^missing]."));
    assert_eq!(blocks[1], Block::Rule);
    let Block::List { start: Some(1), items } = &blocks[2] else {
        panic!("expected trailing ordered list, got {:?}", blocks[2]);
    };
    assert_eq!(items.len(), 3);
    assert!(matches!(&items[0][0], Block::Para(i) if i.text == "First body."));
    assert!(matches!(&items[1][0], Block::Para(i) if i.text == "Second body."));
    assert!(matches!(&items[2][0], Block::Para(i) if i.text == "Orphan note."));
    assert_eq!(tasks, vec![None, None, None]);
    assert!(starts.windows(2).all(|w| w[0] <= w[1]), "block_starts must be non-decreasing: {starts:?}");

    // Find and Markdown::rendered map text inside reordered footnotes back to original source bytes.
    for needle in ["Orphan", "Second", "First", "plus"] {
        let at = src.find(needle).unwrap();
        let want = vec![vec![at..at + needle.len()]];
        assert_eq!(find_with(src, needle, Case::Sensitive, on), want, "find_with {needle}");
        let rendered = Markdown::new(src).footnotes(true).rendered();
        assert_eq!(rendered.find(src, needle, Case::Sensitive), want, "rendered.find {needle}");
    }

    // Multi-block footnote (defined before body) with code and task item keeps on_task offsets and
    // code_frame indices/languages aligned with rendered order.
    const RICH: &str = "[^n]: Note intro.\n\n    ```rust\n    let note = 1;\n    ```\n\n    - [ ] note task\n\nBody[^n].\n\n```python\nbody = 2\n```\n\n- [ ] body task\n";
    struct St {
        frames: Rc<RefCell<Vec<(usize, Option<String>, String)>>>,
        toggled: Vec<(usize, bool)>,
    }
    fn rich_view(s: &St, _: &mut Cx<St>) -> El {
        let k = crate::Kit::neutral(true);
        let frames = Rc::clone(&s.frames);
        col().w(480.0).child(
            Markdown::new(RICH)
                .footnotes(true)
                .code_frame(move |card, cf| {
                    frames.borrow_mut().push((cf.index, cf.language.map(str::to_owned), cf.source.to_owned()));
                    card
                })
                .on_task(|st: &mut St, _, at, checked| st.toggled.push((at, checked)))
                .build(&k)
                .key("md"),
        )
    }
    let mut rt = Runtime::new(St { frames: Rc::default(), toggled: Vec::new() }, rich_view, (480.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_eq!(
        *rt.state.frames.borrow(),
        vec![
            (0, Some("python".into()), "body = 2".into()),
            (1, Some("rust".into()), "let note = 1;".into()),
        ],
    );
    let mut controls: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "checkbox")
        .collect();
    controls.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]));
    assert_eq!(controls.len(), 2, "expected body and footnote task checkboxes");
    for c in controls {
        let pt = (c.rect[0] + c.rect[2] * 0.5, c.rect[1] + c.rect[3] * 0.5);
        rt.pointer_move(pt.0, pt.1);
        rt.pointer_down(pt.0, pt.1);
        rt.pointer_up(pt.0, pt.1);
        rt.frame(1.0 / 60.0);
    }
    let body_task_at = RICH.find("[ ] body task").unwrap();
    let note_task_at = RICH.find("[ ] note task").unwrap();
    assert_eq!(rt.state.toggled, vec![(body_task_at, true), (note_task_at, true)]);

    // References inside a footnote definition defined before the body are numbered after body refs.
    let nested = "[^a]: See[^b].\n\n[^b]: Leaf.\n\nMain[^a].\n";
    let nb = parse_with(nested, on);
    assert!(matches!(&nb[0], Block::Para(i) if i.text == "Main¹."));
    let Block::List { items: nitems, .. } = &nb[2] else { panic!("expected footnote list") };
    assert!(matches!(&nitems[0][0], Block::Para(i) if i.text == "See²."));
    assert!(matches!(&nitems[1][0], Block::Para(i) if i.text == "Leaf."));

    // Streaming in 1-byte/char pieces matches full streaming parse and ends equal to whole parse.
    for end in (1..=src.len()).filter(|&i| src.is_char_boundary(i)) {
        let prefix = &src[..end];
        let ((got, gs, gt, gst, gm), _) = stream_cached_with_meta(prefix, on);
        let (want, ws, wt, _, wst, wm) = parse_streaming_with(prefix, on);
        assert_eq!(*got, want, "streaming footnotes blocks for {prefix:?}");
        assert_eq!((&gs[..], &gt[..], &gst[..], &gm[..]), (&ws[..], &wt[..], &wst[..], &wm[..]));
    }
    assert_eq!(*stream_cached_with_meta(src, on).0.0, blocks);
}
