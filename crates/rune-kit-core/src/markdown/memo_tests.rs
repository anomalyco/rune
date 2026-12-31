use super::*;

#[test]
fn pre_block_and_pre_item_compact_layout_heap_bytes_and_render_parity() {
    #[cfg(target_pointer_width = "64")]
    {
        assert!(std::mem::size_of::<PreBlock>() <= 32, "PreBlock inline size must stay <= 32 B");
        assert!(std::mem::size_of::<PreItem>() <= 48, "PreItem inline size must stay <= 48 B");
    }

    let src = "\
Plain paragraph.

# Plain heading

```rust
fn main() {}
```

```diff
-old
+new
```

---

Paragraph with [link](https://example.com/a).

> Quoted plain line.

- Plain item
- Item with [nested](https://example.com/b) and:

  ```txt
  code
  ```

| Head | [Url](https://example.com/h) |
| --- | --- |
| Cell | [Row](https://example.com/r) |
";
    let (blocks, _, _, _, _, maps) = crate::markdown::parser::parse_doc_with(src, Dialect::default());
    let pres: Vec<Rc<PreBlock>> =
        blocks.iter().enumerate().map(|(i, b)| precompute_block(b, maps.get(i))).collect();

    // Plain blocks (para, heading, code, diff, rule) allocate zero `PreBlockCold` boxes.
    for (i, label) in [(0, "para"), (1, "heading"), (2, "code"), (3, "diff"), (4, "rule")] {
        assert!(pres[i].cold.is_none(), "{label} must not allocate PreBlockCold");
        assert_eq!(pres[i].heap_bytes(), 0, "{label} heap_bytes must be 0");
        assert!(pres[i].links().is_empty());
        assert!(pres[i].items().is_empty());
        assert!(pres[i].inner().is_empty());
        assert!(pres[i].table().is_none());
    }
    assert_eq!(pres[2].src_n(), 1);
    assert_eq!(pres[3].diff_n(), 1);

    // Linked paragraph allocates PreBlockCold and accounts for it plus the link URL.
    const RC_HEADER: usize = 2 * std::mem::size_of::<usize>();
    let linked = &pres[5];
    assert!(linked.cold.is_some());
    assert_eq!(linked.links().len(), 1);
    assert_eq!(&*linked.links()[0], "https://example.com/a");
    assert_eq!(
        linked.heap_bytes(),
        std::mem::size_of::<PreBlockCold>()
            + std::mem::size_of::<Rc<str>>()
            + RC_HEADER
            + "https://example.com/a".len(),
    );

    // Quote, list, and table populate their cold payloads and exact counts.
    let quote = &pres[6];
    assert_eq!(quote.inner().len(), 1);
    assert!(quote.inner()[0].cold.is_none());
    assert!(quote.heap_bytes() > std::mem::size_of::<PreBlockCold>());

    let list = &pres[7];
    assert_eq!(list.items().len(), 2);
    assert!(list.items()[0].cold.is_none(), "plain list item must not allocate PreItemCold");
    assert!(list.items()[1].cold.is_some(), "linked list item allocates PreItemCold");
    assert_eq!(list.src_n(), 1);
    assert_eq!(list.task_n(), 2);
    assert_eq!(list.links().len(), 1);
    assert_eq!(&*list.links()[0], "https://example.com/b");
    assert!(list.heap_bytes() > std::mem::size_of::<PreBlockCold>());

    let table = &pres[8];
    let pt = table.table().expect("table PreTable present");
    assert_eq!(pt.rows.len(), 1);
    assert_eq!(table.links().len(), 2);
    assert!(table.heap_bytes() > std::mem::size_of::<PreBlockCold>() + std::mem::size_of::<PreTable>());

    // Exact u16::MAX - 1 counts stay inline with zero cold box; mixed and overflowing counts
    // round-trip exact u32 values and account for the overflow tuple.
    let max_inline = PreBlock::new(
        (0, 1),
        0,
        None,
        Box::default(),
        (65_534, 65_534, 65_534),
        PreBlockExtra::None,
    );
    assert!(max_inline.cold.is_none());
    assert_eq!(max_inline.heap_bytes(), 0);
    assert_eq!((max_inline.src_n(), max_inline.diff_n(), max_inline.task_n()), (65_534, 65_534, 65_534));

    let mixed = PreBlock::new(
        (1, 2),
        0,
        None,
        Box::default(),
        (65_534, 65_535, 65_536),
        PreBlockExtra::None,
    );
    assert_eq!((mixed.src_n(), mixed.diff_n(), mixed.task_n()), (65_534, 65_535, 65_536));
    assert_eq!(
        mixed.heap_bytes(),
        std::mem::size_of::<PreBlockCold>() + std::mem::size_of::<(u32, u32, u32)>(),
    );

    let big = PreBlock::new(
        (2, 3),
        0,
        None,
        Box::default(),
        (u32::from(u16::MAX) + 17, 100_000, 70_000),
        PreBlockExtra::None,
    );
    assert_eq!(big.src_n(), u32::from(u16::MAX) + 17);
    assert_eq!(big.diff_n(), 100_000);
    assert_eq!(big.task_n(), 70_000);
    assert_eq!(
        big.heap_bytes(),
        std::mem::size_of::<PreBlockCold>() + std::mem::size_of::<(u32, u32, u32)>(),
    );

    let big_item = PreItem::new(
        (3, 4),
        0,
        None,
        false,
        Box::default(),
        (65_534, 65_535, 65_536),
        Box::default(),
    );
    assert_eq!((big_item.src_n(), big_item.diff_n(), big_item.task_n()), (65_534, 65_535, 65_536));
    assert_eq!(
        big_item.cold_heap_bytes(),
        std::mem::size_of::<PreItemCold>() + std::mem::size_of::<(u32, u32, u32)>(),
    );

    // End-to-end rendering parity with memoised compact PreBlocks.
    let mut rt = rune::Runtime::new(
        src.to_owned(),
        |s: &String, _: &mut rune::Cx<String>| {
            col().w(600.0).child(Markdown::new(s).render(&MarkdownStyle::neutral(true)))
        },
        (600.0, 800.0),
        rune::Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let text: String = rt.elements().into_iter().filter_map(|e| e.text).collect::<Vec<_>>().join("\n");
    for needle in ["Plain paragraph.", "Plain heading", "Quoted plain line.", "Plain item", "Cell"] {
        assert!(text.contains(needle), "rendered output missing {needle:?}: {text:?}");
    }
}

#[test]
fn settled_code_and_diff_card_digests_match_pre_block_digest() {
    let src = "```rust\nfn main() {}\n```\n\n```diff\n-old\n+new\n```\n";
    let (blocks, sources, tasks, _, _, maps) = crate::markdown::parser::parse_doc_with(src, Dialect::default());
    let code_pre = precompute_block(&blocks[0], maps.first());
    let diff_pre = precompute_block(&blocks[1], maps.get(1));
    let Block::Code(ref code) = blocks[0] else { panic!("expected code block") };
    let Block::Diff(ref diff) = blocks[1] else { panic!("expected diff block") };
    let code_map = match &maps[0] { BlockMap::Code(m) => Some(m), _ => None };
    let diff_map = match &maps[1] { BlockMap::Diff { map: m, .. } => Some(m), _ => None };
    let md = Markdown::new(src);
    let style = MarkdownStyle::neutral(true);
    let r = render::test_renderer(&md, &style, Rc::new(sources.clone()), Rc::new(tasks));
    with_renderer(&r, || {
        for wrapped in [false, true] {
            for inline_lang in [false, true] {
                let with_pre = r.settled_code_card_digest(code, Some(code_pre.digest), sources.first(), code_map, wrapped, inline_lang);
                let direct = r.settled_code_card_digest(code, None, sources.first(), code_map, wrapped, inline_lang);
                assert!(with_pre.is_some());
                assert_eq!(with_pre, direct);
            }
        }
        let with_pre = r.settled_diff_card_digest(diff, Some(diff_pre.digest), false, diff_map);
        let direct = r.settled_diff_card_digest(diff, None, false, diff_map);
        assert!(with_pre.is_some());
        assert_eq!(with_pre, direct);
        assert_eq!(r.settled_diff_card_digest(diff, Some(diff_pre.digest), true, diff_map), None);
    });
}

#[test]
fn root_cached_static_skips_inner_memo_matches_uncached_and_keeps_windowed_and_stable() {
    type ElemSnap = (String, Option<String>, &'static str, Option<String>, [u32; 4], [u32; 4], [u32; 4]);

    fn snapshot<S: 'static>(rt: &rune::Runtime<S>) -> Vec<ElemSnap> {
        rt.elements()
            .into_iter()
            .filter(|e| !e.exiting)
            .map(|e| {
                (
                    e.path,
                    e.key,
                    e.role,
                    e.text,
                    e.rect.map(f32::to_bits),
                    e.inset.map(f32::to_bits),
                    e.margin.map(f32::to_bits),
                )
            })
            .collect()
    }

    struct DocState {
        src: String,
        style: MarkdownStyle,
        tick: u32,
    }

    std::thread::spawn(|| {
        let mut src = String::from("# Heading\n\n> Quoted line\n>\n> - [x] Done task\n> - [ ] Open task\n\n");
        src.push_str("```rust\nfn alpha() -> i32 { 1 }\n```\n\n");
        src.push_str("```diff\n-old\n+new\n```\n\n");
        src.push_str("| Col A | Col B |\n|---|---|\n| one | two |\n| three | four |\n\n");
        src.push_str("> \u{0645}\u{0631}\u{062d}\u{0628}\u{0627} \u{0628}\u{0627}\u{0644}\u{0639}\u{0627}\u{0644}\u{0645}\n\n");
        for i in 0..70 {
            src.push_str(&format!("Paragraph number {i} with **emphasis** and `code_{i}`.\n\n"));
        }

        let style = MarkdownStyle::neutral(true).text_width(600.0);
        let dialect = Dialect::default();

        // 1. Root-cached static doc skips inner memos and defers `PreBlock` metadata.
        super::super::RENDERS.with(|n| n.set(0));
        reset_block_builds();
        render::reset_memo_lookups();
        let mut cached_rt = rune::Runtime::new(
            DocState { src: src.clone(), style: style.clone(), tick: 0 },
            |s: &DocState, _: &mut rune::Cx<DocState>| {
                let _ = s.tick;
                col().w(600.0).child(Markdown::new(s.src.as_str()).render(&s.style).key("md"))
            },
            (640.0, 4000.0),
            rune::Env::new(true, 1.0),
        );
        cached_rt.frame(0.0);
        assert_eq!(super::super::RENDERS.with(std::cell::Cell::get), 1);
        assert_eq!(block_builds(), 0, "root-cached static doc must skip inner memo::cached builds");
        assert_eq!(render::memo_lookups(), 0, "root-cached static doc must skip inner memo lookups");
        cache::CACHE.with_borrow(|c| {
            let entry = c.peek(&src, dialect).expect("static doc cached");
            assert!(entry.meta.is_empty(), "static root-cached doc must defer PreBlock metadata");
            assert_eq!(entry.meta_bytes, 0);
        });
        assert!(cached_rt.elements().iter().any(|e| e.key.as_deref() == Some("b70")));
        let cached_snap = snapshot(&cached_rt);

        // Unchanged rebuild hits the outer root memo without re-rendering.
        cached_rt.update(|s, _| s.tick += 1);
        cached_rt.frame(1.0 / 60.0);
        assert_eq!(
            super::super::RENDERS.with(std::cell::Cell::get),
            1,
            "unchanged static rebuild must hit root memo",
        );

        // 2. Same doc rendered uncached (no-op `quote_frame` disables `base_can_cache`, keeping
        // `allow_inner_memo = true` and `need_meta = true`) yields an identical element tree.
        reset_block_builds();
        render::reset_memo_lookups();
        let mut uncached_rt = rune::Runtime::new(
            (src.clone(), style.clone()),
            |(src, style): &(String, MarkdownStyle), _: &mut rune::Cx<(String, MarkdownStyle)>| {
                col().w(600.0).child(Markdown::new(src.as_str()).quote_frame(|q, _| q).render(style).key("md"))
            },
            (640.0, 4000.0),
            rune::Env::new(true, 1.0),
        );
        uncached_rt.frame(0.0);
        assert!(block_builds() > 0 && render::memo_lookups() > 0);
        assert_eq!(cached_snap, snapshot(&uncached_rt));

        // 3. Direct renderer parity for keys (`b0..b75`), `next_source`, `next_diff`, `next_task`.
        let ((blocks, sources, tasks, _, maps), meta) = cache::doc_cached_with_meta(&src, dialect);
        let md = Markdown::new(src.as_str());
        let mut r_off = render::test_renderer(&md, &style, Rc::clone(&sources), Rc::clone(&tasks));
        r_off.allow_inner_memo = false;
        let r_on = render::test_renderer(&md, &style, sources, tasks);
        let dirs_off = bidi::Dirs::new(&blocks);
        let dirs_on = bidi::Dirs::default();
        let el_off = with_renderer(&r_off, || r_off.blocks_with_dirs(&blocks, None, &maps, &[], true, &dirs_off));
        let el_on = with_renderer(&r_on, || r_on.blocks_with_dirs(&blocks, Some(&meta), &maps, &[], true, &dirs_on));
        assert_eq!(el_off.children.len(), blocks.len());
        assert_eq!(el_on.children.len(), blocks.len());
        assert_eq!(r_off.next_source.get(), r_on.next_source.get());
        assert_eq!(r_off.next_diff.get(), r_on.next_diff.get());
        assert_eq!(r_off.next_task.get(), r_on.next_task.get());
        for i in 0..blocks.len() {
            let want = format!("b{i}");
            assert_eq!(el_off.children[i].key_ref(), Some(want.as_str()));
            assert_eq!(el_on.children[i].key_ref(), Some(want.as_str()));
        }

        // 4. `windowed`, `stable_block_paths`, and `streaming` keep `allow_inner_memo = true`.
        reset_block_builds();
        let mut win_rt = rune::Runtime::new(
            (src.clone(), style.clone()),
            |(src, style): &(String, MarkdownStyle), _: &mut rune::Cx<(String, MarkdownStyle)>| {
                col()
                    .key("vp")
                    .size(600.0, 240.0)
                    .scroll(rune::ScrollSpec { stick_bottom: false })
                    .child(Markdown::new(src.as_str()).windowed(true).render(style).key("md"))
            },
            (640.0, 280.0),
            rune::Env::new(true, 1.0),
        );
        win_rt.frame(0.0);
        for _ in 0..8 {
            if !win_rt.frame(1.0 / 60.0) {
                break;
            }
        }
        assert!(block_builds() > 0, "windowed static markdown must keep inner per-block memos");

        reset_block_builds();
        render::reset_memo_lookups();
        let mut stable_rt = rune::Runtime::new(
            (src.clone(), style.clone()),
            |(src, style): &(String, MarkdownStyle), _: &mut rune::Cx<(String, MarkdownStyle)>| {
                col().w(600.0).child(Markdown::new(src.as_str()).stable_block_paths(true).render(style).key("md"))
            },
            (640.0, 4000.0),
            rune::Env::new(true, 1.0),
        );
        stable_rt.frame(0.0);
        assert!(block_builds() > 0 && render::memo_lookups() > 0, "stable_block_paths must keep inner memos");

        let mut stream_rt = rune::Runtime::new(
            (format!("{src}tail "), style),
            |(src, style): &(String, MarkdownStyle), _: &mut rune::Cx<(String, MarkdownStyle)>| {
                col().w(600.0).child(Markdown::new(src.as_str()).streaming(true).render(style).key("md"))
            },
            (640.0, 4000.0),
            rune::Env::new(true, 1.0),
        );
        stream_rt.frame(0.0);
        reset_block_builds();
        render::reset_memo_lookups();
        stream_rt.update(|s, _| s.0.push_str("token"));
        stream_rt.frame(1.0 / 60.0);
        assert_eq!(block_builds(), 0, "streaming tail append must reuse settled inner memos");
        assert!(render::memo_lookups() > 0, "streaming tail append must query settled inner memos");
    })
    .join()
    .unwrap();
}

#[test]
fn verify_memos_accepts_unchanged_windowed_markdown_blocks_and_catches_stale_edits() {
    use std::fmt::Write as _;
    use rune::memo::{MemoVerifyMode, memo};

    struct State {
        blocks: usize,
        label: &'static str,
        version: u64,
        keyed: bool,
        tick: u32,
    }

    fn make_doc(blocks: usize, label: &str) -> String {
        let mut out = String::new();
        for i in 0..blocks {
            writeln!(out, "{label} {i}.\n").unwrap();
        }
        out
    }

    fn view(s: &State, _: &mut rune::Cx<State>) -> El {
        let style = MarkdownStyle::neutral(true);
        let body = memo("doc", s.version, || {
            let mut md = Markdown::new(make_doc(s.blocks, s.label)).windowed(true);
            if s.keyed {
                md = md.key("md");
            }
            let first = md.render(&style);
            let second = Markdown::new(make_doc(s.blocks, "Sibling")).windowed(true).render(&style);
            let nested = memo("inner", s.version, || {
                Markdown::new(make_doc(s.blocks, "Nested")).windowed(true).render(&style)
            });
            col().w_full().child(first).child(second).child(nested)
        });
        col()
            .w_full()
            .h_full()
            .scroll(rune::ScrollSpec::default())
            .child(rune::text(format!("tick {}", s.tick)))
            .child(body)
    }

    for keyed in [false, true] {
        for blocks in [32, 33] {
            let mut rt = rune::Runtime::new(
                State { blocks, label: "Para", version: 1, keyed, tick: 0 },
                view,
                (400.0, 300.0),
                rune::Env::new(true, 1.0),
            );
            rt.verify_memos(MemoVerifyMode::WARN);
            rt.frame(0.0);

            // Unrelated sibling update hits the memo with unchanged windowed content.
            rt.update(|s, _| s.tick += 1);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.stale_memo_reuses().is_empty(),
                "unexpected stale memo (keyed={keyed}, blocks={blocks}): {:?}",
                rt.stale_memo_reuses()
            );

            // Version-bumped edit advances the mirrored block prefix epoch; a subsequent hit must
            // still match the cached epoch during verification.
            rt.update(|s, _| {
                s.label = "Updated";
                s.version = 2;
            });
            rt.frame(1.0 / 60.0);
            rt.update(|s, _| s.tick += 1);
            rt.frame(1.0 / 60.0);
            assert!(
                rt.stale_memo_reuses().is_empty(),
                "unexpected stale memo after versioned edit (keyed={keyed}, blocks={blocks}): {:?}",
                rt.stale_memo_reuses()
            );

            // Editing content without bumping the memo version must still be flagged in debug
            // builds without polluting the live mirror cache.
            #[cfg(debug_assertions)]
            {
                rt.update(|s, _| {
                    s.label = "Unversioned";
                    s.tick += 1;
                });
                rt.frame(1.0 / 60.0);
                assert!(
                    !rt.stale_memo_reuses().is_empty(),
                    "expected stale memo report (keyed={keyed}, blocks={blocks})"
                );
                rt.clear_stale_memo_reuses();
                rt.update(|s, _| {
                    s.label = "Updated";
                    s.tick += 1;
                });
                rt.frame(1.0 / 60.0);
                assert!(
                    rt.stale_memo_reuses().is_empty(),
                    "verification probe mutated live mirror cache (keyed={keyed}, blocks={blocks}): {:?}",
                    rt.stale_memo_reuses()
                );
            }
        }
    }
}

#[test]
fn verify_memos_accepts_unchanged_windowed_markdown_table_and_catches_stale_edits() {
    use std::fmt::Write as _;
    use rune::memo::{MemoVerifyMode, memo};

    struct State {
        rows: usize,
        label: &'static str,
        version: u64,
        keyed: bool,
        tick: u32,
    }

    fn make_table(rows: usize, label: &str) -> String {
        let mut out = String::from("| Key | Value |\n| --- | --- |\n");
        for i in 0..rows {
            writeln!(out, "| {label}-{i} | {i} |").unwrap();
        }
        out
    }

    fn view(s: &State, _: &mut rune::Cx<State>) -> El {
        let style = MarkdownStyle::neutral(true).text_width(360.0);
        let body = memo("tbl", s.version, || {
            let mut md = Markdown::new(make_table(s.rows, s.label)).windowed(true);
            if s.keyed {
                md = md.key("tbl-md");
            }
            md.render(&style)
        });
        col()
            .w_full()
            .h_full()
            .scroll(rune::ScrollSpec::default())
            .child(rune::text(format!("tick {}", s.tick)))
            .child(body)
    }

    let rows = crate::markdown::table::WINDOW_TABLE_MIN_ROWS + 5;
    for keyed in [false, true] {
        let mut rt = rune::Runtime::new(
            State { rows, label: "row", version: 1, keyed, tick: 0 },
            view,
            (400.0, 300.0),
            rune::Env::new(true, 1.0),
        );
        rt.verify_memos(MemoVerifyMode::WARN);
        rt.frame(0.0);

        rt.update(|s, _| s.tick += 1);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.stale_memo_reuses().is_empty(),
            "unexpected stale table memo (keyed={keyed}): {:?}",
            rt.stale_memo_reuses()
        );

        rt.update(|s, _| {
            s.label = "next";
            s.version = 2;
        });
        rt.frame(1.0 / 60.0);
        rt.update(|s, _| s.tick += 1);
        rt.frame(1.0 / 60.0);
        assert!(
            rt.stale_memo_reuses().is_empty(),
            "unexpected stale table memo after versioned edit (keyed={keyed}): {:?}",
            rt.stale_memo_reuses()
        );

        #[cfg(debug_assertions)]
        {
            rt.update(|s, _| {
                s.label = "stale";
                s.tick += 1;
            });
            rt.frame(1.0 / 60.0);
            assert!(!rt.stale_memo_reuses().is_empty(), "expected stale table memo report (keyed={keyed})");
            rt.clear_stale_memo_reuses();
            rt.update(|s, _| {
                s.label = "next";
                s.tick += 1;
            });
            rt.frame(1.0 / 60.0);
            assert!(
                rt.stale_memo_reuses().is_empty(),
                "verification probe mutated live table mirror cache (keyed={keyed}): {:?}",
                rt.stale_memo_reuses()
            );
        }
    }
}
