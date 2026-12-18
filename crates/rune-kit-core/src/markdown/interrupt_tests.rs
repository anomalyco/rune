use super::super::cache::stream_cached;
use super::super::parser::parse_doc;
use super::super::*;

const JUICE: &str = "**More useful**\n1. **Run it live.** Real numbers.\n2. **Hands-on.** Press `e`.\n\n**More juice**\n4. **Hash ripple.** A changed hash scrambles.\n5. **Panels that carry over.** The panel stays put.\n8. **Motion with weight.** Panels spring in.\n\n**My pick:** 1, 2 and 4.";

fn texts(blocks: &[Block]) -> Vec<String> {
    blocks
        .iter()
        .map(|b| match b {
            Block::Para(i) => i.text.clone(),
            Block::List { items, .. } => format!("{}", items.len()),
            _ => String::new(),
        })
        .collect()
}

fn item_text(b: &Block, n: usize) -> &str {
    let Block::List { items, .. } = b else { panic!("not a list: {b:?}") };
    let Block::Para(i) = &items[n][0] else { panic!("item {n} isn't text") };
    &i.text
}

#[test]
fn numbered_lines_after_a_heading_line_are_a_list() {
    let blocks = parse(JUICE);
    assert_eq!(texts(&blocks), ["More useful", "2", "More juice", "3", "My pick: 1, 2 and 4."]);
    let Block::List { start, .. } = &blocks[3] else { unreachable!() };
    assert_eq!(*start, Some(4));
    assert_eq!(item_text(&blocks[3], 0), "Hash ripple. A changed hash scrambles.");
    assert_eq!(item_text(&blocks[3], 2), "Motion with weight. Panels spring in.");
    let Block::List { items, .. } = &blocks[3] else { unreachable!() };
    let Block::Para(first) = &items[0][0] else { unreachable!() };
    assert_eq!(&first.text[first.spans[0].0 as usize..first.spans[0].1 as usize], "Hash ripple.");
}

#[test]
fn item_text_maps_to_its_source() {
    let (_, _, _, _, _, maps) = parse_doc(JUICE, true);
    let BlockMap::List(items) = &maps[3] else { panic!("not a list map") };
    let BlockMap::Inline(map) = &items[0][0] else { panic!("not inline") };
    let entry = map.0.first().unwrap();
    assert_eq!(entry.out_start, 0);
    assert_eq!(&JUICE[entry.src()], "Hash ripple.");
}

#[test]
fn a_streamed_reply_reads_like_the_finished_one() {
    let mut last = None;
    for end in (1..=JUICE.len()).filter(|&i| JUICE.is_char_boundary(i)) {
        last = Some(stream_cached(&JUICE[..end]).0);
    }
    assert_eq!(*last.unwrap(), parse(JUICE));
}

#[test]
fn numbers_that_aren_t_list_markers_stay_text() {
    for src in ["Escaped\n4\\. not a list", "**Bold across\n4. lines**", "Bare\n4.", "Decimal\n4.5 points"] {
        let blocks = parse(src);
        assert!(matches!(blocks.as_slice(), [Block::Para(_)]), "{src:?} became {blocks:?}");
    }
}

#[test]
fn a_quoted_list_continues_too() {
    let blocks = parse("> Next\n> 3. three\n> 4. four");
    let [Block::Quote(inner)] = blocks.as_slice() else { panic!("{blocks:?}") };
    assert_eq!(texts(inner), ["Next", "2"]);
}

fn head_texts(t: &Table) -> Vec<String> {
    t.head
        .iter()
        .map(|c| super::super::parser::unpadded(&c.text))
        .collect()
}

fn row_texts(t: &Table) -> Vec<Vec<String>> {
    t.rows
        .iter()
        .map(|r| {
            r.iter()
                .map(|c| super::super::parser::unpadded(&c.text))
                .collect()
        })
        .collect()
}

fn has_table(blocks: &[Block]) -> bool {
    blocks.iter().any(|b| match b {
        Block::Table(_) => true,
        Block::Quote(inner) => has_table(inner),
        Block::List { items, .. } => items.iter().any(|it| has_table(it)),
        _ => false,
    })
}

fn assert_stream_and_doc_cache_parity(doc: &str) {
    use super::super::cache::doc_cached;
    use super::super::stream::parse_streaming;

    for end in (1..=doc.len()).filter(|&i| doc.is_char_boundary(i)) {
        let prefix = &doc[..end];
        let (sb, ss, st, sst, sm) = stream_cached(prefix);
        let (wsb, wss, wst, _, wsst, wsm) = parse_streaming(prefix, true);
        assert_eq!(*sb, wsb, "stream blocks mismatch at {prefix:?}");
        assert_eq!(
            (&ss[..], &st[..], &sst[..], &sm[..]),
            (&wss[..], &wst[..], &wsst[..], &wsm[..]),
            "stream meta mismatch at {prefix:?}"
        );

        let (db, ds, dt, dst, dm) = doc_cached(prefix);
        let (wdb, wds, wdt, _, wdst, wdm) = parse_doc(prefix, true);
        assert_eq!(*db, wdb, "doc blocks mismatch at {prefix:?}");
        assert_eq!(
            (&ds[..], &dt[..], &dst[..], &dm[..]),
            (&wds[..], &wdt[..], &wdst[..], &wdm[..]),
            "doc meta mismatch at {prefix:?}"
        );
    }
}

#[test]
fn table_interrupts_paragraph_directly_after_text() {
    let src = "**Boolean flags**\n| Flag | Does |\n|---|---|\n| `-a` | all |\n";
    let (blocks, _, _, _, starts, maps) = parse_doc(src, true);
    assert_eq!(starts, vec![0, 18]);
    let [Block::Para(p), Block::Table(t)] = blocks.as_slice() else {
        panic!("expected Para + Table, got {blocks:?}");
    };
    assert_eq!(p.text, "Boolean flags");
    assert_eq!(
        p.spans.iter().map(|s| s.2).collect::<Vec<_>>(),
        vec![Style::Strong]
    );
    assert_eq!(head_texts(t), vec!["Flag", "Does"]);
    assert_eq!(row_texts(t), vec![vec!["-a", "all"]]);
    let BlockMap::Table(tm) = &maps[1] else {
        panic!("expected TableMap")
    };
    let entry = tm.head[0].0.first().expect("header span entry");
    assert_eq!(entry.out_start, 0);
    assert_eq!(&src[entry.src()], "Flag");

    // Multiple preceding text lines under soft breaks and hard breaks.
    let multi = "Line one\nLine two\nLine three\n| a | b |\n|---|---|\n| 1 | 2 |\n";
    let soft_blocks = parse(multi);
    let [Block::Para(soft_p), Block::Table(soft_t)] = soft_blocks.as_slice() else {
        panic!("expected Para + Table for multi-line soft breaks, got {soft_blocks:?}");
    };
    assert_eq!(soft_p.text, "Line one Line two Line three");
    assert_eq!(head_texts(soft_t), vec!["a", "b"]);

    let hard_blocks = parse_with(multi, Dialect::new().hard_breaks(true));
    let [Block::Para(hard_p), Block::Table(_)] = hard_blocks.as_slice() else {
        panic!("expected Para + Table for multi-line hard breaks");
    };
    assert_eq!(hard_p.text, "Line one\nLine two\nLine three");

    // Preceding pipe-bearing prose line stays in the paragraph when the next line is the header.
    let two_pipes = parse("foo | bar\n| a | b |\n|---|---|\n");
    let [Block::Para(tp), Block::Table(tt)] = two_pipes.as_slice() else {
        panic!("expected Para + Table, got {two_pipes:?}");
    };
    assert_eq!(tp.text, "foo | bar");
    assert_eq!(head_texts(tt), vec!["a", "b"]);

    // Combines cleanly with numbered-list interruption on the preceding line.
    let combo = parse("**Header**\n4. item four\n| a | b |\n|---|---|");
    assert!(
        matches!(
            combo.as_slice(),
            [
                Block::Para(_),
                Block::List { start: Some(4), .. },
                Block::Table(_)
            ]
        ),
        "{combo:?}"
    );

    // Leading link reference definition before intro + interrupting table resolves cleanly.
    let with_ref = parse("[r]: https://example.com\nIntro [r]\n| a | b |\n|---|---|");
    let [Block::Para(rp), Block::Table(_)] = with_ref.as_slice() else {
        panic!("expected Para + Table, got {with_ref:?}");
    };
    assert_eq!(rp.links.len(), 1);
    assert_eq!(rp.links[0].2, "https://example.com");
}

#[test]
fn table_interrupt_pipes_escapes_and_optional_outer_pipes() {
    for (src, want_align, want_head) in [
        (
            "Intro\na | b\n--- | ---\n1 | 2",
            vec![Align::Start, Align::Start],
            vec!["a", "b"],
        ),
        (
            "Intro\n| a | b\n:---|---:\n1 | 2",
            vec![Align::Start, Align::End],
            vec!["a", "b"],
        ),
        (
            "Intro\na | b |\n---:|:---:\n1 | 2",
            vec![Align::End, Align::Center],
            vec!["a", "b"],
        ),
        (
            "Intro\n| Only |\n|---|\n| one |",
            vec![Align::Start],
            vec!["Only"],
        ),
        (
            "Intro\n| a \\| b | c |\n|---|---|\n| 1 | `x\\|y` |",
            vec![Align::Start, Align::Start],
            vec!["a | b", "c"],
        ),
    ] {
        let blocks = parse(src);
        let [Block::Para(p), Block::Table(t)] = blocks.as_slice() else {
            panic!("{src:?} became {blocks:?}");
        };
        assert_eq!(p.text, "Intro", "{src:?}");
        assert_eq!(t.align, want_align, "{src:?}");
        assert_eq!(head_texts(t), want_head, "{src:?}");
    }
    let escaped = parse("Intro\n| a \\| b | c |\n|---|---|\n| 1 | `x\\|y` |");
    let [_, Block::Table(t)] = escaped.as_slice() else {
        unreachable!()
    };
    assert_eq!(row_texts(t), vec![vec!["1", "x|y"]]);
}

#[test]
fn table_interrupt_rejects_mismatches_setext_and_code() {
    for stay_para in [
        "Intro\n| a | b |\n|---|",
        "Intro\n| a | b |\n|---|---|---|",
        "Intro\nfoo | bar\nnot a delimiter",
        "Intro\n| a | b |\n| c | d |",
        "Intro\nNot a header\n|---|",
        "Intro\nfoo \\| bar\n|---|",
        "Intro\n| a | b |\n    |---|---|",
        "Intro\n    | A | B |\n|---|---|\n\n",
        "Intro\n\t| A | B |\n|---|---|\n",
        "Intro\n  \t| A | B |\n|---|---|\n",
        "[a]: /u\nIntro\n    | A | B |\n|---|---|\n",
        "Intro\n`| a | b |`\n`|---|---|`",
        "Intro\n`| a | b |\n|---|---|`",
        "**Bold across\n| a | b |\n|---|---|**",
    ] {
        let blocks = parse(stay_para);
        assert!(
            matches!(blocks.as_slice(), [Block::Para(_)]),
            "{stay_para:?} became {blocks:?}"
        );
    }

    for (src, level) in [
        ("Heading\n---", 2),
        ("Line 1\nLine 2\n---", 2),
        ("Intro\n| a | b |\n---", 2),
        ("Intro\n| a | b |\n===", 1),
    ] {
        let blocks = parse(src);
        assert!(
            matches!(blocks.as_slice(), [Block::Heading(l, _)] if *l == level),
            "{src:?} became {blocks:?}"
        );
    }

    for code_src in [
        "```\nIntro\n| a | b |\n|---|---|\n```",
        "~~~\nIntro\n| a | b |\n|---|---|\n~~~",
        "    Intro\n    | a | b |\n    |---|---|",
        "\tIntro\n\t| a | b |\n\t|---|---|",
    ] {
        let blocks = parse(code_src);
        assert!(
            !has_table(&blocks),
            "{code_src:?} produced a table: {blocks:?}"
        );
    }
}

#[test]
fn table_interrupt_inside_blockquote_and_list_item() {
    let quoted = parse("> text\n> | a | b |\n> |---|---|\n> | 1 | 2 |\n");
    let [Block::Quote(inner)] = quoted.as_slice() else {
        panic!("{quoted:?}")
    };
    assert!(
        matches!(inner.as_slice(), [Block::Para(p), Block::Table(t)] if p.text == "text" && head_texts(t) == ["a", "b"])
    );

    // A non-quoted delimiter line is a lazy continuation and must not interrupt the blockquote.
    let lazy = parse("> text\n> | a | b |\n|---|---|\n");
    let [Block::Quote(lazy_inner)] = lazy.as_slice() else {
        panic!("{lazy:?}")
    };
    assert!(
        !has_table(lazy_inner),
        "lazy continuation interrupted: {lazy:?}"
    );

    // A non-quoted line after a blockquoted interrupting table exits the blockquote cleanly.
    let exited = parse("> text\n> | a | b |\n> |---|---|\nafter\n");
    assert!(
        matches!(exited.as_slice(), [Block::Quote(_), Block::Para(p)] if p.text == "after"),
        "{exited:?}"
    );

    // Lazy continuation headers and `>= 4`-column indented headers inside blockquotes or list
    // items must not be promoted into a table.
    for lazy_or_indented in [
        "> Intro\n| A | B |\n> |---|---|\n",
        "> > Intro\n> | A | B |\n> > |---|---|\n",
        "> Intro\n>     | A | B |\n> |---|---|\n",
        "- Intro\n| A | B |\n  |---|---|\n",
        "- Intro\n      | A | B |\n  |---|---|\n",
    ] {
        let blocks = parse(lazy_or_indented);
        assert!(
            !has_table(&blocks),
            "lazy/indented header became table for {lazy_or_indented:?}: {blocks:?}"
        );
    }

    // Recovery: a properly matched header line (`< 4` indent) after a lazy or indented line
    // still interrupts as a table.
    let recovered_quote = parse("> Intro\nlazy line\n> | A | B |\n> |---|---|\n");
    let [Block::Quote(rq_inner)] = recovered_quote.as_slice() else {
        panic!("{recovered_quote:?}");
    };
    assert!(
        matches!(rq_inner.as_slice(), [Block::Para(p), Block::Table(t)] if p.text == "Intro lazy line" && head_texts(t) == ["A", "B"])
    );

    let recovered_indent = parse("Intro\n    indented line\n   | A | B |\n|---|---|\n| 1 | 2 |\n");
    let [Block::Para(ri_p), Block::Table(ri_t)] = recovered_indent.as_slice() else {
        panic!("{recovered_indent:?}");
    };
    assert_eq!(ri_p.text, "Intro indented line");
    assert_eq!(head_texts(ri_t), vec!["A", "B"]);

    // Tight list item with a table immediately after its leading text line.
    let list = parse("- text\n  | a | b |\n  |---|---|\n  | 1 | 2 |\n");
    let [Block::List { start: None, items }] = list.as_slice() else {
        panic!("{list:?}")
    };
    assert!(
        matches!(items[0].as_slice(), [Block::Para(p), Block::Table(t)] if p.text == "text" && head_texts(t) == ["a", "b"])
    );
}

#[test]
fn table_interrupt_streams_cleanly_without_flash_and_keeps_cache_cuts_sound() {
    let streaming_doc =
        "P0\n\n**Boolean flags**\n| Flag | Does |\n|---|---|\n| `-a` | all |\n| `-b` | bold |\n";
    for end in (1..=streaming_doc.len()).filter(|&i| streaming_doc.is_char_boundary(i)) {
        let prefix = &streaming_doc[..end];
        let blocks = stream_cached(prefix).0;
        for b in blocks.iter() {
            if let Block::Para(p) = b {
                assert!(
                    !p.text.contains('|') && !p.text.contains("Flag"),
                    "raw header leaked as Para at {prefix:?}: {blocks:?}"
                );
            }
        }
    }

    for doc in [
        streaming_doc,
        "P0\n\nIntro\n| A | B |\n|---|---|---\n",
        "P0\n\nIntro\n| A | B |\n|---|---x\n",
        "P0\n\nIntro\n    | A | B |\n|---|---|\n\n",
        "P0\n\nIntro\n\t| A | B |\n|---|---|\n",
        "P0\n\nIntro\n  \t| A | B |\n|---|---|\n",
        "P0\n\nIntro\n   | A | B |\n|---|---|\n| 1 | 2 |\n",
        "P0\n\n> Intro\n| A | B |\n> |---|---|\n",
        "P0\n\nIntro\na | b\n---|---\n1 | 2\n",
        "P0\r\n\r\nIntro\r\n| A | B |\r\n|---|---|\r\n| 1 | 2 |\r\n",
        "- first\n- second\n  | a | b |\n  |---|---|\n  | 1 | 2 |\n",
    ] {
        assert_stream_and_doc_cache_parity(doc);
    }

    // Late reference definition after a blockquoted interrupting table that ends an unclosed
    // inline code span must trigger a full re-parse and resolve `[r]` during incremental streaming.
    for doc in [
        "[r]\n\n> `open\n> | a | b |\n> |---|---|\n[r]: https://example.com\n",
        "[r]\n\n> `open\n> a | b\n> --- | ---\n[r]: https://example.com\n",
        "[r]\n\n> `open\n> a | b\n> :---: | :---\n[r]: https://example.com\n",
    ] {
        assert_stream_and_doc_cache_parity(doc);
        let blocks = stream_cached(doc).0;
        let Block::Para(p) = &blocks[0] else {
            panic!("expected Para at {doc:?}")
        };
        assert_eq!(p.links.len(), 1, "missed late refdef for {doc:?}");
        assert_eq!(p.links[0].2, "https://example.com");
    }
}
