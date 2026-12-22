use super::super::*;

fn para_links(src: &str) -> Vec<(String, String)> {
    let blocks = parse(src);
    let mut out = Vec::new();
    for b in blocks {
        if let Block::Para(inl) = b {
            for (a, z, u) in &inl.links {
                out.push((inl.text[*a..*z].to_owned(), u.clone()));
            }
        }
    }
    out
}

fn para_link_spans_match(src: &str) {
    let blocks = parse(src);
    for b in blocks {
        if let Block::Para(inl) = b {
            let from_spans: Vec<(usize, usize)> = inl
                .spans
                .iter()
                .filter(|(_, _, st)| matches!(st, Style::Link))
                .map(|&(a, b, _)| (a as usize, b as usize))
                .collect();
            let from_links: Vec<(usize, usize)> = inl.links.iter().map(|&(a, b, _)| (a, b)).collect();
            assert_eq!(from_spans, from_links, "Style::Link spans match links order for {src:?}");
        }
    }
}

#[test]
fn autolinks_after_quotes_and_ascii_punctuation() {
    for (src, want) in [
        ("\"https://example.com\"", "https://example.com"),
        ("'https://example.com'", "https://example.com"),
        ("\"https://example.com/a.\"", "https://example.com/a"),
        ("'https://example.com/a.'", "https://example.com/a"),
        ("See:https://example.com", "https://example.com"),
        ("See:http://example.com:8080/a?x=1#top.", "http://example.com:8080/a?x=1#top"),
        ("url=https://example.com", "https://example.com"),
        ("—https://example.com", "https://example.com"),
        ("https://example.com—next", "https://example.com"),
        ("https://example.com…more", "https://example.com"),
        ("“https://example.com/curly”", "https://example.com/curly"),
        ("‘https://example.com/single’", "https://example.com/single"),
        ("«https://example.com/guil»", "https://example.com/guil"),
        ("(\"https://example.com/a_(b)\")", "https://example.com/a_(b)"),
        ("('https://example.com/a_(b)')", "https://example.com/a_(b)"),
        ("{https://example.com/users/{id}}", "https://example.com/users/{id}"),
        ("{https://example.com}", "https://example.com"),
        ("https://en.wikipedia.org/wiki/Murphy's_law", "https://en.wikipedia.org/wiki/Murphy's_law"),
    ] {
        assert_eq!(
            para_links(src),
            vec![(want.to_owned(), want.to_owned())],
            "input: {src:?}"
        );
    }
}

#[test]
fn autolinks_after_cjk_text_and_strips_cjk_punctuation() {
    for (src, want) in [
        ("中文https://example.com", "https://example.com"),
        ("日本語https://example.com", "https://example.com"),
        ("한국어https://example.com", "https://example.com"),
        ("请看https://example.com/zhpunct。下一句", "https://example.com/zhpunct"),
        ("https://example.com。下一句", "https://example.com"),
        ("https://example.com，下一句", "https://example.com"),
        ("https://example.com；下一句", "https://example.com"),
        ("https://example.com：说明", "https://example.com"),
        ("https://example.com！太棒了", "https://example.com"),
        ("https://example.com？真的吗", "https://example.com"),
        ("（https://example.com/paren）后面", "https://example.com/paren"),
        ("【https://example.com/lenticular】后面", "https://example.com/lenticular"),
        ("《https://example.com/angle》后面", "https://example.com/angle"),
        ("「https://example.com/corner」后面", "https://example.com/corner"),
        ("『https://example.com/white』后面", "https://example.com/white"),
        ("〔https://example.com/tortoise〕后面", "https://example.com/tortoise"),
        ("“https://example.com/cnquote”后面", "https://example.com/cnquote"),
        ("‘https://example.com/cnsingle’后面", "https://example.com/cnsingle"),
        ("请看https://example.com（见文档）", "https://example.com"),
        ("请看https://zh.wikipedia.org/wiki/中文。下一句", "https://zh.wikipedia.org/wiki/中文"),
        ("请看https://ja.wikipedia.org/wiki/ジョン・レノン。次", "https://ja.wikipedia.org/wiki/ジョン・レノン"),
        ("请看(https://example.com/a_(b))。下一句", "https://example.com/a_(b)"),
    ] {
        assert_eq!(
            para_links(src),
            vec![(want.to_owned(), want.to_owned())],
            "input: {src:?}"
        );
    }

    assert_eq!(
        para_links("参考：https://a.example、https://b.example，以及“https://c.example”和‘https://d.example’。"),
        vec![
            ("https://a.example".into(), "https://a.example".into()),
            ("https://b.example".into(), "https://b.example".into()),
            ("https://c.example".into(), "https://c.example".into()),
            ("https://d.example".into(), "https://d.example".into()),
        ]
    );
}

#[test]
fn www_and_scheme_boundaries_reject_word_prefixes() {
    for (src, label, dest) in [
        ("See:www.example.com", "www.example.com", "http://www.example.com"),
        ("\"www.example.com\"", "www.example.com", "http://www.example.com"),
        ("'www.example.com'", "www.example.com", "http://www.example.com"),
        ("url=www.example.com", "www.example.com", "http://www.example.com"),
        ("—www.example.com", "www.example.com", "http://www.example.com"),
        ("中文www.example.com。下一句", "www.example.com", "http://www.example.com"),
    ] {
        assert_eq!(
            para_links(src),
            vec![(label.to_owned(), dest.to_owned())],
            "input: {src:?}"
        );
    }

    for src in [
        "examplewww.com",
        "123www.example.com",
        "foo_www.example.com",
        "sub.www.example.com",
        "user@www.example.com",
        "path/www.example.com",
        "shttp://example.com",
        "foohttps://example.com",
        "123https://example.com",
    ] {
        assert!(para_links(src).is_empty(), "should stay plain: {src:?}");
    }
}

#[test]
fn preserves_explicit_links_incomplete_destinations_code_and_html_attributes() {
    assert_eq!(
        para_links("请看[文档](https://example.com/docs)。"),
        vec![("文档".into(), "https://example.com/docs".into())]
    );
    assert_eq!(
        para_links("[see \"https://example.com\"](https://dest.example)"),
        vec![("see \"https://example.com\"".into(), "https://dest.example".into())]
    );
    assert_eq!(
        para_links("<https://angle.example>"),
        vec![("https://angle.example".into(), "https://angle.example".into())]
    );

    // Incomplete inline link / image destinations stay plain while streaming.
    for src in [
        "[label](https://example.com",
        "[label](<https://example.com",
        "[label](www.example.com",
        "![alt](https://example.com",
    ] {
        assert!(para_links(src).is_empty(), "incomplete link dest should stay plain: {src:?}");
    }

    // Inline code, fenced code, and HTML attributes never autolink.
    for src in [
        "`\"https://example.com\"`",
        "`See:https://example.com`",
        "```\nSee:https://example.com\n```",
        "<a href=\"https://example.com\">click</a>",
        "<a href='https://example.com'>click</a>",
        "<a href=https://example.com>click</a>",
        "<img src=\"https://example.com/a.png\" alt=\"pic\">",
        "<div data-url=\"https://example.com\">\nhello\n</div>",
    ] {
        assert!(para_links(src).is_empty(), "code/HTML should not autolink: {src:?}");
    }

    // Mixed explicit links and bare URLs keep Style::Link spans aligned with links.
    let mixed = "请看https://first.example，然后[中间](https://mid.example)，再看“https://last.example”。";
    assert_eq!(
        para_links(mixed),
        vec![
            ("https://first.example".into(), "https://first.example".into()),
            ("中间".into(), "https://mid.example".into()),
            ("https://last.example".into(), "https://last.example".into()),
        ]
    );
    para_link_spans_match(mixed);
}

#[test]
fn autolink_opt_out_still_disables_bare_urls() {
    let (blocks, ..) = parse_doc("请看\"https://example.com\"。", false);
    let Block::Para(inl) = &blocks[0] else { panic!("{blocks:?}") };
    assert!(inl.links.is_empty());
}

#[test]
fn autolinks_in_headings_lists_quotes_tables_and_halfwidth_cjk() {
    let doc = concat!(
        "# 参考:https://heading.example。\n\n",
        "- \"https://list.example/item\"\n\n",
        "> 请看https://quote.example/a，下一句\n\n",
        "| Col |\n|---|\n| ｢https://table.example/cell｣｡次 |\n\n",
        "**bold \"https://strong.example/a\"**\n",
    );
    let blocks = parse(doc);
    let Block::Heading(_, h) = &blocks[0] else { panic!("{blocks:?}") };
    assert_eq!(h.links.iter().map(|(a, z, u)| (&h.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://heading.example", "https://heading.example")]);

    let Block::List { items, .. } = &blocks[1] else { panic!("{blocks:?}") };
    let Block::Para(li) = &items[0][0] else { panic!("{items:?}") };
    assert_eq!(li.links.iter().map(|(a, z, u)| (&li.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://list.example/item", "https://list.example/item")]);

    let Block::Quote(q) = &blocks[2] else { panic!("{blocks:?}") };
    let Block::Para(qp) = &q[0] else { panic!("{q:?}") };
    assert_eq!(qp.links.iter().map(|(a, z, u)| (&qp.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://quote.example/a", "https://quote.example/a")]);

    let Block::Table(t) = &blocks[3] else { panic!("{blocks:?}") };
    let cell = &t.rows[0][0];
    assert_eq!(cell.links.iter().map(|(a, z, u)| (&cell.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://table.example/cell", "https://table.example/cell")]);

    let Block::Para(sp) = &blocks[4] else { panic!("{blocks:?}") };
    assert_eq!(sp.links.iter().map(|(a, z, u)| (&sp.text[*a..*z], u.as_str())).collect::<Vec<_>>(), [("https://strong.example/a", "https://strong.example/a")]);
}

#[test]
fn streaming_autolink_false_appends_parse_only_tail_and_keep_settled_blocks_memoised() {
    use rune::{Cx, Env, Runtime};

    // Establish a live commit so Budget treats the active 4,096-block stream (> STREAM_BYTES) as on screen.
    let mut commit_rt = Runtime::new((), |_: &(), _: &mut Cx<()>| rune::el(), (10.0, 10.0), Env::default());
    commit_rt.invalidate();
    commit_rt.frame(0.01);
    let kit = Kit::neutral(true);
    let measure = |autolink: bool, para: &str| -> ((usize, usize), usize, usize) {
        let mut src = para.repeat(4096);
        src.push_str("Tail");
        std::hint::black_box(Markdown::new(src.as_str()).streaming(true).autolink(autolink).build(&kit));

        let p0 = PARSES.get();
        let rb0 = REPARSED_BLOCKS.get();
        let b0 = parser::PARSED_BYTES.get();
        for _ in 0..5 {
            src.push('x');
            std::hint::black_box(Markdown::new(src.as_str()).streaming(true).autolink(autolink).build(&kit));
        }
        let p1 = PARSES.get();
        ((p1.0 - p0.0, p1.1 - p0.1), REPARSED_BLOCKS.get() - rb0, parser::PARSED_BYTES.get() - b0)
    };

    let (parses_on, blocks_on, bytes_on) = measure(true, "Stable plain paragraph.\n\n");
    let (parses_off, blocks_off, bytes_off) = measure(false, "Stable other paragraph.\n\n");

    assert_eq!(parses_on, (0, 5), "autolink(true): 0 whole parses, 5 incremental tail parses");
    assert_eq!(parses_off, (0, 5), "autolink(false): 0 whole parses, 5 incremental tail parses");
    assert_eq!(blocks_off, blocks_on, "autolink(false) reparses the same number of blocks as autolink(true)");
    assert_eq!(bytes_off, bytes_on, "autolink(false) passes the same tail byte count as autolink(true)");
    assert!(bytes_off <= 256, "five 1-byte appends should parse only the trailing tail, got {bytes_off} bytes");

    // In a live streaming Runtime with autolink(false), settled earlier blocks stay memoised,
    // bare URLs stay plain, and explicit links still render as links.
    struct StreamState {
        src: String,
    }
    let base = concat!(
        "See https://bare-settled.example and [explicit](https://explicit.example).\n\n",
        "Second paragraph with www.plain-settled.example.\n\n",
        "Tail with https://bare-tail.example and [tail link](https://tail.example)\n",
    );
    let mut rt = Runtime::new(
        StreamState { src: base.into() },
        |s: &StreamState, _: &mut Cx<StreamState>| {
            col().w(480.0).child(
                Markdown::new(s.src.clone())
                    .streaming(true)
                    .autolink(false)
                    .on_link(|_: &mut StreamState, _| {})
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let p0 = PARSES.get();
    let b0 = parser::PARSED_BYTES.get();
    reset_block_builds();
    rt.update(|s, tx| {
        tx.instant();
        s.src.push_str("more tail words");
    });
    rt.frame(1.0 / 60.0);
    let p1 = PARSES.get();
    assert_eq!((p1.0 - p0.0, p1.1 - p0.1), (0, 1), "append uses incremental tail parse");
    assert!(parser::PARSED_BYTES.get() - b0 < base.len(), "append reparses only the tail");
    assert_eq!(block_builds(), 0, "settled earlier blocks stay memoised under autolink(false)");

    assert!(rt.find("https://explicit.example").is_some(), "explicit settled link remains active");
    assert!(rt.find("https://tail.example").is_some(), "explicit tail link remains active");
    assert!(rt.find("https://bare-settled.example").is_none(), "bare settled URL stays plain");
    assert!(rt.find("http://www.plain-settled.example").is_none(), "bare settled www URL stays plain");
    assert!(rt.find("https://bare-tail.example").is_none(), "bare tail URL stays plain");
}

#[test]
fn cached_doc_and_stream_match_uncached_across_all_option_combinations() {
    use rune::{Cx, Env, Runtime};

    let doc = concat!(
        "Visit https://bare.example\nand [explicit](https://explicit.example) or <https://angle.example>.\n\n",
        "- item www.list.example\n  line two\n\n",
        "> quote https://quote.example\n> continued\n\n",
        "| Col |\n|---|\n| https://table.example |\n\n",
        "tail *open https://tail.example",
    );

    let combos: Vec<Dialect> = [true, false]
        .into_iter()
        .flat_map(|autolink| [false, true].into_iter().map(move |hard_breaks| Dialect { autolink, hard_breaks, ..Dialect::default() }))
        .collect();

    // Prefix-by-prefix streaming and settled parses, alternating option combinations on the same text.
    for end in (1..=doc.len()).filter(|&i| doc.is_char_boundary(i)) {
        let src = &doc[..end];
        for &dialect in &combos {
            let ((s_blocks, s_sources, s_tasks, s_starts, s_maps), _) = stream_cached_with_meta(src, dialect);
            let (ws_blocks, ws_sources, ws_tasks, _, ws_starts, ws_maps) = parse_streaming_with(src, dialect);
            assert_eq!(*s_blocks, ws_blocks, "stream blocks mismatch ({dialect:?}) for {src:?}");
            assert_eq!(
                (&s_sources[..], &s_tasks[..], &s_starts[..], &s_maps[..]),
                (&ws_sources[..], &ws_tasks[..], &ws_starts[..], &ws_maps[..]),
                "stream metadata/maps mismatch ({dialect:?}) for {src:?}"
            );

            let ((d_blocks, d_sources, d_tasks, d_starts, d_maps), _) = doc_cached_with_meta(src, dialect);
            let (wd_blocks, wd_sources, wd_tasks, _, wd_starts, wd_maps) = parse_doc_with(src, dialect);
            assert_eq!(*d_blocks, wd_blocks, "doc blocks mismatch ({dialect:?}) for {src:?}");
            assert_eq!(
                (&d_sources[..], &d_tasks[..], &d_starts[..], &d_maps[..]),
                (&wd_sources[..], &wd_tasks[..], &wd_starts[..], &wd_maps[..]),
                "doc metadata/maps mismatch ({dialect:?}) for {src:?}"
            );
        }
    }

    // Bare URLs stay plain when autolink is off, while explicit links and angle-bracket links still work.
    for hard_breaks in [false, true] {
        let ((blocks_off, ..), _) = doc_cached_with_meta(doc, Dialect { autolink: false, hard_breaks, ..Dialect::default() });
        let Block::Para(p0) = &blocks_off[0] else { panic!("{blocks_off:?}") };
        let urls: Vec<&str> = p0.links.iter().map(|(_, _, u)| u.as_str()).collect();
        assert_eq!(urls, ["https://explicit.example", "https://angle.example"]);
        let ((blocks_on, ..), _) = doc_cached_with_meta(doc, Dialect { autolink: true, hard_breaks, ..Dialect::default() });
        let Block::Para(p0_on) = &blocks_on[0] else { panic!("{blocks_on:?}") };
        let urls_on: Vec<&str> = p0_on.links.iter().map(|(_, _, u)| u.as_str()).collect();
        assert_eq!(urls_on, ["https://bare.example", "https://explicit.example", "https://angle.example"]);
    }

    // Both CACHE and STREAMS keep all four option keys distinct and separate from each other.
    CACHE.with_borrow(|c| {
        for &dialect in &combos {
            assert!(c.peek(doc, dialect).is_some(), "CACHE missing ({dialect:?})");
        }
    });
    STREAMS.with_borrow(|c| {
        for &dialect in &combos {
            assert!(c.peek(doc, dialect).is_some(), "STREAMS missing ({dialect:?})");
        }
    });

    // Toggling autolink on a live stream while appending triggers a fresh full parse (never reuses
    // prefix blocks parsed under the other autolink mode) and updates earlier settled blocks.
    struct LiveToggle {
        src: String,
        autolink: bool,
    }
    let mut live = Runtime::new(
        LiveToggle {
            src: "Settled https://toggle-live.example here.\n\nTail line 1\n".into(),
            autolink: true,
        },
        |s: &LiveToggle, _: &mut Cx<LiveToggle>| {
            col().w(480.0).child(
                Markdown::new(s.src.clone())
                    .streaming(true)
                    .autolink(s.autolink)
                    .on_link(|_: &mut LiveToggle, _| {})
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 400.0),
        Env::new(true, 1.0),
    );
    live.frame(0.0);
    assert!(live.find("https://toggle-live.example").is_some(), "autolink(true) links bare URL");

    let p0 = PARSES.get();
    reset_block_builds();
    live.update(|s, tx| {
        tx.instant();
        s.autolink = false;
        s.src.push_str("Tail line 2\n");
    });
    live.frame(1.0 / 60.0);
    let p1 = PARSES.get();
    assert_eq!((p1.0 - p0.0, p1.1 - p0.1), (1, 0), "toggling autolink forces a fresh full parse");
    assert!(block_builds() > 0, "settled earlier block rebuilds under new autolink mode");
    assert!(live.find("https://toggle-live.example").is_none(), "toggling autolink(false) unlinks bare URL");

    // Non-streaming autolink(false) with on_link (skips whole-doc El memo) hits CACHE on redraw.
    struct Redraw {
        tick: usize,
    }
    const SETTLED_SRC: &str = "Redraw cache check https://cached-settled.example and [ok](https://ok.example).";
    let mut redraw = Runtime::new(
        Redraw { tick: 0 },
        |_: &Redraw, _: &mut Cx<Redraw>| {
            col().w(480.0).child(
                Markdown::new(SETTLED_SRC)
                    .autolink(false)
                    .on_link(|_: &mut Redraw, _| {})
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 200.0),
        Env::new(true, 1.0),
    );
    redraw.frame(0.0);
    let p0 = PARSES.get();
    let b0 = parser::PARSED_BYTES.get();
    redraw.update(|s, tx| {
        tx.instant();
        s.tick += 1;
    });
    redraw.frame(1.0 / 60.0);
    assert_eq!(PARSES.get(), p0, "settled autolink(false) redraw hits CACHE without reparsing");
    assert_eq!(parser::PARSED_BYTES.get(), b0, "settled autolink(false) redraw parses 0 bytes");
}

#[test]
fn autolink_false_late_reference_definition_falls_back_to_full_parse() {
    let prefix = "See [guide] and https://plain-ref.example.\n\nMiddle paragraph.\n\nTail paragraph.";
    let full = format!("{prefix}\n\n[guide]: https://resolved.example");

    let no_auto = Dialect { autolink: false, ..Dialect::default() };
    // Streaming: appending a reference definition must fall back to a whole parse and resolve [guide].
    let _ = stream_cached_with_meta(prefix, no_auto);
    let p0 = PARSES.get();
    let ((s_blocks, s_sources, s_tasks, s_starts, s_maps), _) = stream_cached_with_meta(&full, no_auto);
    let p1 = PARSES.get();
    assert_eq!((p1.0 - p0.0, p1.1 - p0.1), (1, 0), "late reference definition triggers whole parse in STREAMS");
    let (ws_blocks, ws_sources, ws_tasks, _, ws_starts, ws_maps) = parse_streaming_with(&full, no_auto);
    assert_eq!(*s_blocks, ws_blocks);
    assert_eq!((&s_sources[..], &s_tasks[..], &s_starts[..], &s_maps[..]), (&ws_sources[..], &ws_tasks[..], &ws_starts[..], &ws_maps[..]));
    let Block::Para(p) = &s_blocks[0] else { panic!("{s_blocks:?}") };
    assert_eq!(
        p.links.iter().map(|(a, z, u)| (&p.text[*a..*z], u.as_str())).collect::<Vec<_>>(),
        [("guide", "https://resolved.example")],
        "reference link resolves while bare URL stays plain"
    );

    // Settled: same fallback and resolution in CACHE.
    let _ = doc_cached_with_meta(prefix, no_auto);
    let p0 = PARSES.get();
    let ((d_blocks, d_sources, d_tasks, d_starts, d_maps), _) = doc_cached_with_meta(&full, no_auto);
    let p1 = PARSES.get();
    assert_eq!((p1.0 - p0.0, p1.1 - p0.1), (1, 0), "late reference definition triggers whole parse in CACHE");
    let (wd_blocks, wd_sources, wd_tasks, _, wd_starts, wd_maps) = parse_doc_with(&full, no_auto);
    assert_eq!(*d_blocks, wd_blocks);
    assert_eq!((&d_sources[..], &d_tasks[..], &d_starts[..], &d_maps[..]), (&wd_sources[..], &wd_tasks[..], &wd_starts[..], &wd_maps[..]));
}

fn para_links_with(src: &str, dialect: Dialect) -> Vec<(String, String)> {
    let blocks = parse_with(src, dialect);
    let mut out = Vec::new();
    for b in blocks {
        if let Block::Para(inl) = b {
            for (a, z, u) in &inl.links {
                out.push((inl.text[*a..*z].to_owned(), u.clone()));
            }
        }
    }
    out
}

fn assert_link_spans_match(blocks: &[Block], src: &str) {
    fn check(inl: &Inline, src: &str) {
        let from_spans: Vec<(usize, usize)> = inl
            .spans
            .iter()
            .filter(|(_, _, st)| matches!(st, Style::Link))
            .map(|&(a, b, _)| (a as usize, b as usize))
            .collect();
        let from_links: Vec<(usize, usize)> = inl.links.iter().map(|&(a, b, _)| (a, b)).collect();
        assert_eq!(from_spans, from_links, "Style::Link spans match links order for {src:?}");
        for &(a, b, _) in &inl.links {
            assert!(a < b && b <= inl.text.len(), "valid bounds {a}..{b} in {:?}", inl.text);
            assert!(inl.text.is_char_boundary(a) && inl.text.is_char_boundary(b));
        }
    }
    for b in blocks {
        match b {
            Block::Para(inl) | Block::Heading(_, inl) => check(inl, src),
            Block::List { items, .. } => {
                for item in items {
                    assert_link_spans_match(item, src);
                }
            }
            Block::Quote(inner) => assert_link_spans_match(inner, src),
            Block::Table(t) => {
                for c in &t.head {
                    check(c, src);
                }
                for r in &t.rows {
                    for c in r {
                        check(c, src);
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn autolink_code_matches_whole_span_embedded_ipv6_and_balanced_delimiters() {
    let code_on = Dialect::new().autolink_code(true);
    for (src, want) in [
        ("`https://github.com/anomalyco/rune/pull/6513`", vec!["https://github.com/anomalyco/rune/pull/6513"]),
        ("`http://localhost:3000/api`", vec!["http://localhost:3000/api"]),
        ("`HTTP://EXAMPLE.COM/Path`", vec!["HTTP://EXAMPLE.COM/Path"]),
        ("`curl -fsSL https://opencode.ai/install | bash`", vec!["https://opencode.ai/install"]),
        ("`fetch('https://api.example.com/v1?x=1#top')`", vec!["https://api.example.com/v1?x=1#top"]),
        ("`fetch(\"https://api.example.com/v2\")`", vec!["https://api.example.com/v2"]),
        ("`{'url':'https://example.com/a','m':'GET'}`", vec!["https://example.com/a"]),
        (
            "`{'a':'https://a.example','b':'https://b.example'}`",
            vec!["https://a.example", "https://b.example"],
        ),
        (
            "`https://en.wikipedia.org/wiki/Murphy's_law`",
            vec!["https://en.wikipedia.org/wiki/Murphy's_law"],
        ),
        (
            "`(https://en.wikipedia.org/wiki/Rust_(programming_language))`",
            vec!["https://en.wikipedia.org/wiki/Rust_(programming_language)"],
        ),
        ("`http://[::1]`", vec!["http://[::1]"]),
        ("`http://[::1]:3000/api`", vec!["http://[::1]:3000/api"]),
        ("`http://[2001:db8::1]:8080/health`", vec!["http://[2001:db8::1]:8080/health"]),
        ("`https://example.com/a.`", vec!["https://example.com/a"]),
        ("`https://example.com/a,`", vec!["https://example.com/a"]),
        ("`https://example.com/a;`", vec!["https://example.com/a"]),
        ("`https://example.com/a:`", vec!["https://example.com/a"]),
        ("`https://example.com/a!`", vec!["https://example.com/a"]),
        ("`https://example.com/a?`", vec!["https://example.com/a"]),
        ("`{https://example.com}`", vec!["https://example.com"]),
        ("`<https://example.com/wrapped>`", vec!["https://example.com/wrapped"]),
        ("`<span>https://example.com/tag</span>`", vec!["https://example.com/tag"]),
        (
            "`https://github.com/anomalyco/rune/compare/dev...main`",
            vec!["https://github.com/anomalyco/rune/compare/dev...main"],
        ),
        (
            "`curl https://a.example/x, https://b.example/y;`",
            vec!["https://a.example/x", "https://b.example/y"],
        ),
    ] {
        let expected: Vec<(String, String)> = want.into_iter().map(|u| (u.to_owned(), u.to_owned())).collect();
        assert_eq!(para_links_with(src, code_on), expected, "autolink_code(true) for {src:?}");
        assert!(para_links_with(src, Dialect::default()).is_empty(), "default keeps {src:?} plain");
        assert_link_spans_match(&parse_with(src, code_on), src);
    }
}

#[test]
fn autolink_code_rejects_placeholders_ellipses_unsafe_schemes_bare_www_and_blocks() {
    let code_on = Dialect::new().autolink_code(true);
    for src in [
        "`www.example.com`",
        "`javascript:alert(1)`",
        "`data:text/html,<script>alert(1)</script>`",
        "`file:///etc/hosts`",
        "`mailto:user@example.com`",
        "`vbscript:msgbox(1)`",
        "`https://example.com/<id>`",
        "`http://host:<port>`",
        "`http://<host>:8080/api`",
        "`https://example.com/{id}`",
        "`https://example.com/${id}`",
        "`https://example.com/$id`",
        "`https://$HOST/api`",
        "``https://example.com/`cmd` ``",
        "`https://example.com/...`",
        "`https://example.com/...,`",
        "`https://example.com/...;`",
        "`(https://example.com/...),`",
        "`https://example.com/…`",
        "`https://example.com/…,`",
        "`(https://example.com/...)`",
        "`http://...`",
        "`https://*.example.com`",
        "`http://user:pass@example.com`",
        "`http://[placeholder]/api`",
        "`http://[::1]:<port>`",
        "`http://[::1]:`",
        "`http://[::1]:,`",
        "`(http://[::1]:)`",
        "`http://localhost:`",
        "`https://example.com:`",
        "`foohttps://example.com`",
        "`my_http://example.com`",
        "`https://`",
        "```\nhttps://in.fence.example\n```",
        "    https://in.indented.example\n",
    ] {
        let blocks = parse_with(src, code_on);
        for b in &blocks {
            if let Block::Para(inl) = b {
                assert!(inl.links.is_empty(), "must not autolink {src:?}, got {:?}", inl.links);
            }
        }
    }
}

#[test]
fn autolink_code_preserves_outer_links_orders_mixed_links_and_works_across_containers() {
    let code_on = Dialect::new().autolink_code(true);
    let code_only = Dialect::new().autolink(false).autolink_code(true);

    // Explicit outer link wrapping an inline-code URL keeps the outer destination untouched.
    assert_eq!(
        para_links_with("[`https://foo.com`](https://bar.com)", code_on),
        vec![("\u{2066}https://foo.com\u{2069}".into(), "https://bar.com".into())]
    );
    assert_link_spans_match(&parse_with("[`https://foo.com`](https://bar.com)", code_on), "outer");

    // Inline-code URL before a prose URL keeps `inl.links` and `Style::Link` spans sorted.
    let mixed = "Run `https://first.example` then visit https://second.example and [third](https://third.example).";
    assert_eq!(
        para_links_with(mixed, code_on),
        vec![
            ("https://first.example".into(), "https://first.example".into()),
            ("https://second.example".into(), "https://second.example".into()),
            ("third".into(), "https://third.example".into()),
        ]
    );
    assert_link_spans_match(&parse_with(mixed, code_on), mixed);

    // `autolink(false).autolink_code(true)` links inline-code URLs while leaving bare prose plain.
    assert_eq!(
        para_links_with(mixed, code_only),
        vec![
            ("https://first.example".into(), "https://first.example".into()),
            ("third".into(), "https://third.example".into()),
        ]
    );
    assert_link_spans_match(&parse_with(mixed, code_only), mixed);

    // Works in headings, lists, quotes, and tables.
    let doc = concat!(
        "# See `https://head.example`\n\n",
        "- Run `curl https://list.example/sh`\n\n",
        "> Check `https://quote.example/q`\n\n",
        "| Link |\n| --- |\n| `https://table.example/t` |\n",
    );
    let blocks = parse_with(doc, code_on);
    assert_link_spans_match(&blocks, doc);
    let Block::Heading(_, h) = &blocks[0] else { panic!("{blocks:?}") };
    assert_eq!(h.links.iter().map(|(_, _, u)| u.as_str()).collect::<Vec<_>>(), ["https://head.example"]);
    let Block::List { items, .. } = &blocks[1] else { panic!("{blocks:?}") };
    let Block::Para(li) = &items[0][0] else { panic!("{items:?}") };
    assert_eq!(li.links.iter().map(|(_, _, u)| u.as_str()).collect::<Vec<_>>(), ["https://list.example/sh"]);
    let Block::Quote(q) = &blocks[2] else { panic!("{blocks:?}") };
    let Block::Para(qp) = &q[0] else { panic!("{q:?}") };
    assert_eq!(qp.links.iter().map(|(_, _, u)| u.as_str()).collect::<Vec<_>>(), ["https://quote.example/q"]);
    let Block::Table(t) = &blocks[3] else { panic!("{blocks:?}") };
    assert_eq!(t.rows[0][0].links.iter().map(|(_, _, u)| u.as_str()).collect::<Vec<_>>(), ["https://table.example/t"]);
}

#[test]
fn autolink_code_streaming_char_by_char_parity_and_dialect_cache_isolation() {
    let src = "See `https://github.com/anomalyco/rune/pull/6513` and `curl -fsSL https://opencode.ai/install | bash` plus [`https://foo.com`](https://bar.com).";
    let code_on = Dialect::new().autolink_code(true);
    let code_off = Dialect::default();

    for (byte_idx, ch) in src.char_indices() {
        let end = byte_idx + ch.len_utf8();
        let prefix = &src[..end];
        let streamed = parse_streaming_with(prefix, code_on).0;
        assert_link_spans_match(&streamed, prefix);
        let ((cached, ..), _) = stream_cached_with_meta(prefix, code_on);
        assert_eq!(*cached, streamed, "cached streaming prefix {prefix:?} matches direct parse");
    }

    let full_stream = parse_streaming_with(src, code_on).0;
    let full_static = parse_doc_with(src, code_on).0;
    assert_eq!(full_stream, full_static, "finished stream equals non-streaming parse");

    // Ordinary prose autolinking stays 100% unchanged for bracketed IPv6 when `autolink_code` is off.
    for prose_ipv6 in ["Visit http://[::1] now.", "Visit http://[::1]:3000/api now."] {
        assert!(
            para_links_with(prose_ipv6, Dialect::default()).is_empty(),
            "prose autolink must remain unchanged for {prose_ipv6:?}"
        );
        assert!(
            para_links_with(prose_ipv6, code_on).is_empty(),
            "prose IPv6 outside backticks stays plain even with autolink_code(true): {prose_ipv6:?}"
        );
    }

    // Cache isolates `autolink_code(false)` vs `autolink_code(true)` on identical source.
    let ((off_blocks, ..), _) = doc_cached_with_meta(src, code_off);
    let ((on_blocks, ..), _) = doc_cached_with_meta(src, code_on);
    let Block::Para(off_p) = &off_blocks[0] else { panic!() };
    let Block::Para(on_p) = &on_blocks[0] else { panic!() };
    assert_eq!(off_p.links.len(), 1, "only explicit outer link when autolink_code is false");
    assert_eq!(on_p.links.len(), 3, "both inline-code URLs plus outer link when autolink_code is true");
}

fn run_inline(
    text: &str,
    spans: Vec<(u32, u32, Style)>,
    images: &[(usize, usize)],
    prose: bool,
    code: bool,
) -> Vec<(String, String)> {
    let mut inl = Inline { text: text.to_owned(), spans, links: Vec::new() };
    super::autolink_inline(&mut inl, images, prose, code);
    inl.links.iter().map(|(a, b, u)| (inl.text[*a..*b].to_owned(), u.clone())).collect()
}

#[test]
fn swar_anchor_alignment_utf8_and_case_sensitivity() {
    for (url, dest) in [
        ("https://ex.com", "https://ex.com"),
        ("hTtPs://ex.com/a", "hTtPs://ex.com/a"),
        ("HTTP://ex.com", "HTTP://ex.com"),
        ("www.ex.com", "http://www.ex.com"),
    ] {
        assert_eq!(para_links(url), vec![(url.to_owned(), dest.to_owned())], "offset 0: {url}");
        for pad in 0..=16 {
            let src = format!("{} {url}", "x".repeat(pad));
            assert_eq!(para_links(&src), vec![(url.to_owned(), dest.to_owned())], "pad={pad} url={url}");
        }
    }
    let code_on = Dialect::new().autolink_code(true);
    for pad in 0..=16 {
        let src = format!("`{} http://[2001:db8::1]:8080/ok`", "x".repeat(pad));
        let want = "http://[2001:db8::1]:8080/ok".to_owned();
        assert_eq!(para_links_with(&src, code_on), vec![(want.clone(), want)], "code ipv6 pad={pad}");
    }
    for glyph in ["é", "中", "🦀"] {
        for count in 1..=5 {
            let prefix = glyph.repeat(count);
            for (url, dest) in [("hTtPs://ex.com", "hTtPs://ex.com"), ("www.ex.com", "http://www.ex.com")] {
                let src = format!("{prefix}{url}");
                assert_eq!(para_links(&src), vec![(url.to_owned(), dest.to_owned())], "utf8 {src:?}");
            }
        }
    }
    for upper in ["WWW.example.com", "Www.example.com", "wWw.example.com"] {
        assert!(para_links(upper).is_empty(), "www. must remain lowercase: {upper}");
    }
}

#[test]
fn swar_false_anchors_overlaps_brackets_and_excluded_ranges() {
    for plain in [
        ":::",
        "...",
        "://://example.com",
        "http:example.com",
        "https:/example.com",
        "www:example.com",
        "ww.example.com",
        "ftp://example.com",
        "std::fmt::Display",
    ] {
        assert!(para_links(plain).is_empty(), "false anchor stayed plain: {plain:?}");
    }
    assert_eq!(
        para_links("http://http://example.com"),
        vec![("http://example.com".into(), "http://example.com".into())]
    );
    assert_eq!(
        para_links("https://https://example.com"),
        vec![("https://example.com".into(), "https://example.com".into())]
    );
    assert_eq!(
        para_links("http://www.example.com"),
        vec![("http://www.example.com".into(), "http://www.example.com".into())]
    );
    assert_eq!(
        para_links("https://a.example/www."),
        vec![("https://a.example/www".into(), "https://a.example/www".into())]
    );
    let code_on = Dialect::new().autolink_code(true);
    assert!(para_links_with("`http://http://example.com`", code_on).is_empty());

    // Fused bracket counting matches balanced pairs and trims excess closers.
    for (src, want) in [
        ("(https://ex.com/a(b)))", "https://ex.com/a(b)"),
        ("[https://ex.com/a[1]]]", "https://ex.com/a[1]"),
        ("{https://ex.com/a{0}}}", "https://ex.com/a{0}"),
        ("{{{https://ex.com/a}}}", "https://ex.com/a"),
    ] {
        assert_eq!(run_inline(src, Vec::new(), &[], true, false), vec![(want.into(), want.into())]);
    }
    for (src, want) in [
        ("(https://ex.com/a(b)))", vec![("https://ex.com/a(b)".into(), "https://ex.com/a(b)".into())]),
        ("[https://ex.com/a[1]]]", vec![("https://ex.com/a[1]".into(), "https://ex.com/a[1]".into())]),
        ("{{{https://ex.com/a}}}", vec![("https://ex.com/a".into(), "https://ex.com/a".into())]),
        ("{https://ex.com/a{0}}}", Vec::new()),
    ] {
        let len = src.len() as u32;
        assert_eq!(run_inline(src, vec![(0, len, Style::Code)], &[], false, true), want);
    }

    // Anchors split across excluded ranges must never match backward into excluded text.
    assert!(run_inline("http://example.com", vec![(0, 4, Style::Code)], &[], true, false).is_empty());
    assert!(run_inline("https://example.com", vec![(0, 5, Style::Math)], &[], true, true).is_empty());
    assert!(run_inline("www.example.com", vec![], &[(0, 3)], true, false).is_empty());
    assert_eq!(
        run_inline(
            "http://[::1]:8080/a http://[::1]:9090/b",
            vec![(0, 19, Style::Code), (0, 19, Style::Math), (20, 39, Style::Code)],
            &[],
            false,
            true,
        ),
        vec![("http://[::1]:9090/b".into(), "http://[::1]:9090/b".into())]
    );
    for b in 0u8..=127 {
        let c = b as char;
        assert_eq!(
            super::is_url_terminator(c),
            c.is_whitespace() || c.is_control() || matches!(b, b'<' | b'>' | b'"'),
            "ascii terminator mismatch for 0x{b:02X}"
        );
    }
}

#[test]
fn autolink_scratch_pool_skips_zero_url_and_honors_reentrancy_and_hooks() {
    use rune_core::rest_hooks::{run_thread_rest_hooks, run_thread_trim_hooks};

    run_thread_rest_hooks();
    assert!(super::autolink_scratch_stats().is_none());

    // Blocks without HTTP(S) or lowercase `www.` anchors skip TLS completely.
    assert!(run_inline("Plain: text... WWW.EX.COM ftp://ex.com", vec![(0, 5, Style::Code)], &[], true, true).is_empty());
    assert!(super::autolink_scratch_stats().is_none());
    assert!(run_inline("https://ex.com", Vec::new(), &[], false, false).is_empty());
    assert!(super::autolink_scratch_stats().is_none());

    // Real `autolink_inline` call warms the pool and drains `found` (no owned `String`s pinned).
    assert_eq!(
        run_inline(
            "https://a.ex https://b.ex",
            vec![(13, 25, Style::Code)],
            &[],
            true,
            true,
        ),
        vec![
            ("https://a.ex".into(), "https://a.ex".into()),
            ("https://b.ex".into(), "https://b.ex".into()),
        ]
    );
    let primed = super::autolink_scratch_stats().expect("pool primed after URL scan");
    assert_eq!(primed.map(|(len, _)| len), [0, 0, 0]);
    assert!(primed[2].1 > 0 && primed[2].1 <= super::MAX_RETAINED_CAP);

    // Re-entrant entry uses a fresh fallback while the slot is taken; `found` clears on return.
    super::with_autolink_scratch(|outer| {
        assert!(super::autolink_scratch_stats().is_none());
        outer.excluded.push((0, 2));
        outer.found.push((0, 5, "outer".into()));
        super::with_autolink_scratch(|inner| {
            assert!(inner.excluded.is_empty() && inner.merged_ex.is_empty() && inner.found.is_empty());
            inner.found.push((0, 5, "inner".into()));
        });
        assert_eq!(outer.found.len(), 1);
        let after_inner = super::autolink_scratch_stats().expect("inner parked scratch");
        assert_eq!(after_inner[2].0, 0, "inner found cleared before parking");
    });

    // Borrow contention falls back cleanly without panicking.
    super::AUTOLINK_SCRATCH
        .try_with(|cell| {
            let _held = cell.borrow_mut();
            super::with_autolink_scratch(|s| {
                s.excluded.reserve(8);
                s.found.push((0, 1, "busy".into()));
            });
        })
        .expect("TLS available");

    // Steady-state cap, active trim hook, and rest hook eviction.
    run_thread_rest_hooks();
    super::with_autolink_scratch(|s| {
        s.excluded.reserve(super::MAX_RETAINED_CAP + 64);
        s.merged_ex.reserve(super::MAX_RETAINED_CAP + 64);
        s.found.reserve(super::MAX_RETAINED_CAP + 64);
        s.found.push((0, 3, "pin".into()));
    });
    let warm = super::autolink_scratch_stats().expect("warm scratch parked");
    for (len, cap) in warm {
        assert_eq!(len, 0);
        assert!(cap > super::ACTIVE_TRIM_CAP && cap <= super::MAX_RETAINED_CAP, "warm cap={cap}");
    }
    let epoch = super::autolink_scratch_rest_epoch();
    run_thread_trim_hooks();
    assert_eq!(super::autolink_scratch_rest_epoch(), epoch.wrapping_add(1));
    let trimmed = super::autolink_scratch_stats().expect("trimmed scratch remains parked");
    for (len, cap) in trimmed {
        assert_eq!(len, 0);
        assert!(cap > 0 && cap <= super::ACTIVE_TRIM_CAP, "trimmed cap={cap}");
    }
    run_thread_rest_hooks();
    assert!(super::autolink_scratch_stats().is_none());

    // In-flight trim/rest bumps the epoch so the returning guard drops instead of parking stale scratch.
    for hook in [run_thread_trim_hooks as fn(), run_thread_rest_hooks as fn()] {
        super::with_autolink_scratch(|s| {
            s.excluded.reserve(16);
            hook();
        });
        assert!(super::autolink_scratch_stats().is_none());
    }
    run_thread_rest_hooks();
}
