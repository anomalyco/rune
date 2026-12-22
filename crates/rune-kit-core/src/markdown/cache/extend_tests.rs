use std::rc::Rc;

use super::super::source::AppendableSource;
use super::super::verified::VerifiedSlotKey;
use super::super::{
    CACHE, PARSES, STREAMS, doc_cached_verified, doc_cached_with_meta, stream_cached_verified,
    stream_cached_with_meta, stream_cached_with_transform,
};
use crate::markdown::memo::precompute_block;
use crate::markdown::parser::{PARSED_BYTES, parse_doc_with};
use crate::markdown::stream::parse_streaming_with;
use crate::markdown::{Block, Dialect, InputEdit, InputTransform};

fn assert_list_prefix_matches_whole(prefix: &str, dialect: Dialect, streaming: bool) {
    let (got, meta) = if streaming {
        stream_cached_with_meta(prefix, dialect)
    } else {
        doc_cached_with_meta(prefix, dialect)
    };
    let want = if streaming {
        parse_streaming_with(prefix, dialect)
    } else {
        parse_doc_with(prefix, dialect)
    };
    assert_eq!(*got.0, want.0, "blocks mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.1, &want.1[..], "sources mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.2, &want.2[..], "tasks mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.3, &want.4[..], "starts mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.4, &want.5[..], "maps mismatch (streaming={streaming}) at {prefix:?}");

    let entry = if streaming {
        STREAMS.with_borrow(|c| c.peek(prefix, dialect).expect("stream entry").clone())
    } else {
        CACHE.with_borrow(|c| c.peek(prefix, dialect).expect("doc entry").clone())
    };
    assert_eq!(&*entry.cuts, &want.3[..], "cuts mismatch (streaming={streaming}) at {prefix:?}");

    assert_eq!(meta.len(), want.0.len());
    let mut fresh_meta_bytes = 0usize;
    for (i, b) in want.0.iter().enumerate() {
        let fresh = precompute_block(b, want.5.get(i));
        assert_eq!(meta[i].digest, fresh.digest, "PreBlock digest mismatch at block {i}");
        assert_eq!(meta[i].flags, fresh.flags, "PreBlock flags mismatch at block {i}");
        assert_eq!(meta[i].dir, fresh.dir, "PreBlock dir mismatch at block {i}");
        assert_eq!(meta[i].links(), fresh.links(), "PreBlock links mismatch at block {i}");
        fresh_meta_bytes += fresh.heap_bytes();
    }
    let live_ast = super::super::bytes::doc_ast_bytes(&got.0, &got.4, &got.1);
    assert_eq!(entry.ast_bytes, live_ast, "ast_bytes mismatch at {prefix:?}");
    assert_eq!(entry.meta_bytes, fresh_meta_bytes, "meta_bytes mismatch at {prefix:?}");
}

#[test]
fn long_streaming_list_extends_in_linear_bytes_not_quadratic() {
    let dialect = Dialect::default();
    let mut doc = String::from("# Long list\n\n");
    for i in 0..220 {
        doc.push_str(&format!("- Item {i} with **bold** and `code_{i}`\n"));
        if i % 10 == 0 {
            doc.push_str(&format!("  - Nested child {i}.a\n  - Nested child {i}.b\n"));
        }
    }
    doc.push_str("\nClosing paragraph after list.\n");

    let before_parses = PARSES.with(std::cell::Cell::get);
    let before_bytes = PARSED_BYTES.with(std::cell::Cell::get);

    // Stream the document in 24-byte chunks so every list item receives incremental updates.
    let mut pos = 0usize;
    while pos < doc.len() {
        pos = (pos + 24).min(doc.len());
        while pos < doc.len() && !doc.is_char_boundary(pos) {
            pos += 1;
        }
        let _ = stream_cached_with_meta(&doc[..pos], dialect);
    }

    let after_parses = PARSES.with(std::cell::Cell::get);
    let parsed_bytes = PARSED_BYTES.with(std::cell::Cell::get) - before_bytes;
    let whole_parses = after_parses.0 - before_parses.0;
    let tail_parses = after_parses.1 - before_parses.1;

    assert!(whole_parses <= 4, "long list stream must not reparse whole repeatedly: {whole_parses}");
    assert!(tail_parses > 200, "long list stream should use incremental sub-cuts: {tail_parses}");
    // Quadratic reparsing of ~12 KB in 24 B steps would parse > 3,000,000 bytes.
    // With O(tail_item) list sub-cuts, total parsed bytes stay well under 20x doc.len().
    assert!(
        parsed_bytes < doc.len() * 20,
        "parsed bytes must stay O(N), not O(N^2): parsed={parsed_bytes}, doc_len={}",
        doc.len(),
    );

    assert_list_prefix_matches_whole(&doc, dialect, true);
}

#[test]
fn list_subcuts_match_whole_parse_across_ordered_tasks_markers_and_ref_defs() {
    let dialect = Dialect::default();
    let docs = [
        // Ordered list with marker change, nested sub-list, and trailing paragraph.
        "1. first\n2. second\n   - nested a\n   - nested b\n3. third\n1) split list\n\nAfter.\n",
        // GFM task list with mixed states and code fences inside items.
        "- [x] done\n- [~] active\n- [ ] open\n  ```rs\n  let x = 1;\n  ```\n- [x] final\n",
        // Bullet marker change from `-` to `*` starts a new top-level list.
        "- dash 1\n- dash 2\n* star 1\n* star 2\n",
        // Late link reference definition invalidates incremental cut and resolves earlier link.
        "- see [ref]\n- item two\n- item three\n\n[ref]: https://example.com\n",
    ];
    for doc in docs {
        for streaming in [false, true] {
            for end in (1..=doc.len()).filter(|&i| doc.is_char_boundary(i)) {
                assert_list_prefix_matches_whole(&doc[..end], dialect, streaming);
            }
        }
    }

    // Verify settled top-level blocks before a streaming list stay Rc-shared across list sub-cuts.
    let s1 = "Intro paragraph.\n\n- item 0\n- item 1\n- item 2";
    let s2 = "Intro paragraph.\n\n- item 0\n- item 1\n- item 2 extended";
    let (d1, m1) = stream_cached_with_meta(s1, dialect);
    let (d2, m2) = stream_cached_with_meta(s2, dialect);
    assert!(Rc::ptr_eq(&m1[0], &m2[0]), "settled intro block before list must remain shared");
    assert!(matches!(&d1.0[1], Block::List { items, .. } if items.len() == 3));
    assert!(matches!(&d2.0[1], Block::List { items, .. } if items.len() == 3));
}

#[test]
fn tight_to_loose_and_loose_to_tight_tail_list_transitions_match_whole_parse() {
    let dialect = Dialect::default();

    // Tight-to-loose transition: appending `\n- gamma\n` converts the enclosing list from tight
    // to loose so `list_interrupts` now splits `2. nested` in item 0 into a nested ordered list.
    let tight_base = "- alpha
  2. nested
- beta
";
    let loose_full = "- alpha
  2. nested
- beta

- gamma
";
    for streaming in [false, true] {
        assert_list_prefix_matches_whole(tight_base, dialect, streaming);
        assert_list_prefix_matches_whole(loose_full, dialect, streaming);
        let (got, _) = if streaming {
            stream_cached_with_meta(loose_full, dialect)
        } else {
            doc_cached_with_meta(loose_full, dialect)
        };
        let Block::List { items, .. } = &got.0[0] else {
            panic!("expected top-level list");
        };
        assert_eq!(items.len(), 3);
        assert!(
            items[0].iter().any(|b| matches!(b, Block::List { start: Some(2), .. })),
            "tight-to-loose transition must reparse item 0 with nested ordered list (streaming={streaming})",
        );
    }

    // Reverse: an already-loose list receiving a tight-looking tail item containing `2. nested`
    // must also match whole-document loose parsing.
    let loose_base = "- alpha

- beta
";
    let loose_tail = "- alpha

- beta
- gamma
  2. nested
";
    for streaming in [false, true] {
        assert_list_prefix_matches_whole(loose_base, dialect, streaming);
        assert_list_prefix_matches_whole(loose_tail, dialect, streaming);
        let (got, _) = if streaming {
            stream_cached_with_meta(loose_tail, dialect)
        } else {
            doc_cached_with_meta(loose_tail, dialect)
        };
        let Block::List { items, .. } = &got.0[0] else {
            panic!("expected top-level list");
        };
        assert_eq!(items.len(), 3);
        assert!(
            items[2].iter().any(|b| matches!(b, Block::List { start: Some(2), .. })),
            "loose list tail item must preserve loose nested ordered list parsing (streaming={streaming})",
        );
    }
}
fn assert_verified_code_prefix_matches(
    got: &super::super::Doc,
    meta: &super::super::Meta,
    prefix: &str,
    dialect: Dialect,
    streaming: bool,
    slot_key: VerifiedSlotKey,
) {
    let want = if streaming { parse_streaming_with(prefix, dialect) } else { parse_doc_with(prefix, dialect) };
    assert_eq!(*got.0, want.0, "verified blocks mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.1, &want.1[..], "verified sources mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.2, &want.2[..], "verified tasks mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.3, &want.4[..], "verified starts mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.4, &want.5[..], "verified maps mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(meta.len(), want.0.len());
    let mut fresh_meta_bytes = 0usize;
    for (i, b) in want.0.iter().enumerate() {
        let fresh = precompute_block(b, want.5.get(i));
        assert_eq!(meta[i].digest, fresh.digest, "verified PreBlock digest mismatch at block {i}");
        assert_eq!(meta[i].flags, fresh.flags, "verified PreBlock flags mismatch at block {i}");
        assert_eq!(meta[i].dir, fresh.dir, "verified PreBlock dir mismatch at block {i}");
        assert_eq!(meta[i].links(), fresh.links(), "verified PreBlock links mismatch at block {i}");
        fresh_meta_bytes += fresh.heap_bytes();
    }
    let tls = if streaming { &STREAMS } else { &CACHE };
    let (ast_bytes, meta_bytes) = tls.with_borrow(|c| {
        let entry = c.verified.peek(&slot_key).expect("verified slot");
        assert_eq!(&*entry.parsed.cuts, &want.3[..], "verified cuts mismatch at {prefix:?}");
        (entry.parsed.ast_bytes, entry.parsed.meta_bytes)
    });
    assert_eq!(ast_bytes, super::super::bytes::doc_ast_bytes(&got.0, &got.4, &got.1), "verified ast_bytes mismatch");
    assert_eq!(meta_bytes, fresh_meta_bytes, "verified meta_bytes mismatch");
}

#[test]
fn open_code_tail_matches_whole_parse_byte_by_byte() {
    let dialect = Dialect::default();
    let docs = [
        "```rs\nfn main() {\n    let s = \"hello `world` $x ~y\";\n}\n```\n",
        "~~~ts\nconst a = `template ${x}`;\n~~~\n",
        "~~~ts~info\nconst b = 1;\n~~~\n",
        "```diff\n+added line\n-removed line\n context\n```\n",
        "```patch\n+p\n-q\n```\n",
        "```mermaid\ngraph TD\n  A-->B\n```\n",
        "Intro.\n\n```rs\nlet a = 1;\n``\nlet b = 2;\n```x\n````\nAfter.\n",
        "````md\n```rs\ninner\n```\n````\n",
        "```rs\n    ```\nmore\n```\n",
        "```rs\n> ```\nmore\n```\n",
        "```rs\n\t```\nmore\n```\n",
        "```rs\n\x0b```\nmore\n```\n",
        "```rs\n\u{00a0}```\nmore\n```\n",
        "```rs\n```\u{00a0}\nmore\n```\n",
        "```rs\n\n\n\n```\n",
        "```rs\n```\n",
        "```rs\n\na\n\nb\n\n",
        "```rs\r\nlet a = 1;\r\nlet b = 2;\r\n```\r\n",
        "```rs\nlet a = 1;\r\nlet b = 2;\rlet c = 3;\n```\n",
        "```rs\nlet z = \"a\0b\";\nnext\n```\n",
        "```rs\n// 日本語 🚀 café\nlet x = \"αβγ\";\n```\n",
        " ```rs\n a\n  b\n```\n",
        "   ~~~py\n   x = 1\n   ~~~\n",
        "```a`b\nhello\n```",
        "See [r].\n\n```ts\n[r]: https://inside.example\n```\n\n[r]: https://outside.example\n",
        "```sh\n| a | b |\n|---|---|\n$$x + y$$\n\\(z\\)\n```\n",
    ];
    for (idx, doc) in docs.iter().enumerate() {
        for streaming in [false, true] {
            let sid = 0xC0DE_7A11_0000 + (idx as u64) * 2 + u64::from(streaming);
            let mut buf = AppendableSource::with_text(sid, "");
            let sk = VerifiedSlotKey { source_id: sid, dialect, transform_id: None };
            let mut prev = 0usize;
            for end in (1..=doc.len()).filter(|&i| doc.is_char_boundary(i)) {
                let prefix = &doc[..end];
                assert_list_prefix_matches_whole(prefix, dialect, streaming);
                buf.append(&doc[prev..end]);
                prev = end;
                let (vdoc, vmeta, _, _) = if streaming {
                    stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, true)
                } else {
                    doc_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, true)
                };
                assert_verified_code_prefix_matches(&vdoc, &vmeta, prefix, dialect, streaming, sk);
            }
        }
    }

    // Holding the prior Meta alive exercises the shared Rc<PreBlock> allocation path without mutating old digests.
    let s1 = "Intro.\n\n```rs\nlet a = 1;\n";
    let s2 = "Intro.\n\n```rs\nlet a = 1;\nlet b = 2;";
    let (d1, m1) = stream_cached_with_meta(s1, dialect);
    let old_digest = m1[1].digest;
    let (d2, m2) = stream_cached_with_meta(s2, dialect);
    assert!(Rc::ptr_eq(&m1[0], &m2[0]), "settled intro block must stay shared");
    assert_eq!(m1[1].digest, old_digest, "shared prior PreBlock must remain immutable");
    assert_eq!(m1[1].digest, precompute_block(&d1.0[1], d1.4.get(1)).digest);
    assert_eq!(m2[1].digest, precompute_block(&d2.0[1], d2.4.get(1)).digest);

    // Non-identity InputTransform inside an open fence must not be bypassed by CodeTail.
    let redact = InputTransform::new(|slice| {
        slice.match_indices("SECRET").map(|(at, m)| InputEdit::new(at..at + m.len(), "X")).collect()
    });
    let _ = stream_cached_with_transform("```rs\nlet a = 1;\n", dialect, Some(&redact));
    let (td, _, _) = stream_cached_with_transform("```rs\nlet a = 1;\nlet k = SECRET;", dialect, Some(&redact));
    assert!(matches!(&td.0[0], Block::Code(c) if c.contains("let k = X;") && !c.contains("SECRET")));
}

#[test]
fn open_code_tail_streams_in_zero_reparse_bytes_across_20kb_fences() {
    let dialect = Dialect::default();
    let line = "let value_x = compute_item(42, `ok`, $y, ~z);\n";
    let multi_body = line.repeat(450);
    let single_body = "x".repeat(20_480);
    let cases = [
        ("rs-standalone", "```rs\n", multi_body.as_str(), "```\n"),
        ("rs-after-intro", "Intro paragraph.\n\n```rs\n", multi_body.as_str(), "```\n"),
        ("diff-standalone", "```diff\n", multi_body.as_str(), "```\n"),
        ("mermaid-standalone", "```mermaid\n", multi_body.as_str(), "```\n"),
        ("single-line-20kb", "```js\n", single_body.as_str(), "\n```\n"),
    ];
    for (idx, (label, open, body, close)) in cases.iter().enumerate() {
        let doc = format!("{open}{body}{close}");
        let open_end = open.len();
        let close_start = open_end + body.len();
        let _ = stream_cached_with_meta(&doc[..open_end], dialect);
        let b0 = PARSED_BYTES.with(std::cell::Cell::get);
        let p0 = PARSES.with(std::cell::Cell::get);
        let mut pos = open_end;
        while pos < close_start {
            pos = (pos + 32).min(close_start);
            let _ = stream_cached_with_meta(&doc[..pos], dialect);
        }
        assert_eq!(PARSED_BYTES.with(std::cell::Cell::get) - b0, 0, "{label}: cached open fence must reparse 0 bytes");
        assert_eq!(PARSES.with(std::cell::Cell::get).0 - p0.0, 0, "{label}: cached open fence must do 0 whole parses");
        assert_list_prefix_matches_whole(&doc[..close_start], dialect, true);
        let _ = stream_cached_with_meta(&doc, dialect);
        assert_list_prefix_matches_whole(&doc, dialect, true);

        let sid = 0xC0DE_20EB_0000 + idx as u64;
        let mut buf = AppendableSource::with_text(sid, &doc[..open_end]);
        let sk = VerifiedSlotKey { source_id: sid, dialect, transform_id: None };
        let _ = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
        let vb0 = PARSED_BYTES.with(std::cell::Cell::get);
        let mut vpos = open_end;
        while vpos < close_start {
            let next = (vpos + 32).min(close_start);
            buf.append(&doc[vpos..next]);
            vpos = next;
            let _ = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
        }
        assert_eq!(PARSED_BYTES.with(std::cell::Cell::get) - vb0, 0, "{label}: verified open fence must reparse 0 bytes");
        buf.append(close);
        let (vd, vm, _, _) = stream_cached_verified(buf.as_str(), buf.stream_key(), dialect, None, false);
        assert_verified_code_prefix_matches(&vd, &vm, &doc, dialect, true, sk);
    }
}
