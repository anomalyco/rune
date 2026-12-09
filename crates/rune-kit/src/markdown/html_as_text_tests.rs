//! Tests for `Markdown::html_as_text`: inline HTML, HTML blocks, code/autolink preservation,
//! highlights, copy/selection, parse/stream/memo cache separation, and live-stream toggling.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime};

use super::*;

fn blocks(src: &str, html_as_text: bool) -> Vec<Block> {
    parse_doc_with(src, Dialect { html_as_text, ..Dialect::default() }).0
}

fn find_by_suffix<T: 'static>(rt: &Runtime<T>, suffix: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

#[test]
fn default_drops_raw_html_and_opt_in_draws_inline_html_with_styles() {
    // Default (false) keeps dropping inline HTML and HTML blocks.
    assert_eq!(
        blocks("Replace <name> with **it**.", false),
        vec![Block::Para(Inline {
            text: "Replace  with it.".into(),
            spans: vec![(14, 16, Style::Strong)],
            links: Vec::new(),
        })],
    );
    assert_eq!(
        blocks("tail text <span>html</span>", false),
        vec![Block::Para(Inline { text: "tail text html".into(), ..Inline::default() })],
    );
    assert_eq!(
        blocks("<div>\nhello\n</div>\n\nafter", false),
        vec![Block::Para(Inline { text: "after".into(), ..Inline::default() })],
    );

    // Inline HTML draws as text in its line with surrounding styles.
    assert_eq!(
        blocks("Replace <name> with **it**.", true),
        vec![Block::Para(Inline {
            text: "Replace <name> with it.".into(),
            spans: vec![(20, 22, Style::Strong)],
            links: Vec::new(),
        })],
    );
    assert_eq!(
        blocks("tail text <span>html</span>", true),
        vec![Block::Para(Inline { text: "tail text <span>html</span>".into(), ..Inline::default() })],
    );

    // Surrounding inline styles (emphasis, strong, strike, link) wrap inline HTML.
    for (src, expected, style) in [
        ("*a <tag> b*", "a <tag> b", Style::Em),
        ("**a <tag> b**", "a <tag> b", Style::Strong),
        ("~~a <tag> b~~", "a <tag> b", Style::Strike),
        ("**<tag>**", "<tag>", Style::Strong),
    ] {
        let bs = blocks(src, true);
        let [Block::Para(inl)] = bs.as_slice() else { panic!("{bs:?}") };
        assert_eq!(inl.text, expected, "text for {src:?}");
        assert_eq!(inl.spans, vec![(0, expected.len() as u32, style)], "span for {src:?}");
    }

    let link_bs = blocks("[click <here>](https://example.com)", true);
    let [Block::Para(link_inl)] = link_bs.as_slice() else { panic!("{link_bs:?}") };
    assert_eq!(link_inl.text, "click <here>");
    assert_eq!(link_inl.links, vec![(0, 12, "https://example.com".into())]);
    assert_eq!(link_inl.spans, vec![(0u32, 12u32, Style::Link)]);

    // Headings, list items (bullet, task, in-progress [~]), block quotes, tables, image alt.
    let h_bs = blocks("# Title <v2>", true);
    assert_eq!(h_bs, vec![Block::Heading(1, Inline { text: "Title <v2>".into(), ..Inline::default() })]);

    let list_bs = blocks("- item <x>\n- [ ] task <y>\n- [~] active <z>", true);
    let [Block::List { items, .. }] = list_bs.as_slice() else { panic!("{list_bs:?}") };
    assert_eq!(items[0], vec![Block::Para(Inline { text: "item <x>".into(), ..Inline::default() })]);
    assert_eq!(items[1], vec![Block::Para(Inline { text: "task <y>".into(), ..Inline::default() })]);
    assert_eq!(items[2], vec![Block::Para(Inline { text: "active <z>".into(), ..Inline::default() })]);

    let q_bs = blocks("> quote <x>", true);
    assert_eq!(q_bs, vec![Block::Quote(vec![Block::Para(Inline { text: "quote <x>".into(), ..Inline::default() })])]);

    let t_bs = blocks("| <col> | val |\n|---|---|\n| a | <parcel_id> |", true);
    let [Block::Table(t)] = t_bs.as_slice() else { panic!("{t_bs:?}") };
    assert_eq!(t.head[0].text, "<col>");
    assert_eq!(t.rows[0][1].text, "<parcel_id>");

    // Streaming pending table header preserves inline HTML in cells.
    let pending = parse_doc_with("| <col> | <val> |", Dialect { html_as_text: true, ..Dialect::default() }).0;
    let [Block::Table(pt)] = pending.as_slice() else { panic!("{pending:?}") };
    assert_eq!(pt.head[0].text, "<col>");
    assert_eq!(pt.head[1].text, "<val>");

    // Image alt text containing inline HTML.
    let img_bs = blocks("![<alt>](pic.png)", true);
    assert_eq!(img_bs, vec![Block::Image { src: "pic.png".into(), alt: "<alt>".into(), title: String::new() }]);

    // Inline HTML immediately after an inline code span.
    let after_code = blocks("`foo`<bar>", true);
    let [Block::Para(ac)] = after_code.as_slice() else { panic!("{after_code:?}") };
    assert_eq!(unpadded(&ac.text), "foo<bar>");

    // Multi-line inline HTML turns line breaks (LF and CRLF) into spaces when hard_breaks(false)
    // and into newlines when hard_breaks(true), matching escaped soft breaks in paragraphs, quotes
    // and list items.
    let soft = Dialect::new().html_as_text(true);
    let hard = Dialect::new().html_as_text(true).hard_breaks(true);

    let ml_lf_soft = parse_doc_with("hello <span\nclass=\"a\">x</span> end", soft).0;
    let ml_crlf_soft = parse_doc_with("hello <span\r\nclass=\"a\">x</span> end", soft).0;
    assert_eq!(ml_lf_soft, ml_crlf_soft);
    let [Block::Para(ml_s)] = ml_lf_soft.as_slice() else { panic!("{ml_lf_soft:?}") };
    assert_eq!(ml_s.text, "hello <span class=\"a\">x</span> end");

    let ml_lf_hard = parse_doc_with("hello <span\nclass=\"a\">x</span> end", hard).0;
    let ml_crlf_hard = parse_doc_with("hello <span\r\nclass=\"a\">x</span> end", hard).0;
    assert_eq!(ml_lf_hard, ml_crlf_hard);
    let [Block::Para(ml_h)] = ml_lf_hard.as_slice() else { panic!("{ml_lf_hard:?}") };
    assert_eq!(ml_h.text, "hello <span\nclass=\"a\">x</span> end");

    let q_ml_soft = parse_doc_with("> hello <span\n> class=\"a\">x</span>", soft).0;
    assert_eq!(q_ml_soft, vec![Block::Quote(vec![Block::Para(Inline { text: "hello <span class=\"a\">x</span>".into(), ..Inline::default() })])]);
    let q_ml_hard = parse_doc_with("> hello <span\n> class=\"a\">x</span>", hard).0;
    assert_eq!(q_ml_hard, vec![Block::Quote(vec![Block::Para(Inline { text: "hello <span\nclass=\"a\">x</span>".into(), ..Inline::default() })])]);

    let l_ml_soft = parse_doc_with("- a <span\n  class=\"a\">x</span>", soft).0;
    assert_eq!(l_ml_soft, vec![Block::List { start: None, items: vec![vec![Block::Para(Inline { text: "a <span class=\"a\">x</span>".into(), ..Inline::default() })]] }]);
    let l_ml_hard = parse_doc_with("- a <span\n  class=\"a\">x</span>", hard).0;
    assert_eq!(l_ml_hard, vec![Block::List { start: None, items: vec![vec![Block::Para(Inline { text: "a <span\nclass=\"a\">x</span>".into(), ..Inline::default() })]] }]);

    // SpanMap keeps source ranges aligned across multi-line inline HTML in both modes.
    let ml_src = "hello <span\r\nclass=\"a\">x</span>";
    let cls_at = ml_src.find("class=\"a\"").unwrap();
    for (dialect, expected) in [(soft, "<span class=\"a\">"), (hard, "<span\nclass=\"a\">")] {
        let (bs, _, _, _, _, maps) = parse_doc_with(ml_src, dialect);
        let (Block::Para(p), BlockMap::Inline(m)) = (&bs[0], &maps[0]) else { panic!() };
        let r_cls = m.map_ranges(&[cls_at..cls_at + 9], &p.text);
        assert_eq!(r_cls.len(), 1);
        assert_eq!(&p.text[r_cls[0].clone()], "class=\"a\"");
        let r_tag = m.map_ranges(&[6..cls_at + 10], &p.text);
        assert_eq!(r_tag.len(), 1);
        assert_eq!(&p.text[r_tag[0].clone()], expected);
    }
}

#[test]
fn html_blocks_draw_as_multiline_paragraphs_and_preserve_code_and_autolinks() {
    // Multi-line HTML block (LF and CRLF) becomes a paragraph with line breaks kept.
    let lf = blocks("<div>\nhello\n</div>\n\nafter", true);
    let crlf = blocks("<div>\r\nhello\r\n</div>\r\n\r\nafter", true);
    assert_eq!(lf, crlf);
    assert_eq!(
        lf,
        vec![
            Block::Para(Inline { text: "<div>\nhello\n</div>".into(), ..Inline::default() }),
            Block::Para(Inline { text: "after".into(), ..Inline::default() }),
        ],
    );

    // HTML block at EOF without trailing newline, indented lines, blank line inside <pre>/comment,
    // and standalone type-7 tag on its own line.
    assert_eq!(
        blocks("<div>\n  <span>hi</span>\n</div>", true),
        vec![Block::Para(Inline { text: "<div>\n  <span>hi</span>\n</div>".into(), ..Inline::default() })],
    );
    assert_eq!(
        blocks("<pre>\na\n\nb\n</pre>", true),
        vec![Block::Para(Inline { text: "<pre>\na\n\nb\n</pre>".into(), ..Inline::default() })],
    );
    assert_eq!(
        blocks("<!--\na\n\nb\n-->", true),
        vec![Block::Para(Inline { text: "<!--\na\n\nb\n-->".into(), ..Inline::default() })],
    );
    assert_eq!(
        blocks("<name>\n\nafter", true),
        vec![
            Block::Para(Inline { text: "<name>".into(), ..Inline::default() }),
            Block::Para(Inline { text: "after".into(), ..Inline::default() }),
        ],
    );

    // HTML block inside a block quote and QuoteFrame::text.
    assert_eq!(
        blocks("> <div>\n> hello\n> </div>", true),
        vec![Block::Quote(vec![Block::Para(Inline { text: "<div>\nhello\n</div>".into(), ..Inline::default() })])],
    );
    let captured: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        captured.clone(),
        |cap: &Rc<RefCell<Vec<String>>>, _: &mut Cx<Rc<RefCell<Vec<String>>>>| {
            let cap = cap.clone();
            col().w(400.0).child(
                Markdown::new("> <div>\n> hello\n> </div>")
                    .html_as_text(true)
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
    assert_eq!(captured.borrow().as_slice(), ["<div>\nhello\n</div>"]);

    // HTML block inside a list item.
    assert_eq!(
        blocks("- intro\n  <div>\n  hello\n  </div>", true),
        vec![Block::List {
            start: None,
            items: vec![vec![
                Block::Para(Inline { text: "intro".into(), ..Inline::default() }),
                Block::Para(Inline { text: "<div>\nhello\n</div>".into(), ..Inline::default() }),
            ]],
        }],
    );

    // HTML block lays out across multiple visual lines in Runtime.
    let mut layout_rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let style = MarkdownStyle::neutral(true);
            col().w(480.0)
                .child(Markdown::new("single line").html_as_text(true).render(&style).key("one"))
                .child(Markdown::new("<div>\nhello\n</div>").html_as_text(true).render(&style).key("html"))
        },
        (480.0, 300.0),
        Env::new(true, 1.0),
    );
    layout_rt.frame(0.0);
    let one = find_by_suffix(&layout_rt, "one/b0");
    let html = find_by_suffix(&layout_rt, "html/b0");
    assert_eq!(html.text.as_deref().map(unpadded).as_deref(), Some("<div>\nhello\n</div>"));
    assert!(html.rect[3] > one.rect[3] * 2.0, "3-line HTML block should lay out taller: one={:?} html={:?}", one.rect, html.rect);

    // Code spans, code blocks, and <...> autolinks are unchanged.
    for src in [
        "`<name>`",
        "```html\n<div>\nhello\n</div>\n```",
        "    <div>\n    hello\n    </div>\n",
        "Visit <https://example.com> or <user@example.org>.",
    ] {
        assert_eq!(blocks(src, true), blocks(src, false), "unchanged for {src:?}");
    }
    let auto_bs = blocks("Visit <https://example.com> or <user@example.org>.", true);
    let [Block::Para(auto_inl)] = auto_bs.as_slice() else { panic!("{auto_bs:?}") };
    assert_eq!(
        auto_inl.links,
        vec![
            (6, 25, "https://example.com".into()),
            (29, 45, "user@example.org".into()),
        ],
    );

    #[cfg(feature = "math")]
    {
        let math_inline = blocks("Compute $x + 1$ for <name>.", true);
        let [Block::Para(mi)] = math_inline.as_slice() else { panic!("{math_inline:?}") };
        assert_eq!(mi.text, "Compute $x + 1$ for <name>.");
        assert_eq!(mi.spans, vec![(8u32, 15u32, Style::Math)]);

        let math_html_blk = blocks("<div>\n$x + 1$\n</div>", true);
        let [Block::Para(mh)] = math_html_blk.as_slice() else { panic!("{math_html_blk:?}") };
        assert_eq!(mh.text, "<div>\n$x + 1$\n</div>");
        assert!(mh.spans.is_empty(), "HTML block keeps literal text without math spans");
    }
}

#[test]
fn highlights_block_keys_and_copy_source_work_with_html_as_text() {
    // SpanMap maps highlights inside both inline HTML and CRLF HTML blocks accurately.
    let src_crlf = "Replace <name> here.\r\n\r\n<div>\r\nhello\r\n</div>\r\n";
    let name_at = src_crlf.find("<name>").unwrap();
    let hello_at = src_crlf.find("hello").unwrap();
    let div_at = src_crlf.find("<div>").unwrap();
    let (bs, _, _, _, starts, maps) = parse_doc_with(src_crlf, Dialect { html_as_text: true, ..Dialect::default() });
    assert_eq!(bs.len(), 2);
    assert_eq!(starts, vec![0, div_at]);
    let (Block::Para(p0), BlockMap::Inline(m0)) = (&bs[0], &maps[0]) else { panic!() };
    let (Block::Para(p1), BlockMap::Inline(m1)) = (&bs[1], &maps[1]) else { panic!() };
    let r0 = m0.map_ranges(&[name_at..name_at + 6], &p0.text);
    assert_eq!(r0.len(), 1);
    assert_eq!(&p0.text[r0[0].clone()], "<name>");
    let r1 = m1.map_ranges(&[hello_at..hello_at + 5], &p1.text);
    assert_eq!(r1.len(), 1);
    assert_eq!(&p1.text[r1[0].clone()], "hello");

    // block_keys binds to the HTML block's start offset, and highlights produce mark elements.
    let mut hl_rt = Runtime::new(
        (src_crlf, div_at, name_at, hello_at),
        |&(src, div, name, hello): &(&str, usize, usize, usize), _: &mut Cx<(&str, usize, usize, usize)>| {
            col().w(480.0).child(
                Markdown::new(src)
                    .html_as_text(true)
                    .block_keys([(div, "html-blk")])
                    .highlights([name..name + 6, hello..hello + 5])
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 300.0),
        Env::new(true, 1.0),
    );
    hl_rt.frame(0.0);
    assert_eq!(find_by_suffix(&hl_rt, "md/html-blk").text.as_deref().map(unpadded).as_deref(), Some("<div>\nhello\n</div>"));
    let marks = hl_rt.elements().into_iter().filter(|e| e.role == "mark").count();
    assert_eq!(marks, 2, "both inline HTML and HTML block highlights should render");

    // selectable(true): copy_source(false) copies drawn HTML text; copy_source(true) copies raw source.
    const COPY_SRC: &str = "Replace <name> with **it**.\n\n<div>\nhello\n</div>\n\nafter";
    let copy_all = |html_as_text: bool, copy_source: bool| {
        let mut rt = Runtime::new(
            (html_as_text, copy_source),
            |&(html, cs): &(bool, bool), _: &mut Cx<(bool, bool)>| {
                col().w(480.0).child(
                    Markdown::new(COPY_SRC)
                        .html_as_text(html)
                        .selectable(true)
                        .copy_source(cs)
                        .render(&MarkdownStyle::neutral(true))
                        .key("msg"),
                )
            },
            (480.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.update(|_, tx| tx.select_all_text("msg"));
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(1.0 / 60.0);
        clipboard.text().map(|t| t.to_string()).unwrap_or_default()
    };
    assert_eq!(copy_all(true, true), COPY_SRC);
    assert_eq!(copy_all(true, false), "Replace <name> with it.\n\n<div>\nhello\n</div>\n\nafter");
    assert_eq!(copy_all(false, false), "Replace  with it.\n\nafter");
}

#[test]
fn parse_cache_memo_and_streaming_keep_dialects_separate_and_incremental() {
    const SRC: &str = "Unique html cache <name>\nline two\n\n<div>\nhello\n</div>";

    // Side-by-side in one commit: both modes render independently and stay in CACHE.
    let mut both = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let style = MarkdownStyle::neutral(true);
            col().w(480.0)
                .child(Markdown::new(SRC).html_as_text(false).render(&style).key("off"))
                .child(Markdown::new(SRC).html_as_text(true).render(&style).key("on"))
        },
        (480.0, 400.0),
        Env::new(true, 1.0),
    );
    both.frame(0.0);
    assert_eq!(find_by_suffix(&both, "off/b0").text.as_deref().map(unpadded).as_deref(), Some("Unique html cache  line two"));
    assert!(both.elements().iter().all(|e| !e.path.ends_with("off/b1")), "HTML block dropped when off");
    assert_eq!(find_by_suffix(&both, "on/b0").text.as_deref().map(unpadded).as_deref(), Some("Unique html cache <name> line two"));
    assert_eq!(find_by_suffix(&both, "on/b1").text.as_deref().map(unpadded).as_deref(), Some("<div>\nhello\n</div>"));
    CACHE.with_borrow(|c| {
        assert!(c.peek(SRC, Dialect::default()).is_some(), "off mode cached");
        assert!(c.peek(SRC, Dialect { html_as_text: true, ..Dialect::default() }).is_some(), "on mode cached");
    });

    // Toggling html_as_text on a live non-streaming Runtime invalidates whole-doc memo (RENDERS).
    struct Toggle { html: bool }
    let mut rt = Runtime::new(
        Toggle { html: false },
        |s: &Toggle, _: &mut Cx<Toggle>| {
            col().w(480.0).child(
                Markdown::new("Toggle <tag> here.")
                    .html_as_text(s.html)
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 200.0),
        Env::new(true, 1.0),
    );
    RENDERS.with(|n| n.set(0));
    rt.frame(0.0);
    let r0 = RENDERS.with(Cell::get);
    assert_eq!(find_by_suffix(&rt, "md/b0").text.as_deref().map(unpadded).as_deref(), Some("Toggle  here."));

    rt.update(|s, tx| { tx.instant(); s.html = true; });
    rt.frame(1.0 / 60.0);
    assert!(RENDERS.with(Cell::get) > r0, "toggling html_as_text must miss whole-doc memo");
    assert_eq!(find_by_suffix(&rt, "md/b0").text.as_deref().map(unpadded).as_deref(), Some("Toggle <tag> here."));

    // Prefix-by-prefix parity across all 8 (autolink, hard_breaks, html_as_text) combinations.
    let doc = concat!(
        "Replace <name> and https://bare.example\nline two.\n\n",
        "<div>\nhello\n</div>\n\n",
        "- item <span>ok</span>\n  more\n\n",
        "tail <tag> *open",
    );
    let combos: Vec<Dialect> = [true, false]
        .into_iter()
        .flat_map(|autolink| {
            [false, true].into_iter().flat_map(move |hard_breaks| {
                [false, true].into_iter().map(move |html_as_text| Dialect { autolink, hard_breaks, html_as_text, ..Dialect::default() })
            })
        })
        .collect();
    for end in (1..=doc.len()).filter(|&i| doc.is_char_boundary(i)) {
        let src = &doc[..end];
        for &dialect in &combos {
            let ((sb, ss, st, sst, sm), _) = stream_cached_with_meta(src, dialect);
            let (wsb, wss, wst, _, wsst, wsm) = parse_streaming_with(src, dialect);
            assert_eq!(*sb, wsb, "stream blocks mismatch ({dialect:?}) for {src:?}");
            assert_eq!((&ss[..], &st[..], &sst[..], &sm[..]), (&wss[..], &wst[..], &wsst[..], &wsm[..]));

            let ((db, ds, dt, dst, dm), _) = doc_cached_with_meta(src, dialect);
            let (wdb, wds, wdt, _, wdst, wdm) = parse_doc_with(src, dialect);
            assert_eq!(*db, wdb, "doc blocks mismatch ({dialect:?}) for {src:?}");
            assert_eq!((&ds[..], &dt[..], &dst[..], &dm[..]), (&wds[..], &wdt[..], &wdst[..], &wdm[..]));
        }
    }

    // Streaming append with html_as_text(true) reparses only the trailing block and keeps settled blocks memoised.
    struct Live { src: String, html: bool }
    let base = "Settled <one> block.\n\n<div>\nsettled\n</div>\n\nTail <two> line 1\n";
    let mut live = Runtime::new(
        Live { src: base.into(), html: true },
        |s: &Live, _: &mut Cx<Live>| {
            col().w(480.0).child(
                Markdown::new(s.src.clone())
                    .streaming(true)
                    .html_as_text(s.html)
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 400.0),
        Env::new(true, 1.0),
    );
    live.frame(0.0);
    assert_eq!(find_by_suffix(&live, "md/b0").text.as_deref().map(unpadded).as_deref(), Some("Settled <one> block."));
    assert_eq!(find_by_suffix(&live, "md/b1").text.as_deref().map(unpadded).as_deref(), Some("<div>\nsettled\n</div>"));

    let p0 = PARSES.get();
    let rb0 = REPARSED_BLOCKS.get();
    reset_block_builds();
    live.update(|s, tx| { tx.instant(); s.src.push_str("Tail <three> line 2\n"); });
    live.frame(1.0 / 60.0);
    let p1 = PARSES.get();
    assert_eq!((p1.0 - p0.0, p1.1 - p0.1), (0, 1), "append uses incremental tail parse");
    assert_eq!(REPARSED_BLOCKS.get() - rb0, 1, "only trailing block reparsed");
    assert_eq!(block_builds(), 0, "settled earlier blocks stay memoised");
    assert_eq!(find_by_suffix(&live, "md/b2").text.as_deref().map(unpadded).as_deref(), Some("Tail <two> line 1 Tail <three> line 2"));

    // Toggling html_as_text on a live stream while appending triggers a fresh full parse and updates settled blocks.
    let p_before = PARSES.get();
    reset_block_builds();
    live.update(|s, tx| {
        tx.instant();
        s.html = false;
        s.src.push_str("more\n");
    });
    live.frame(1.0 / 60.0);
    let p_after = PARSES.get();
    assert_eq!((p_after.0 - p_before.0, p_after.1 - p_before.1), (1, 0), "toggling html_as_text forces full parse");
    assert!(block_builds() > 0, "settled blocks rebuild when dialect toggles");
    assert_eq!(find_by_suffix(&live, "md/b0").text.as_deref().map(unpadded).as_deref(), Some("Settled  block."));
    assert_eq!(find_by_suffix(&live, "md/b1").text.as_deref().map(unpadded).as_deref(), Some("Tail  line 1 Tail  line 2 more"));
}

#[test]
fn find_and_rendered_support_dialect_without_changing_defaults_and_share_cache() {
    let src = "Replace <name> with **it**.\r\n\r\n<div>\r\nhello\r\n</div>\r\n\r\nafter";
    let name_at = src.find("<name>").unwrap();
    let div_at = src.find("<div>").unwrap();
    let hello_at = src.find("hello").unwrap();
    let html_dialect = Dialect::new().html_as_text(true);

    // Default find / Rendered::new keep dropping raw HTML (defaults do not move).
    assert!(find(src, "<name>", Case::Insensitive).is_empty(), "default find drops inline HTML");
    assert!(Markdown::find(src, "hello", Case::Insensitive).is_empty(), "default Markdown::find drops HTML block");
    let rendered_default = Rendered::new(src);
    assert!(rendered_default.find(src, "<name>", Case::Insensitive).is_empty());
    assert_eq!(rendered_default.texts().collect::<Vec<_>>(), ["Replace  with it.", "after"]);

    // Dialect-aware find_with / Markdown::find_with / Rendered::new_with match inline HTML and HTML blocks.
    let name_matches = find_with(src, "<name>", Case::Sensitive, html_dialect);
    assert_eq!(name_matches, vec![vec![name_at..name_at + 6]]);
    assert_eq!(Markdown::find_with(src, "hello", Case::Insensitive, html_dialect), vec![vec![hello_at..hello_at + 5]]);
    let crlf_multi = find_with(src, "<div>\nhello", Case::Sensitive, html_dialect);
    assert_eq!(crlf_multi, vec![vec![div_at..div_at + 5, div_at + 6..hello_at + 5]]);
    let lf_src = "<div>\nhello\n</div>";
    assert_eq!(find_with(lf_src, "<div>\nhello", Case::Sensitive, html_dialect), vec![vec![0..11]]);
    let cross_matches = find_with(src, "Replace <name> with it", Case::Sensitive, html_dialect);
    assert_eq!(cross_matches, vec![vec![0..20, 22..24]]);

    let rendered_html = Rendered::new_with(src, html_dialect);
    assert_eq!(rendered_html.texts().collect::<Vec<_>>(), ["Replace <name> with it.", "<div>\nhello\n</div>", "after"]);
    assert_eq!(rendered_html.find(src, "<name>", Case::Sensitive), name_matches);

    // Matches from find_with highlight on a Markdown view with html_as_text(true) and share CACHE.
    let cache_src = "Cache share search <placeholder> here.\n\n<div>\nblock text\n</div>";
    let mut rt = Runtime::new(
        cache_src,
        |&s: &&str, _: &mut Cx<&str>| {
            let matches = find_with(s, "<placeholder>", Case::Sensitive, Dialect::new().html_as_text(true));
            col().w(480.0).child(
                Markdown::new(s)
                    .html_as_text(true)
                    .highlights(matches)
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (480.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.elements().into_iter().filter(|e| e.role == "mark").count(), 1);

    // Both find_with and Rendered::new_with reuse the already-cached html_as_text parse.
    let p0 = PARSES.get();
    let found = find_with(cache_src, "block text", Case::Sensitive, html_dialect);
    assert_eq!(found.len(), 1);
    let rendered = Rendered::new_with(cache_src, html_dialect);
    assert_eq!(rendered.find(cache_src, "<placeholder>", Case::Sensitive).len(), 1);
    assert_eq!(PARSES.get(), p0, "find_with and Rendered::new_with must share CACHE with Markdown");
}
