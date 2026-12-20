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
fn preseeded_hashers_and_table_prefixes_match_fresh_and_direct_digests() {
    let src = "# Heading\n\nParagraph with `code`.\n\n| K | V |\n|---|---|\n| `a` | 1 |\n| `b` | 2 |\n";
    let (blocks, sources, tasks, _, _, maps) = crate::markdown::parser::parse_doc_with(src, Dialect::default());
    let md = Markdown::new(src);
    let style = MarkdownStyle::neutral(true);
    let r = render::test_renderer(&md, &style, Rc::new(sources), Rc::new(tasks));

    let fresh_tag = |tag: u8, base: (u64, u64)| {
        let mut h = PairHasher::new();
        (tag, base, "probe").hash(&mut h);
        h.finish128()
    };
    let finish_seeded = |mut h: PairHasher| {
        "probe".hash(&mut h);
        h.finish128()
    };

    let base_out = r.base_hash();
    let outside = (finish_seeded(r.block_hasher()), finish_seeded(r.item_hasher()), finish_seeded(r.table_row_hasher()));
    with_renderer(&r, || {
        assert_eq!(r.base_hash(), base_out);
        assert_eq!(finish_seeded(r.block_hasher()), fresh_tag(1, base_out));
        assert_eq!(finish_seeded(r.item_hasher()), fresh_tag(2, base_out));
        assert_eq!(finish_seeded(r.table_row_hasher()), fresh_tag(4, base_out));
        assert_eq!((finish_seeded(r.block_hasher()), finish_seeded(r.item_hasher()), finish_seeded(r.table_row_hasher())), outside);

        let pb_para = precompute_block(&blocks[1], maps.get(1));
        let d_base = r.settled_block_digest(&blocks[1], Some(&pb_para), &maps[1], "b1", 0.0, None, false, (0, 0), (0, 0)).unwrap();
        assert_ne!(d_base, r.settled_block_digest(&blocks[1], Some(&pb_para), &maps[1], "b2", 0.0, None, false, (0, 0), (0, 0)).unwrap());
        assert_ne!(d_base, r.settled_block_digest(&blocks[1], Some(&pb_para), &maps[1], "b1", 8.0, None, false, (0, 0), (0, 0)).unwrap());
        assert_ne!(d_base, r.settled_block_digest(&blocks[1], Some(&pb_para), &maps[1], "b1", 0.0, Some(rune::Direction::Ltr), false, (0, 0), (0, 0)).unwrap());
        assert_ne!(d_base, r.settled_block_digest(&blocks[1], Some(&pb_para), &maps[1], "b1", 0.0, Some(rune::Direction::Rtl), false, (0, 0), (0, 0)).unwrap());
        assert_ne!(d_base, r.settled_block_digest(&blocks[1], Some(&pb_para), &maps[1], "b1", 0.0, None, true, (0, 0), (0, 0)).unwrap());

        let Block::Table(t) = &blocks[2] else { panic!("expected table") };
        let pb_tbl = precompute_block(&blocks[2], maps.get(2));
        let pt = pb_tbl.table().expect("pre table");
        let natural = [40.0f32, 30.0];
        let min = [20.0f32, 15.0];
        let widths = [44.0f32, 36.0];
        let font = r.body_font();
        for w in [None, Some(&widths[..])] {
            let prefix = r
                .table_row_digest_prefix(&t.align, None, &natural, &min, w, font, style.text, style.table_pad, "cell")
                .expect("prefix");
            for (i, cells) in t.rows.iter().enumerate() {
                let key = format!("r{i}");
                let extra = 4u64 | ((i as u64) << 5);
                let via_prefix = r.finish_table_row_digest(&prefix, cells, pt.rows.get(i), &[], &key, extra);
                let direct = r.settled_table_row_digest(
                    cells, pt.rows.get(i), &[], &t.align, None, &natural, &min, w, font, style.text, style.table_pad, "cell", &key, extra,
                );
                assert_eq!(via_prefix, direct);
            }
        }

        let inline_code_key = (
            style.inline_code_scale.to_bits(),
            style.inline_code_weight.to_bits(),
            style.inline_code_pad.to_bits(),
            style.strong_weight.to_bits(),
            style.shortcut_keycaps,
            style.body.family,
            style.code_block.features,
        );
        let mk = (1u64, (2u64, 3u64));
        let wk_prefix = r.table_row_width_prefix((2, false, style.text), font, inline_code_key, mk);
        for (i, cells) in t.rows.iter().enumerate() {
            let via_prefix = r.finish_table_row_width_key(&wk_prefix, cells, pt.rows.get(i), 2);
            let direct = r.table_row_width_key(cells, pt.rows.get(i), (2, false, style.text), font, inline_code_key, mk);
            assert_eq!(via_prefix, direct);
        }
    });
}
