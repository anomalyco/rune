use std::rc::Rc;

use super::super::{CACHE, PARSES, STREAMS, doc_cached_with_meta, stream_cached_with_meta};
use crate::markdown::memo::precompute_block;
use crate::markdown::parser::{PARSED_BYTES, parse_doc_with};
use crate::markdown::stream::parse_streaming_with;
use crate::markdown::{Block, Dialect};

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