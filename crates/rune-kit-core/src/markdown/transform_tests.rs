use std::cell::{Cell, RefCell};

use super::super::cache::{
    CACHE, PARSES, STREAMS, doc_cached_with_meta, doc_cached_with_transform,
    stream_cached_with_chunks, stream_cached_with_transform,
};
use super::super::{
    Case, Kit, Rendered, TextLink, find, find_with, find_with_transform, parse, parse_cached_with,
    parse_cached_with_transform, parse_with,
};
use super::*;

fn replace_blocked_images(slice: &str, allow: bool) -> Vec<InputEdit> {
    if allow {
        return Vec::new();
    }
    let mut edits = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = slice[from..].find("![") {
        let start = from + rel;
        let Some(alt_rel) = slice[start + 2..].find("](") else { break };
        let alt_start = start + 2;
        let alt_end = alt_start + alt_rel;
        let url_start = alt_end + 2;
        let Some(url_rel) = slice[url_start..].find(')') else { break };
        let url = &slice[url_start..url_start + url_rel];
        let end = url_start + url_rel + 1;
        if url.starts_with("https://blocked.test/") {
            let alt = &slice[alt_start..alt_end];
            edits.push(InputEdit::new(start..end, format!("[image: {alt}]")));
        }
        from = end;
    }
    edits
}

/// Replaces single newlines (not part of `\n\n`) outside fenced ` ``` ` blocks with `"  \n"`.
fn rewrite_soft_breaks_outside_fences(slice: &str) -> Vec<InputEdit> {
    let mut edits = Vec::new();
    let mut in_fence = false;
    let mut pos = 0usize;
    let bytes = slice.as_bytes();
    while pos < bytes.len() {
        let nl = slice[pos..].find('\n').map_or(bytes.len(), |d| pos + d);
        let line = &slice[pos..nl];
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        } else if !in_fence && nl < bytes.len() && !line.trim().is_empty() {
            let next_start = nl + 1;
            let next_nl = slice[next_start..].find('\n').map_or(bytes.len(), |d| next_start + d);
            let next_line = &slice[next_start..next_nl];
            if next_start < bytes.len()
                && !next_line.trim().is_empty()
                && !next_line.trim_start().starts_with("```")
            {
                edits.push(InputEdit::new(nl..nl + 1, "  \n"));
            }
        }
        pos = (nl + 1).min(bytes.len());
    }
    edits
}

fn para_text(block: &Block) -> &str {
    match block {
        Block::Para(inl) => &inl.text,
        other => panic!("expected Block::Para, got {other:?}"),
    }
}

#[test]
fn identity_when_no_transform_or_no_effective_edits() {
    let src = "xform-identity-1: Hello **world**\nline two with <em>html</em> and https://example.com.\n\n- [ ] task";
    for dialect in [
        Dialect::new(),
        Dialect::new().hard_breaks(true),
        Dialect::new().html_as_text(true),
        Dialect::new().autolink(false),
        Dialect::new().hard_breaks(true).html_as_text(true),
    ] {
        let empty = InputTransform::new(|_| Vec::new());
        let noop = InputTransform::new(|s| {
            let mut v = vec![InputEdit::new(0..0, "")];
            if s.len() >= 5 {
                v.push(InputEdit::new(0..5, &s[..5]));
            }
            v
        });
        assert_eq!(parse_with_transform(src, dialect, &empty), parse_with(src, dialect));
        assert_eq!(parse_with_transform(src, dialect, &noop), parse_with(src, dialect));
        assert_eq!(*parse_cached_with_transform(src, dialect, &empty), *parse_cached_with(src, dialect));
        assert_eq!(
            find_with_transform(src, "world", Case::Sensitive, dialect, &empty),
            find_with(src, "world", Case::Sensitive, dialect),
        );
        let (base_doc, _) = doc_cached_with_meta(src, dialect);
        let (x_doc, _) = doc_cached_with_transform(src, dialect, Some(&noop));
        assert_eq!(*x_doc.0, *base_doc.0);
        assert_eq!(*x_doc.2, *base_doc.2);
        assert_eq!(*x_doc.3, *base_doc.3);
        assert_eq!(*x_doc.4, *base_doc.4);
    }
    assert_eq!(parse("xform-id-plain **ok**"), parse_with("xform-id-plain **ok**", Dialect::new()));
    assert_eq!(
        find("xform-id-plain **ok**", "ok", Case::Sensitive),
        find_with("xform-id-plain **ok**", "ok", Case::Sensitive, Dialect::new()),
    );
}

#[test]
fn apply_edits_sanitizes_invalid_overlapping_and_merges_adjacent() {
    let raw = "héllo world!";
    // 'é' occupies bytes 1..3; byte 2 is NOT a UTF-8 char boundary.
    let res = apply_edits(
        raw,
        vec![
            InputEdit::new(2..3, "bad-mid-utf8"),
            #[allow(clippy::reversed_empty_ranges)]
            InputEdit::new(5..3, "bad-reversed"),
            InputEdit::new(0..99, "bad-oob"),
            InputEdit::new(0..1, "h"), // no-op identity
            InputEdit::insert(0, ""),  // empty insert
            // Unsorted valid edits plus overlapping later edit:
            InputEdit::new(7..12, "earth"),
            InputEdit::new(9..11, "OVERLAP-DROPPED"),
            InputEdit::insert(1, "A"),
            InputEdit::insert(1, "B"), // merged with earlier insert at 1..1
            InputEdit::delete(3..4),   // first 'l'
            InputEdit::delete(4..5),   // second 'l', merged with 3..4
        ],
    );
    match res {
        Transformed::Edited { text, edits } => {
            assert_eq!(text, "hABéo earth!");
            assert_eq!(
                edits,
                vec![
                    AppliedEdit { raw: 1..1, out: 1..3 },
                    AppliedEdit { raw: 3..5, out: 5..5 },
                    AppliedEdit { raw: 7..12, out: 7..12 },
                ]
            );
        }
        Transformed::Identity => panic!("expected Edited"),
    }

    // All-invalid or identity list takes the zero-allocation Identity fast path.
    assert!(matches!(
        apply_edits(raw, vec![InputEdit::new(2..3, "x"), InputEdit::new(0..1, "h")]),
        Transformed::Identity
    ));
}

#[test]
fn streaming_append_reuses_settled_prefix_blocks_and_transforms_only_tail() {
    let full: String = (0..30)
        .map(|i| format!("xform-stream-p{i:02}: See ![pic{i}](https://blocked.test/{i}.png) inline.\n\n"))
        .collect();

    let calls = Rc::new(Cell::new(0usize));
    let total_bytes = Rc::new(Cell::new(0usize));
    let seen_slices: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let c_calls = calls.clone();
    let c_bytes = total_bytes.clone();
    let c_seen = seen_slices.clone();
    let transform = InputTransform::new(move |slice| {
        c_calls.set(c_calls.get() + 1);
        c_bytes.set(c_bytes.get() + slice.len());
        c_seen.borrow_mut().push(slice.to_owned());
        replace_blocked_images(slice, false)
    })
    .key(1u64);

    let before = PARSES.with(Cell::get);
    let dialect = Dialect::new();
    let mut prev_first_meta = None;
    let mut end = 0usize;
    let step = 37usize;
    let mut last_doc = None;
    while end < full.len() {
        end = (end + step).min(full.len());
        while !full.is_char_boundary(end) {
            end += 1;
        }
        let (doc, meta, _) = stream_cached_with_transform(&full[..end], dialect, Some(&transform));
        if meta.len() >= 4 {
            match &prev_first_meta {
                None => prev_first_meta = Some(meta[0].clone()),
                Some(first) => {
                    assert!(
                        Rc::ptr_eq(first, &meta[0]),
                        "settled prefix block 0 PreBlock must keep Rc identity on append (end={end})"
                    );
                }
            }
        }
        last_doc = Some(doc);
    }

    let (whole, tail) = {
        let after = PARSES.with(Cell::get);
        (after.0 - before.0, after.1 - before.1)
    };
    assert!(whole <= 4, "only initial chunks should parse whole, got {whole}");
    assert!(tail > 20, "later appends should extend from settled cut, got {tail}");
    assert!(
        seen_slices.borrow().last().unwrap().len() < full.len() / 4,
        "final transform invocation should only inspect the unsettled tail, not the whole doc"
    );
    // O(n^2) would feed ~full.len() * calls / 2 bytes; O(delta) stays a small multiple of full.len().
    let naive_quadratic = full.len() * calls.get() / 2;
    assert!(
        total_bytes.get() < naive_quadratic / 4,
        "transform bytes ({}) should be far below quadratic ({naive_quadratic})",
        total_bytes.get()
    );
    assert!(
        !seen_slices.borrow().last().unwrap().contains("xform-stream-p00"),
        "settled paragraph 0 must not be passed to transform on late appends"
    );

    let final_doc = last_doc.unwrap();
    let (expected_blocks, expected_sources, expected_tasks, _, expected_starts, expected_maps) =
        parse_slice(&full, 0, dialect, super::super::stream::parse_streaming_with_refs, Some(&transform), false).unwrap().0;
    assert_eq!(*final_doc.0, expected_blocks);
    assert_eq!(*final_doc.1, expected_sources);
    assert_eq!(*final_doc.2, expected_tasks);
    assert_eq!(*final_doc.3, expected_starts);
    assert_eq!(*final_doc.4, expected_maps);
    assert_eq!(para_text(&final_doc.0[0]), "xform-stream-p00: See [image: pic0] inline.");
}

#[test]
fn non_streaming_cache_also_extends_incrementally_with_transform() {
    let prefix = "xform-doc-p0: ![a](https://blocked.test/a.png)\n\nxform-doc-p1: hello\n";
    let full = format!("{prefix}\nxform-doc-p2: ![b](https://blocked.test/b.png)\n");

    let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let c_seen = seen.clone();
    let t = InputTransform::new(move |s| {
        c_seen.borrow_mut().push(s.to_owned());
        replace_blocked_images(s, false)
    })
    .key(7u64);

    let dialect = Dialect::new();
    let (_, meta1) = doc_cached_with_transform(prefix, dialect, Some(&t));
    let (doc2, meta2) = doc_cached_with_transform(&full, dialect, Some(&t));
    assert!(Rc::ptr_eq(&meta1[0], &meta2[0]), "settled block 0 reused in CACHE");
    assert_eq!(seen.borrow().len(), 2);
    assert!(!seen.borrow()[1].contains("xform-doc-p0"), "prefix block 0 skipped on append");
    assert_eq!(doc2.0.len(), 3);
    assert_eq!(para_text(&doc2.0[0]), "xform-doc-p0: [image: a]");
    assert_eq!(para_text(&doc2.0[2]), "xform-doc-p2: [image: b]");

    // Exact repeat hits CACHE without calling the transform closure again.
    let (doc2_hit, _) = doc_cached_with_transform(&full, dialect, Some(&t));
    assert_eq!(seen.borrow().len(), 2, "exact cache hit must not re-run transform");
    assert!(Rc::ptr_eq(&doc2.0, &doc2_hit.0));
}

#[test]
fn prefix_edit_triggers_full_reparse_without_stale_blocks() {
    let t = InputTransform::new(|s| replace_blocked_images(s, false)).key(11u64);
    let dialect = Dialect::new();
    let v1 = "xform-edit-alpha ![a](https://blocked.test/a.png)\n\nxform-edit-beta\n\nxform-edit-gamma\n";
    let v2 = "xform-edit-ALPHA ![a](https://blocked.test/a.png)\n\nxform-edit-beta\n\nxform-edit-gamma\n";

    let (d1, _, _) = stream_cached_with_transform(v1, dialect, Some(&t));
    assert_eq!(para_text(&d1.0[0]), "xform-edit-alpha [image: a]");

    let before = PARSES.with(Cell::get).0;
    let (d2, _, _) = stream_cached_with_transform(v2, dialect, Some(&t));
    assert_eq!(PARSES.with(Cell::get).0, before + 1, "prefix edit must do a full re-parse");
    assert_eq!(para_text(&d2.0[0]), "xform-edit-ALPHA [image: a]");
    assert_eq!(para_text(&d2.0[2]), "xform-edit-gamma");
}

#[test]
fn transform_key_change_invalidates_exact_and_streaming_cache_entries() {
    fn make_policy(allow: bool, rev: u64, calls: &Rc<Cell<usize>>) -> InputTransform {
        let c = calls.clone();
        InputTransform::new(move |s| {
            c.set(c.get() + 1);
            replace_blocked_images(s, allow)
        })
        .key(rev)
    }

    let calls = Rc::new(Cell::new(0usize));
    let blocked = make_policy(false, 1, &calls);
    let admitted = make_policy(true, 2, &calls);
    let dialect = Dialect::new();

    let src = "xform-key: ![cat](https://blocked.test/cat.png)\n\nxform-key-tail\n";
    let (d_blocked, _, _) = stream_cached_with_transform(src, dialect, Some(&blocked));
    assert_eq!(calls.get(), 1);
    assert_eq!(d_blocked.0.len(), 2);
    assert_eq!(para_text(&d_blocked.0[0]), "xform-key: [image: cat]");

    // Changing policy key on the same source never serves stale cached blocks.
    let (d_admitted, _, _) = stream_cached_with_transform(src, dialect, Some(&admitted));
    assert_eq!(calls.get(), 2);
    assert!(
        d_admitted.0.iter().any(|b| matches!(b, Block::Image { alt, .. } if alt == "cat")),
        "admitted policy must lift image into Block::Image, got {:?}",
        *d_admitted.0
    );

    // Untransformed parse lives in its own cache slot alongside both transform keys.
    let (d_plain, _, _) = stream_cached_with_chunks(src, dialect);
    assert!(d_plain.0.iter().any(|b| matches!(b, Block::Image { alt, .. } if alt == "cat")));
    STREAMS.with_borrow(|c| {
        assert!(c.peek(src, dialect).is_some());
        assert!(c.peek_with_transform(src, dialect, &blocked).is_some());
        assert!(c.peek_with_transform(src, dialect, &admitted).is_some());
    });

    // Re-querying the blocked key hits its separate cache slot (no extra call).
    let (d_blocked_again, _, _) = stream_cached_with_transform(src, dialect, Some(&blocked));
    assert_eq!(calls.get(), 2);
    assert_eq!(para_text(&d_blocked_again.0[0]), "xform-key: [image: cat]");

    // Streaming append combined with a key change MUST NOT reuse the old key's settled prefix.
    let grown = format!("{src}more tail text");
    let admitted_v3 = make_policy(true, 3, &calls);
    let (d_grown, _, _) = stream_cached_with_transform(&grown, dialect, Some(&admitted_v3));
    assert_eq!(calls.get(), 3);
    assert!(
        d_grown.0.iter().any(|b| matches!(b, Block::Image { alt, .. } if alt == "cat")),
        "key change during append must re-transform prefix block 0"
    );

    // Distinct closure types without `.key()` stay segregated automatically by TypeId.
    let c_a = InputTransform::new(|s| {
        s.match_indices("TOKEN").map(|(at, m)| InputEdit::new(at..at + m.len(), "AAA")).collect()
    });
    let c_b = InputTransform::new(|s| {
        s.match_indices("TOKEN").map(|(at, m)| InputEdit::new(at..at + m.len(), "BBB")).collect()
    });
    let tok_src = "xform-typeid: TOKEN";
    assert_eq!(para_text(&parse_cached_with_transform(tok_src, dialect, &c_a)[0]), "xform-typeid: AAA");
    assert_eq!(para_text(&parse_cached_with_transform(tok_src, dialect, &c_b)[0]), "xform-typeid: BBB");
    CACHE.with_borrow(|c| {
        assert!(c.peek_with_transform(tok_src, dialect, &c_a).is_some());
        assert!(c.peek_with_transform(tok_src, dialect, &c_b).is_some());
    });
}

#[test]
fn fenced_code_blocks_hold_cut_while_open_and_settle_once_closed() {
    let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let c_seen = seen.clone();
    let t = InputTransform::new(move |s| {
        c_seen.borrow_mut().push(s.to_owned());
        rewrite_soft_breaks_outside_fences(s)
    })
    .key(21u64);
    let dialect = Dialect::new();

    let s1 = "xform-fence-intro\nline two\n\n```rust\nlet a = 1;\n\n";
    let s2 = "xform-fence-intro\nline two\n\n```rust\nlet a = 1;\n\nlet b = 2;\n";
    let s3 = "xform-fence-intro\nline two\n\n```rust\nlet a = 1;\n\nlet b = 2;\n```\n\nOutro\n";
    let s4 = "xform-fence-intro\nline two\n\n```rust\nlet a = 1;\n\nlet b = 2;\n```\n\nOutro\nsecond line";

    let (_, m1, _) = stream_cached_with_transform(s1, dialect, Some(&t));
    let (d2, m2, _) = stream_cached_with_transform(s2, dialect, Some(&t));
    assert!(Rc::ptr_eq(&m1[0], &m2[0]), "intro paragraph stays settled while fence streams");
    assert!(
        seen.borrow().last().unwrap().starts_with("```rust"),
        "open fence must stay uncut so transform sees the opening delimiter: {:?}",
        seen.borrow().last()
    );
    assert_eq!(
        d2.0[1],
        Block::Code("let a = 1;\n\nlet b = 2;".into()),
        "code inside fence must NOT have soft-break trailing spaces injected"
    );

    let (_, m3, _) = stream_cached_with_transform(s3, dialect, Some(&t));
    let (d4, m4, _) = stream_cached_with_transform(s4, dialect, Some(&t));
    assert!(Rc::ptr_eq(&m3[1], &m4[1]), "closed fence settles once Outro has a newline");
    assert_eq!(seen.borrow().last().unwrap(), "Outro\nsecond line");
    assert_eq!(para_text(&d4.0[0]), "xform-fence-intro\nline two");
    assert_eq!(para_text(&d4.0[2]), "Outro\nsecond line");
}

#[test]
fn lists_indented_code_and_custom_multiblock_syntax_preserve_safe_cuts() {
    let dialect = Dialect::new();

    // 1. Loose list continuation re-transforms the whole list while reusing the earlier paragraph.
    let list_seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let ls = list_seen.clone();
    let list_t = InputTransform::new(move |s| {
        ls.borrow_mut().push(s.to_owned());
        replace_blocked_images(s, false)
    })
    .key(31u64);
    let l1 = "xform-list-intro\n\n- item 1 ![x](https://blocked.test/x.png)\n\n";
    let l2 = format!("{l1}  continuation line\n");
    let (_, lm1, _) = stream_cached_with_transform(l1, dialect, Some(&list_t));
    let (ld2, lm2, _) = stream_cached_with_transform(&l2, dialect, Some(&list_t));
    assert!(Rc::ptr_eq(&lm1[0], &lm2[0]));
    assert!(list_seen.borrow().last().unwrap().starts_with("- item 1"));
    assert_eq!(ld2.0.len(), 2);
    assert!(matches!(&ld2.0[1], Block::List { items, .. } if items.len() == 1 && items[0].len() == 2));

    // 2. Indented code block stays un-cut across internal blank lines.
    let ind_t = InputTransform::new(|s| replace_blocked_images(s, false)).key(32u64);
    let i1 = "xform-ind-intro\n\n    line 1\n\n";
    let i2 = "xform-ind-intro\n\n    line 1\n\n    line 2\n";
    let (_, im1, _) = stream_cached_with_transform(i1, dialect, Some(&ind_t));
    let (id2, im2, _) = stream_cached_with_transform(i2, dialect, Some(&ind_t));
    assert!(Rc::ptr_eq(&im1[0], &im2[0]));
    assert_eq!(id2.0[1], Block::Code("line 1\n\nline 2".into()));

    // 3. Custom multi-block `:::note ... :::` callout eagerly rewritten as a blockquote holds cuts
    //    across its internal blank line and settles after the closing `:::`.
    let callout_seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let cs = callout_seen.clone();
    let callout_t = InputTransform::new(move |s| {
        cs.borrow_mut().push(s.to_owned());
        let mut edits = Vec::new();
        let mut from = 0usize;
        while let Some(rel) = s[from..].find(":::note\n") {
            let start = from + rel;
            let body_start = start + ":::note\n".len();
            let (body_end, end) = match s[body_start..].find("\n:::") {
                Some(close_rel) => {
                    let be = body_start + close_rel;
                    let after = be + "\n:::".len();
                    (be, after)
                }
                None => (s.len(), s.len()),
            };
            let quoted: String = s[body_start..body_end]
                .split('\n')
                .map(|l| if l.is_empty() { ">".to_owned() } else { format!("> {l}") })
                .collect::<Vec<_>>()
                .join("\n");
            edits.push(InputEdit::new(start..end, quoted));
            from = end;
        }
        edits
    })
    .key(33u64);

    let c1 = "xform-callout-intro\n\n:::note\nfirst para\n\nsecond para\n";
    let c2 = "xform-callout-intro\n\n:::note\nfirst para\n\nsecond para\n:::\n\nAfter callout\n";
    let c3 = "xform-callout-intro\n\n:::note\nfirst para\n\nsecond para\n:::\n\nAfter callout\nmore";
    let (_, cm1, _) = stream_cached_with_transform(c1, dialect, Some(&callout_t));
    let (cd2, cm2, _) = stream_cached_with_transform(c2, dialect, Some(&callout_t));
    assert!(Rc::ptr_eq(&cm1[0], &cm2[0]), "intro reused while callout closes");
    assert!(callout_seen.borrow().last().unwrap().starts_with(":::note\n"));
    assert!(matches!(&cd2.0[1], Block::Quote(inner) if inner.len() == 2));

    let (cd3, cm3, _) = stream_cached_with_transform(c3, dialect, Some(&callout_t));
    assert!(Rc::ptr_eq(&cm2[1], &cm3[1]), "closed callout settles once After has a newline");
    assert_eq!(callout_seen.borrow().last().unwrap(), "After callout\nmore");
    assert_eq!(para_text(&cd3.0[2]), "After callout more");

    // 4. An edit that injects a synthetic blank line (`<sep>` -> `\n\n`) must NOT produce a cut
    //    inside the edit.
    let split_t = InputTransform::new(|s| {
        s.match_indices("<sep>").map(|(at, m)| InputEdit::new(at..at + m.len(), "\n\n")).collect()
    })
    .key(34u64);
    let sp1 = "xform-split-0\n\nleft<sep>right\n";
    let sp2 = "xform-split-0\n\nleft<sep>right more";
    let _sd1 = stream_cached_with_transform(sp1, dialect, Some(&split_t));
    STREAMS.with_borrow(|c| {
        let entry = c.peek_with_transform(sp1, dialect, &split_t).unwrap();
        assert_eq!(
            entry.cuts.iter().map(|cut| cut.at).collect::<Vec<_>>(),
            vec![0, "xform-split-0\n\n".len()],
            "synthetic inner cut inside `<sep>` replacement must be suppressed"
        );
    });
    let (sd2, _, _) = stream_cached_with_transform(sp2, dialect, Some(&split_t));
    assert_eq!(sd2.0.len(), 3);
    assert_eq!(para_text(&sd2.0[1]), "left");
    assert_eq!(para_text(&sd2.0[2]), "right more");
}

#[test]
fn reference_definitions_raw_or_transform_synthesized_fall_back_to_full_reparse() {
    let dialect = Dialect::new();

    // Synthesized `[ref]: https://example.com` produced by the transform only on the appended tail.
    let t = InputTransform::new(|s| {
        s.match_indices("@@REF@@")
            .map(|(at, m)| InputEdit::new(at..at + m.len(), "[ref]: https://example.com"))
            .collect()
    })
    .key(41u64);

    let s1 = "xform-ref: visit [ref]\n\nmiddle block\n";
    let s2 = "xform-ref: visit [ref]\n\nmiddle block\n\n@@REF@@\n";
    let (d1, _, _) = stream_cached_with_transform(s1, dialect, Some(&t));
    match &d1.0[0] {
        Block::Para(inl) => assert!(inl.links.is_empty()),
        other => panic!("expected para, got {other:?}"),
    }

    let (d2, _, _) = stream_cached_with_transform(s2, dialect, Some(&t));
    match &d2.0[0] {
        Block::Para(inl) => {
            assert_eq!(inl.links.len(), 1, "synthesized ref def must resolve earlier link");
            assert_eq!(inl.links[0].2, "https://example.com");
        }
        other => panic!("expected para, got {other:?}"),
    }
    STREAMS.with_borrow(|c| {
        assert!(c.peek_with_transform(s2, dialect, &t).unwrap().has_ref_def);
    });

    // Raw reference link definition appended on tail also triggers full re-parse.
    let raw_t = InputTransform::new(|s| replace_blocked_images(s, false)).key(42u64);
    let r1 = "xform-rawref: [go] ![p](https://blocked.test/p.png)\n\nsecond\n";
    let r2 = format!("{r1}\n[go]: https://rune.test\n");
    let _d_r1 = stream_cached_with_transform(r1, dialect, Some(&raw_t));
    let (d_r2, _, _) = stream_cached_with_transform(&r2, dialect, Some(&raw_t));
    match &d_r2.0[0] {
        Block::Para(inl) => {
            assert_eq!(inl.text, "xform-rawref: go [image: p]");
            assert_eq!(inl.links.len(), 1);
            assert_eq!(inl.links[0].2, "https://rune.test");
        }
        other => panic!("expected para, got {other:?}"),
    }
}

#[test]
fn raw_source_byte_offsets_stay_accurate_for_find_highlights_starts_and_tasks() {
    let dialect = Dialect::new();
    let raw = "xform-off: See ![cat](https://blocked.test/cat.png) here.\n\n- [ ] buy ![milk](https://blocked.test/milk.png) now\n";
    let t = InputTransform::new(|s| replace_blocked_images(s, false)).key(51u64);

    let img_cat_start = raw.find("![cat]").unwrap();
    let img_cat_end = raw.find(") here.").unwrap() + 1;
    let here_start = raw.find("here").unwrap();
    let list_line_start = raw.find("- [ ]").unwrap();
    let task_bracket = raw[list_line_start..].find('[').map(|d| list_line_start + d).unwrap();
    let now_start = raw.find("now").unwrap();

    // `find_with_transform` returns exact raw source byte ranges.
    assert_eq!(
        find_with_transform(raw, "here", Case::Sensitive, dialect, &t),
        vec![vec![here_start..here_start + 4]],
    );
    assert_eq!(
        find_with_transform(raw, "[image: cat]", Case::Sensitive, dialect, &t),
        vec![vec![img_cat_start..img_cat_end]],
    );
    assert_eq!(
        find_with_transform(raw, "cat", Case::Sensitive, dialect, &t),
        vec![vec![img_cat_start..img_cat_end]],
    );
    assert_eq!(
        find_with_transform(raw, "now", Case::Sensitive, dialect, &t),
        vec![vec![now_start..now_start + 3]],
    );

    // `Rendered::new_with_transform` agrees with `find_with_transform`.
    let rendered = Rendered::new_with_transform(raw, dialect, &t);
    assert_eq!(
        rendered.find(raw, "here", Case::Sensitive),
        vec![vec![here_start..here_start + 4]],
    );
    assert_eq!(
        rendered.find(raw, "cat", Case::Sensitive),
        vec![vec![img_cat_start..img_cat_end]],
    );
    assert_eq!(
        Markdown::find_with_transform(raw, "now", Case::Sensitive, dialect, &t),
        vec![vec![now_start..now_start + 3]],
    );

    // `starts` (for `block_keys` / `copy_source`), `tasks` (for `on_task`), and `SpanMap::map_ranges`
    // (for `Markdown::highlights`) all map to raw source offsets.
    let ((blocks, _, tasks, starts, maps), _) = doc_cached_with_transform(raw, dialect, Some(&t));
    assert_eq!(*starts, vec![0, list_line_start]);
    assert_eq!(tasks[0].map(|(_, at)| at), Some(task_bracket));
    assert_eq!(&raw[task_bracket..task_bracket + 3], "[ ]");

    let Block::Para(inl) = &blocks[0] else { panic!("expected para") };
    let BlockMap::Inline(span_map) = &maps[0] else { panic!("expected inline map") };
    let cat_rendered = span_map.map_ranges(std::slice::from_ref(&(img_cat_start..img_cat_end)), &inl.text);
    assert_eq!(cat_rendered.len(), 1);
    assert_eq!(&inl.text[cat_rendered[0].clone()], "[image: cat]");
    let here_rendered = span_map.map_ranges(std::slice::from_ref(&(here_start..here_start + 4)), &inl.text);
    assert_eq!(here_rendered.len(), 1);
    assert_eq!(&inl.text[here_rendered[0].clone()], "here");

    // Deletion & pure insertion preserve exact raw ranges for surviving text.
    let del_raw = "xform-del: abXXcd";
    let del_t = InputTransform::new(|s| {
        s.match_indices("XX").map(|(at, m)| InputEdit::delete(at..at + m.len())).collect()
    });
    let cd_start = del_raw.find("cd").unwrap();
    assert_eq!(
        find_with_transform(del_raw, "cd", Case::Sensitive, dialect, &del_t),
        vec![vec![cd_start..cd_start + 2]],
    );
    let ab_start = del_raw.find("ab").unwrap();
    assert_eq!(
        find_with_transform(del_raw, "abcd", Case::Sensitive, dialect, &del_t),
        vec![vec![ab_start..ab_start + 2, cd_start..cd_start + 2]],
    );

    let ins_raw = "xform-ins: Hello world";
    let ins_at = ins_raw.find("world").unwrap();
    let ins_t = InputTransform::new(move |_| vec![InputEdit::insert(ins_at, "**bold** ")]);
    assert_eq!(
        find_with_transform(ins_raw, "world", Case::Sensitive, dialect, &ins_t),
        vec![vec![ins_at..ins_at + 5]],
    );

    // Same-byte-length multi-byte UTF-8 replacement (`é` 2 bytes -> `ab` 2 bytes) does not merge
    // into surrounding unchanged spans, so searching `a` highlights only `é`.
    let utf_raw = "xform-utf: hi é!";
    let e_start = utf_raw.find('é').unwrap();
    let e_end = e_start + 'é'.len_utf8();
    let utf_t = InputTransform::new(|s| {
        s.match_indices('é').map(|(at, m)| InputEdit::new(at..at + m.len(), "ab")).collect()
    });
    assert_eq!(
        find_with_transform(utf_raw, "a", Case::Sensitive, dialect, &utf_t),
        vec![vec![e_start..e_end]],
    );
}

#[test]
fn concurrent_streams_reentrant_transform_and_markdown_builder_integration() {
    let dialect = Dialect::new();
    let ta = InputTransform::new(|s| {
        // Re-entrantly query the parse cache inside the transform closure: must not panic.
        let _inner = parse_cached_with("xform-reentrant-helper", Dialect::new());
        replace_blocked_images(s, false)
    })
    .key(61u64);
    let tb = InputTransform::new(rewrite_soft_breaks_outside_fences).key(62u64);

    let doc_a: String = (0..10).map(|i| format!("xform-ca-{i} ![a](https://blocked.test/{i}.png)\n\n")).collect();
    let doc_b: String = (0..10).map(|i| format!("xform-cb-{i} l1\nl2\n\n")).collect();
    let mut at = 0usize;
    let max = doc_a.len().max(doc_b.len());
    while at < max {
        at = (at + 31).min(max);
        let (da, _, _) = stream_cached_with_transform(&doc_a[..at.min(doc_a.len())], dialect, Some(&ta));
        let (db, _, _) = stream_cached_with_transform(&doc_b[..at.min(doc_b.len())], dialect, Some(&tb));
        if at >= doc_a.len() {
            assert_eq!(para_text(&da.0[0]), "xform-ca-0 [image: a]");
        }
        if at >= doc_b.len() {
            assert_eq!(para_text(&db.0[0]), "xform-cb-0 l1\nl2");
        }
    }

    // End-to-end `Markdown::build` combining `input_transform`, `hard_breaks`, `html_as_text`,
    // `text_links`, `highlights`, `selectable`, and `copy_source`.
    let kit = Kit::neutral(true);
    let src = "xform-e2e: <span>tag</span> ![x](https://blocked.test/x.png) @42";
    let d = Dialect::new().hard_breaks(true).html_as_text(true);
    // Also exercises re-entrant `CACHE` read inside a `CACHE` miss via `find_with_transform`.
    let matches = find_with_transform(src, "tag", Case::Sensitive, d, &ta);
    let _el = Markdown::new(src)
        .dialect(d)
        .streaming(true)
        .input_transform(ta)
        .text_links(1u64, |run| {
            run.match_indices("@42")
                .map(|(pos, m)| TextLink::new(pos..pos + m.len(), "user:42"))
                .collect()
        })
        .highlights(matches)
        .selectable(true)
        .copy_source(true)
        .build(&kit);
}

#[test]
fn boundary_insertions_and_deletions_never_duplicate_on_append() {
    let dialect = Dialect::new();

    // Pure insertion at the start of paragraph 2 stays with the tail cut rather than duplicating.
    let ins_t = InputTransform::new(|s| {
        s.match_indices("NOTE:").map(|(at, _)| InputEdit::insert(at, "> ")).collect()
    })
    .key(71u64);
    let s1 = "xform-bins-p1\n\nNOTE: first\n";
    let s2 = "xform-bins-p1\n\nNOTE: first\nsecond";
    let (_, m1, _) = stream_cached_with_transform(s1, dialect, Some(&ins_t));
    let (d2, m2, _) = stream_cached_with_transform(s2, dialect, Some(&ins_t));
    assert!(Rc::ptr_eq(&m1[0], &m2[0]));
    assert_eq!(*d2.0, parse_with_transform(s2, dialect, &ins_t));

    // Pure deletion of a marker line at the start of paragraph 2 keeps the cut safe.
    let del_t = InputTransform::new(|s| {
        s.match_indices("<!-- hide -->\n").map(|(at, m)| InputEdit::delete(at..at + m.len())).collect()
    })
    .key(72u64);
    let r1 = "xform-bdel-p1\n\n<!-- hide -->\nvisible\n";
    let r2 = "xform-bdel-p1\n\n<!-- hide -->\nvisible\nmore";
    let (_, rm1, _) = stream_cached_with_transform(r1, dialect, Some(&del_t));
    let (rd2, rm2, _) = stream_cached_with_transform(r2, dialect, Some(&del_t));
    assert!(Rc::ptr_eq(&rm1[0], &rm2[0]));
    assert_eq!(*rd2.0, parse_with_transform(r2, dialect, &del_t));

    // Direct `map_cut` checks around boundary edits.
    let raw = "p1\n\np2\n";
    let after_ins = [AppliedEdit { raw: 4..4, out: 4..6 }];
    assert_eq!(map_cut(&after_ins, raw, 4, 9), Some(4));
    assert_eq!(map_cut(&after_ins, raw, 5, 9), None);
    assert_eq!(map_cut(&after_ins, raw, 6, 9), None);
    assert_eq!(map_point_start(&after_ins, 4, raw.len()), 4);
    assert_eq!(map_point_end(&after_ins, 6, raw.len()), 4);
    assert_eq!(map_point_start(&after_ins, 6, raw.len()), 4);
}

#[test]
fn equal_byte_length_replacements_map_submatches_to_full_raw_edit_range() {
    let dialect = Dialect::new();

    // Equal-byte-length ASCII replacement (`abcd` -> `wxyz`, 4 -> 4 bytes): any sub-match inside
    // the replacement must expand to the full raw edit range rather than slicing `abcd` linearly.
    let raw = "xform-eqlen: pre abcd post";
    let pre = raw.find("pre").unwrap();
    let edit_start = raw.find("abcd").unwrap();
    let edit_end = edit_start + 4;
    let post = raw.find("post").unwrap();
    let t = InputTransform::new(|s| {
        s.match_indices("abcd").map(|(at, m)| InputEdit::new(at..at + m.len(), "wxyz")).collect()
    })
    .key(73u64);

    assert_eq!(find_with_transform(raw, "xy", Case::Sensitive, dialect, &t), vec![vec![edit_start..edit_end]]);
    assert_eq!(find_with_transform(raw, "wx", Case::Sensitive, dialect, &t), vec![vec![edit_start..edit_end]]);
    assert_eq!(find_with_transform(raw, "wxyz", Case::Sensitive, dialect, &t), vec![vec![edit_start..edit_end]]);
    assert_eq!(find_with_transform(raw, "pre", Case::Sensitive, dialect, &t), vec![vec![pre..pre + 3]]);
    assert_eq!(find_with_transform(raw, "post", Case::Sensitive, dialect, &t), vec![vec![post..post + 4]]);
    assert_eq!(find_with_transform(raw, "yz po", Case::Sensitive, dialect, &t), vec![vec![edit_start..post + 2]]);

    // `Rendered::source_ranges` agrees and rejects non-UTF-8-boundary offsets.
    let mb_raw = "xform-eqlen-mb: hi αβ!";
    let mb_start = mb_raw.find("αβ").unwrap();
    let mb_end = mb_start + "αβ".len();
    let mb_t = InputTransform::new(|s| {
        s.match_indices("αβ").map(|(at, m)| InputEdit::new(at..at + m.len(), "γδ")).collect()
    })
    .key(74u64);
    assert_eq!(find_with_transform(mb_raw, "γ", Case::Sensitive, dialect, &mb_t), vec![vec![mb_start..mb_end]]);
    let rendered = Rendered::new_with_transform(mb_raw, dialect, &mb_t);
    let vis = rendered.texts().next().unwrap();
    let gamma = vis.find('γ').unwrap();
    let delta = vis.find('δ').unwrap();
    assert_eq!(rendered.source_ranges(mb_raw, 0, gamma..gamma + 'γ'.len_utf8()), vec![mb_start..mb_end]);
    assert!(rendered.source_ranges(mb_raw, 0, gamma + 1..delta).is_empty());
    assert!(rendered.source_ranges(mb_raw, 0, gamma..gamma + 1).is_empty());
    assert!(rendered.source_ranges(mb_raw, 0, gamma..gamma).is_empty());
    assert!(rendered.source_ranges(mb_raw, 0, vis.len()..vis.len() + 1).is_empty());
    assert!(rendered.source_ranges(mb_raw, 1, 0..1).is_empty());

    // Soft breaks (`\n` -> ` `) stay isolated so sub-matches do not expand to the whole line.
    let soft = "xform-eqlen-soft: first line\nsecond line";
    let hit = find(soft, "line second", Case::Sensitive);
    assert_eq!(hit.len(), 1);
    assert_eq!(&soft[hit[0][0].clone()], "line\nsecond");
    assert_eq!(find("a\nb", "b", Case::Sensitive), vec![vec![2..3]]);
    assert_eq!(find("a\nb", "a b", Case::Sensitive), vec![vec![0..3]]);
    assert_eq!(find("a\r\nb", "b", Case::Sensitive), vec![vec![3..4]]);
    assert_eq!(find("a\r\nb", "a b", Case::Sensitive), vec![vec![0..4]]);
    assert_eq!(find("`one\ntwo`", "two", Case::Sensitive), vec![vec![5..8]]);

    // Explicit multi-byte `InputEdit` replacing `"a\nb"` with `"a b"` must expand sub-matches to
    // the full raw edit range rather than treating the newline-to-space substitution as linear.
    let nl_t = InputTransform::new(|_| vec![InputEdit::new(0..3, "a b")]).key(75u64);
    assert_eq!(find_with_transform("a\nb", "b", Case::Sensitive, dialect, &nl_t), vec![vec![0..3]]);
    assert_eq!(find_with_transform("a\nb", "a", Case::Sensitive, dialect, &nl_t), vec![vec![0..3]]);
    assert_eq!(Rendered::new_with_transform("a\nb", dialect, &nl_t).find("a\nb", "b", Case::Sensitive), vec![vec![0..3]]);

    // A parser soft break in the same paragraph as an explicit newline-to-space edit stays exact.
    let mixed = "pre a\nb mid\nend";
    let mixed_t = InputTransform::new(|_| vec![InputEdit::new(4..7, "a b")]).key(76u64);
    assert_eq!(find_with_transform(mixed, "b", Case::Sensitive, dialect, &mixed_t), vec![vec![4..7]]);
    assert_eq!(find_with_transform(mixed, "mid end", Case::Sensitive, dialect, &mixed_t), vec![vec![8..15]]);
    assert_eq!(find_with_transform(mixed, "end", Case::Sensitive, dialect, &mixed_t), vec![vec![12..15]]);

    // Explicit `"a\rb"` -> `"a\nb"` under `hard_breaks(true)` also expands to the full raw edit.
    let cr_t = InputTransform::new(|_| vec![InputEdit::new(0..3, "a\nb")]).key(77u64);
    assert_eq!(
        find_with_transform("a\rb", "b", Case::Sensitive, Dialect::new().hard_breaks(true), &cr_t),
        vec![vec![0..3]],
    );
}
