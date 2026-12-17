use std::cell::Cell;
use std::rc::Rc;

use rune::{Env, Key, KeyEvent, Mods, Runtime, col};

use super::super::key::HASHED_SRC_BYTES;
use super::super::ref_def::REF_DEF_SCAN_BYTES;
use super::super::{
    CACHE, PARSES, REPARSED_BLOCKS, STREAMS, doc_cached_with_meta, stream_cached_with_meta,
    stream_cached_with_transform,
};
use super::{TableTail, count_gfm_delimiter_cols};
use crate::Kit;
use crate::markdown::memo::precompute_block;
use crate::markdown::parser::{PARSED_BYTES, parse_doc_with};
use crate::markdown::stream::parse_streaming_with;
use crate::markdown::{Block, Case, Dialect, InputEdit, InputTransform, Markdown, find_with};

fn assert_prefix_matches_whole(prefix: &str, dialect: Dialect, streaming: bool) {
    let (got, meta) =
        if streaming { stream_cached_with_meta(prefix, dialect) } else { doc_cached_with_meta(prefix, dialect) };
    let want = if streaming { parse_streaming_with(prefix, dialect) } else { parse_doc_with(prefix, dialect) };
    assert_eq!(*got.0, want.0, "blocks mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.1, &want.1[..], "sources mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.2, &want.2[..], "tasks mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.3, &want.4[..], "starts mismatch (streaming={streaming}) at {prefix:?}");
    assert_eq!(&*got.4, &want.5[..], "maps mismatch (streaming={streaming}) at {prefix:?}");

    let entry = if streaming {
        STREAMS.with_borrow(|c| c.peek(prefix, dialect).expect("stream cache entry").clone())
    } else {
        CACHE.with_borrow(|c| c.peek(prefix, dialect).expect("doc cache entry").clone())
    };
    assert_eq!(&*entry.cuts, &want.3[..], "cuts mismatch (streaming={streaming}) at {prefix:?}");

    // Verify PreBlock / PreTable digests and meta_bytes match fresh precompute_block.
    assert_eq!(meta.len(), want.0.len());
    let mut fresh_bytes = 0usize;
    for (i, b) in want.0.iter().enumerate() {
        let fresh = precompute_block(b, want.5.get(i));
        assert_eq!(meta[i].digest, fresh.digest, "PreBlock digest mismatch at block {i}, prefix={prefix:?}");
        assert_eq!(meta[i].flags, fresh.flags, "PreBlock flags mismatch at block {i}");
        assert_eq!(meta[i].dir, fresh.dir, "PreBlock dir mismatch at block {i}");
        assert_eq!(meta[i].links(), fresh.links(), "PreBlock links mismatch at block {i}");
        if let (Some(gt), Some(ft)) = (meta[i].table(), fresh.table()) {
            assert_eq!(gt.head.digest, ft.head.digest, "PreTable head digest mismatch");
            assert_eq!(gt.rows.len(), ft.rows.len(), "PreTable row count mismatch");
            for (r, (gr, fr)) in gt.rows.iter().zip(&ft.rows).enumerate() {
                assert_eq!(gr.digest, fr.digest, "PreRow[{r}] digest mismatch at prefix={prefix:?}");
            }
        }
        fresh_bytes += fresh.heap_bytes();
    }
    let live_ast = super::super::bytes::doc_ast_bytes(&got.0, &got.4, &got.1);
    assert_eq!(entry.ast_bytes, live_ast, "ast_bytes must match doc_ast_bytes() at {prefix:?}");
    let live_bytes: usize = meta.iter().map(|p| p.heap_bytes()).sum();
    assert_eq!(entry.meta_bytes, live_bytes, "meta_bytes must match live PreBlock::heap_bytes() at {prefix:?}");
    if !matches!(entry.table_tail, TableTail::Open(_)) {
        assert_eq!(entry.meta_bytes, fresh_bytes, "closed table must shrink spare PreRow capacity at {prefix:?}");
    }
}

fn assert_char_by_char_matches_whole(src: &str, dialect: Dialect, streaming: bool) {
    for end in (1..=src.len()).filter(|&i| src.is_char_boundary(i)) {
        assert_prefix_matches_whole(&src[..end], dialect, streaming);
    }
}

fn build_rich_table(rows: usize) -> String {
    let mut s = String::from(
        "| ID | Feature | Code & Escapes | Link | Notes |\n\
         | :--- | :---: | :--- | ---: | --- |\n",
    );
    for i in 0..rows {
        match i % 5 {
            0 => s.push_str(&format!(
                "| {i:03} | **bold {i}** and *em* | `a\\|b` and `fn_{i}()` | [doc {i}](https://example.com/{i}) | plain \\| pipe |\n"
            )),
            1 => s.push_str(&format!(
                "| {i:03} | ~~old {i}~~ | `x|y` | [site](https://example.org/{i}) | extra | truncated |\n"
            )),
            2 => s.push_str(&format!("| {i:03} | short row |\n")),
            3 => s.push_str(&format!(
                "| {i:03} | café 日本語 🚀 | `k_{i}` &amp; *ital* | https://auto.example/{i} | end {i} |\n"
            )),
            _ => s.push_str(&format!(
                "| {i:03} | [nested **bold**](https://example.net/{i}) | ``a `b` c`` | 100% | ok |\n"
            )),
        }
    }
    s
}

#[test]
fn delimiter_column_counter_enforces_gfm_rules() {
    assert_eq!(count_gfm_delimiter_cols("|---|---|"), Some(2));
    assert_eq!(count_gfm_delimiter_cols("   | :--- | :---: | ---: |   "), Some(3));
    assert_eq!(count_gfm_delimiter_cols("---|---"), Some(2));
    assert_eq!(count_gfm_delimiter_cols("|---|"), Some(1));
    assert_eq!(count_gfm_delimiter_cols("---|"), Some(1));
    assert_eq!(count_gfm_delimiter_cols("|---"), Some(1));
    assert_eq!(count_gfm_delimiter_cols("|---|---|\r"), Some(2));

    // Rejected: 4+ space indent, tab indent, no pipe, empty cell, invalid colons/chars.
    assert_eq!(count_gfm_delimiter_cols("    |---|---|"), None);
    assert_eq!(count_gfm_delimiter_cols("\t|---|---|"), None);
    assert_eq!(count_gfm_delimiter_cols("---"), None);
    assert_eq!(count_gfm_delimiter_cols("|---||"), None);
    assert_eq!(count_gfm_delimiter_cols("||---|"), None);
    assert_eq!(count_gfm_delimiter_cols("|:|:|"), None);
    assert_eq!(count_gfm_delimiter_cols("|::--|"), None);
    assert_eq!(count_gfm_delimiter_cols("|:-:-|"), None);
    assert_eq!(count_gfm_delimiter_cols("|---|x|"), None);
}

#[test]
fn streaming_100_row_table_token_by_token_matches_whole_and_copy_source() {
    let dialect = Dialect::default();
    let table = build_rich_table(100);
    let src = format!("Lead intro paragraph before table.\n\n{table}");

    // Stream with an irregular token stride that splits mid-cell, mid-pipe, mid-newline, mid-link,
    // and mid-UTF-8-sequence boundaries (snapped to char boundaries).
    let strides = [1usize, 3, 5, 2, 7, 4, 11, 1, 6, 9];
    let mut end = 0usize;
    let mut step_idx = 0usize;
    let mut settled_intro = None;
    let mut checked = 0usize;
    while end < src.len() {
        let step = strides[step_idx % strides.len()];
        step_idx += 1;
        end = (end + step).min(src.len());
        while end < src.len() && !src.is_char_boundary(end) {
            end += 1;
        }
        let prefix = &src[..end];
        let (doc, meta) = stream_cached_with_meta(prefix, dialect);
        let in_open_table = STREAMS
            .with_borrow(|c| c.peek(prefix, dialect).is_some_and(|e| matches!(e.table_tail, TableTail::Open(_))));
        if in_open_table && meta.len() >= 2 {
            match &settled_intro {
                None => settled_intro = Some(meta[0].clone()),
                Some(prev) => assert!(Rc::ptr_eq(prev, &meta[0]), "settled intro block must stay shared at end={end}"),
            }
        }
        // Spot-check bit-for-bit parity every ~15 ticks plus the final prefix.
        if step_idx % 15 == 0 || end == src.len() {
            assert_prefix_matches_whole(prefix, dialect, true);
            checked += 1;
        }
        let _ = doc;
    }
    assert!(checked > 50);

    // Also verify non-streaming (`doc_cached`) growth ends bit-for-bit identical.
    let mut pos = 0usize;
    while pos < src.len() {
        pos = (pos + 29).min(src.len());
        while pos < src.len() && !src.is_char_boundary(pos) {
            pos += 1;
        }
        doc_cached_with_meta(&src[..pos], dialect);
    }
    assert_prefix_matches_whole(&src, dialect, false);

    // Verify `find_with` raw byte offsets on escaped pipes, inline code, links, and UTF-8 cells.
    for needle in ["bold 0", "fn_50()", "doc 95", "日本語", "end 98"] {
        let want_at = src.find(needle).expect(needle);
        let hits = find_with(&src, needle, Case::Sensitive, dialect);
        let want_range = want_at..want_at + needle.len();
        assert!(
            hits.iter().any(|m| m.as_slice() == std::slice::from_ref(&want_range)),
            "find_with mismatch for {needle:?}: got {hits:?}, want {want_range:?}"
        );
    }

    // Verify `copy_source(true)` via Runtime preserves the raw Markdown source verbatim.
    let mut rt = Runtime::new(
        src.clone(),
        |s: &String, _| {
            col().w(800.0).child(
                Markdown::new(s.as_str())
                    .streaming(true)
                    .selectable(true)
                    .copy_source(true)
                    .build(&Kit::neutral(true))
                    .key("md"),
            )
        },
        (800.0, 4000.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.update(|_, tx| tx.select_all_text("md"));
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(2.0 / 60.0);
    let copied = clipboard.text().map(|t| t.to_string()).unwrap_or_default();
    assert_eq!(copied.trim_end(), src.trim_end(), "copy_source must match raw table source verbatim");
}

#[test]
fn streaming_100_and_200_row_tables_parse_linear_bytes_not_quadratic() {
    let dialect = Dialect::default();

    let measure_row_by_row = |rows: usize| -> (usize, usize, usize, usize, usize, usize) {
        let table = build_rich_table(rows);
        let mut breaks = Vec::new();
        for (i, b) in table.bytes().enumerate() {
            if b == b'\n' {
                breaks.push(i + 1);
            }
        }
        let b_parsed = PARSED_BYTES.with(Cell::get);
        let b_parses = PARSES.with(Cell::get);
        let b_scan = REF_DEF_SCAN_BYTES.with(Cell::get);
        let b_hash = HASHED_SRC_BYTES.with(Cell::get);

        for end in breaks {
            stream_cached_with_meta(&table[..end], dialect);
        }

        let parsed = PARSED_BYTES.with(Cell::get) - b_parsed;
        let parses = PARSES.with(Cell::get);
        let scanned = REF_DEF_SCAN_BYTES.with(Cell::get) - b_scan;
        let hashed = HASHED_SRC_BYTES.with(Cell::get) - b_hash;
        (table.len(), parsed, parses.0 - b_parses.0, parses.1 - b_parses.1, scanned, hashed)
    };

    // Reset max_len between runs so run 2's shorter prefixes aren't forced through full exact-hit
    // lookups against run 1's longer cached entry.
    let reset_streams = || {
        STREAMS.with_borrow_mut(|c| {
            c.docs.rest();
            c.docs.rest();
            c.docs.rest();
            c.max_len = 0;
        });
    };
    reset_streams();
    let (len100, bytes100, whole100, tail100, scan100, hash100) = measure_row_by_row(100);
    reset_streams();
    let (len200, bytes200, whole200, tail200, scan200, hash200) = measure_row_by_row(200);

    // Row-by-row streaming across 100 rows parses O(N) total bytes (<= 3x document size, vs ~50x O(N²)).
    assert!(whole100 <= 3, "100-row table must only full-parse header/delimiter (whole={whole100}, tail={tail100})");
    assert!(tail100 >= 95, "expected incremental tail parse per row (tail={tail100})");
    assert!(bytes100 <= len100 * 3, "row-by-row 100-row PARSED_BYTES must be O(N): parsed={bytes100}, len={len100}");
    assert!(
        scan100 <= len100 * 3,
        "row-by-row 100-row REF_DEF_SCAN_BYTES must be O(N): scanned={scan100}, len={len100}"
    );
    assert!(hash100 <= len100 * 3, "row-by-row 100-row HASHED_SRC_BYTES must be O(N): hashed={hash100}, len={len100}");

    // Scaling 100 -> 200 rows must grow linearly (~2x), not quadratically (~4x).
    assert!(whole200 <= 3, "200-row table whole parses={whole200}, tail={tail200}");
    assert!(bytes200 <= len200 * 3, "row-by-row 200-row PARSED_BYTES must be O(N): parsed={bytes200}, len={len200}");
    assert!(
        bytes200 * 10 <= bytes100 * 24,
        "scaling 100->200 rows must be ~2.0x (O(N)), not ~4.0x (O(N²)): 100={bytes100}, 200={bytes200}"
    );
    assert!(scan200 <= len200 * 3 && hash200 <= len200 * 3);

    // Token-by-token (8-byte chunks) scaling 100 -> 200 rows must ALSO scale linearly (~2x, not ~4x).
    let measure_tokens = |rows: usize| -> (usize, usize, usize) {
        let mut table = String::from("| Col A | Col B | Col C |\n| :--- | :---: | ---: |\n");
        for i in 0..rows {
            table.push_str(&format!("| row-{i:03} | **val {i}** | `k_{i}` |\n"));
        }
        let b_parsed = PARSED_BYTES.with(Cell::get);
        let b_parses = PARSES.with(Cell::get);
        let mut end = 0usize;
        while end < table.len() {
            end = (end + 8).min(table.len());
            stream_cached_with_meta(&table[..end], dialect);
        }
        let parsed = PARSED_BYTES.with(Cell::get) - b_parsed;
        let whole = PARSES.with(Cell::get).0 - b_parses.0;
        (table.len(), parsed, whole)
    };

    reset_streams();
    let (tlen100, tbytes100, twhole100) = measure_tokens(100);
    reset_streams();
    let (_tlen200, tbytes200, twhole200) = measure_tokens(200);
    // Without incremental table tail, 100 rows (~4000 B) in 8-byte tokens (~500 ticks) parses
    // ~1,000,000+ bytes (~250x tlen100). With TableTail, each tick parses only ~50 bytes (~25,000 B).
    assert!(twhole100 <= 12 && twhole200 <= 12, "whole parses: 100={twhole100}, 200={twhole200}");
    assert!(
        tbytes100 < tlen100 * 15,
        "token-by-token 100-row table parsed too many bytes: {tbytes100} (len={tlen100})"
    );
    assert!(
        tbytes200 * 10 <= tbytes100 * 24,
        "token-by-token scaling 100->200 must be ~2.0x (O(N)), not ~4.0x (O(N²)): 100={tbytes100}, 200={tbytes200}"
    );
}

#[test]
fn char_by_char_parity_across_pipes_escapes_code_links_padding_truncation_and_exits() {
    let dialect = Dialect::default();
    let cases = [
        // Escaped pipes, inline code with escaped and unescaped pipes, unclosed ticks, links, bold/em.
        "| A | B | C |\n|:---|:---:|---:|\n| `a\\|b` | **bold** | [x](https://e.test) |\n| `unclosed |   |   |\n|   |   |   |\n| 1 | 2 | 3 | 4 | 5 |\n| only-one |\n",
        // Unescaped pipe inside backticks + empty trailing line + resume.
        "| H1 | H2 |\n|---|---|\n| `a|b` |\n|   |\n| ok | done |\n",
        // Unclosed link dest in settled cell followed by empty row then normal row.
        "| H1 | H2 |\n|---|---|\n| [bad](url |\n|   |\n| good | row |\n",
        // 1-column table and pipeless-edge table.
        "| Only |\n|---|\n| row 1 |\n| **row 2** |\n\nAfter single-col.\n",
        "H1 | H2\n---|---\n1 | 2\n3 | 4\n\nNext para.\n",
        // Trailing blank line ending table, followed by a second table.
        "| A | B |\n|---|---|\n| 1 | 2 |\n\n| C | D |\n|:---|---:|\n| 3 | 4 |\n",
        // Table ended directly (no blank line) by rule, heading, fence, quote, list, and HTML.
        "| A | B |\n|---|---|\n| 1 | 2 |\n---\n| not | table |\n",
        "| A | B |\n|---|---|\n| 1 | 2 |\n# Heading\nBody\n",
        "| A | B |\n|---|---|\n| 1 | 2 |\n```rust\nlet x = 1;\n```\n",
        "| A | B |\n|---|---|\n| 1 | 2 |\n> quote\n\n- [ ] task\n",
        "| A | B |\n|---|---|\n| 1 | 2 |\n<!-- html -->\nAfter.\n",
        // Trailing markers (`*`, `**`, `!`, `]`, `` ` ``) at start of new rows.
        "| A | B |\n|---|---|\n| 1 | 2 |\n**bold** | *em*\n| ! | [ok](https://e.test) |\n",
        // Multi-byte UTF-8 (CJK, Arabic, emoji, combining accents).
        "| الاسم | 項目 | Emoji |\n|:---|:---:|---:|\n| ملف | 日本語 `コード` | 🚀✨ café |\n| سطر | テスト | 🎉 |\n",
    ];

    for case in cases {
        assert_char_by_char_matches_whole(case, dialect, true);
        assert_char_by_char_matches_whole(case, dialect, false);
    }

    // Also verify `html_as_text: true` and `autolink: false` dialects.
    let html_case = "| A | B |\n|---|---|\n| <span>hi</span> | https://example.com |\n<!-- raw -->\nNext.\n";
    let d_html = Dialect::new().html_as_text(true).autolink(false);
    assert_char_by_char_matches_whole(html_case, d_html, true);
    assert_char_by_char_matches_whole(html_case, d_html, false);
}

#[test]
fn crlf_and_bare_cr_split_across_tokens_match_whole_parse() {
    let dialect = Dialect::default();
    let crlf_table = "| A | B |\r\n|:---|---:|\r\n| 1 | **two** |\r\n| `three` | 4 |\r\n\r\nAfter CRLF.\r\n";

    // Stream byte-by-byte, splitting directly between `\r` and `\n` on every single line!
    assert_char_by_char_matches_whole(crlf_table, dialect, true);
    assert_char_by_char_matches_whole(crlf_table, dialect, false);

    // Confirm CRLF table still enters `TableTail::Open` after delimiter `\r\n`.
    let delim_done = "| A | B |\r\n|:---|---:|\r\n";
    stream_cached_with_meta(delim_done, dialect);
    STREAMS.with_borrow(|c| {
        assert!(
            matches!(c.peek(delim_done, dialect).unwrap().table_tail, TableTail::Open(_)),
            "CRLF delimiter row must enter TableTail::Open"
        );
    });

    // Standalone Mac `\r` line breaks fall back cleanly without miscounting rows.
    let bare_cr = "| A | B |\n|---|---|\n| 1 | 2 |\r| 3 | 4 |\n| 5 | 6 |\n";
    assert_char_by_char_matches_whole(bare_cr, dialect, true);
    assert_char_by_char_matches_whole(bare_cr, dialect, false);
}

#[test]
fn delimiter_edit_ref_def_after_table_and_nested_tables_fall_back_cleanly() {
    let dialect = Dialect::default();

    // 1. Delimiter row edited mid-stream (before `\n`) and after `\n` (non-append edit).
    let delim_stream = "| A | B | C |\n|---|---|---:|\n| 1 | 2 | 3 |\n";
    assert_char_by_char_matches_whole(delim_stream, dialect, true);
    let edited_delim = "| A | B | C |\n|:---:|:---|---:|\n| 1 | 2 | 3 |\n";
    assert_prefix_matches_whole(edited_delim, dialect, true);
    let broken_delim = "| A | B |\n|---|---|\n| 1 | 2 |\n";
    stream_cached_with_meta(broken_delim, dialect);
    let mismatched_delim = "| A | B |\n|---|---|---|\n| 1 | 2 |\n";
    assert_prefix_matches_whole(mismatched_delim, dialect, true);

    // 2. Link reference definition `[a]: /url` after a table (after blank line, immediately after,
    //    and split across tokens + multiline `[a]:\n/url`) resolves `[a]` inside header and rows.
    let ref_cases = [
        "| [a] | B |\n|---|---|\n| [a] | 2 |\n| 3 | 4 |\n\n[a]: https://example.com/after-blank\n",
        "| [a] | B |\n|---|---|\n| [a] | 2 |\n| 3 | 4 |\n[a]: https://example.com/immediate\n",
        "| [a] | B |\n|---|---|\n| [a] | 2 |\n\n[a]:\nhttps://example.com/multiline\n",
        "| [a] | B |\n|---|---|\n| `unclosed | 2 |\n---\n[a]: https://example.com/after-rule\n",
    ];
    for case in ref_cases {
        assert_char_by_char_matches_whole(case, dialect, true);
        assert_char_by_char_matches_whole(case, dialect, false);
        let (doc, _) = stream_cached_with_meta(case, dialect);
        let Block::Table(t) = &doc.0[0] else { panic!("expected table for {case:?}") };
        if case.contains("after-blank") || case.contains("multiline") || case.contains("after-rule") {
            assert_eq!(t.head[0].links.len(), 1, "header link [a] must resolve for {case:?}");
        }
    }

    // 3. Table inside blockquote and inside list falls back cleanly and matches char-by-char.
    let quoted_table = "> | A | B |\n> |---|---|\n> | 1 | **2** |\n> | 3 | 4 |\n";
    assert_char_by_char_matches_whole(quoted_table, dialect, true);
    assert_char_by_char_matches_whole(quoted_table, dialect, false);

    let list_table = "- item\n\n  | A | B |\n  |---|---|\n  | 1 | `2` |\n  | 3 | 4 |\n";
    assert_char_by_char_matches_whole(list_table, dialect, true);
    assert_char_by_char_matches_whole(list_table, dialect, false);
}

#[test]
fn deep_tail_fast_path_survives_identity_input_transform_and_eof_scan_resync_is_bounded() {
    let dialect = Dialect::default();

    // 1. A no-op / table-only `InputTransform` must NOT disable the nested-list `DeepTail` path.
    let table_only_t = InputTransform::new(|slice| {
        if slice.contains("@@EDIT@@") {
            slice.match_indices("@@EDIT@@").map(|(at, m)| InputEdit::new(at..at + m.len(), "replaced")).collect()
        } else {
            Vec::new()
        }
    })
    .key(4935u64);

    let mut deep = String::from("Intro.\n\n");
    for depth in 0..256 {
        for _ in 0..depth {
            deep.push_str("  ");
        }
        deep.push_str("- n\n");
    }
    let indent = "  ".repeat(256);
    for i in 0..70 {
        deep.push_str(&format!("{indent}- item {i}\n"));
    }
    stream_cached_with_transform(&deep, dialect, Some(&table_only_t));
    STREAMS.with_borrow(|c| {
        assert!(
            c.peek_with_transform(&deep, dialect, &table_only_t).unwrap().eof_deep_tail.is_some(),
            "identity InputTransform must keep DeepTail eligible"
        );
    });
    let before_parses = PARSES.with(Cell::get);
    let before_blocks = REPARSED_BLOCKS.with(Cell::get);
    for i in 70..75 {
        deep.push_str(&format!("{indent}- streamed {i}\n"));
        stream_cached_with_transform(&deep, dialect, Some(&table_only_t));
    }
    assert_eq!(PARSES.with(Cell::get), before_parses, "DeepTail with identity transform must not reparse");
    assert_eq!(REPARSED_BLOCKS.with(Cell::get) - before_blocks, 5);

    // 2. Bounded `eof_scan` resync in `extend_owned`: an open HTML block containing ``` where
    //    scanner & pulldown disagree must NOT rescan O(block²) across appends on the same cut.
    let mut html_stream = String::from("See [h].\n\nMiddle.\n\n<div>\n```\n");
    stream_cached_with_meta(&html_stream, dialect);
    let b_scan = REF_DEF_SCAN_BYTES.with(Cell::get);
    let mut added = 0usize;
    for i in 0..100 {
        let line = format!("line {i:03} inside html block with text\n");
        added += line.len();
        html_stream.push_str(&line);
        stream_cached_with_meta(&html_stream, dialect);
    }
    let scanned = REF_DEF_SCAN_BYTES.with(Cell::get) - b_scan;
    assert!(
        scanned <= added * 3,
        "eof_scan resync must stay O(N) while last_cut does not advance: scanned={scanned}, added={added}"
    );
    // Once the HTML block closes and a new cut advances, resync clears `in_fence()` cleanly.
    html_stream.push_str("</div>\n\nSettled paragraph.\n\n");
    stream_cached_with_meta(&html_stream, dialect);
    STREAMS.with_borrow(|c| {
        assert!(
            !c.peek(&html_stream, dialect).unwrap().eof_scan.in_fence(),
            "eof_scan must resync once last_cut advances"
        );
    });
}

fn assert_chunked_matches_whole(chunks: &[&str], dialect: Dialect) {
    STREAMS.with_borrow_mut(|c| {
        c.docs.rest();
        c.docs.rest();
        c.docs.rest();
        c.max_len = 0;
    });
    let mut acc = String::new();
    for ch in chunks {
        acc.push_str(ch);
        assert_prefix_matches_whole(&acc, dialect, true);
    }
}

#[test]
fn streaming_close_tail_settled_row_and_escape_edge_repros_match_whole() {
    let dialect = Dialect::default();

    // All 7 adversarial streaming-parity repros tested both standalone (detect_table_tail)
    // and after an already-settled row (extend_table_tail_owned), both char-by-char and chunked.
    let repro_chunks: &[&[&str]] = &[
        // 1. Unclosed backtick on newline-terminated row, followed by a clean row.
        &["| H |\n|---|\n", "| `x\n", "| y |\n"],
        &["| H |\n|---|\n| s0 |\n", "| `x\n", "| y |\n"],
        // 2. Unclosed link destination on newline-terminated row, followed by a clean row.
        &["| H |\n|---|\n", "| [a](u\n", "| y |\n"],
        &["| H |\n|---|\n| s0 |\n", "| [a](u\n", "| y |\n"],
        // 3. Dropped trailing backtick at end of newline-terminated row, followed by a clean row.
        &["| A | B |\n|---|---|\n", "| a | `\n", "| b | c |\n"],
        &["| A | B |\n|---|---|\n| s0 | s1 |\n", "| a | `\n", "| b | c |\n"],
        // 4. Excess columns past table width after unclosed backtick, then empty row / blank line.
        &["| A | B |\n|---|---|\n", "| `a || ok |\n", "||\n", "| z | w |\n"],
        &["| A | B |\n|---|---|\n| s0 | s1 |\n", "| `a || ok |\n", "||\n", "| z | w |\n"],
        &["| A | B |\n|---|---|\n", "| `a || ok |\n", "\n", "After.\n"],
        &["| A | B |\n|---|---|\n| s0 | s1 |\n", "| `a || ok |\n", "\n", "After.\n"],
        // 5. Unclosed backtick + empty cell followed by excess-column-only row.
        &["| A | B |\n|---|---|\n", "| `a ||\n", "||| ok |\n", "| z | w |\n"],
        &["| A | B |\n|---|---|\n| s0 | s1 |\n", "| `a ||\n", "||| ok |\n", "| z | w |\n"],
        // 6. Double backslash before pipe (\\|) kept inside cell by pulldown-cmark, then blank / empty row.
        &["| A | B |\n|---|---|\n", "| `a\\\\|b |\n", "\n", "After.\n"],
        &["| A | B |\n|---|---|\n| s0 | s1 |\n", "| `a\\\\|b |\n", "\n", "After.\n"],
        &["| A | B |\n|---|---|\n| s0 | s1 |\n", "| `a\\\\|b |\n", "||\n", "| z | w |\n"],
        // 7a. Backslash before backtick inside code span (\` does not escape closing backtick).
        &["| A | B |\n|---|---|\n", "| `a\\` `b |\n", "\n", "After.\n"],
        &["| A | B |\n|---|---|\n| s0 | s1 |\n", "| `a\\` `b |\n", "\n", "After.\n"],
        // 7b. Backslash before `)` inside link destination (\`) still closes find(')') in close_tail).
        &["| A | B |\n|---|---|\n", "| [a](b\\) `c ) |\n", "\n", "After.\n"],
        &["| A | B |\n|---|---|\n| s0 | s1 |\n", "| [a](b\\) `c ) |\n", "\n", "After.\n"],
        // 8. Unclosed backtick in the header row itself followed by lone `|` -> `||` then normal row.
        &["| a | `b |\n|---|---|\n", "|   |\n", "| ok | done |\n"],
        &["| a | `b |\n|---|---|\n", "|", "|\n", "| ok | done |\n"],
    ];

    for chunks in repro_chunks {
        assert_chunked_matches_whole(chunks, dialect);
        let full: String = chunks.concat();
        assert_char_by_char_matches_whole(&full, dialect, true);
        assert_char_by_char_matches_whole(&full, dialect, false);
    }
}

#[test]
fn deep_tail_non_identity_input_transform_falls_back_to_cut_not_full_parse() {
    let dialect = Dialect::default();
    let edit_t = InputTransform::new(|slice| {
        slice.match_indices("@@EDIT@@").map(|(at, m)| InputEdit::new(at..at + m.len(), "replaced")).collect()
    })
    .key(4963u64);

    let mut deep = String::from("Settled intro paragraph before deep list.\n\n");
    for depth in 0..256 {
        for _ in 0..depth {
            deep.push_str("  ");
        }
        deep.push_str("- n\n");
    }
    let indent = "  ".repeat(256);
    for i in 0..70 {
        deep.push_str(&format!("{indent}- item {i}\n"));
    }

    let (_, m0, _) = stream_cached_with_transform(&deep, dialect, Some(&edit_t));
    STREAMS.with_borrow(|c| {
        assert!(c.peek_with_transform(&deep, dialect, &edit_t).unwrap().eof_deep_tail.is_some());
    });

    // Appending a line that triggers a non-identity edit inside DeepTail must fall back to
    // incremental `Cut` (keeping settled block 0 shared and incrementing tail parses, not whole).
    deep.push_str(&format!("{indent}- trigger @@EDIT@@ here\n"));
    let before = PARSES.with(Cell::get);
    let (d1, m1, _) = stream_cached_with_transform(&deep, dialect, Some(&edit_t));
    let after = PARSES.with(Cell::get);

    assert_eq!(after.0 - before.0, 0, "non-identity DeepTail edit must fall back to Cut, not parse_full");
    assert_eq!(after.1 - before.1, 1, "expected exactly 1 incremental Cut tail parse");
    assert!(Rc::ptr_eq(&m0[0], &m1[0]), "settled intro paragraph must remain shared across Cut fallback");
    assert_eq!(d1.0.len(), 2);
}

#[test]
fn remap_span_map_rejects_u32_overflow_without_truncation() {
    let mut map = crate::markdown::parser::SpanMap::default();
    map.push(12..18, 0..6);
    assert!(super::remap_span_map(&mut map, 12, 100).is_some());
    assert_eq!(map.0[0].src(), 100..106);

    // Remapping past u32::MAX must return None rather than truncating via `as u32`.
    let mut overflow = crate::markdown::parser::SpanMap::default();
    overflow.push(12..18, 0..6);
    let huge = usize::try_from(u32::MAX).unwrap();
    assert!(super::remap_span_map(&mut overflow, 12, huge).is_none());

    // Underflowing prefix_len must also return None.
    let mut underflow = crate::markdown::parser::SpanMap::default();
    underflow.push(4..8, 0..4);
    assert!(super::remap_span_map(&mut underflow, 12, 100).is_none());
}

#[test]
fn table_tail_bails_out_when_prefix_plus_tail_exceeds_cell_budget() {
    let dialect = Dialect::default();
    let base_src = "| a | b | c | d |\n|---|---|---|---|\n| 1 | 2 | 3 | 4 |\n| 5 | 6 | 7 | 8 |\n";
    let _ = doc_cached_with_meta(base_src, dialect);
    let base = CACHE.with_borrow(|c| c.peek(base_src, dialect).expect("cached table").clone());
    // Retained prefix = 4 header cells + 8 settled body cells = 12 cells.
    let one_row = format!("{base_src}| 9 | 10 | 11 | 12 |\n");
    let (open, eof_scan) = super::plan_table_tail(&base, base_src.len(), &one_row).expect("open tail");

    let run = |limit| {
        super::extend_table_tail_with_limit(
            base.clone(),
            base_src.len(),
            open,
            eof_scan,
            &one_row,
            crate::markdown::parser::parse_doc_with_refs,
            false,
            dialect,
            limit,
        )
    };
    // 12 retained + 4 added + 4 transient margin = 20.
    assert!(run(20).is_some(), "tail within retained + added + margin budget must stay incremental");
    assert!(run(19).is_none(), "tail crossing budget across retained prefix + tail must bail out");
    assert!(run(12).is_none(), "already-exhausted prefix must bail out immediately");
}
